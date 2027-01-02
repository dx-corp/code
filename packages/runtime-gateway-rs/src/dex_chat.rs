//! Gateway turns on the dex-loop kernel.
//!
//! Every gateway surface that runs a model turn composes it here: the same
//! local execution host the native actor used (`HostTools`), the host's prompt
//! hooks, a model resolved through that host, and `maestro_dex_host`'s
//! `HostTurnRun`. The chat endpoints project the turn onto the wire desktop
//! and web clients already read (`message_*`, `tool_execution_*`,
//! `action_approval_required`, `status`, `error`, `done`).
//!
//! The one human gate is the kernel's: a gated call parks the turn on a
//! question about that exact call, shown as the approval card under the call's
//! own id. `/api/pending-requests/{id}/resume` delivers the decision through
//! `pending_tool_responses` exactly as it did for the native actor, and it
//! becomes the `Answer` that runs or declines that same stored call. Caller-run
//! tools (client tools and the session-messaging tools) park the same way and
//! resume with a `ClientToolResult`.

use super::*;
mod desktop_chart;

use crate::chat::{
    annotate_completed_turn, managed_gateway_receipt_status, record_chat_assistant_message,
    record_chat_error,
};
use crate::chat_output::ChatEventWriter;
use crate::native_turns::{NativeTurn, NativeTurnCommand};
use crate::turn_diffs::{ChatSnapshot, finish_chat_snapshot};
use maestro_dex_host::dex_loop::{
    ApprovalMode as TurnMode, Event, ExecutorKind, Exit, GovernanceClass, Outcome, Output,
    PrincipalId, ThreadId, ToolName, ToolSpec, TurnId,
};
use maestro_dex_host::{
    AiRsModel, HostTools, HostTurn, HostTurnRun, Observed, Park, Step, admit_prompt, turn_dir,
};
#[cfg(test)]
use maestro_local_host::agent::dex_loop_execution_host;
use maestro_local_host::agent::{NativeAgentConfig, dex_loop_execution_host_for_turn};
use maestro_local_host::ai::ManagedGatewayReceipt;
use maestro_local_host::tools::{current_file, file_version};
use maestro_runtime::agent::native_host::{ApprovalMode, NativeExecutionHostHandle, Permissions};
use maestro_runtime::agent::{CredentialVault, ToolResponseConsumption};

/// The principal a local gateway turn acts under. The gateway's own
/// authentication already admitted the caller; the kernel needs one stable
/// name so a confirmation binds to the person who was asked.
pub(crate) const LOCAL_PRINCIPAL: &str = "local";

/// What a gateway surface asks for.
pub(crate) struct KernelRequest {
    pub model: String,
    pub cwd: String,
    pub system_prompt: Option<String>,
    pub prompt: String,
    pub attachments: Vec<String>,
    pub thinking_budget: Option<u32>,
    pub sandbox_policy: Option<maestro_local_host::sandbox::SandboxPolicy>,
    pub background_task_access: maestro_local_host::tools::background_tasks::BackgroundTaskAccess,
}

/// A composed kernel turn, before its tools are chosen.
pub(crate) struct Kernel {
    pub host: NativeExecutionHostHandle,
    pub model: AiRsModel,
    /// Managed-gateway receipts, as each model call returns one.
    pub receipts: mpsc::UnboundedReceiver<ManagedGatewayReceipt>,
    /// The prompt and attachments the host's hooks admitted.
    pub prompt: String,
    pub attachments: Vec<String>,
}

/// The model name a request carries. A managed route keeps its namespace;
/// the managed boundary strips it immediately before dispatch, as it does
/// for the native actor.
fn request_model_name(model: &str) -> String {
    let model = model.trim();
    let managed = ["evalops/", "maestro-managed/"].iter().any(|prefix| {
        model
            .get(..prefix.len())
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(prefix))
    });
    if managed {
        model.to_owned()
    } else {
        maestro_local_host::ai::provider_model_name(model)
    }
}

/// Composes the host, runs the prompt hooks, and resolves the model the way
/// the native actor did for the same request.
pub(crate) async fn compose(request: KernelRequest) -> Result<Kernel, String> {
    compose_for_mode(request, crate::chat::InteractionMode::Implement, None).await
}

/// A kernel whose turn runs none of the person's or the project's hooks.
pub(crate) async fn compose_without_hooks(request: KernelRequest) -> Result<Kernel, String> {
    compose_for_mode(request, crate::chat::InteractionMode::Discuss, None).await
}

async fn compose_for_mode(
    request: KernelRequest,
    interaction_mode: crate::chat::InteractionMode,
    desktop_turn: Option<(String, String)>,
) -> Result<Kernel, String> {
    let config = NativeAgentConfig {
        model: request.model.clone(),
        cwd: request.cwd,
        system_prompt: request.system_prompt.clone(),
        sandbox_policy: request.sandbox_policy,
        background_task_access: request.background_task_access,
        ..NativeAgentConfig::default()
    };
    let host = dex_loop_execution_host_for_turn(
        std::sync::Arc::new(maestro_local_host::agent::tool_host::BuiltInToolHost),
        &config,
        CredentialVault::new(),
        desktop_turn,
    )
    .map_err(|error| error.to_string())?;
    // Hooks can run commands independently of model tools. Discuss admits
    // neither boundary; this fresh host is private to this turn.
    if interaction_mode == crate::chat::InteractionMode::Discuss {
        host.hook_set_enabled(false).await;
    }
    let admitted = admit_prompt(&host, request.prompt, request.attachments, &request.model).await?;
    let client = host.resolve_model(&request.model)?.client.ok_or_else(|| {
        format!(
            "model {} has no provider client for this runtime",
            request.model
        )
    })?;
    let system = maestro_runtime::agent::runtime_system_prompt(
        request.system_prompt.as_deref(),
        admitted.context.as_deref(),
        &request.model,
        host.model_capabilities(&request.model),
    );
    let (receipt_sender, receipts) = mpsc::unbounded_channel();
    let mut model = AiRsModel::new(
        client,
        request_model_name(&request.model),
        host.default_max_output_tokens(&request.model),
    )
    .with_receipts(receipt_sender);
    if env::var("MAESTRO_NATIVE_CODE_COMPANION").as_deref() == Ok("1") {
        let credentials = crate::native_credentials::Credentials::from_env()?;
        let refresh_http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| "Native model credential transport is unavailable")?;
        let refresh_host = host.clone();
        let refresh_model = request.model.clone();
        model = model.with_client_refresh(move || {
            let credentials = credentials.clone();
            let http = refresh_http.clone();
            let host = refresh_host.clone();
            let model = refresh_model.clone();
            async move {
                credentials.current(&http).await?;
                host.resolve_model(&model)?
                    .client
                    .ok_or_else(|| "Native hosted model provider is unavailable".into())
            }
        });
    }
    if let Some(system) = system {
        model = model.with_system(system);
    }
    if let Some(budget) = request.thinking_budget {
        model = model.with_thinking(budget);
    }
    Ok(Kernel {
        host,
        model,
        receipts,
        prompt: admitted.prompt,
        attachments: admitted.attachments,
    })
}

/// The thread a gateway turn's log is scoped to.
pub(crate) fn local_thread(id: &str) -> ThreadId {
    ThreadId {
        org: "local".into(),
        workspace: "local".into(),
        thread: id.to_owned(),
    }
}

pub(crate) fn host_turn(thread: &str, dir: &Path, kernel: &Kernel, approval: TurnMode) -> HostTurn {
    HostTurn {
        thread: local_thread(thread),
        principal: PrincipalId::new(LOCAL_PRINCIPAL),
        turn: TurnId::new(
            dir.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("turn"),
        ),
        prompt: kernel.prompt.clone(),
        attachments: kernel.attachments.clone(),
        approval,
    }
}

/// A turn's private log directory, removed when the turn's driver is done
/// with it.
pub(crate) struct TurnDir(pub PathBuf);

impl Drop for TurnDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A caller-declared tool the kernel parks on.
pub(crate) fn client_tool_spec(definition: &ToolDefinition) -> ToolSpec {
    ToolSpec {
        name: ToolName::new(&definition.tool.name),
        label: definition.tool.name.clone(),
        description: definition.tool.description.clone(),
        schema: definition.tool.input_schema.clone(),
        read_only: false,
        core: true,
        governance: GovernanceClass::Plain,
        executor: ExecutorKind::Client,
    }
}

async fn tools_for_mode(
    host: NativeExecutionHostHandle,
    approval: ApprovalMode,
    client_tools: &[ToolDefinition],
    interaction_mode: crate::chat::InteractionMode,
    local_desktop: bool,
) -> HostTools {
    if interaction_mode == crate::chat::InteractionMode::Discuss {
        // Policy denies unsolicited calls because they are absent from the catalog.
        return HostTools::empty(host, approval);
    }
    let tools = if local_desktop {
        HostTools::with_local_mcp(host, approval).await
    } else {
        HostTools::new(host, approval)
    };
    tools.with_client_tools(client_tools.iter().map(client_tool_spec))
}

fn governed_tools(host: NativeExecutionHostHandle, approval: ApprovalMode) -> HostTools {
    HostTools::empty(host, approval).with_client_tools([crate::governed_native::spec()])
}

/// The id of the `asked`th card about one question. The first keeps the
/// question's own id.
fn approval_request_id(question: &str, asked: u32) -> String {
    match asked {
        0 => question.to_owned(),
        again => format!("{question}-again-{again}"),
    }
}

/// The approval card's event. `current_file` is for the person only: what a
/// `write` would replace.
fn approval_event(
    id: &str,
    tool: &str,
    args: &Value,
    reason: &str,
    current_file: Option<Value>,
) -> Value {
    let mut event = serde_json::json!({
        "type": "action_approval_required",
        "request": {"id": id, "toolName": tool, "args": args, "reason": reason}
    });
    if let Some(current_file) = current_file {
        event["request"]["currentFile"] = current_file;
        // A card too large to keep is lost when the app reconnects.
        if event.to_string().len() > crate::native_turns::MAX_APPROVAL_PROJECTION_BYTES / 2 {
            if let Some(file) = event["request"]["currentFile"].as_object_mut() {
                file.remove("text");
            }
        }
    }
    event
}

/// What a turn said and did, in the shape sessions and A2A persist, plus the
/// chat frames each write projects to.
#[derive(Default)]
pub(crate) struct Transcript {
    pub response_started: bool,
    pub thinking_started: bool,
    pub assistant_text: String,
    pub thinking_text: String,
    /// Where each text began its latest response, to keep responses apart.
    response_from: (usize, usize),
    pub tools: Vec<Value>,
    pub usage: Option<TokenUsage>,
    pub error: Option<String>,
    desktop_chart: Option<Value>,
    project_desktop_charts: bool,
    /// The private files the step that just finished had read.
    private_reads: Vec<String>,
    started: HashMap<String, String>,
    calls: HashMap<String, (String, Value)>,
}

/// Adds to what a turn said. A response that follows another starts a new
/// paragraph, as its words were written apart.
fn push_response(all: &mut String, response_from: usize, text: &str) {
    if all.len() == response_from && !all.is_empty() && !text.is_empty() {
        all.push_str("\n\n");
    }
    all.push_str(text);
}

impl Transcript {
    fn message(&self) -> Value {
        composer_assistant_message(&self.assistant_text, &self.thinking_text, None)
    }

    fn start_response(&mut self, frames: &mut Vec<Value>) {
        if !self.response_started {
            self.response_started = true;
            self.response_from = (self.assistant_text.len(), self.thinking_text.len());
            frames.push(serde_json::json!({ "type": "message_start", "message": self.message() }));
        }
    }

    fn tool_name(&self, id: &str) -> String {
        self.started
            .get(id)
            .cloned()
            .or_else(|| self.calls.get(id).map(|(tool, _)| tool.clone()))
            .unwrap_or_else(|| "tool".to_owned())
    }

    /// Records one accepted write and returns the chat frames it projects to.
    pub fn apply(&mut self, observed: Observed) -> Vec<Value> {
        let mut frames = Vec::new();
        let event = match observed {
            Observed::Text(text) => {
                self.start_response(&mut frames);
                push_response(&mut self.assistant_text, self.response_from.0, &text);
                frames.push(serde_json::json!({
                    "type": "message_update",
                    "message": self.message(),
                    "assistantMessageEvent": { "type": "text_delta", "contentIndex": 0, "delta": text }
                }));
                return frames;
            }
            Observed::Event(_, event) => *event,
        };
        match event {
            Event::ThinkingDelta { text } => {
                self.start_response(&mut frames);
                if !self.thinking_started {
                    self.thinking_started = true;
                    let message = self.message();
                    frames.push(serde_json::json!({
                        "type": "message_update",
                        "message": message,
                        "assistantMessageEvent": { "type": "thinking_start", "contentIndex": 0, "partial": message }
                    }));
                }
                push_response(&mut self.thinking_text, self.response_from.1, &text);
                frames.push(serde_json::json!({
                    "type": "message_update",
                    "message": self.message(),
                    "assistantMessageEvent": { "type": "thinking_delta", "contentIndex": 0, "delta": text }
                }));
            }
            Event::ModelStepCompleted { calls, .. } => {
                for call in calls {
                    self.calls.insert(
                        call.id.as_str().to_owned(),
                        (call.tool.as_str().to_owned(), call.args.clone()),
                    );
                }
                self.response_started = false;
                self.thinking_started = false;
            }
            // A Code Mode script's nested calls carry their own arguments; keep
            // them so a nested chart's source shows the query that selected it.
            // The model's response is still in progress, so its state stays.
            Event::CodeModeCallsProposed { calls, .. } => {
                for call in calls {
                    self.calls.insert(
                        call.id.as_str().to_owned(),
                        (call.tool.as_str().to_owned(), call.args.clone()),
                    );
                }
            }
            Event::ToolStarted { call, tool, .. } => {
                let id = call.as_str().to_owned();
                let args = self
                    .calls
                    .get(&id)
                    .map(|(_, args)| args.clone())
                    .unwrap_or_else(|| serde_json::json!({}));
                record_tool_call_metadata(&mut self.tools, &id, tool.as_str(), args.clone());
                update_tool_metadata_status(&mut self.tools, &id, "running");
                self.started.insert(id.clone(), tool.as_str().to_owned());
                frames.push(serde_json::json!({
                    "type": "tool_execution_start",
                    "toolCallId": id,
                    "toolName": tool.as_str(),
                    "args": args
                }));
            }
            Event::ToolProgress { call, label } => {
                frames.push(serde_json::json!({
                    "type": "tool_execution_update",
                    "toolCallId": call.as_str(),
                    "toolName": self.tool_name(call.as_str()),
                    "args": {},
                    "partialResult": label
                }));
            }
            Event::ToolFinished {
                call,
                outcome,
                output,
                ..
            } => {
                let id = call.as_str().to_owned();
                // A denial finishes a call that never started;
                // the transcript shows only calls that ran.
                if let Some(name) = self.started.remove(&id) {
                    let success = outcome == Outcome::Succeeded;
                    finish_tool_metadata(&mut self.tools, &id, success);
                    let chart = if success && self.project_desktop_charts {
                        desktop_chart::project(
                            &id,
                            &name,
                            self.calls.get(&id).map(|(_, args)| args),
                            &output,
                        )
                    } else {
                        None
                    };
                    let text = match output {
                        Output::Text(text) => text,
                        _ => String::new(),
                    };
                    let mut frame = serde_json::json!({
                        "type": "tool_execution_end",
                        "toolCallId": id,
                        "toolName": &name,
                        "result": { "success": success, "output": text },
                        "isError": !success
                    });
                    let private = std::mem::take(&mut self.private_reads);
                    // A command can read one and still fail. A search or read that
                    // failed returned nothing.
                    let command = matches!(name.as_str(), "bash" | "background_tasks");
                    if (success || command) && !private.is_empty() {
                        frame["privateFiles"] = private.into();
                    }
                    if let Some(chart) = chart {
                        frame["autoChart"] = chart.clone();
                        self.desktop_chart = Some(chart);
                    }
                    frames.push(frame);
                }
            }
            Event::Usage(usage) => {
                let total = self.usage.get_or_insert_with(TokenUsage::default);
                total.input_tokens += usage.input_tokens;
                total.output_tokens += usage.output_tokens;
                total.cache_read_tokens += usage.cache_read_input_tokens;
                total.cache_write_tokens += usage.cache_creation_input_tokens;
                #[allow(clippy::cast_precision_loss)]
                let cost = usage.cost_micros as f64 / 1_000_000.0;
                if cost > 0.0 {
                    *total.cost.get_or_insert(0.0) += cost;
                }
            }
            Event::Error { message, .. } => self.error = Some(message),
            _ => {}
        }
        frames
    }

    /// Records a caller-run tool the turn parked on.
    pub fn client_call(&mut self, call: &str, tool: &str, args: &Value) {
        record_tool_call_metadata(&mut self.tools, call, tool, args.clone());
    }

    pub fn client_result(&mut self, call: &str, success: bool) {
        finish_tool_metadata(&mut self.tools, call, success);
    }

    /// What a stopped turn had written and done by then, to keep in the
    /// conversation.
    fn cut_off(&mut self) -> Option<Value> {
        if self.assistant_text.is_empty() && self.tools.is_empty() {
            return None;
        }
        let unfinished: Vec<String> = self
            .tools
            .iter()
            .filter(|tool| tool["result"].is_null())
            .filter_map(|tool| tool["id"].as_str().map(str::to_owned))
            .collect();
        for call in unfinished {
            finish_tool_metadata(&mut self.tools, &call, false);
        }
        Some(composer_assistant_message_with_tools(
            &self.assistant_text,
            &self.thinking_text,
            self.usage.clone(),
            &self.tools,
        ))
    }
}

/// Which chat transport a turn writes to.
#[derive(Clone, Copy)]
pub(crate) enum Wire {
    Sse,
    WebSocket,
}

impl Wire {
    fn transport(self) -> CodexBridgeTransport {
        match self {
            Self::Sse => CodexBridgeTransport::Sse,
            Self::WebSocket => CodexBridgeTransport::WebSocket,
        }
    }
}

/// One chat turn's inputs, as the chat endpoints already prepared them.
pub(crate) struct DexChatTurn<'a> {
    pub state: &'a AppState,
    pub auth: &'a AuthContext,
    pub session_id: Option<String>,
    pub turn_scope: Option<String>,
    pub model: String,
    pub unattended: bool,
    pub system_prompt: Option<String>,
    pub prompt: String,
    pub client_tools: Vec<ToolDefinition>,
    pub interaction_mode: crate::chat::InteractionMode,
    /// The person's permission choice; only a desktop turn they are watching
    /// uses it.
    pub permissions: Permissions,
    /// Prepared attachment files; images reach the model as image blocks.
    pub attachments: Vec<String>,
    pub thinking_enabled: bool,
    pub usage_provider: String,
    pub usage_model: String,
    /// The session generation a context observation is recorded against;
    /// `None` leaves the session's context meter untouched.
    pub context_generation: Option<String>,
}

/// A chat stream that detaches instead of failing: once the client is gone
/// nothing more is written, and the turn is cancelled but still driven to its
/// exit, because a started mutation must never be dropped mid-flight.
struct Sink<'s, W: ChatEventWriter> {
    wire: Wire,
    stream: &'s mut W,
    detached: bool,
}

impl<W: ChatEventWriter> Sink<'_, W> {
    async fn send(&mut self, value: Value) {
        if !self.detached
            && self
                .stream
                .send_event(self.wire.transport(), &value)
                .await
                .is_err()
        {
            self.detached = true;
        }
    }
}

/// Resolves when the execution owner or process shutdown requests cancellation.
/// Closing an observer alone does not cancel native-owned work.
async fn owner_cancelled(state: &AppState, owner: Option<&Arc<NativeTurn>>) {
    tokio::select! {
        () = state.lifecycle().cancel.cancelled() => {},
        () = async {
            match owner {
                Some(owner) => owner.cancel.cancelled().await,
                None => std::future::pending().await,
            }
        } => {},
    }
}

/// The next control a native turn's owner sends; never without one.
async fn next_command(
    controls: Option<&mut mpsc::Receiver<NativeTurnCommand>>,
) -> Option<NativeTurnCommand> {
    match controls {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

fn interactive_desktop_turn(
    owner: Option<PendingToolResponseOwner>,
    mode: crate::chat::InteractionMode,
    remote_or_untrusted: bool,
    unattended: bool,
) -> Option<(String, String)> {
    match owner {
        Some(PendingToolResponseOwner::NativeTurn {
            session_id,
            turn_id,
            ..
        }) if !remote_or_untrusted
            && !unattended
            && mode == crate::chat::InteractionMode::Implement =>
        {
            Some((session_id, turn_id))
        }
        _ => None,
    }
}

/// A turn from anywhere else, or with nobody there, keeps asking.
fn desktop_permissions(choice: Permissions, watched_desktop_turn: bool) -> Permissions {
    if watched_desktop_turn {
        choice
    } else {
        Permissions::Supervised
    }
}

fn pending_owner(
    native: Option<PendingToolResponseOwner>,
    auth: &AuthContext,
    session_id: Option<&str>,
    approval: bool,
) -> Option<PendingToolResponseOwner> {
    native
        .filter(|_| approval)
        .or_else(|| PendingToolResponseOwner::for_request(session_id, auth))
}

/// Waits for the decision on one pending request, registered under `id` so
/// the resume endpoint can deliver it and owner checks still apply. A native
/// owner's stop ends the wait with no decision.
async fn await_pending(
    state: &AppState,
    auth: &AuthContext,
    session_id: Option<&str>,
    id: &str,
    owner: Option<&Arc<NativeTurn>>,
    approval: bool,
) -> Option<(bool, Option<ToolResult>)> {
    let (sender, mut receiver) = mpsc::unbounded_channel();
    {
        let mut senders = state.pending_tool_responses.lock().await;
        let mut owners = state.pending_tool_response_sessions.lock().await;
        senders.insert(id.to_owned(), sender);
        if let Some(owner) = pending_owner(
            owner.map(|turn| turn.pending_request_owner()),
            auth,
            session_id,
            approval,
        ) {
            owners.insert(id.to_owned(), owner);
        }
    }
    let decision = tokio::select! {
        received = receiver.recv() => received.map(|(_, approved, result, _, ack)| {
            if let Some(ack) = ack {
                let _ = ack.send(ToolResponseConsumption::Accepted);
            }
            (approved, result)
        }),
        () = owner_cancelled(state, owner) => None,
    };
    state.pending_tool_responses.lock().await.remove(id);
    state.pending_tool_response_sessions.lock().await.remove(id);
    decision
}

/// Runs one chat turn on the kernel and writes it to `stream`. Returns
/// whether the turn completed (the caller acknowledges peer messages then).
pub(crate) async fn run_dex_chat(
    wire: Wire,
    stream: &mut impl ChatEventWriter,
    turn: DexChatTurn<'_>,
    snapshot: &mut Option<ChatSnapshot>,
) -> Result<bool, String> {
    let admission = turn
        .state
        .lifecycle()
        .admit()
        .map_err(|()| "Runtime is draining".to_string())?;
    let dir = turn_dir("maestro-dex-chat");
    let mut sink = Sink {
        wire,
        stream,
        detached: false,
    };
    let outcome =
        crate::lifecycle::scope(Some(admission), drive(&mut sink, &turn, snapshot, &dir)).await;
    let _ = tokio::fs::remove_dir_all(&dir).await;
    match outcome {
        Ok(completed) => Ok(completed),
        Err(message) => {
            record_chat_error(turn.state, turn.session_id.as_deref(), message.clone()).await;
            sink.send(serde_json::json!({ "type": "error", "message": message }))
                .await;
            sink.send(serde_json::json!({ "type": "done" })).await;
            Ok(false)
        }
    }
}

async fn drive_governed_tool<W: ChatEventWriter>(
    sink: &mut Sink<'_, W>,
    client: &crate::governed_native::Client,
    admission: &crate::governed_native::Admission,
    step: &str,
    args: &Value,
    owner: Option<&NativeTurn>,
) -> Result<(bool, String, Option<Value>), String> {
    let mut execution = client.execute(admission, step, args).await?;
    let id = execution["id"]
        .as_str()
        .ok_or("Hosted execution identity is missing")?
        .to_owned();
    let mut shown_approval: Option<String> = None;
    loop {
        let state = crate::governed_native::state(&execution)?;
        let waiting = state == "TOOL_EXECUTION_STATE_WAITING_APPROVAL";
        if waiting && owner.is_some_and(|owner| owner.cancel.is_cancelled()) {
            if let Some(approval) = shown_approval.take() {
                sink.send(serde_json::json!({"type":"action_approval_resolved","requestId":approval,"executionId":id})).await;
            }
            return Ok((
                false,
                "Stopped while waiting for account approval".into(),
                None,
            ));
        }
        if waiting {
            let approval = execution["approvalWait"]["approvalRequestId"]
                .as_str()
                .filter(|value| !value.is_empty())
                .ok_or("Hosted approval identity is missing")?;
            if shown_approval.as_deref() != Some(approval) {
                shown_approval = Some(approval.to_owned());
                sink.send(
                    serde_json::json!({"type":"action_approval_required","request":{
                        "id":approval,"approvalRequestId":approval,"toolExecutionId":id,"platformAdmissionId":admission.admission_id,
                        "owner":"platform-tool-execution","toolName":"computer.shell","args":args,
                        "reason":execution["approvalWait"]["reason"]
                    }}),
                )
                .await;
            }
        } else if let Some(approval) = shown_approval.take() {
            sink.send(serde_json::json!({"type":"action_approval_resolved","requestId":approval,"executionId":id})).await;
        }
        match state {
            "TOOL_EXECUTION_STATE_SUCCEEDED" => {
                sink.send(serde_json::json!({"type":"status","status":"tool_execution_receipt","details":{"executionId":id,"state":state,"provenance":execution["provenance"]}})).await;
                return Ok((
                    true,
                    serde_json::to_string(&execution["output"]["safeOutput"])
                        .map_err(|_| "Hosted safe output is invalid")?,
                    crate::governed_changes::receipt(&execution, admission)?,
                ));
            }
            "TOOL_EXECUTION_STATE_FAILED"
            | "TOOL_EXECUTION_STATE_DENIED"
            | "TOOL_EXECUTION_STATE_CANCELLED" => {
                return Ok((
                    false,
                    format!(
                        "Hosted tool ended with {state}: {}",
                        execution["failureCode"]
                            .as_str()
                            .unwrap_or("TOOL_EXECUTION_FAILURE_CODE_UNSPECIFIED")
                    ),
                    crate::governed_changes::receipt(&execution, admission)?,
                ));
            }
            _ => {}
        }
        // Approval decisions and resumed execution stay with the account's
        // Platform owner. This credential has no decision authority.
        execution = client.observe(&id, admission, step, args).await?;
        if crate::governed_native::state(&execution)? == "TOOL_EXECUTION_STATE_WAITING_APPROVAL" {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}

#[cfg(test)]
pub(crate) async fn drive_governed_tool_for_test(
    state: &AppState,
    client: &crate::governed_native::Client,
    admission: &crate::governed_native::Admission,
    owner: Arc<NativeTurn>,
    scope: &str,
    args: &Value,
) -> Result<(), String> {
    let mut output = crate::chat_output::NativeTurnOutput(owner.clone());
    let mut sink = Sink {
        wire: Wire::WebSocket,
        stream: &mut output,
        detached: false,
    };
    let (_, _, changes) = drive_governed_tool(
        &mut sink,
        client,
        admission,
        "tool-step",
        args,
        Some(&owner),
    )
    .await?;
    if let Some(changes) = changes {
        crate::governed_changes::save(state, admission, Some(scope), changes).await?;
    }
    Ok(())
}

async fn drive<W: ChatEventWriter>(
    sink: &mut Sink<'_, W>,
    turn: &DexChatTurn<'_>,
    snapshot: &mut Option<ChatSnapshot>,
    dir: &Path,
) -> Result<bool, String> {
    let state = turn.state;
    // A receipt captures the workspace's net change. Overlapping accepted
    // Implement turns cannot safely attribute that net change to either turn.
    let hosted_capture = (state.config.native_code_hosted
        && turn.interaction_mode == crate::chat::InteractionMode::Implement)
        .then(|| state.native_snapshot_registry.acquire());
    let session_mode = crate::pull_request_watch::unattended_approval_mode(
        state,
        turn.session_id.as_deref(),
        turn.unattended,
    )
    .await;
    let native_owner = sink.stream.native_turn();
    let desktop_turn = interactive_desktop_turn(
        native_owner
            .as_ref()
            .map(|owner| owner.pending_request_owner()),
        turn.interaction_mode,
        state.config.native_code_hosted
            || !state.config.listen_host_is_loopback()
            || turn.auth.source != crate::auth::AuthSource::StaticGatewayKey,
        turn.unattended || session_mode == "auto",
    );
    let permissions = desktop_permissions(turn.permissions, desktop_turn.is_some());
    let kernel = compose_for_mode(
        KernelRequest {
            model: turn.model.clone(),
            cwd: state.config.cwd.to_string_lossy().to_string(),
            system_prompt: turn.system_prompt.clone(),
            prompt: turn.prompt.clone(),
            attachments: turn.attachments.clone(),
            thinking_budget: turn.thinking_enabled.then(|| {
                env::var("MAESTRO_THINKING_BUDGET")
                    .ok()
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(10_000)
            }),
            sandbox_policy: None,
            background_task_access: crate::background::access_for_session(
                state,
                turn.session_id.as_deref(),
                turn.auth,
            )
            .await,
        },
        if state.config.native_code_hosted {
            crate::chat::InteractionMode::Discuss
        } else {
            turn.interaction_mode
        },
        desktop_turn,
    )
    .await?;
    // `auto` approves what the native actor would have asked about, as
    // Yolo does; a sandbox bypass still asks, and `auto` confirms it below.
    let mode = if session_mode == "auto" {
        ApprovalMode::Yolo
    } else {
        ApprovalMode::Selective
    };
    let governed = if state.config.native_code_hosted
        && turn.interaction_mode == crate::chat::InteractionMode::Implement
    {
        let admission = native_owner
            .as_ref()
            .and_then(|owner| owner.platform_admission())
            .ok_or("Hosted Implement requires its admitted native owner")?;
        Some((crate::governed_native::Client::from_env()?, admission))
    } else {
        None
    };
    let tools = if governed.is_some() {
        governed_tools(kernel.host.clone(), mode)
    } else {
        tools_for_mode(
            kernel.host.clone(),
            mode,
            &turn.client_tools,
            turn.interaction_mode,
            native_owner.is_some() && !state.config.native_code_hosted,
        )
        .await
        .with_permissions(permissions)
    };
    let failed_tool_servers = kernel.host.failed_tool_servers();
    let request = host_turn(
        turn.session_id.as_deref().unwrap_or("chat"),
        dir,
        &kernel,
        TurnMode::Interactive,
    );
    let Kernel {
        host,
        model,
        mut receipts,
        ..
    } = kernel;
    let started = Instant::now();
    let mut run = HostTurnRun::start(dir, model, tools, request).await?;

    if let Some(session_id) = turn.session_id.as_deref() {
        sink.send(serde_json::json!({
            "type": "status",
            "status": "session",
            "details": { "sessionId": session_id, "runtime": "rust-dex-loop" }
        }))
        .await;
    }
    sink.send(serde_json::json!({ "type": "agent_start" }))
        .await;
    sink.send(serde_json::json!({ "type": "turn_start" })).await;
    if !failed_tool_servers.is_empty() {
        let servers: Vec<_> = failed_tool_servers
            .iter()
            .map(|(name, reason)| serde_json::json!({ "name": name, "reason": reason }))
            .collect();
        sink.send(serde_json::json!({ "type": "tool_servers_failed", "servers": servers }))
            .await;
    }

    let mut transcript = Transcript {
        project_desktop_charts: native_owner.is_some(),
        ..Transcript::default()
    };
    // A native-owned turn is stopped by its owner, not by its observers; the
    // kernel keeps driving a started mutation to its exit either way.
    let mut controls = native_owner
        .as_ref()
        .and_then(|owner| owner.take_commands());
    let mut stop_requested = false;
    let exit = loop {
        if sink.detached {
            run.cancel();
        }
        let step = tokio::select! {
            step = run.next() => step?,
            () = owner_cancelled(state, native_owner.as_ref()), if !stop_requested => {
                stop_requested = true;
                run.cancel();
                continue;
            }
            command = next_command(controls.as_mut()) => {
                match command {
                    // The dex-loop kernel has no mid-turn steering input, so
                    // the owner hears that plainly instead of timing out.
                    Some(NativeTurnCommand::Steer { content, reply }) => {
                        tracing::debug!(
                            bytes = content.len(),
                            "steering refused: the dex-loop kernel takes no mid-turn input"
                        );
                        let _ = reply.send(Err(
                            "Steering is not available for this runtime".to_owned(),
                        ));
                    }
                    None => controls = None,
                }
                continue;
            }
            Some(receipt) = receipts.recv() => {
                sink.send(managed_gateway_receipt_status(
                    receipt.request_id,
                    receipt.record_id,
                    receipt.lineage_id,
                    receipt.record_status,
                ))
                .await;
                continue;
            }
        };
        match step {
            Step::Observed(observed) => {
                if let Observed::Event(_, event) = &observed {
                    if let Event::ToolStarted { call, tool, .. } = event.as_ref() {
                        // Show what runs, which a hook may have rewritten.
                        if let Some(args) = run.step_args(call) {
                            transcript
                                .calls
                                .insert(call.as_str().to_owned(), (tool.as_str().to_owned(), args));
                        }
                    }
                    if let Event::ToolFinished { call, .. } = event.as_ref() {
                        transcript.private_reads = run.private_reads(call);
                    }
                }
                if let (Some(generation), Observed::Event(_, event)) =
                    (turn.context_generation.as_deref(), &observed)
                {
                    if let Event::Usage(usage) = event.as_ref() {
                        // Each model call reports its whole prompt, cached or
                        // not: the latest one is the session's context in use.
                        crate::session_context::record_observed_input(
                            state,
                            turn.session_id.as_deref(),
                            generation,
                            usage.input_tokens,
                            &turn.usage_provider,
                            &turn.usage_model,
                        )
                        .await;
                    }
                }
                for frame in transcript.apply(observed) {
                    sink.send(frame).await;
                }
            }
            Step::Park(Park::Confirm {
                question,
                binding,
                reason,
                args,
            }) => {
                let approved = match session_mode.as_str() {
                    "auto" => {
                        if binding.tool.as_str() == "write" {
                            let cwd = state.config.cwd.to_string_lossy();
                            if let Some(found) = file_version(&cwd, &args).await {
                                run.hold_to(&binding, found);
                            }
                        }
                        true
                    }
                    "fail" => {
                        sink.send(approval_blocked_tool_event(
                            question.as_str(),
                            binding.tool.as_str(),
                        ))
                        .await;
                        false
                    }
                    _ => {
                        let cwd = state.config.cwd.to_string_lossy();
                        let writes = binding.tool.as_str() == "write";
                        let mut asked = 0;
                        let answer = loop {
                            // Read before the text: a change between the two asks again.
                            let (shown, mut current_file) = if writes {
                                (
                                    file_version(&cwd, &args).await,
                                    current_file(&cwd, &args).await,
                                )
                            } else {
                                (None, None)
                            };
                            if asked > 0 {
                                current_file
                                    .get_or_insert_with(|| serde_json::json!({"exists": true}))["changedSinceAsked"] =
                                    true.into();
                            }
                            // One id stands for one version of the file, so an
                            // answer to an earlier card never reaches this one.
                            let id = approval_request_id(question.as_str(), asked);
                            sink.send(approval_event(
                                &id,
                                binding.tool.as_str(),
                                &args,
                                &reason,
                                current_file,
                            ))
                            .await;
                            // Parked, nothing in flight: a gone client ends here.
                            if sink.detached {
                                break None;
                            }
                            let Some((approved, _)) = await_pending(
                                state,
                                turn.auth,
                                turn.session_id.as_deref(),
                                &id,
                                native_owner.as_ref(),
                                true,
                            )
                            .await
                            else {
                                break None;
                            };
                            if !approved || !writes || file_version(&cwd, &args).await == shown {
                                // The write checks again as it happens.
                                if let Some(shown) = shown {
                                    run.hold_to(&binding, shown);
                                }
                                // The end of a step clears only the first card.
                                if asked > 0 {
                                    sink.send(serde_json::json!({
                                        "type": "action_approval_resolved",
                                        "requestId": id
                                    }))
                                    .await;
                                }
                                break Some(approved);
                            }
                            sink.send(serde_json::json!({
                                "type": "action_approval_resolved",
                                "requestId": id,
                                "reason": "file_changed"
                            }))
                            .await;
                            asked += 1;
                        };
                        match answer {
                            Some(approved) => approved,
                            None => break Exit::Interrupted,
                        }
                    }
                };
                run.confirm(question, &binding, approved).await?;
            }
            Step::Park(Park::ClientTool { call, tool, args }) => {
                transcript.client_call(call.as_str(), tool.as_str(), &args);
                let result = if let Some((client, admission)) = &governed {
                    if tool.as_str() != "computer.shell" {
                        return Err("Hosted tool is not in its governed catalog".into());
                    }
                    if native_owner
                        .as_ref()
                        .is_some_and(|owner| owner.cancel.is_cancelled())
                    {
                        break Exit::Interrupted;
                    }
                    let (success, output, changes) = drive_governed_tool(
                        sink,
                        client,
                        admission,
                        call.as_str(),
                        &args,
                        native_owner.as_deref(),
                    )
                    .await?;
                    if let Some(mut changes) = changes {
                        if hosted_capture
                            .as_ref()
                            .is_some_and(|lease| lease.ambiguous())
                        {
                            changes["changes"] = serde_json::json!({"availability":"unavailable","files":[],"reason":"Another Implement turn overlapped this workspace capture"});
                        }
                        crate::governed_changes::save(
                            state,
                            admission,
                            turn.turn_scope.as_deref(),
                            changes,
                        )
                        .await?;
                    }
                    Some(if success {
                        ToolResult::success(output)
                    } else {
                        ToolResult::failure(output)
                    })
                } else if crate::pull_request_watch::is_tool(tool.as_str()) {
                    let (sender, mut results) = mpsc::unbounded_channel();
                    if let Some(event) = crate::watch_tool_approval::dispatch(
                        state,
                        turn.auth,
                        turn.session_id.as_deref(),
                        crate::watch_tool_approval::WatchToolRequest {
                            call_id: call.as_str(),
                            tool: tool.as_str(),
                            args: &args,
                        },
                        sender,
                        &session_mode,
                    )
                    .await
                    {
                        sink.send(event).await;
                    }
                    if sink.detached {
                        state
                            .pending_tool_responses
                            .lock()
                            .await
                            .remove(call.as_str());
                        state
                            .pending_tool_response_sessions
                            .lock()
                            .await
                            .remove(call.as_str());
                        state
                            .completed_client_tool_results
                            .lock()
                            .await
                            .remove(call.as_str());
                        break Exit::Interrupted;
                    }
                    let (result, stopped) = tokio::select! {
                        received = results.recv() => (
                            received.and_then(|(_, approved, result, _, _)| {
                                approved.then_some(result).flatten()
                            }),
                            false,
                        ),
                        () = owner_cancelled(state, native_owner.as_ref()) => (None, true),
                    };
                    state
                        .pending_tool_responses
                        .lock()
                        .await
                        .remove(call.as_str());
                    state
                        .pending_tool_response_sessions
                        .lock()
                        .await
                        .remove(call.as_str());
                    state
                        .completed_client_tool_results
                        .lock()
                        .await
                        .remove(call.as_str());
                    if stopped {
                        break Exit::Interrupted;
                    }
                    result
                } else if is_session_messaging_tool(tool.as_str()) {
                    Some(
                        handle_session_messaging_tool_call(
                            state,
                            turn.auth,
                            turn.session_id.as_deref(),
                            turn.turn_scope.as_deref(),
                            call.as_str(),
                            tool.as_str(),
                            &args,
                        )
                        .await,
                    )
                } else {
                    sink.send(serde_json::json!({
                        "type": "tool_execution_start",
                        "toolCallId": call.as_str(),
                        "toolName": tool.as_str(),
                        "args": args,
                        "clientOwned": true
                    }))
                    .await;
                    if sink.detached {
                        break Exit::Interrupted;
                    }
                    match await_pending(
                        state,
                        turn.auth,
                        turn.session_id.as_deref(),
                        call.as_str(),
                        native_owner.as_ref(),
                        false,
                    )
                    .await
                    {
                        Some((_, result)) => result,
                        None => break Exit::Interrupted,
                    }
                };
                let result = result.unwrap_or_else(|| ToolResult::failure("no result".to_owned()));
                transcript.client_result(call.as_str(), result.success);
                let output = if result.success {
                    result.output
                } else {
                    result.error.unwrap_or(result.output)
                };
                run.client_result(call, result.success, output).await?;
            }
            Step::Exit(exit) => break exit,
        }
    };

    if transcript.usage.is_some() {
        record_usage_entry(
            state,
            turn.session_id.as_deref(),
            &turn.usage_provider,
            &turn.usage_model,
            transcript.usage.as_ref(),
        )
        .await;
    }
    match exit {
        Exit::Done => {
            let usage = transcript.usage.clone().unwrap_or_default();
            if turn.interaction_mode == crate::chat::InteractionMode::Implement
                && !state.config.native_code_hosted
            {
                // Post-message hooks can run commands or sync history; they
                // remain part of Implement and are absent from Discuss.
                let _ = host
                    .hook_post_message(
                        &transcript.assistant_text,
                        usage.input_tokens,
                        usage.output_tokens,
                        u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                        Some("stop"),
                    )
                    .await;
            }
            let mut message = composer_assistant_message_with_tools(
                &transcript.assistant_text,
                &transcript.thinking_text,
                transcript.usage.clone(),
                &transcript.tools,
            );
            if let Some(chart) = transcript.desktop_chart {
                message["autoChart"] = chart;
            }
            finish_chat_snapshot(snapshot, &mut message).await;
            annotate_completed_turn(&mut message);
            record_chat_assistant_message(state, turn.session_id.as_deref(), message.clone()).await;
            sink.send(serde_json::json!({ "type": "message_end", "message": message }))
                .await;
            sink.send(
                serde_json::json!({ "type": "turn_end", "message": message, "toolResults": [] }),
            )
            .await;
            sink.send(serde_json::json!({ "type": "agent_end", "messages": [message], "stopReason": "stop" }))
                .await;
            sink.send(serde_json::json!({ "type": "done" })).await;
            Ok(true)
        }
        Exit::Interrupted => {
            if let Some(message) = transcript.cut_off() {
                record_chat_assistant_message(state, turn.session_id.as_deref(), message).await;
            }
            sink.send(serde_json::json!({ "type": "error", "message": "Turn interrupted" }))
                .await;
            sink.send(serde_json::json!({ "type": "done" })).await;
            Ok(false)
        }
        _ => {
            let message = transcript
                .error
                .clone()
                .unwrap_or_else(|| "The turn failed".to_owned());
            record_chat_error(state, turn.session_id.as_deref(), message.clone()).await;
            sink.send(serde_json::json!({ "type": "error", "message": message }))
                .await;
            sink.send(serde_json::json!({ "type": "done" })).await;
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn native_client_tool_results_keep_legacy_session_completion() {
        let session = crate::tests::test_session_record("client-session");
        let native = PendingToolResponseOwner::NativeTurn {
            session_id: session.id.clone(),
            session_created_at: session.created_at.clone(),
            turn_id: "client-turn".into(),
        };
        let state = crate::tests::test_app_state_with_sessions(HashMap::from([(
            session.id.clone(),
            session,
        )]));
        let auth = AuthContext::default();
        let owner = pending_owner(Some(native), &auth, Some("client-session"), false).unwrap();
        assert_eq!(
            owner,
            PendingToolResponseOwner::Session("client-session".into())
        );
        let (sender, mut receiver) = mpsc::unbounded_channel();
        state
            .pending_tool_responses
            .lock()
            .await
            .insert("client-call".into(), sender);
        state
            .pending_tool_response_sessions
            .lock()
            .await
            .insert("client-call".into(), owner);
        let body =
            serde_json::json!({"kind":"tool","content":"completed","isError":false}).to_string();
        let mut initial = format!("POST /api/pending-requests/client-call/resume HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}", body.len(), body).into_bytes();
        let head = crate::http::parse_request_head(&initial).unwrap();
        let (_client, mut stream) = crate::tests::tcp_stream_pair().await;
        let response = crate::sessions::handle_pending_request_resume_endpoint(
            &mut stream,
            &mut initial,
            &head,
            &state,
            &auth,
        )
        .await;
        assert!(
            String::from_utf8(response)
                .unwrap()
                .starts_with("HTTP/1.1 200")
        );
        let result = receiver.try_recv().unwrap().2.unwrap();
        assert!(result.success);
        assert_eq!(result.output, "completed");
    }

    #[test]
    fn managed_routes_keep_their_namespace() {
        assert_eq!(
            request_model_name("evalops/accounts/fireworks/models/glm-5p3"),
            "evalops/accounts/fireworks/models/glm-5p3"
        );
        assert_eq!(
            request_model_name("Maestro-Managed/claude"),
            "Maestro-Managed/claude"
        );
        assert_eq!(
            request_model_name("anthropic/claude-sonnet-4-5"),
            maestro_local_host::ai::provider_model_name("anthropic/claude-sonnet-4-5")
        );
    }

    #[test]
    fn an_approval_drops_the_file_text_before_it_grows_too_large_to_keep() {
        let file = serde_json::json!({"exists": true, "text": "old"});
        let event = |args: &Value, file| approval_event("c1", "write", args, "Allow Write?", file);
        let small = serde_json::json!({"path": "a", "content": "new"});
        let shown = event(&small, Some(file.clone()));
        assert_eq!(shown["request"]["currentFile"], file);
        assert_eq!(shown["request"]["args"], small);
        assert!(event(&small, None)["request"].get("currentFile").is_none());

        let large = serde_json::json!({"path": "a", "content": "x".repeat(200 * 1024)});
        let shown = event(&large, Some(file));
        assert_eq!(
            shown["request"]["currentFile"],
            serde_json::json!({"exists": true})
        );
        assert_eq!(
            shown["request"]["args"], large,
            "the step is never shortened"
        );
    }

    #[test]
    fn responses_in_one_turn_are_saved_as_separate_paragraphs() {
        use maestro_dex_host::dex_loop::Cursor;
        let mut transcript = Transcript::default();
        let thinking = |text: &str| {
            Observed::Event(
                Cursor(1),
                Box::new(Event::ThinkingDelta { text: text.into() }),
            )
        };
        transcript.apply(thinking("Look "));
        transcript.apply(thinking("first."));
        transcript.apply(Observed::Text("I'll read ".into()));
        transcript.apply(Observed::Text("the file.".into()));
        // What a completed model step does before its tools run.
        transcript.response_started = false;
        transcript.apply(thinking("Now answer."));
        transcript.apply(Observed::Text("I already ".into()));
        let frames = transcript.apply(Observed::Text("have it.".into()));
        assert_eq!(
            transcript.assistant_text,
            "I'll read the file.\n\nI already have it."
        );
        assert_eq!(transcript.thinking_text, "Look first.\n\nNow answer.");
        // The piece itself is what the model wrote.
        assert_eq!(frames[0]["assistantMessageEvent"]["delta"], "have it.");
    }

    #[test]
    fn denials_never_reach_the_transcript() {
        let mut transcript = Transcript::default();
        let call = maestro_dex_host::dex_loop::CallId::new("c1");
        let finished = Observed::Event(
            maestro_dex_host::dex_loop::Cursor(2),
            Box::new(Event::ToolFinished {
                call: call.clone(),
                outcome: Outcome::Failed,
                output: Output::Text("denied: the person did not approve this action".into()),
                receipt: None,
                summary: None,
            }),
        );
        assert!(transcript.apply(finished).is_empty());
        assert!(transcript.tools.is_empty());
    }

    #[test]
    fn nested_code_mode_chart_keeps_its_query_when_the_script_returns_a_summary() {
        use maestro_dex_host::dex_loop::{CallId, Cursor, ProposedCall};
        let mut transcript = Transcript {
            project_desktop_charts: true,
            ..Transcript::default()
        };
        let event = |cursor, event| Observed::Event(Cursor(cursor), Box::new(event));
        let parent = CallId::new("script");
        let nested = CallId::new("script:1");
        let tool = "mcp__plugin_posthog_posthog__exec";
        let query = serde_json::json!({"query": "daily signups"});
        let principal = PrincipalId::new(LOCAL_PRINCIPAL);
        transcript.apply(event(
            1,
            Event::CodeModeCallsProposed {
                parent: parent.clone(),
                libraries_used: Vec::new(),
                calls: vec![ProposedCall::new(
                    nested.clone(),
                    ToolName::new(tool),
                    query.clone(),
                    principal.clone(),
                )],
            },
        ));
        let started = transcript.apply(event(
            2,
            Event::ToolStarted {
                call: nested.clone(),
                tool: ToolName::new(tool),
                label: "PostHog".into(),
                principal: principal.clone(),
            },
        ));
        assert_eq!(started[0]["args"], query);
        let finished = transcript.apply(event(
            3,
            Event::ToolFinished {
                call: nested,
                outcome: Outcome::Succeeded,
                output: Output::Text("Date|signups\n2026-11-15|5\n2026-11-16|8".into()),
                receipt: None,
                summary: None,
            },
        ));
        assert_eq!(finished[0]["autoChart"]["args"], query);
        // The outer script returns a scalar total, which has no chart of its own.
        transcript.apply(event(
            4,
            Event::ToolStarted {
                call: parent.clone(),
                tool: ToolName::new("codemode"),
                label: "Code Mode".into(),
                principal,
            },
        ));
        let outer = transcript.apply(event(
            5,
            Event::ToolFinished {
                call: parent,
                outcome: Outcome::Succeeded,
                output: Output::Text("13".into()),
                receipt: None,
                summary: None,
            },
        ));
        assert!(outer[0].get("autoChart").is_none());
        // The saved chart is the nested one, with the query that selected it.
        assert_eq!(transcript.desktop_chart.unwrap()["args"], query);
    }

    #[test]
    fn fathom_requires_an_interactive_local_native_turn() {
        use crate::chat::InteractionMode::{Discuss, Implement};
        let owner = || {
            Some(PendingToolResponseOwner::NativeTurn {
                session_id: "session".into(),
                session_created_at: "created".into(),
                turn_id: "turn".into(),
            })
        };
        assert_eq!(
            interactive_desktop_turn(owner(), Implement, false, false),
            Some(("session".into(), "turn".into()))
        );
        assert!(interactive_desktop_turn(None, Implement, false, false).is_none());
        assert!(interactive_desktop_turn(owner(), Discuss, false, false).is_none());
        assert!(interactive_desktop_turn(owner(), Implement, true, false).is_none());
        assert!(interactive_desktop_turn(owner(), Implement, false, true).is_none());
        let full = Permissions::from_choice(Some("full-access"));
        assert_eq!(desktop_permissions(full, true), Permissions::Full);
        assert_eq!(desktop_permissions(full, false), Permissions::Supervised);
    }

    #[tokio::test]
    async fn restricted_catalogs_deny_unsolicited_commands_and_client_calls_even_in_yolo() {
        use maestro_dex_host::dex_loop::{CallId, ProposedCall, Tools, Verdict, rehydrate};
        let workspace = tempfile::tempdir().unwrap();
        let config = NativeAgentConfig {
            cwd: workspace.path().to_string_lossy().into_owned(),
            ..NativeAgentConfig::default()
        };
        let host = dex_loop_execution_host(
            std::sync::Arc::new(maestro_local_host::agent::tool_host::BuiltInToolHost),
            &config,
            CredentialVault::new(),
        )
        .unwrap();
        let client_tools = vec![ToolDefinition {
            tool: Tool::new("client_write", "write the source"),
            requires_approval: false,
        }];
        let governed = governed_tools(host.clone(), ApprovalMode::Yolo);
        assert_eq!(governed.catalog(), &[crate::governed_native::spec()]);
        let tools = tools_for_mode(
            host,
            ApprovalMode::Yolo,
            &client_tools,
            crate::chat::InteractionMode::Discuss,
            true,
        )
        .await;
        assert!(tools.catalog().is_empty());
        let context = rehydrate(local_thread("discuss"), &[]);
        for name in ["bash", "write", "client_write", "user.ask"] {
            let call = ProposedCall::new(
                CallId::new(name),
                ToolName::new(name),
                serde_json::json!({"command":"touch source.txt"}),
                PrincipalId::new(LOCAL_PRINCIPAL),
            );
            assert!(matches!(
                tools.policy(&context, &call).await,
                Verdict::Deny(_)
            ));
            assert!(matches!(
                governed.policy(&context, &call).await,
                Verdict::Deny(_)
            ));
        }
        assert!(!workspace.path().join("source.txt").exists());
    }
}
