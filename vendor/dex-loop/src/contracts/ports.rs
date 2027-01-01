//! The host ports. Each is implemented once, by the service that runs the
//! engine; tests implement them in memory.

use std::future::Future;

use futures_util::Stream;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::context::Context;
use crate::event::{
    ApprovalId, AttemptNext, CallId, Cursor, ErrorClass, Event, GatewayAttemptFailure, PrincipalId,
    ProposedCall, ProviderReasoning, ServedBy, StepTiming, ThreadId, ToolName, ToolResult, Usage,
};

/// The log or the effect ledger refused a write. The engine stops at once and
/// appends nothing more. Returned for a lost lease and for any write that
/// cannot be made durable; the next lease holder rehydrates from the log.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("write fenced: {reason}")]
pub struct Fenced {
    pub reason: String,
}

impl Fenced {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

/// The thread's event log, the only source of truth.
pub trait Log: Send + Sync {
    /// Opt in only if appending consecutive `TextDelta` rows together gives
    /// each fragment the same durability, order and visibility as `append_text`.
    /// Logs with their own text buffers keep using `append_text` exclusively.
    fn batch_ready_text(&self) -> bool {
        false
    }

    /// Appends `events` in order and returns one cursor per event. Everything
    /// buffered by `append_text` is written first.
    fn append(&self, events: &[Event]) -> impl Future<Output = Result<Vec<Cursor>, Fenced>> + Send;

    /// Publish a reply only while the engine's view of steering is current:
    /// refuse it when a steer for this turn landed after `_control_through`.
    /// Used for every thread whose running turn can take a person's message
    /// (shared and private workspace threads).
    fn append_shared_reply(
        &self,
        events: &[Event],
        _control_through: Cursor,
    ) -> impl Future<Output = Result<Vec<Cursor>, Fenced>> + Send {
        self.append(events)
    }

    /// Customer-visible model text. The log coalesces it into `TextDelta`
    /// rows of 25-100 ms or a few KB each, so the stored text is what the
    /// customer saw; the engine never assumes one row per call.
    fn append_text(&self, text: String) -> impl Future<Output = Result<(), Fenced>> + Send;

    /// Control events (`Event::is_control`) with a cursor greater than
    /// `after`, in log order.
    fn control_since(
        &self,
        after: Cursor,
    ) -> impl Future<Output = Result<Vec<(Cursor, Event)>, Fenced>> + Send;
}

/// One chunk of a streaming model response.
#[derive(Clone, Debug, PartialEq)]
pub enum ModelChunk {
    Text(String),
    /// A summary of the model's thinking, streamed while it thinks. Shown as
    /// progress only: never answer text, never model history, not usage.
    Thinking(String),
    /// The engine assigns the `CallId`; provider call ids are not used.
    ToolCall {
        name: ToolName,
        args: serde_json::Value,
    },
    Usage(Usage),
    /// The step's opaque provider continuation state. At most one per step,
    /// sent only after a clean terminal (the same commit rule as `Usage`), after the last `ToolCall` and before `Usage`. The engine
    /// stores it on `ModelStepCompleted`; history returns it on
    /// `Message::Assistant`.
    Reasoning(ProviderReasoning),
    /// Which provider route and model served this response. Sent at most
    /// once, before the first other chunk; the engine stores it on
    /// `ModelStepCompleted`.
    Served(ServedBy),
    /// Where the step's time went. Sent at most once, after a clean
    /// terminal; the engine stores it on `ModelStepCompleted`.
    Timing(StepTiming),
    /// A model attempt on one route failed. May be sent any number of times
    /// before the first other chunk of the step (a final `Abandon` may follow
    /// output already streamed); the engine appends it to the log at once
    /// and never stores it on the step. `code` is the port's fixed error
    /// vocabulary, never the error message.
    AttemptFailed {
        provider: String,
        model: String,
        code: String,
        elapsed_ms: u64,
        then: AttemptNext,
        gateway: Option<GatewayAttemptFailure>,
    },
}

/// The model call failed after the `Model` port's own retries.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("model call failed: {message}")]
pub struct ModelError {
    pub message: String,
    pub class: ErrorClass,
}

impl ModelError {
    /// The adapter-supplied class; message text cannot change it.
    pub fn class(&self) -> ErrorClass {
        self.class
    }
}

/// Full prepared request sizes. These are conservative input units, not a
/// provider tokenizer count, and separately encoded transport bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestSize {
    pub input_units: usize,
    pub wire_bytes: usize,
}

impl RequestSize {
    /// Retrying is safe only when neither constrained component grows and at
    /// least one shrinks. Admission still checks the new route's own limits.
    pub(crate) fn strictly_reduces(self, before: Self) -> bool {
        self.input_units <= before.input_units
            && self.wire_bytes <= before.wire_bytes
            && (self.input_units < before.input_units || self.wire_bytes < before.wire_bytes)
    }
}

/// The code of a model call a capped turn did not send, because its worst case
/// does not fit what the turn has left ([`crate::Context::spend_left_micros`]).
pub const TURN_SPEND_CAP: &str = "turn_spend_cap";

/// How much of what a turn read the check of its answer is sent.
pub const FINAL_CHECK_EVIDENCE_BYTES: usize = 192_000;
/// The output limit of that check, its thinking included.
pub const FINAL_CHECK_OUTPUT_TOKENS: u32 = 8_192;
/// Room for that check's instructions, the request, the draft and the calls
/// that failed.
pub(crate) const FINAL_CHECK_INSTRUCTION_BYTES: u64 = 64 * 1024;

/// The model, streaming.
pub trait Model: Send + Sync {
    /// Streams one response to `ctx.history()` with `tools` offered. The
    /// engine drops the stream to cancel it.
    fn stream<'a>(
        &'a self,
        ctx: &'a Context,
        tools: &'a [&'a ToolSpec],
    ) -> impl Stream<Item = Result<ModelChunk, ModelError>> + Send + 'a;

    /// Measures the actual prepared model context without inference. The host
    /// includes instructions, tools, enrichment and resolved results. Final
    /// dispatch must still admit the rebuilt request against its hard bounds.
    fn needs_compaction(
        &self,
        _ctx: &Context,
        _tools: &[&ToolSpec],
    ) -> impl Future<Output = Option<bool>> + Send {
        async { None }
    }

    /// Measures a complete request even when it exceeds admission limits.
    /// Implementations preserve validation and ownership checks and perform no
    /// inference or credential minting. None retains the rough-history fallback.
    fn request_size(
        &self,
        _ctx: &Context,
        _tools: &[&ToolSpec],
    ) -> impl Future<Output = Option<RequestSize>> + Send {
        async { None }
    }

    /// Reads bounded stored-result excerpts for a historical summary, using
    /// the original context's owner scope. No inference or tool execution.
    /// Missing entries mean the contents were not inspected; the summarizer
    /// may retain exact retrieval references but must not infer their contents.
    fn summary_outputs(
        &self,
        _ctx: &Context,
        _entries: &[crate::Entry],
    ) -> impl Future<Output = Result<Vec<(crate::OutputRef, String)>, ModelError>> + Send {
        async { Ok(Vec::new()) }
    }

    /// Called once when a turn is admitted, before its first step, with the
    /// context that step will see. An implementation may start work the
    /// first request needs (it must not block: spawn it) so that request
    /// finds it done. The default does nothing.
    fn prepare_turn(&self, _ctx: &Context) {}
}

/// Which governance a tool falls under. Read by `Tools::policy`, not by the
/// engine. No class waits for a person (AGENTS.md, "Agents do the work"):
/// `Guardian`, the highest, runs on submit after an independent review that
/// blocks only an action that does not match the person's intent. Only a
/// customer's own policy can ask for an approval, and that is a policy
/// verdict, not a class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GovernanceClass {
    Plain,
    Guardrails,
    Guardian,
}

/// Where a call runs. The engine only distinguishes `User`: those calls are
/// answered by a person, so the engine asks instead of running them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutorKind {
    InProcess,
    ToolExecutor,
    Computer,
    /// The call's `args.question` string is shown to the user; the answer is
    /// the result.
    User,
    /// Runs on the declaring client session (a browser tab, a desktop
    /// client), not on the host. The engine parks the call as
    /// `ClientToolRequested` and resumes on that session's
    /// `ClientToolResult`, exactly as `User` parks on `Answer`.
    Client,
}

/// How model-visible text names a tool: registry names use dots
/// (`dex.read`), and providers reject dots in function names, so the model
/// sees `dex_read`. A few engine and core tools carry the general names of
/// docs/design/dex-minimal-tools.md instead. `dex-model`
/// declares tools under this same name whenever it is a valid function name,
/// so prose and declarations agree, and maps a returned name back to the
/// registry name, which the log, policy, receipts and surfaces keep.
pub fn model_tool_name(name: &str) -> String {
    MODEL_NAMES
        .iter()
        .find(|(registry, _)| *registry == name)
        .map_or_else(|| name.replace('.', "_"), |(_, model)| (*model).to_owned())
}

/// Registry names the model sees under a general name: the bounded script
/// tool is `run`, the call of a found tool is `call`, and asking the person
/// is `ask_human`.
const MODEL_NAMES: &[(&str, &str)] = &[
    (agent_codemode::TOOL_NAME, "run"),
    ("tools.call", "call"),
    ("user.ask", "ask_human"),
];

/// One registry entry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: ToolName,
    /// The only tool text a surface may show.
    pub label: String,
    /// What the model is told the tool does. Never shown on a surface (`label`
    /// is). Empty means the model falls back to the schema description, then
    /// the label. `Registry` fills it from `Entry::description`.
    #[serde(default)]
    pub description: String,
    pub schema: serde_json::Value,
    /// Read-only calls that policy allows run together in one parallel wave,
    /// and may run again after a restart. Every other call is a mutation and
    /// goes through `Effects`.
    pub read_only: bool,
    /// Offered to the model on every step. Other tools are offered only after
    /// `tools.search` exposes them in the turn.
    pub core: bool,
    pub governance: GovernanceClass,
    pub executor: ExecutorKind,
}

/// A declared tool that runs another catalog tool. The first route that
/// matches the call's arguments names the tool, and the
/// arguments pass to it unchanged. The call is unwrapped when proposed, as a
/// `tools.call` is, so the log, policy, receipts and surfaces see the routed
/// tool; a routed tool is callable without being core or found.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolWrapper {
    pub spec: ToolSpec,
    pub routes: Vec<WrapperRoute>,
}

/// One way a `ToolWrapper` call is routed: present `field` means `tool`;
/// with a `value`, only when `field` is that string. An empty `field` matches
/// an empty argument object. `tool` may be `tools.search`, which the wrapper
/// then declares in its place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrapperRoute {
    pub field: String,
    pub value: Option<String>,
    pub tool: ToolName,
}

impl WrapperRoute {
    /// Whether this route names the tool for `arguments`.
    pub fn matches(&self, arguments: &serde_json::Map<String, serde_json::Value>) -> bool {
        if self.field.is_empty() {
            return self.value.is_none() && arguments.is_empty();
        }
        arguments.get(&self.field).is_some_and(|present| {
            self.value
                .as_deref()
                .is_none_or(|value| present.as_str() == Some(value))
        })
    }
}

/// A change `act` previews without a search first. `act`'s description names
/// each by its model name and `summary`; the list is the same for every
/// organization, so the declared bytes are too, and one an organization does
/// not have is an unknown tool when previewed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActOperation {
    pub tool: ToolName,
    pub summary: String,
}

/// The policy decision for one call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// The model sees `"denied: {reason}"` as the call's result.
    Deny(String),
    /// Park the turn. `summary` is customer-safe and shown on the approval card.
    NeedsApproval {
        approval: ApprovalId,
        summary: String,
    },
    /// Ask about this call itself. A positive decision resumes this exact
    /// call through current policy, without asking the model to recreate it.
    AskOnCall {
        question: String,
    },
    /// Nothing runs. The call finishes with `preview` as its result (a
    /// structured `needs_confirmation` document the model reads and turns into
    /// one plain question for the user) and the turn goes on. No approval is
    /// parked: the user's answer arrives as an ordinary message, and the model
    /// calls again with a confirmation bound to the same arguments.
    NeedsConfirmation {
        preview: String,
    },
    /// The user confirmed this exact call in chat. Granted at once; the engine
    /// writes the receipt under the confirming user's principal
    /// (`call.principal`), not `AUTO_APPROVER`. `summary` carries the
    /// `confirmed_by_user` decision label.
    Confirmed {
        approval: ApprovalId,
        summary: String,
    },
    /// A check the policy runs could not answer (`check` names it: the
    /// guardian model's verdict was unusable, a grant store was down). Not a
    /// decision against the call, and never an allow: the engine asks once
    /// more after a short wait, then blocks the call for the rest of the turn
    /// (docs/design/dex-turn-state-machine.md, fail-closed policy checks).
    Unavailable {
        check: String,
    },
}

/// The tool registry, policy, and executors.
pub trait Tools: Send + Sync {
    /// Every tool this turn may use, core or discoverable.
    fn catalog(&self) -> &[ToolSpec];

    /// Declared tools that route to catalog tools by their arguments, in the
    /// order they are declared. The same list on every step keeps the
    /// provider's tool block byte-stable.
    fn wrappers(&self) -> &[ToolWrapper] {
        &[]
    }

    /// Declared wrappers for this turn. Hosts may narrow their model-facing
    /// routes using immutable turn admission; dispatch still checks every
    /// routed call.
    fn wrappers_for(&self, _ctx: &Context) -> &[ToolWrapper] {
        self.wrappers()
    }

    /// Whether the engine declares `act`, the optional preview-then-submit
    /// path for changes. A change still runs directly, declared or through
    /// `tools.call`, with or without it.
    fn act(&self) -> bool {
        false
    }

    /// The changes `act` reaches without a search, in the order its
    /// description names them. They are not declared on their own; a
    /// script reaches them as it reaches a wrapper's routed tools.
    fn act_operations(&self) -> &[ActOperation] {
        &[]
    }

    /// Whether the turn's instructions already say how to call `name`, so it
    /// needs no search first. It is still not declared, and it must still be
    /// in this turn's catalog.
    fn named_in_instructions(&self, _name: &ToolName) -> bool {
        false
    }

    fn codemode_output_schema(&self, _name: &ToolName) -> Option<serde_json::Value> {
        None
    }

    /// Refusal-only names a script may invoke without exposing them through
    /// `ALL_TOOLS`, `searchTools`, or schema discovery.
    fn codemode_refusal_invocations(&self, _ctx: &Context) -> Vec<ToolName> {
        Vec::new()
    }

    /// Server-owned libraries available to scripts. Their code is loaded only
    /// when the submitted script references one of their exports.
    fn codemode_libraries(&self) -> &'static [agent_codemode::CodeLibrary] {
        &[]
    }

    /// The catalog-declared facts a request card describes `name`'s change
    /// with. None means the action declares no connector surface; the card
    /// then describes the call from the spec's label alone.
    fn action_surface(&self, _name: &ToolName) -> Option<crate::ActionSurface> {
        None
    }
    /// Whether a call of `name` repeating one that already succeeded in the
    /// turn (same arguments, same principal) is a duplicate, answered "already
    /// done" without running: a write to a connected system, such as a Slack
    /// reaction or post. Off by default: running a check or a command again
    /// after an edit, or polling a run, is progress.
    fn repeat_is_duplicate(&self, _name: &ToolName) -> bool {
        false
    }
    /// What an "always allow" rule covering `name` would say it covers, for
    /// the confirmation card's third choice. `None` means no such choice is
    /// offered: reads and actions a rule cannot repeat.
    fn allow_rule_label(&self, _name: &ToolName) -> Option<String> {
        None
    }
    fn codemode_model_operation(&self, _name: &ToolName) -> Option<crate::ModelOperation> {
        None
    }
    fn codemode_model_binding(&self, _name: &ToolName) -> Option<crate::ModelBinding> {
        None
    }
    /// Actual host reservation bounds, never estimates inferred from model prose.
    /// Only first-party typed failure codes/templates, never raw output prose.
    fn completion_summary(&self, _call: &ProposedCall, _result: &ToolResult) -> Option<String> {
        None
    }
    fn model_cost_bound(&self, _name: &ToolName) -> Option<u64> {
        None
    }
    fn model_token_bound(&self, _name: &ToolName) -> Option<u64> {
        None
    }
    fn model_cost_bound_for(&self, call: &ProposedCall) -> Option<u64> {
        self.model_cost_bound(&call.tool)
    }
    fn model_token_bound_for(&self, call: &ProposedCall) -> Option<u64> {
        self.model_token_bound(&call.tool)
    }
    fn model_usage(
        &self,
        _ctx: &Context,
        _call: &ProposedCall,
        _result: &ToolResult,
    ) -> impl Future<Output = Result<Option<Usage>, String>> + Send {
        std::future::ready(Ok(None))
    }

    fn unavailable_reason(&self, _name: &ToolName) -> Option<String> {
        None
    }

    fn spec(&self, name: &ToolName) -> Option<&ToolSpec> {
        self.catalog().iter().find(|spec| &spec.name == name)
    }

    /// The model-facing catalog entry for this turn. The default preserves
    /// the registry; hosts can omit a route without changing its executor.
    fn spec_for(&self, _ctx: &Context, name: &ToolName) -> Option<ToolSpec> {
        self.spec(name).cloned()
    }

    /// Whether a hidden system-turn page read must be dispatched only to its
    /// local refusal handler, so the attempt is recorded rather than treated
    /// as an unknown tool.
    fn is_system_turn_page_read(&self, _ctx: &Context, _call: &ProposedCall) -> bool {
        false
    }

    /// Catalog tools matching `query` that `principal` may use, best first.
    fn search(
        &self,
        principal: &PrincipalId,
        query: &str,
    ) -> impl Future<Output = Vec<ToolName>> + Send;

    /// Current authorization for one call under `call.principal`: governance,
    /// grants, guardrails and guardian. Called in the model's call order just
    /// before the call would run, and again when a parked call resumes.
    fn policy(&self, ctx: &Context, call: &ProposedCall) -> impl Future<Output = Verdict> + Send;

    /// Runs one call. `call.id` is unique only within `thread`: a turn id is
    /// caller-chosen, so the same `CallId` string can occur in two different
    /// threads. Where the downstream system needs a globally unique
    /// idempotency key, build it from `thread` and `call.id` together, not
    /// `call.id` alone. `cancel` fires on interrupt for reads and mutations
    /// alike, and the engine keeps awaiting the call to return either way:
    /// it never drops a mutation's future, and it records whatever result
    /// comes back in the effect ledger. What cancel means is the tool's to
    /// decide. A read abandons its work; a mutation that can stop cleanly
    /// (a background process, say) stops it and returns the partial outcome,
    /// and one that cannot simply finishes.
    fn run(
        &self,
        thread: &ThreadId,
        call: &ProposedCall,
        cancel: &CancellationToken,
    ) -> impl Future<Output = ToolResult> + Send;

    /// The host's bounded hydration allowance for an admitted tool result.
    /// Ordinary tools retain the default; owned paged reads may need room for
    /// their stored JSON wrapper before a script selects a smaller projection.
    fn codemode_result_byte_limit(&self, _name: &ToolName) -> usize {
        256 * 1024
    }

    /// Resolve one already-journaled owner result for bounded script data
    /// processing. This never dispatches the tool again. Hosts with owned
    /// output storage must verify exact thread/principal/call evidence and
    /// read the immutable ref through that owner. Unresolved refs fail closed.
    fn resolve_codemode_result(
        &self,
        ctx: &Context,
        call: &ProposedCall,
        result: &ToolResult,
        max_bytes: usize,
    ) -> impl Future<Output = Result<ToolResult, String>> + Send {
        let _ = (ctx, call);
        std::future::ready(match &result.output {
            crate::Output::Text(text) if text.len() <= max_bytes => Ok(result.clone()),
            crate::Output::Text(_) => Err(
                "tool result exceeds the script data limit; request a smaller page directly".into(),
            ),
            crate::Output::Blocks(_) => {
                Err("image results require explicit image projection".into())
            }
            crate::Output::Ref(_) => Err(
                "stored tool output is unavailable for script processing; read it directly".into(),
            ),
        })
    }

    /// Which of `earlier` holds the same content as `fresh`, the stored
    /// output the host just returned for a read the engine ran. `earlier`
    /// are already recorded results of the identical call (same principal,
    /// tool and arguments) in this turn, newest first. The engine then
    /// records that earlier reference for the new call, so the no-progress
    /// detector sees a read that returned nothing new
    /// (docs/design/dex-turn-state-machine.md, Progress). Hosts verify each
    /// earlier result as recorded evidence the way `resolve_codemode_result`
    /// does; anything unreadable matches nothing. The default compares
    /// nothing.
    fn same_stored_output(
        &self,
        ctx: &Context,
        earlier: &[(ProposedCall, ToolResult)],
        fresh: &crate::OutputRef,
    ) -> impl Future<Output = Option<usize>> + Send {
        let _ = (ctx, earlier, fresh);
        std::future::ready(None)
    }

    /// Finishes a call an `ExecutorKind::Client` session already reported an
    /// outcome for. The engine never dispatches these through `run` (the
    /// client, not this port, already ran the call); it calls this instead,
    /// exactly once per call id, to let the host wrap untrusted client
    /// content and store a large output before the result reaches history --
    /// the same shaping a live dispatch of any other executor gets. Called
    /// identically whether `raw` just arrived or is being adopted on replay
    /// after a restart, so the two produce the same wrapped result. The
    /// default passes `raw` through unchanged.
    fn wrap_client_result(
        &self,
        thread: &ThreadId,
        call: &ProposedCall,
        raw: ToolResult,
    ) -> impl Future<Output = ToolResult> + Send {
        let _ = thread;
        let _ = call;
        std::future::ready(raw)
    }
}

/// The answer to `Effects::claim`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Claim {
    /// First claim for this call: dispatch it, then `record` the outcome.
    Granted,
    /// Claimed before. The recorded result, reconciled with downstream where
    /// possible; `Outcome::Running` or `Outcome::Unknown` if not. The engine
    /// never reports `Running` to the model as a call's final outcome —
    /// nothing revisits it — so it settles `Running` to `Unknown` first.
    Existing(ToolResult),
}

/// The durable effect ledger, keyed by `CallId`. Every mutation is claimed
/// before dispatch and recorded after, so a mutation is dispatched at most
/// once per call id, across restarts and replicas.
pub trait Effects: Send + Sync {
    fn claim(&self, call: &ProposedCall) -> impl Future<Output = Result<Claim, Fenced>> + Send;

    fn record(
        &self,
        call: &CallId,
        result: &ToolResult,
    ) -> impl Future<Output = Result<(), Fenced>> + Send;
}
