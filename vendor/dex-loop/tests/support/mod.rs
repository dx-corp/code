//! In-memory ports for scenario tests.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use dex_loop::{
    ApprovalId, Budget, CallId, CancellationToken, Claim, ClientToolSpec, Context, Cursor, Effects,
    Engine, Entry, Event, ExecutorKind, Fenced, GovernanceClass, Lexicon, Log, Message, Model,
    ModelChunk, ModelError, NoCompaction, Outcome, Output, OutputRef, PrincipalId, ProposedCall,
    Summarize, Summary, ThreadId, ToolName, ToolResult, ToolSpec, Tools, TurnId, Usage, Verdict,
    rehydrate,
};
use futures_util::{FutureExt, Stream, StreamExt, stream};
use tokio::sync::Barrier;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn thread() -> ThreadId {
    ThreadId {
        org: "org-1".into(),
        workspace: "ws-1".into(),
        thread: "thread-1".into(),
    }
}

pub fn alice() -> PrincipalId {
    PrincipalId::new("alice")
}

pub fn bob() -> PrincipalId {
    PrincipalId::new("bob")
}

pub fn call_id(turn: &str, step: u32, index: usize) -> CallId {
    CallId::new(format!("{turn}-{step}-{index}"))
}

pub type TestEngine<C = NoCompaction> =
    Engine<FakeLog, FakeModel, FakeTools, FakeEffects, Lexicon, C>;

pub fn engine(log: &FakeLog, model: &FakeModel, tools: &FakeTools, budget: Budget) -> TestEngine {
    engine_with(log, model, tools, &FakeEffects::default(), budget)
}

pub fn engine_with(
    log: &FakeLog,
    model: &FakeModel,
    tools: &FakeTools,
    effects: &FakeEffects,
    budget: Budget,
) -> TestEngine {
    Engine::new(
        log.clone(),
        model.clone(),
        tools.clone(),
        effects.clone(),
        Lexicon::default(),
        budget,
    )
}

// ---------------------------------------------------------------- Log

#[derive(Default)]
struct LogState {
    events: Vec<(Cursor, Event)>,
    text_writes: Vec<String>,
    /// Writes still allowed before every write is refused.
    allowed_writes: Option<usize>,
    refused: usize,
    /// Committed by another writer just before the next reply is published.
    before_reply: Option<Event>,
}

impl LogState {
    fn admit(&mut self) -> Result<(), Fenced> {
        if let Some(allowed) = &mut self.allowed_writes {
            if *allowed == 0 {
                self.refused += 1;
                return Err(Fenced::new("lease generation moved"));
            }
            *allowed -= 1;
        }
        Ok(())
    }

    fn push(&mut self, event: Event) -> Cursor {
        let cursor = Cursor(self.events.len() as i64 + 1);
        self.events.push((cursor, event));
        cursor
    }
}

/// Coalesces consecutive text into one `TextDelta` row, as a real log does.
#[derive(Clone, Default)]
pub struct FakeLog {
    state: Arc<Mutex<LogState>>,
}

/// Alice's `UserMessage` for `turn`, with no attachments or client tools.
pub fn user_message(turn: &str, text: &str) -> Event {
    Event::UserMessage {
        author: Some(dex_loop::TurnAuthor::person()),
        interaction_mode: dex_loop::InteractionMode::Unspecified,
        turn: TurnId::new(turn),
        message_id: None,
        principal: alice(),
        text: text.into(),
        attachments: Vec::new(),
        client_tools: Vec::new(),
        authorized_tools: Vec::new(),
        model_binding: None,
        context_window_tokens: None,
        max_cost_micros: None,
        voice: None,
        approval_mode: dex_loop::ApprovalMode::Interactive,
        page: None,
        specialist_profile: None,
        asker: None,
    }
}

impl FakeLog {
    /// A host-side write (ingress). Never fenced.
    pub fn host_append(&self, event: Event) -> Cursor {
        lock(&self.state).push(event)
    }

    /// Appends Alice's `UserMessage` and returns the rehydrated context.
    pub fn start_turn(&self, turn: &str, text: &str) -> Context {
        self.start_turn_with_client_tools(turn, text, Vec::new())
    }

    /// Appends `principal`'s `UserMessage` and returns the rehydrated context.
    pub fn start_turn_as(&self, principal: PrincipalId, turn: &str, text: &str) -> Context {
        let mut message = user_message(turn, text);
        if let Event::UserMessage { principal: who, .. } = &mut message {
            *who = principal;
        }
        self.host_append(message);
        self.rehydrate()
    }

    /// Appends Alice's `UserMessage`, declaring `client_tools`, and returns
    /// the rehydrated context.
    pub fn start_turn_with_client_tools(
        &self,
        turn: &str,
        text: &str,
        client_tools: Vec<ClientToolSpec>,
    ) -> Context {
        self.host_append(Event::UserMessage {
            author: Some(dex_loop::TurnAuthor::person()),
            interaction_mode: dex_loop::InteractionMode::Unspecified,
            turn: TurnId::new(turn),
            message_id: None,
            principal: alice(),
            text: text.into(),
            attachments: Vec::new(),
            client_tools,
            authorized_tools: Vec::new(),
            model_binding: None,
            context_window_tokens: None,
            max_cost_micros: None,
            voice: None,
            approval_mode: dex_loop::ApprovalMode::Interactive,
            page: None,
            specialist_profile: None,
            asker: None,
        });
        self.rehydrate()
    }

    /// Appends Alice's `UserMessage` under `approval_mode` and returns the
    /// rehydrated context.
    pub fn start_turn_with_approval_mode(
        &self,
        turn: &str,
        text: &str,
        approval_mode: dex_loop::ApprovalMode,
    ) -> Context {
        self.host_append(Event::UserMessage {
            author: Some(dex_loop::TurnAuthor::person()),
            interaction_mode: dex_loop::InteractionMode::Unspecified,
            turn: TurnId::new(turn),
            message_id: None,
            principal: alice(),
            text: text.into(),
            attachments: Vec::new(),
            client_tools: Vec::new(),
            authorized_tools: Vec::new(),
            model_binding: None,
            context_window_tokens: None,
            max_cost_micros: None,
            voice: None,
            approval_mode,
            page: None,
            specialist_profile: None,
            asker: None,
        });
        self.rehydrate()
    }

    /// The client's report for a `ClientToolRequested` call.
    pub fn submit_tool_result(&self, call: &CallId, outcome: Outcome, output: &str) {
        self.host_append(Event::ClientToolResult {
            call: call.clone(),
            principal: alice(),
            outcome,
            output: output.into(),
        });
    }

    pub fn rehydrate(&self) -> Context {
        rehydrate(thread(), &self.entries())
    }

    pub fn entries(&self) -> Vec<(Cursor, Event)> {
        lock(&self.state).events.clone()
    }

    pub fn events(&self) -> Vec<Event> {
        self.entries().into_iter().map(|(_, event)| event).collect()
    }

    pub fn shapes(&self) -> Vec<String> {
        self.events().iter().map(shape).collect()
    }

    /// Shapes of the events after the first `skip`.
    pub fn shapes_after(&self, skip: usize) -> Vec<String> {
        self.shapes().into_iter().skip(skip).collect()
    }

    pub fn len(&self) -> usize {
        lock(&self.state).events.len()
    }

    /// Every `append_text` call, before coalescing.
    pub fn text_writes(&self) -> Vec<String> {
        lock(&self.state).text_writes.clone()
    }

    /// The engine may make `writes` more writes; later writes fail.
    pub fn fence_after(&self, writes: usize) {
        lock(&self.state).allowed_writes = Some(writes);
    }

    /// `event` lands after the engine last read control and before its next
    /// reply is published: what a host that stops running in between allows.
    #[allow(dead_code)] // used by tests/private_redirect.rs only
    pub fn lands_before_reply(&self, event: Event) {
        lock(&self.state).before_reply = Some(event);
    }

    pub fn refused(&self) -> usize {
        lock(&self.state).refused
    }
}

impl Log for FakeLog {
    async fn append(&self, events: &[Event]) -> Result<Vec<Cursor>, Fenced> {
        let mut state = lock(&self.state);
        state.admit()?;
        Ok(events
            .iter()
            .map(|event| state.push(event.clone()))
            .collect())
    }

    /// As dex-runtime's log: a reply written before a steer is refused.
    async fn append_shared_reply(
        &self,
        events: &[Event],
        control_through: Cursor,
    ) -> Result<Vec<Cursor>, Fenced> {
        {
            let mut state = lock(&self.state);
            if let Some(event) = state.before_reply.take() {
                state.push(event);
            }
            if state.events.iter().any(|(cursor, event)| {
                *cursor > control_through && matches!(event, Event::Steer { .. })
            }) {
                return Err(Fenced::new("guidance arrived before publication"));
            }
        }
        self.append(events).await
    }

    async fn append_text(&self, text: String) -> Result<(), Fenced> {
        let mut state = lock(&self.state);
        state.admit()?;
        state.text_writes.push(text.clone());
        if let Some((_, Event::TextDelta { text: row })) = state.events.last_mut() {
            row.push_str(&text);
        } else {
            state.push(Event::TextDelta { text });
        }
        Ok(())
    }

    async fn control_since(&self, after: Cursor) -> Result<Vec<(Cursor, Event)>, Fenced> {
        Ok(lock(&self.state)
            .events
            .iter()
            .filter(|(cursor, event)| *cursor > after && event.is_control())
            .cloned()
            .collect())
    }
}

// ---------------------------------------------------------------- Model

pub fn text(text: &str) -> Result<ModelChunk, ModelError> {
    Ok(ModelChunk::Text(text.into()))
}

pub fn thinking(text: &str) -> Result<ModelChunk, ModelError> {
    Ok(ModelChunk::Thinking(text.into()))
}

pub fn call(name: &str, args: serde_json::Value) -> Result<ModelChunk, ModelError> {
    Ok(ModelChunk::ToolCall {
        name: ToolName::new(name),
        args,
    })
}

pub fn usage(
    input_tokens: u64,
    output_tokens: u64,
    cost_micros: u64,
) -> Result<ModelChunk, ModelError> {
    Ok(ModelChunk::Usage(Usage {
        input_tokens,
        output_tokens,
        cost_micros,
        ..Usage::default()
    }))
}

#[derive(Default)]
struct ModelState {
    scripts: VecDeque<Vec<Result<ModelChunk, ModelError>>>,
    chunk_delay: Duration,
    /// After its script, a call's stream never yields again or ends.
    hang: bool,
    seen: Vec<Vec<Message>>,
    offered: Vec<Vec<String>>,
}

/// Replays one script per model call and records what each call was sent.
#[derive(Clone, Default)]
pub struct FakeModel {
    state: Arc<Mutex<ModelState>>,
}

impl FakeModel {
    pub fn new(scripts: Vec<Vec<Result<ModelChunk, ModelError>>>) -> Self {
        let model = Self::default();
        lock(&model.state).scripts = scripts.into();
        model
    }

    pub fn with_chunk_delay(self, delay: Duration) -> Self {
        lock(&self.state).chunk_delay = delay;
        self
    }

    /// Each call's stream stays open after its script: no further chunk and
    /// no end, as a provider that stalls mid-response.
    #[allow(dead_code)] // used by tests/prefetch.rs only
    pub fn hanging(self) -> Self {
        lock(&self.state).hang = true;
        self
    }

    /// The history of every model call, in order.
    pub fn seen(&self) -> Vec<Vec<Message>> {
        lock(&self.state).seen.clone()
    }

    /// The tool names offered to every model call, in order.
    pub fn offered(&self) -> Vec<Vec<String>> {
        lock(&self.state).offered.clone()
    }

    pub fn calls(&self) -> usize {
        lock(&self.state).seen.len()
    }
}

impl Model for FakeModel {
    fn stream<'a>(
        &'a self,
        ctx: &'a Context,
        tools: &'a [&'a ToolSpec],
    ) -> impl Stream<Item = Result<ModelChunk, ModelError>> + Send + 'a {
        let mut state = lock(&self.state);
        state.seen.push(
            ctx.history()
                .iter()
                .map(|entry| entry.message.clone())
                .collect(),
        );
        state
            .offered
            .push(tools.iter().map(|spec| spec.name.to_string()).collect());
        let script = state.scripts.pop_front().unwrap_or_else(|| {
            vec![Err(ModelError {
                class: dex_loop::ErrorClass::Unknown,
                message: "no script left".into(),
            })]
        });
        let delay = state.chunk_delay;
        let hang = state.hang;
        let hold = stream::once(async move {
            if hang {
                std::future::pending::<()>().await;
            }
        })
        .filter_map(|()| async { None });
        stream::iter(script)
            .then(move |chunk| async move {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                chunk
            })
            .chain(hold)
    }
}

// ---------------------------------------------------------------- Tools

pub fn read_tool(name: &str) -> ToolSpec {
    spec(name, true, true, ExecutorKind::InProcess)
}

/// A read whose arguments must be an object with a string `key`.
#[allow(dead_code)] // used by tests/prefetch.rs only
pub fn strict_read_tool(name: &str) -> ToolSpec {
    ToolSpec {
        description: String::new(),
        schema: serde_json::json!({
            "type": "object",
            "properties": {"key": {"type": "string"}},
            "required": ["key"],
        }),
        ..read_tool(name)
    }
}

pub fn write_tool(name: &str) -> ToolSpec {
    spec(name, false, true, ExecutorKind::ToolExecutor)
}

pub fn ask_tool(name: &str) -> ToolSpec {
    spec(name, true, true, ExecutorKind::User)
}

/// A tool a test's client session declares on `Send`, exactly as
/// `Context::client_tools` stores it (unresolved: the client's own claim).
/// Composing that into an actual `Tools::catalog()` entry is a host concern
/// (`dex_tools::client::declare` in dex-runtime); a dex-loop-level test that
/// wants a dispatchable `Client`-executor tool uses `client_executed_tool`
/// on `FakeTools` directly instead.
pub fn client_tool(name: &str, read_only: bool) -> ClientToolSpec {
    ClientToolSpec {
        name: ToolName::new(name),
        schema: serde_json::json!({"type": "object"}),
        read_only,
        label: format!("Label for {name}"),
    }
}

/// A catalog entry with `ExecutorKind::Client`, as a host's `Tools::catalog`
/// would offer one already resolved from a client's declaration.
pub fn client_executed_tool(name: &str, read_only: bool) -> ToolSpec {
    ToolSpec {
        description: String::new(),
        name: ToolName::new(name),
        label: format!("Label for {name}"),
        schema: serde_json::json!({"type": "object"}),
        read_only,
        core: true,
        governance: if read_only {
            GovernanceClass::Plain
        } else {
            GovernanceClass::Guardian
        },
        executor: ExecutorKind::Client,
    }
}

/// Not core: offered only after `tools.search` exposes it.
pub fn hidden_read_tool(name: &str) -> ToolSpec {
    spec(name, true, false, ExecutorKind::ToolExecutor)
}

fn spec(name: &str, read_only: bool, core: bool, executor: ExecutorKind) -> ToolSpec {
    ToolSpec {
        description: String::new(),
        name: ToolName::new(name),
        label: format!("Label for {name}"),
        schema: serde_json::json!({"type": "object"}),
        read_only,
        core,
        governance: GovernanceClass::Plain,
        executor,
    }
}

#[derive(Clone, Debug)]
pub struct RunRecord {
    pub call: CallId,
    /// The thread `Tools::run` was called with. `CallId` alone is unique
    /// only within a thread, so tests that check downstream uniqueness
    /// assert on the pair.
    pub thread: ThreadId,
    pub args: serde_json::Value,
    pub started: Instant,
    pub finished: Instant,
    pub cancelled: bool,
}

type Hook = Arc<dyn Fn(&ProposedCall) + Send + Sync>;

#[derive(Default)]
struct ToolState {
    inline_results: HashMap<String, String>,
    error_results: HashMap<String, String>,
    verdicts: HashMap<String, Verdict>,
    principal_verdicts: HashMap<(String, PrincipalId), Verdict>,
    searches: HashMap<String, Vec<ToolName>>,
    delays: HashMap<String, Duration>,
    barrier: Option<(Arc<Barrier>, Vec<String>)>,
    on_run: Option<Hook>,
    runs: Vec<RunRecord>,
    policy_checks: Vec<(CallId, PrincipalId)>,
    /// What the safety review of each call to a tool costs.
    review_costs: HashMap<String, u64>,
    /// Every call `Tools::wrap_client_result` was asked to finish, in order.
    wrapped: Vec<CallId>,
    /// Stored outputs of identical calls hold the same content.
    same_stored: bool,
    /// Comparing stored outputs never finishes, as a stalled storage read.
    stalled_comparison: bool,
    /// How far the clock moves once a stalled comparison begins.
    stalled_for: Option<Duration>,
    /// Contents given to stored outputs, in run order, cycling.
    stored_contents: Vec<String>,
    /// The content of each stored output, by reference.
    contents_by_ref: HashMap<String, String>,
}

#[derive(Clone)]
pub struct FakeTools {
    catalog: Arc<[ToolSpec]>,
    wrappers: Arc<[dex_loop::ToolWrapper]>,
    system_wrappers: Option<Arc<[dex_loop::ToolWrapper]>>,
    blocked_system_reads: Arc<[ToolName]>,
    act: bool,
    act_operations: Arc<[dex_loop::ActOperation]>,
    named: Option<ToolName>,
    duplicates: Arc<[ToolName]>,
    state: Arc<Mutex<ToolState>>,
}

impl FakeTools {
    pub fn new(catalog: Vec<ToolSpec>) -> Self {
        Self {
            catalog: catalog.into(),
            wrappers: Arc::from([]),
            system_wrappers: None,
            blocked_system_reads: Arc::from([]),
            act: false,
            act_operations: Arc::from([]),
            named: None,
            duplicates: Arc::from([]),
            state: Arc::default(),
        }
    }

    /// Every call to `tool` is reviewed first, at `cost`, as the host's guardian
    /// does: one that does not fit what the turn can spend is denied.
    #[allow(dead_code)] // configured by the spend cap scenarios
    pub fn with_review_cost(self, tool: &str, cost: u64) -> Self {
        lock(&self.state).review_costs.insert(tool.into(), cost);
        self
    }

    /// Tools whose identical repeat in a turn is a duplicate (connector
    /// writes in production).
    #[allow(dead_code)] // configured by the repeated-change scenarios
    pub fn with_duplicates(mut self, names: &[&str]) -> Self {
        self.duplicates = names.iter().map(|name| ToolName::new(*name)).collect();
        self
    }

    /// Declare wrappers routing to catalog tools.
    #[allow(dead_code)] // configured by the wrapper scenarios
    pub fn wrappers(mut self, wrappers: Vec<dex_loop::ToolWrapper>) -> Self {
        self.wrappers = wrappers.into();
        self
    }

    #[allow(dead_code)]
    pub fn system_wrappers(mut self, wrappers: Vec<dex_loop::ToolWrapper>) -> Self {
        self.system_wrappers = Some(wrappers.into());
        self
    }

    #[allow(dead_code)]
    pub fn blocked_system_reads(mut self, names: &[&str]) -> Self {
        self.blocked_system_reads = names.iter().map(|name| ToolName::new(*name)).collect();
        self
    }

    /// Declare `act`, the preview-then-submit path for changes.
    #[allow(dead_code)] // configured by the act scenarios
    pub fn with_act(mut self) -> Self {
        self.act = true;
        self
    }

    /// The one operation the turn's instructions say how to call.
    #[allow(dead_code)] // configured by the tool exposure scenarios
    pub fn with_named_in_instructions(mut self, name: &str) -> Self {
        self.named = Some(ToolName::new(name));
        self
    }

    /// Changes `act` reaches without a search, each by name and summary.
    #[allow(dead_code)] // configured by the act scenarios
    pub fn with_act_operations(mut self, operations: &[(&str, &str)]) -> Self {
        self.act_operations = operations
            .iter()
            .map(|(tool, summary)| dex_loop::ActOperation {
                tool: ToolName::new(*tool),
                summary: (*summary).to_owned(),
            })
            .collect();
        self
    }

    /// Match tools whose production contract retains bounded inline text.
    #[allow(dead_code)] // configured by the GRC context integration test
    pub fn inline_result(self, tool: &str, text: &str) -> Self {
        lock(&self.state)
            .inline_results
            .insert(tool.into(), text.into());
        self
    }

    pub fn error_result(self, tool: &str, message: &str) -> Self {
        lock(&self.state)
            .error_results
            .insert(tool.into(), message.into());
        self
    }

    /// Every stored output of an identical call holds the same content.
    #[allow(dead_code)] // configured by the no-progress scenarios
    pub fn same_stored_outputs(self) -> Self {
        lock(&self.state).same_stored = true;
        self
    }

    /// Comparing stored outputs never finishes, as a stalled storage read.
    #[allow(dead_code)] // configured by the no-progress scenarios
    pub fn stalled_comparison(self) -> Self {
        lock(&self.state).stalled_comparison = true;
        self
    }

    /// [`Self::stalled_comparison`], with the clock moved `past` the moment
    /// the first one begins. Needs a current-thread runtime.
    #[allow(dead_code)] // configured by the script deadline scenario
    pub fn comparison_outlives(self, past: Duration) -> Self {
        lock(&self.state).stalled_for = Some(past);
        self.stalled_comparison()
    }

    /// Stored outputs hold these contents, one per run in order, cycling.
    #[allow(dead_code)] // configured by the no-progress scenarios
    pub fn stored_contents(self, contents: &[&str]) -> Self {
        lock(&self.state).stored_contents = contents.iter().map(|&text| text.to_owned()).collect();
        self
    }

    pub fn verdict(self, tool: &str, verdict: Verdict) -> Self {
        self.set_verdict(tool, verdict);
        self
    }

    /// Changes policy for later checks (a grant revoked while parked).
    pub fn set_verdict(&self, tool: &str, verdict: Verdict) {
        lock(&self.state).verdicts.insert(tool.into(), verdict);
    }

    /// Policy for `tool` when the call acts under `principal`.
    pub fn verdict_for(self, tool: &str, principal: PrincipalId, verdict: Verdict) -> Self {
        lock(&self.state)
            .principal_verdicts
            .insert((tool.into(), principal), verdict);
        self
    }

    pub fn search_result(self, query: &str, tools: &[&str]) -> Self {
        lock(&self.state).searches.insert(
            query.into(),
            tools.iter().map(|t| ToolName::new(*t)).collect(),
        );
        self
    }

    /// Calls whose `args.key` equals `key` sleep for `delay`.
    pub fn delay(self, key: &str, delay: Duration) -> Self {
        lock(&self.state).delays.insert(key.into(), delay);
        self
    }

    /// Calls with these `args.key` values wait for each other before
    /// sleeping. Serial dispatch would deadlock; the timeout turns that into
    /// an error result.
    pub fn barrier(self, keys: &[&str]) -> Self {
        lock(&self.state).barrier = Some((
            Arc::new(Barrier::new(keys.len())),
            keys.iter().map(|key| (*key).to_owned()).collect(),
        ));
        self
    }

    pub fn on_run(self, hook: impl Fn(&ProposedCall) + Send + Sync + 'static) -> Self {
        lock(&self.state).on_run = Some(Arc::new(hook));
        self
    }

    pub fn runs(&self) -> Vec<RunRecord> {
        lock(&self.state).runs.clone()
    }

    pub fn run_ids(&self) -> Vec<String> {
        self.runs().iter().map(|run| run.call.to_string()).collect()
    }

    pub fn run_of(&self, call: &CallId) -> RunRecord {
        self.runs()
            .into_iter()
            .find(|run| &run.call == call)
            .unwrap_or_else(|| panic!("{call} never ran"))
    }

    pub fn policy_checks(&self) -> Vec<(String, String)> {
        lock(&self.state)
            .policy_checks
            .iter()
            .map(|(call, principal)| (call.to_string(), principal.to_string()))
            .collect()
    }

    /// Every call id `wrap_client_result` was asked to finish, in order --
    /// the engine's own record of when it routed a client-reported result
    /// through the host, whether live or on replay.
    pub fn wrapped_calls(&self) -> Vec<CallId> {
        lock(&self.state).wrapped.clone()
    }
}

fn key(call: &ProposedCall) -> String {
    call.args
        .get("key")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

pub fn output_for(call: &CallId) -> ToolResult {
    ToolResult::stored(OutputRef::new(format!("out/{call}")), None)
}

impl Tools for FakeTools {
    fn catalog(&self) -> &[ToolSpec] {
        &self.catalog
    }

    fn wrappers(&self) -> &[dex_loop::ToolWrapper] {
        &self.wrappers
    }

    fn wrappers_for(&self, ctx: &Context) -> &[dex_loop::ToolWrapper] {
        if ctx.system_turn().is_some() {
            self.system_wrappers.as_deref().unwrap_or(&self.wrappers)
        } else {
            &self.wrappers
        }
    }

    fn act(&self) -> bool {
        self.act
    }

    fn repeat_is_duplicate(&self, name: &ToolName) -> bool {
        self.duplicates.contains(name)
    }

    fn act_operations(&self) -> &[dex_loop::ActOperation] {
        &self.act_operations
    }

    fn named_in_instructions(&self, name: &ToolName) -> bool {
        self.named.as_ref() == Some(name)
    }

    fn codemode_refusal_invocations(&self, ctx: &Context) -> Vec<ToolName> {
        if ctx.system_turn().is_some() {
            self.blocked_system_reads.to_vec()
        } else {
            Vec::new()
        }
    }

    fn spec_for(&self, ctx: &Context, name: &ToolName) -> Option<ToolSpec> {
        if ctx.system_turn().is_some() && self.blocked_system_reads.contains(name) {
            return None;
        }
        self.spec(name).cloned()
    }

    fn is_system_turn_page_read(&self, ctx: &Context, call: &ProposedCall) -> bool {
        ctx.system_turn().is_some() && self.blocked_system_reads.contains(&call.tool)
    }

    async fn search(&self, _principal: &PrincipalId, query: &str) -> Vec<ToolName> {
        lock(&self.state)
            .searches
            .get(query)
            .cloned()
            .unwrap_or_default()
    }

    async fn policy(&self, _ctx: &Context, call: &ProposedCall) -> Verdict {
        let mut state = lock(&self.state);
        state
            .policy_checks
            .push((call.id.clone(), call.principal.clone()));
        if let Some(&cost_micros) = state.review_costs.get(call.tool.as_str()) {
            let review = dex_loop::ReviewSpend::hold(cost_micros);
            if review.allowed().is_some_and(|left| left < cost_micros) {
                review.settle(Usage::default());
                return Verdict::Deny("its safety check does not fit".into());
            }
            review.settle(Usage {
                input_tokens: 100,
                output_tokens: 10,
                cost_micros,
                ..Usage::default()
            });
        }
        let by_principal = (call.tool.to_string(), call.principal.clone());
        state
            .principal_verdicts
            .get(&by_principal)
            .or_else(|| state.verdicts.get(call.tool.as_str()))
            .cloned()
            .unwrap_or(Verdict::Allow)
    }

    async fn run(
        &self,
        thread: &ThreadId,
        call: &ProposedCall,
        cancel: &CancellationToken,
    ) -> ToolResult {
        let started = Instant::now();
        let key = key(call);
        let (delay, barrier, hook) = {
            let state = lock(&self.state);
            let barrier = state
                .barrier
                .as_ref()
                .filter(|(_, keys)| keys.contains(&key))
                .map(|(barrier, _)| Arc::clone(barrier));
            (
                state.delays.get(&key).copied().unwrap_or_default(),
                barrier,
                state.on_run.clone(),
            )
        };
        if let Some(hook) = hook {
            hook(call);
        }
        let mut result = if call.principal.as_str().starts_with("system:")
            && self.blocked_system_reads.contains(&call.tool)
        {
            ToolResult::error(
                "system turn page read refused: available wake refs are [wake:control-test:declared]",
            )
        } else {
            let state = lock(&self.state);
            state
                .error_results
                .get(call.tool.as_str())
                .map(|message| ToolResult::error(message.clone()))
                .or_else(|| {
                    state
                        .inline_results
                        .get(call.tool.as_str())
                        .map(|text| ToolResult {
                            outcome: Outcome::Succeeded,
                            output: Output::Text(text.clone()),
                            receipt: None,
                        })
                })
                .unwrap_or_else(|| output_for(&call.id))
        };
        let mut cancelled = false;
        if let Some(barrier) = barrier
            && tokio::time::timeout(Duration::from_secs(5), barrier.wait())
                .await
                .is_err()
        {
            result = ToolResult::error("barrier timed out: calls did not overlap");
        }
        tokio::select! {
            () = tokio::time::sleep(delay) => {}
            () = cancel.cancelled() => {
                cancelled = true;
                result = ToolResult::error("cancelled");
            }
        }
        let mut state = lock(&self.state);
        if let Output::Ref(reference) = &result.output
            && !state.stored_contents.is_empty()
        {
            let content = state.stored_contents
                [state.contents_by_ref.len() % state.stored_contents.len()]
            .clone();
            state
                .contents_by_ref
                .insert(reference.as_str().to_owned(), content);
        }
        state.runs.push(RunRecord {
            call: call.id.clone(),
            thread: thread.clone(),
            args: call.args.clone(),
            started,
            finished: Instant::now(),
            cancelled,
        });
        result
    }

    async fn resolve_codemode_result(
        &self,
        ctx: &Context,
        call: &ProposedCall,
        result: &ToolResult,
        _max_bytes: usize,
    ) -> Result<ToolResult, String> {
        // As Dex's resolver: only a result recorded as this call's evidence
        // is handed to the script.
        if !ctx
            .tool_evidence()
            .iter()
            .any(|evidence| evidence.call == *call && evidence.result == *result)
        {
            return Err("result is not recorded evidence for this call and principal".into());
        }
        Ok(match &result.output {
            Output::Text(_) | Output::Blocks(_) => result.clone(),
            Output::Ref(reference) => ToolResult {
                output: Output::Text(
                    serde_json::json!({"output_ref":reference.as_str()}).to_string(),
                ),
                ..result.clone()
            },
        })
    }

    async fn same_stored_output(
        &self,
        _ctx: &Context,
        earlier: &[(ProposedCall, ToolResult)],
        fresh: &OutputRef,
    ) -> Option<usize> {
        let stalled = lock(&self.state).stalled_comparison;
        if stalled {
            let past = lock(&self.state).stalled_for.take();
            if let Some(past) = past {
                // One poll moves the clock. It runs again before this yields,
                // so nothing else in the test sees it stopped.
                tokio::time::pause();
                let _ = tokio::time::advance(past).now_or_never();
                tokio::time::resume();
            }
            return std::future::pending().await;
        }
        let state = lock(&self.state);
        if state.same_stored {
            return (!earlier.is_empty()).then_some(0);
        }
        let fresh = state.contents_by_ref.get(fresh.as_str())?;
        earlier.iter().position(|(_, result)| {
            matches!(&result.output, Output::Ref(reference) if state.contents_by_ref.get(reference.as_str()) == Some(fresh))
        })
    }

    /// Marks that this call's result was wrapped, and rewrites a text output
    /// so a test can tell a wrapped result from the client's raw one.
    async fn wrap_client_result(
        &self,
        _thread: &ThreadId,
        call: &ProposedCall,
        raw: ToolResult,
    ) -> ToolResult {
        lock(&self.state).wrapped.push(call.id.clone());
        match raw.output {
            Output::Text(text) => ToolResult {
                output: Output::Text(format!("wrapped:{text}")),
                ..raw
            },
            output => ToolResult { output, ..raw },
        }
    }
}

// ---------------------------------------------------------------- Effects

/// A ledger: claimed calls map to their recorded result, or `None` while the
/// outcome is not recorded.
#[derive(Clone, Default)]
pub struct FakeEffects {
    ledger: Arc<Mutex<HashMap<CallId, Option<ToolResult>>>>,
}

impl FakeEffects {
    /// A claim from before a crash, with or without a recorded outcome.
    pub fn seed(self, call: CallId, recorded: Option<ToolResult>) -> Self {
        lock(&self.ledger).insert(call, recorded);
        self
    }

    pub fn recorded(&self, call: &CallId) -> Option<Option<ToolResult>> {
        lock(&self.ledger).get(call).cloned()
    }
}

impl Effects for FakeEffects {
    async fn claim(&self, call: &ProposedCall) -> Result<Claim, Fenced> {
        let mut ledger = lock(&self.ledger);
        match ledger.get(&call.id) {
            Some(Some(result)) => Ok(Claim::Existing(result.clone())),
            Some(None) => Ok(Claim::Existing(ToolResult {
                outcome: Outcome::Running,
                output: Output::Text("dispatched; no outcome recorded yet".into()),
                receipt: None,
            })),
            None => {
                ledger.insert(call.id.clone(), None);
                Ok(Claim::Granted)
            }
        }
    }

    async fn record(&self, call: &CallId, result: &ToolResult) -> Result<(), Fenced> {
        lock(&self.ledger).insert(call.clone(), Some(result.clone()));
        Ok(())
    }
}

// ---------------------------------------------------------------- Summarizer

#[derive(Clone, Default)]
pub struct FakeSummarizer;

impl Summarize for FakeSummarizer {
    async fn summarize(&self, _ctx: &Context, entries: &[Entry]) -> Summary {
        Summary {
            text: Some(format!("summary of {} entries", entries.len())),
            usage: Usage::default(),
        }
    }
}

// ---------------------------------------------------------------- Assertions

fn outcome(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Succeeded => "ok",
        Outcome::Failed => "err",
        Outcome::Running => "running",
        Outcome::Unknown => "unknown",
    }
}

fn ids(calls: &[ProposedCall]) -> String {
    calls
        .iter()
        .map(|call| call.id.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

/// A compact, readable form of an event for sequence assertions.
pub fn shape(event: &Event) -> String {
    match event {
        Event::UserMessage { text, .. } => format!("user:{text}"),
        Event::Steer { text, .. } => format!("steer:{text}"),
        Event::WorkUpdate {
            notice: Some(text), ..
        } => format!("notice:{text}"),
        Event::Interrupt { .. } => "interrupt".into(),
        Event::ApprovalDecided { call, approved, .. } => format!("decided:{call}:{approved}"),
        Event::Answer { call, text, .. } => format!("answer:{call}:{text}"),
        Event::StepStarted { step, .. } => format!("step:{step}"),
        Event::TextDelta { text } => format!("delta:{text}"),
        Event::ThinkingDelta { text } => format!("thinking:{text}"),
        Event::Usage(usage) => format!("usage:{}", usage.tokens()),
        Event::ModelStepCompleted { text, calls, .. } => {
            format!("completed:{text}:[{}]", ids(calls))
        }
        Event::ModelAttemptAbandoned { step } => format!("abandoned:{step}"),
        Event::ModelAttemptFailed {
            step, code, then, ..
        } => {
            format!("attempt_failed:{step}:{code}:{then:?}")
        }
        Event::CodeModeStorePrepared { parent, .. } => format!("store_prepared:{parent}"),
        Event::ContentPolicyRepairRequested { step, .. } => format!("policy_repair:{step}"),
        Event::ModelUsageResolved { call } => format!("usage_resolved:{call}"),
        Event::ModelUsageUnresolved { call, .. } => format!("usage_unresolved:{call}"),
        Event::CodeModeCallsProposed { parent, calls, .. } => {
            format!("script:{parent}:[{}]", ids(calls))
        }
        Event::ToolStarted { call, .. } => format!("started:{call}"),
        Event::ToolProgress { call, label } => format!("progress:{call}:{label}"),
        Event::WorkUpdate { text, .. } => format!("work_update:{text}"),
        Event::Interim { step, text } => format!("interim:{step}:{text}"),
        Event::ToolsExposed { tools, .. } => format!(
            "exposed:[{}]",
            tools
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",")
        ),
        Event::ToolFinished {
            call,
            outcome: result,
            ..
        } => format!("finished:{call}:{}", outcome(*result)),
        Event::ApprovalRequested { call, .. } => format!("approval:{call}"),
        Event::AutoApproved { call, .. } => format!("auto_approved:{call}"),
        Event::Question { call, text, .. } => format!("question:{call}:{text}"),
        Event::ClientToolRequested { call, tool, .. } => format!("client_tool:{call}:{tool}"),
        Event::ClientToolResult {
            call,
            outcome: result,
            ..
        } => format!("client_tool_result:{call}:{}", outcome(*result)),
        Event::Compaction { summary, .. } => format!("compaction:{summary}"),
        Event::CompactionAttempted => "compaction_attempted".into(),
        Event::CompactionEvidenceComplete { version } => {
            format!("compaction_evidence_complete:{version}")
        }
        Event::Final { text, .. } => format!("final:{text}"),
        Event::Error { code, message, .. } => format!("error:{}:{message}", code.as_str()),
        Event::Interrupted => "interrupted".into(),
    }
}

/// A compact form of the model's view.
pub fn view(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .map(|message| match message {
            Message::User { text, .. } => format!("user:{text}"),
            Message::Assistant { text, calls, .. } => {
                format!("assistant:{text}:[{}]", ids(calls))
            }
            Message::Tool {
                call,
                outcome: result,
                output,
                ..
            } => {
                let output = match output {
                    Output::Ref(reference) => reference.to_string(),
                    Output::Text(text) => text.clone(),
                    Output::Blocks(_) => "selected media".into(),
                };
                format!("tool:{call}:{}:{output}", outcome(*result))
            }
            Message::Summary { text } => format!("summary:{text}"),
            Message::Notice { text } => format!("notice:{text}"),
        })
        .collect()
}

pub fn history(ctx: &Context) -> Vec<String> {
    view(
        &ctx.history()
            .iter()
            .map(|entry| entry.message.clone())
            .collect::<Vec<_>>(),
    )
}

pub fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

pub fn approval(id: &str) -> Verdict {
    Verdict::NeedsApproval {
        approval: ApprovalId::new(id),
        summary: format!("Approve {id}"),
    }
}

/// Log rows for a turn that crashed after `ToolStarted` for `call`.
pub fn crashed_after_start(log: &FakeLog, call: &ProposedCall) {
    for event in [
        Event::UserMessage {
            author: Some(dex_loop::TurnAuthor::person()),
            interaction_mode: dex_loop::InteractionMode::Unspecified,
            turn: TurnId::new("t1"),
            message_id: None,
            principal: alice(),
            text: "do it".into(),
            attachments: vec![],
            client_tools: vec![],
            authorized_tools: Vec::new(),
            model_binding: None,
            context_window_tokens: None,
            max_cost_micros: None,
            voice: None,
            approval_mode: dex_loop::ApprovalMode::Interactive,
            page: None,
            specialist_profile: None,
            asker: None,
        },
        Event::StepStarted {
            step: 1,
            control_through: Cursor::START,
        },
        Event::ModelStepCompleted {
            interruption: None,
            step: 1,
            text: String::new(),
            calls: vec![call.clone()],
            reasoning: None,
            served: None,
            timing: None,
        },
        Event::ToolStarted {
            call: call.id.clone(),
            tool: call.tool.clone(),
            label: format!("Label for {}", call.tool),
            principal: call.principal.clone(),
        },
    ] {
        log.host_append(event);
    }
}
