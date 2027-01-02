//! The in-memory state of one thread, derived from its log.
//!
//! `Context::observe` is the only state transition. The engine calls it for
//! every event it appends and every control event it reads; `rehydrate` calls
//! it for every event in the log. The same events therefore always produce
//! the same context, whether the actor stayed warm or restarted.

use std::sync::Arc;

use crate::event::{
    ActionConfirmation, ApprovalId, ApprovalMode, ArtifactRef, CallId, ClientToolSpec,
    ConfirmationDecision, Cursor, Event, HEADLESS_AUTO_APPROVER, MessageId, Outcome, Output,
    PrincipalId, ProposedCall, ProviderReasoning, ReceiptId, ServedBy, ThreadId, ToolName,
    ToolResult, TurnId, Usage,
};
use crate::ports::{FINAL_CHECK_EVIDENCE_BYTES, FINAL_CHECK_INSTRUCTION_BYTES};

const NOT_RUN_NEW_TURN: &str = "not run: a new turn started first";
const UNKNOWN_NEW_TURN: &str = "outcome unknown: a new turn started before the result was recorded";
const MAX_ACTION_RECORDS: usize = 128;
/// Consecutive identical calls without progress after which the stall guard
/// refuses the call and the model is told to change approach or report the
/// blocker. A call makes no progress when it fails, or when it succeeds with
/// the output the identical call returned just before it.
const STALL_FAILURES: u32 = 3;
/// Consecutive scripts that succeeded without calling a tool after which the
/// next model call offers no tools. A script composes tool calls; one that
/// calls none only inspects what the turn already has, and a second in a
/// row has found nothing to call (production 2026-11-18, turn
/// operating_turn_b8642fdf: 39 such scripts, each different, so the
/// identical-call guard never counted them).
const STALL_IDLE_SCRIPTS: u32 = 2;
/// A change this turn already made, asked for again with the same
/// arguments: not run again. A success, so the model takes it as done.
/// The result of a call whose policy check stayed unavailable after one
/// retry: it did not run and is not checked again in this turn. The result
/// says which action did not happen; our check's failure is internal.
pub const POLICY_BLOCKED: &str = "blocked: a required safety check could not answer, so this call did not run, and it will not be tried again in this turn. Do not call it again. The action did not happen and can be retried later; the failed check is internal to Deixic, not something the person can act on";
/// The fixed opening of every [`POLICY_BLOCKED`] result, whatever version
/// stored it. A turn resumed after an upgrade still finds its earlier block.
const POLICY_BLOCKED_OPENING: &str = "blocked: a required safety check could not answer";

/// Whether a stored tool result is a policy block ([`POLICY_BLOCKED`] from
/// this or an earlier version).
pub fn is_policy_blocked(text: &str) -> bool {
    text.starts_with(POLICY_BLOCKED_OPENING)
}

pub(crate) const REPEATED_CHANGE: &str = "already done: this turn made this exact change earlier and it succeeded, so it was not run again. Do not repeat it; finish your answer";
/// "Already done" answers in one turn after which the next model call offers
/// no tools and must answer: the change ran once, the first repeat is
/// answered "already done", and the second repeat ends the tool calls.
const STALL_REPEATED_CHANGES: u32 = 2;
// A public question permits 4096 characters, each at most four UTF-8 bytes.
const MAX_ACTION_ARGUMENT_BYTES: usize = 16 * 1024;
/// The longest owner-written confirmation question a preview may carry.
const MAX_ACTION_QUESTION_CHARS: usize = 600;

/// One message in the model's view of the thread.
#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    User {
        /// Who wrote `text`. `None` for a turn whose sender did not say; none
        /// of its text is taken as a person's own words.
        author: Option<crate::TurnAuthor>,
        turn: TurnId,
        message_id: Option<MessageId>,
        principal: PrincipalId,
        text: String,
        attachments: Vec<ArtifactRef>,
    },
    Assistant {
        text: String,
        calls: Vec<ProposedCall>,
        /// The step's provider continuation state, as the `Model` port
        /// wrote it; `None` for steps logged without one.
        reasoning: Option<ProviderReasoning>,
        /// The provider and model that served the step, when known.
        served: Option<ServedBy>,
    },
    Tool {
        call: CallId,
        name: ToolName,
        outcome: Outcome,
        output: Output,
    },
    /// A compaction summary of everything before it.
    Summary { text: String },
    /// An [`Event::notice`], opened by
    /// [`crate::host_frames::NOTICE_FRAME`]. It is not a user
    /// message, so nothing that reads what a person wrote, asked or answered
    /// can take it for one.
    Notice { text: String },
}

impl Message {
    /// The person who wrote this message, and their own words in it. `None`
    /// for everything a person did not write: a turn the product started and
    /// a turn whose sender did not say who wrote it. Text the product put
    /// around the person's words is left out. Code that needs what a person
    /// said reads it here, never from `text`.
    pub fn person_wrote(&self) -> Option<(&PrincipalId, &str)> {
        match self {
            Self::User {
                author: Some(author),
                principal,
                text,
                ..
            } => author.words(text).map(|words| (principal, words)),
            _ => None,
        }
    }
}

impl Message {
    /// A rough size in bytes, for compaction thresholds.
    pub(crate) fn size(&self) -> usize {
        match self {
            Message::User { text, .. } | Message::Summary { text } | Message::Notice { text } => {
                text.len()
            }
            Message::Assistant {
                text,
                calls,
                reasoning,
                ..
            } => {
                text.len()
                    + reasoning
                        .as_ref()
                        .map_or(0, |state| state.payload.to_string().len())
                    + calls
                        .iter()
                        .map(|call| call.tool.as_str().len() + call.args.to_string().len())
                        .sum::<usize>()
            }
            Message::Tool { output, .. } => match output {
                Output::Text(text) => text.len(),
                Output::Blocks(blocks) => {
                    serde_json::to_vec(blocks).map_or(64 * 1024, |bytes| bytes.len())
                }
                // A reference may render a preview as well as metadata. Dex's
                // host caps a preview at 16 KiB; count that conservative
                // allowance so tool-heavy histories compact before rendering.
                Output::Ref(reference) => reference.as_str().len().saturating_add(16 * 1024),
            },
        }
    }
}

/// A history message and the cursor of the event that placed it. Cursors are
/// non-decreasing along the history.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub cursor: Cursor,
    pub message: Message,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Idle,
    Running,
    Done,
    Interrupted,
    Failed,
}

/// Where one call of the open step stands.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CallState {
    /// Not yet dispatched.
    Todo,
    /// `ToolStarted` is in the log; no `ToolFinished` yet.
    Started,
    Parked {
        approval: ApprovalId,
        decision: Option<Decision>,
    },
    Asked {
        answer: Option<String>,
    },
    /// `ClientToolRequested` is in the log; no `ClientToolResult` yet.
    AwaitingClient {
        result: Option<ToolResult>,
        /// Unix milliseconds after which the engine gives up on the wait,
        /// from `ClientToolRequested::deadline_ms`. Carried on the state
        /// itself, not read fresh from the log, so it is exactly the value
        /// the call was originally requested with, on a warm engine and on
        /// every rehydrate alike.
        deadline_ms: i64,
    },
    Done(ToolResult),
}

/// A recorded approval decision, checked again on resume.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Decision {
    pub(crate) approved: bool,
    pub(crate) args_digest: String,
}

/// Repairs a turn may spend on drafts Dex's own checks rejected before the
/// last draft is salvaged or the turn ends with `AnswerUnsupported`.
pub(crate) const MAX_CONTENT_POLICY_REPAIRS: u32 = 2;

/// A rejected draft while Dex rewrites it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingDraft {
    draft: crate::RejectedDraft,
    /// How many results the turn held when the draft was rejected.
    outputs: usize,
    /// A message joined the turn after the rejection.
    steered: bool,
}

/// The calls of the last `ModelStepCompleted` until every one has a result.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OpenStep {
    pub(crate) calls: Vec<ProposedCall>,
    pub(crate) states: Vec<CallState>,
}

/// The most recent operation and how many consecutive times it ran without
/// progress, derived from tool events. Named for the failures it first
/// counted; it also counts identical successes that return the same output
/// (production 2026-11-18, turn operating_turn_b8642fdf: 39 succeeded script
/// calls that fetched nothing ran to the step cap).
#[derive(Clone, Debug, PartialEq)]
struct FailedCall {
    principal: PrincipalId,
    tool: ToolName,
    args: serde_json::Value,
    /// The digest of the output when the streak is of successes; `None` for
    /// a streak of failures, which repeat whatever each failure said.
    same_output: Option<String>,
    count: u32,
    /// The model step whose result made this the third consecutive failure;
    /// every later model call carries the recovery guidance.
    stalled_at: Option<u32>,
    /// The guard refused this call in a model step after `stalled_at`: the
    /// model saw the guidance and proposed the identical call again.
    repeated_after_guidance: bool,
}

/// One succeeded tool result of the running turn, as a final check reads it:
/// the call that produced it, its tool and arguments when the call was
/// proposed in this context, the output and the owner receipt.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnOutput {
    pub call: CallId,
    pub tool: Option<ToolName>,
    pub args: Option<serde_json::Value>,
    pub output: Output,
    pub receipt: Option<ReceiptId>,
}

/// One call of the running turn that did not succeed, with the outcome the
/// log recorded for it. An answer review reads these, so "it was refused",
/// "it failed" and "it may have happened" stay different facts.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnFailure {
    pub call: TurnOutput,
    pub outcome: Outcome,
    /// Whether the call was dispatched. `false` is a refusal before it ran,
    /// so it changed nothing.
    pub ran: bool,
}

/// The latest edited Slack draft and its delivery attempt in the running turn.
/// Folded from owner events independently of bounded tool evidence and summaries.
#[derive(Clone, Debug, PartialEq)]
pub struct SlackDraftSubmission {
    pub question: CallId,
    pub principal: PrincipalId,
    pub draft: crate::SlackMessageDraft,
    pub delivery: Option<CallId>,
}

/// The latest owner tool completions retained independently of model history.
/// Proposals and results are paired only by the typed event fold.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolEvidence {
    cursor: Cursor,
    turn: Option<TurnId>,
    pub call: ProposedCall,
    pub result: ToolResult,
}

impl ToolEvidence {
    /// Exact owner ToolFinished event, independent of the grouped history cursor.
    pub(crate) fn cursor(&self) -> Cursor {
        self.cursor
    }
}

/// Evidence retention is bounded. Evicted results no longer authorize follow-up
/// verification; callers must run the tool again to establish fresh evidence.
pub const TOOL_EVIDENCE_LIMIT: usize = 128;

/// Maximum document references retained across accepted messages. The current
/// message remains exact so the document owner can reject invalid admissions.
pub const MAX_CONTEXT_ATTACHMENTS: usize = 20;

/// Typed provenance derived only from accepted user messages, independent of
/// summaries. These coordinates select evidence; the document owner still
/// verifies message admission, principal access and immutable versions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentInput {
    /// The turn that admitted the files: the message's own turn, or for the
    /// files of a reply that answered a question, the reply's channel turn.
    pub turn: TurnId,
    pub message_id: Option<MessageId>,
    pub principal: PrincipalId,
    pub attachments: Vec<ArtifactRef>,
    /// The turn whose question these files answered. `None` for a message.
    pub answered: Option<TurnId>,
}

/// A message for the running turn, until the engine's next step reads it.
#[derive(Clone, Debug, PartialEq)]
struct QueuedSteer {
    at: Cursor,
    principal: PrincipalId,
    /// The person's words in `text`, which may name the page they are on.
    author: crate::TurnAuthor,
    text: String,
}

/// Everything the engine knows about a thread.
#[derive(Clone, Debug, PartialEq)]
pub struct Context {
    thread: ThreadId,
    turn: Option<TurnId>,
    acting: Option<PrincipalId>,
    status: Status,
    /// The last turn ended on `Error { code: BudgetExhausted }`.
    budget_exhausted: bool,
    /// Shared until a fold writes it. `for_model` and the compaction
    /// projection clone the context and only set budget or step fields.
    #[expect(
        clippy::rc_buffer,
        reason = "copy-on-write history needs Vec growth and retain through Arc::make_mut"
    )]
    history: Arc<Vec<Entry>>,
    /// Every principal whose turns or tool results any compaction summary has
    /// covered. A summary is model-written over all of them, so only a
    /// principal that is the sole member may be shown it.
    summarised_principals: Vec<PrincipalId>,
    // Model projections share the result payloads just like history. Only
    // the event fold and principal filtering can change these records.
    #[expect(
        clippy::rc_buffer,
        reason = "copy-on-write evidence grows and is filtered"
    )]
    tool_evidence: Arc<Vec<ToolEvidence>>,
    context_pocket_authority_lost: bool,
    /// The graph read a script started. Its result reaches the model inside
    /// the script's output, not as a graph-read message, so the transcript
    /// alone cannot show that the one retained read is spent
    /// (`grc_context::admission`).
    grc_script_read: Option<CallId>,
    /// Script proposals are evidence, never assistant/provider messages.
    nested_calls: Vec<ProposedCall>,
    // Newest input first (even when it has no uploads), then bounded earlier
    // attachment batches. Compaction never manufactures or edits provenance.
    attachment_inputs: Vec<AttachmentInput>,
    attachment_history_truncated: bool,
    step: u32,
    usage: Usage,
    cursor: Cursor,
    control: Cursor,
    steers: Vec<QueuedSteer>,
    /// The page of the newest message of this turn, as told to the model.
    message_page: Option<crate::PageContext>,
    /// `Event::notice` rows of the running turn the engine has not placed.
    notices: Vec<(Cursor, String)>,
    interrupt_requested: bool,
    /// Queued turns a stop named before they started: each ends as soon as
    /// it begins. Only a stop naming a turn other than the running one lands
    /// here.
    stopped_turns: Vec<TurnId>,
    /// The latest turn that ended because someone stopped it.
    interrupted_turn: Option<TurnId>,
    attempt: Option<u32>,
    open_step: Option<OpenStep>,
    exposed: Vec<ToolName>,
    client_tools: Vec<ClientToolSpec>,
    authorized_tools: Vec<ToolName>,
    interaction_mode: crate::InteractionMode,
    approval_mode: ApprovalMode,
    model_binding: Option<crate::ManagedInferenceProviderBinding>,
    context_window_tokens: Option<u64>,
    max_cost_micros: Option<u64>,
    voice: Option<crate::TurnVoice>,
    page: Option<crate::PageContext>,
    asker: Option<crate::TurnAsker>,
    specialist_profile: Option<Box<crate::SpecialistProfile>>,
    /// Last completed serving route in this turn, derived from existing events.
    /// Kept outside compactable history so recovery does not retry a failed primary.
    last_served: Option<ServedBy>,
    /// `UserMessage`s for a later turn that arrived (by log cursor) while an
    /// earlier turn was still running. FIFO: applied one at a time, each when
    /// the turn ahead of it reaches a terminal status, so the still-running
    /// turn's own later events (its `ModelStepCompleted`, `ToolFinished`,
    /// `Final`) are never attributed to the turn that raced in ahead of them.
    pending_turns: Vec<PendingTurn>,
    /// What this turn's tools returned, derived from the durable log, for a
    /// final check. Kept outside compactable history.
    #[expect(clippy::rc_buffer, reason = "copy-on-write results grow on completion")]
    turn_outputs: Arc<Vec<TurnOutput>>,
    #[expect(
        clippy::rc_buffer,
        reason = "copy-on-write failures grow on completion"
    )]
    turn_failures: Arc<Vec<TurnFailure>>,
    authorized_principal: Option<PrincipalId>,
    /// Unknown call outcomes in this turn, derived from the durable log.
    /// Kept outside model history so compaction cannot permit a fresh retry.
    uncertain_calls: Vec<ProposedCall>,
    // Derived only from exact Question/Answer rows, retained outside summaries.
    action_confirmations: Vec<(CallId, ActionConfirmation, ConfirmationDecision, bool)>,
    slack_draft_submission: Option<SlackDraftSubmission>,
    // Exact owner policy previews survive model-history cuts. Expired refs fail closed.
    action_previews: Vec<ProposedCall>,
    /// The owner's plain question for a preview, by proposal call id.
    action_questions: Vec<(CallId, String)>,
    /// Calls the engine blocked this turn because a policy check stayed
    /// unavailable, by turn: recorded only for a call that never started, so a
    /// tool's own failure text cannot manufacture a block.
    policy_blocks: Vec<(Option<TurnId>, ProposedCall)>,
    /// Calls whose `ToolStarted` landed before their step's
    /// `ModelStepCompleted`: reads the engine started while the model was
    /// still streaming. They begin the step as `Started`, so a warm engine
    /// adopts their results and a rehydrated one runs them again, the same
    /// as any other read that started before a restart.
    pre_started: Vec<CallId>,
    /// Cursor of the latest `Compaction` event itself (not the cursor it
    /// covers to). Assistant entries at or before it were produced before
    /// the summary existed.
    last_compaction: Option<Cursor>,
    /// Derived from tool events, outside compactable history. This tracks a
    /// consecutive failure, not a permanent blacklist or an automatic retry.
    failed_call: Option<FailedCall>,
    /// Scripts in a row that succeeded without proposing a nested call. Any
    /// other succeeded call, a script that calls a tool, or new user input
    /// starts the count over.
    idle_scripts: u32,
    /// The no-progress detector (`progress`).
    progress: progress::Progress,
    /// Set only on the model-attempt copy, never on durable thread context.
    remaining_budget: Option<crate::RemainingBudget>,
    quiet_since: quiet::QuietSince,
    scratch: crate::codemode_state::Scratch,
    model_usage_unresolved: bool,
    /// Spend when the open model step began, and the most one step has cost.
    step_began: Usage,
    costliest_step_micros: u64,
    unmeasured_step: bool,
    /// A call was not sent because its worst case did not fit the cap.
    call_refused_by_cap: bool,
    /// The last step started offered no tools because of the spend cap.
    capped_step: bool,
    ended_at_spend_cap: bool,
    specialist_usage_recorded: bool,
    // Turn-local safe feedback and cap survive history compaction/recovery.
    content_policy_repairs: u32,
    content_policy_feedback: Option<String>,
    rejected_draft: Option<PendingDraft>,
    // Derived from the retained interrupted step and the following StepStarted.
    // The allowance survives replay and is spent before another model request.
    interrupted_answer: Option<String>,
    answer_continuation_started: bool,
    /// The last turn to end failed or was interrupted, so its request sits
    /// unanswered in history above the current one.
    previous_turn_unanswered: bool,
    answer_continuation_used: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct PendingTurn {
    author: Option<crate::TurnAuthor>,
    turn: TurnId,
    message_id: Option<MessageId>,
    principal: PrincipalId,
    text: String,
    attachments: Vec<ArtifactRef>,
    /// Resolved when this turn actually starts, so a message that raced in
    /// does not replace the still-running turn's client tools.
    client_tools: Vec<ClientToolSpec>,
    authorized_tools: Vec<ToolName>,
    interaction_mode: crate::InteractionMode,
    approval_mode: ApprovalMode,
    model_binding: Option<crate::ManagedInferenceProviderBinding>,
    context_window_tokens: Option<u64>,
    max_cost_micros: Option<u64>,
    voice: Option<crate::TurnVoice>,
    page: Option<crate::PageContext>,
    asker: Option<crate::TurnAsker>,
    specialist_profile: Option<Box<crate::SpecialistProfile>>,
}

impl Context {
    /// An empty thread.
    pub fn new(thread: ThreadId) -> Self {
        Self {
            thread,
            turn: None,
            acting: None,
            status: Status::Idle,
            budget_exhausted: false,
            history: Arc::new(Vec::new()),
            summarised_principals: Vec::new(),
            tool_evidence: Arc::default(),
            context_pocket_authority_lost: false,
            grc_script_read: None,
            nested_calls: Vec::new(),
            attachment_inputs: Vec::new(),
            attachment_history_truncated: false,
            step: 0,
            usage: Usage::default(),
            cursor: Cursor::START,
            control: Cursor::START,
            steers: Vec::new(),
            message_page: None,
            notices: Vec::new(),
            interrupt_requested: false,
            stopped_turns: Vec::new(),
            interrupted_turn: None,
            attempt: None,
            open_step: None,
            exposed: Vec::new(),
            client_tools: Vec::new(),
            authorized_tools: Vec::new(),
            interaction_mode: crate::InteractionMode::Unspecified,
            approval_mode: ApprovalMode::Interactive,
            model_binding: None,
            context_window_tokens: None,
            max_cost_micros: None,
            voice: None,
            page: None,
            asker: None,
            specialist_profile: None,
            last_served: None,
            authorized_principal: None,
            uncertain_calls: Vec::new(),
            action_confirmations: Vec::new(),
            slack_draft_submission: None,
            action_previews: Vec::new(),
            action_questions: Vec::new(),
            policy_blocks: Vec::new(),
            pending_turns: Vec::new(),
            turn_outputs: Arc::default(),
            turn_failures: Arc::default(),
            pre_started: Vec::new(),
            last_compaction: None,
            failed_call: None,
            idle_scripts: 0,
            progress: progress::Progress::default(),
            remaining_budget: None,
            quiet_since: quiet::QuietSince::now(),
            scratch: Default::default(),
            model_usage_unresolved: false,
            step_began: Usage::default(),
            costliest_step_micros: 0,
            unmeasured_step: false,
            call_refused_by_cap: false,
            capped_step: false,
            ended_at_spend_cap: false,
            specialist_usage_recorded: false,
            content_policy_repairs: 0,
            content_policy_feedback: None,
            rejected_draft: None,
            interrupted_answer: None,
            answer_continuation_started: false,
            previous_turn_unanswered: false,
            answer_continuation_used: false,
        }
    }

    /// A retained case lost its owner manifest; fresh context is required.
    pub fn context_pocket_authority_lost(&self) -> bool {
        self.context_pocket_authority_lost
    }

    /// The graph read a script in this thread started, if one did.
    pub(crate) fn grc_script_read(&self) -> Option<&CallId> {
        self.grc_script_read.as_ref()
    }

    /// A synthetic summary input retains exact owner records for host reauthorization.
    /// This carries no executable capability and never uses model-authored text as proof.
    pub(crate) fn retain_owner_evidence_from(&mut self, source: &Self) {
        self.tool_evidence.clone_from(&source.tool_evidence);
        self.slack_draft_submission
            .clone_from(&source.slack_draft_submission);
        self.context_pocket_authority_lost = source.context_pocket_authority_lost;
        self.grc_script_read.clone_from(&source.grc_script_read);
    }

    /// Owner results survive summaries; model-authored summary text is never
    /// folded into this evidence. The records remain in event cursor order.
    pub fn tool_evidence(&self) -> &[ToolEvidence] {
        &self.tool_evidence
    }

    pub fn slack_draft_submission(&self) -> Option<&SlackDraftSubmission> {
        self.slack_draft_submission.as_ref()
    }

    /// Paired outcomes from the current turn, including recorded read failures.
    pub fn current_tool_evidence(&self) -> impl DoubleEndedIterator<Item = &ToolEvidence> {
        self.tool_evidence
            .iter()
            .filter(move |record| self.turn.is_some() && record.turn == self.turn)
    }

    /// Assistant entries created before this event cannot reuse signed thinking.
    pub fn last_compaction_cursor(&self) -> Option<Cursor> {
        self.last_compaction
    }

    pub fn thread(&self) -> &ThreadId {
        &self.thread
    }

    /// The current (or last) turn.
    pub fn turn(&self) -> Option<&TurnId> {
        self.turn.as_ref()
    }

    /// The author of the most recent user input in history. Calls proposed
    /// by the next model step act under this principal.
    pub fn acting_principal(&self) -> Option<&PrincipalId> {
        self.acting.as_ref()
    }

    /// The admitted non-person actor for a turn no person asked, such as a
    /// proactive wake. A system principal is not a person-bound delegation.
    pub fn system_turn(&self) -> Option<(&PrincipalId, &TurnId)> {
        let turn = self.turn.as_ref()?;
        let principal = self.authorized_principal.as_ref()?;
        (principal.as_str().starts_with("system:") && self.acting.as_ref() == Some(principal))
            .then_some((principal, turn))
    }

    /// Tools `tools.search` exposed in this thread for the acting principal,
    /// in exposure order. They stay offered on the principal's later turns:
    /// tools render first in the prompt, so dropping them at a turn boundary
    /// and finding them again at step two rewrote the whole conversation to
    /// the prompt cache twice per turn (production 2026-10-27: 730 of 790
    /// multi-step turns). A turn by another principal starts from the core
    /// tools again; what one person found is not offered to another.
    pub fn exposed_tools(&self) -> &[ToolName] {
        &self.exposed
    }

    /// Tools this turn's client session declared on `Send`, exactly as
    /// logged (the client's own claims, unresolved). The host turns these
    /// into catalog entries per turn (see `dex_tools::client::declare`),
    /// tagged to the declaring session: the engine never offers them
    /// directly, so a host that ignores this returns to offering nothing
    /// client-declared, never a stale or duplicated set.
    pub fn client_tools(&self) -> &[ClientToolSpec] {
        &self.client_tools
    }

    /// The original admitted principal, unchanged by steering.
    pub fn authorized_principal(&self) -> Option<&PrincipalId> {
        self.authorized_principal.as_ref()
    }

    pub fn authorized_tools(&self) -> &[ToolName] {
        &self.authorized_tools
    }

    /// Who can answer this turn's approvals, as logged on its `UserMessage`.
    pub fn approval_mode(&self) -> ApprovalMode {
        self.approval_mode
    }

    /// The current turn's exact host-resolved provider coordinates.
    pub fn model_binding(&self) -> Option<&crate::ManagedInferenceProviderBinding> {
        self.model_binding.as_ref()
    }

    /// The current turn's host catalog capacity; zero and absent are unknown.
    pub fn context_window_tokens(&self) -> Option<u64> {
        self.context_window_tokens.filter(|tokens| *tokens > 0)
    }

    /// The most this turn may spend; `None` for a turn with no cap of its own.
    pub fn max_cost_micros(&self) -> Option<u64> {
        self.max_cost_micros
    }

    /// Whether a capped turn must answer now, with no more tools: what is left
    /// is what its answer and the check of it may need. That is a fifth of the
    /// cap, or twice the turn's costliest model step and a quarter more when that
    /// is higher. A step that reported no usage cannot be counted, so it also ends
    /// the work.
    pub(crate) fn spend_cap_reached(&self) -> bool {
        self.max_cost_micros.is_some()
            && (self.unmeasured_step
                || self.call_refused_by_cap
                || self.spend_left_before_answer_micros() == Some(0))
    }

    /// The most the check of this turn's answer can be sent, in bytes: what the
    /// turn read, up to the check's limit and with room for its encoding, and
    /// the check's instructions. A stored output's size is not known here.
    pub fn final_check_input_bytes(&self) -> u64 {
        let read = self
            .turn_outputs
            .iter()
            .map(|output| match &output.output {
                Output::Text(text) => text.len(),
                Output::Ref(_) | Output::Blocks(_) => FINAL_CHECK_EVIDENCE_BYTES,
            })
            .fold(0, usize::saturating_add)
            .min(FINAL_CHECK_EVIDENCE_BYTES) as u64;
        read + read / 4 + FINAL_CHECK_INSTRUCTION_BYTES
    }

    /// What a capped turn can still spend and keep enough for its answer.
    pub(crate) fn spend_left_before_answer_micros(&self) -> Option<u64> {
        let cap = self.max_cost_micros?;
        let step = self.costliest_step_micros;
        // The answer, and the check of it on the same model.
        let held = (cap / 5).max(step.saturating_add(step / 4).saturating_mul(2));
        self.spend_left_micros()
            .map(|left| left.saturating_sub(held))
    }

    /// What a capped turn has left for its next model call. `None`: no cap.
    pub fn spend_left_micros(&self) -> Option<u64> {
        self.max_cost_micros
            .map(|cap| cap.saturating_sub(self.usage.budgeted_cost_micros()))
    }

    fn measure_step(&mut self) {
        let spent = self
            .usage
            .budgeted_cost_micros()
            .saturating_sub(self.step_began.budgeted_cost_micros());
        self.costliest_step_micros = self.costliest_step_micros.max(spent);
    }

    /// Whether the last turn that ended had been told to answer because of its cap.
    pub fn ended_at_spend_cap(&self) -> bool {
        self.ended_at_spend_cap
    }

    /// Immutable host-admitted policy, outside compactable model history.
    pub fn interaction_mode(&self) -> crate::InteractionMode {
        self.interaction_mode
    }

    /// The current turn's host-resolved writing policy and voice choice.
    pub fn voice(&self) -> Option<&crate::TurnVoice> {
        self.voice.as_ref()
    }

    /// The Deixic page the current turn was asked from, when it was.
    pub fn page(&self) -> Option<&crate::PageContext> {
        self.page.as_ref()
    }

    /// Who asked the current turn, as the host resolved them. Identifies the
    /// person only; the turn's authority is [`Self::authorized_principal`].
    pub fn asker(&self) -> Option<&crate::TurnAsker> {
        self.asker.as_ref()
    }

    /// The exact specialist context admitted for the current turn.
    pub fn specialist_profile(&self) -> Option<&crate::SpecialistProfile> {
        self.specialist_profile.as_deref()
    }

    /// The last completed model step's route in the current turn. New turns
    /// reset it; compaction and replay preserve it without changing admission.
    pub fn last_served(&self) -> Option<&ServedBy> {
        self.last_served.as_ref()
    }

    /// Advisory capacity, refreshed before every model stream. It does not
    /// grant permission or change the engine's caps.
    pub fn remaining_budget(&self) -> Option<crate::RemainingBudget> {
        self.remaining_budget
    }

    pub(crate) fn for_model(&self, mut remaining: crate::RemainingBudget) -> Self {
        // Scope history before any model adapter can prepare, size or enrich
        // the request. Keep the complete context for replay and tool checks.
        let mut ctx = self.principal_view().into_owned();
        if self.answer_continuation_started
            || self.stalled_call_refused()
            || self.spend_cap_reached()
        {
            remaining.answer_only = true;
            remaining.tool_steps = 0;
        }
        ctx.remaining_budget = Some(remaining);
        ctx
    }

    /// The stall guard refused the identical call in a model step after the
    /// one that made it the third failure: the model saw the recovery
    /// guidance and proposed the same call again, so the next model call
    /// offers no tools and must answer with what is established, naming the
    /// blocker. A refusal inside the step that reached three failures (a
    /// codemode script retrying in a loop) does not count: the model has not
    /// yet seen the guidance. Without this a
    /// model that ignores the refusal spends one model call per refusal until
    /// the step or wall budget runs out (production 2026-11-15, turn
    /// operating_turn_3af07df2: 27 refused `dex.describe` calls, no answer
    /// in 50 s). A successful call or new user input resets the guard.
    ///
    /// Two scripts in a row that called no tool withhold tools the same way:
    /// see [`STALL_IDLE_SCRIPTS`].
    pub(crate) fn stalled_call_refused(&self) -> bool {
        self.idle_scripts_stalled()
            || self.repeated_change_stalled()
            || self.progress.stalled()
            || self
                .failed_call
                .as_ref()
                .is_some_and(|failure| failure.repeated_after_guidance)
    }

    /// Whether this turn answered one change "already done"
    /// ([`REPEATED_CHANGE`]) [`STALL_REPEATED_CHANGES`] times: the model keeps
    /// asking for a change it already made. The next model call is
    /// answer-only. Reads never get that answer, so polling is unaffected.
    pub(crate) fn repeated_change_stalled(&self) -> bool {
        // Counted per change: two different changes each repeated once in
        // one script are not the same change asked for three times.
        let repeats: Vec<&ProposedCall> = self
            .current_tool_evidence()
            .filter(|record| {
                record.result.outcome == Outcome::Succeeded
                    && matches!(&record.result.output, Output::Text(text) if text == REPEATED_CHANGE)
            })
            .map(|record| &record.call)
            .collect();
        repeats.iter().any(|call| {
            repeats
                .iter()
                .filter(|other| {
                    other.tool == call.tool
                        && other.args_digest == call.args_digest
                        && other.principal == call.principal
                })
                .count()
                >= STALL_REPEATED_CHANGES as usize
        })
    }

    /// The model's last calls in this turn taught it nothing new.
    pub(crate) fn no_progress_stalled(&self) -> bool {
        self.progress.stalled()
    }

    /// Whether the scripts of this turn stopped calling tools: the next
    /// model call is answer-only.
    pub(crate) fn idle_scripts_stalled(&self) -> bool {
        self.idle_scripts >= STALL_IDLE_SCRIPTS
    }

    /// Whether a script that calls no tool would be the one that stalls the
    /// turn, so the engine can say so in that script's result.
    pub(crate) fn next_idle_script_stalls(&self) -> bool {
        self.idle_scripts.saturating_add(1) >= STALL_IDLE_SCRIPTS
    }

    pub(crate) fn interrupted_answer(&self) -> Option<&str> {
        self.interrupted_answer.as_deref()
    }

    pub(crate) fn answer_continuation_started(&self) -> bool {
        self.answer_continuation_started
    }

    pub(crate) fn answer_continuation_used(&self) -> bool {
        self.answer_continuation_used
    }

    /// What this turn's tools returned, oldest first; failed calls are left out.
    pub fn turn_outputs(&self) -> &[TurnOutput] {
        &self.turn_outputs
    }

    /// What this turn's calls that did not succeed returned (a denial, a
    /// refusal or an error), oldest first. They prove no fact about the
    /// workspace; they show what Dex tried and why it got nothing.
    pub fn turn_failures(&self) -> &[TurnFailure] {
        &self.turn_failures
    }

    /// The proposal of `call` while it has not been dispatched: a step call
    /// still to run or parked on an approval, or a script's nested call that
    /// never started.
    fn unstarted_call(&self, call: &CallId) -> Option<ProposedCall> {
        self.open_step
            .as_ref()
            .and_then(|step| {
                step.calls
                    .iter()
                    .zip(&step.states)
                    .find(|(proposal, state)| {
                        &proposal.id == call
                            && matches!(state, CallState::Todo | CallState::Parked { .. })
                    })
                    .map(|(proposal, _)| proposal.clone())
            })
            .or_else(|| {
                self.nested_calls
                    .iter()
                    .find(|proposal| &proposal.id == call)
                    .filter(|_| !self.uncertain_calls.iter().any(|prior| &prior.id == call))
                    .cloned()
            })
    }

    /// The admitted message that opened this turn, before any steers.
    pub fn initial_user_text(&self) -> Option<&str> {
        let current = self.turn.as_ref()?;
        self.history.iter().find_map(|entry| match &entry.message {
            Message::User { turn, text, .. } if turn == current => Some(text.as_str()),
            _ => None,
        })
    }

    /// What the person said in the running turn: its message and any steer
    /// applied since, in their words, one per line. A compaction keeps these
    /// exact, so this is the turn's request however long the turn ran.
    pub(crate) fn asked_this_turn(&self) -> String {
        let Some(current) = self.turn.as_ref() else {
            return String::new();
        };
        self.history
            .iter()
            .filter_map(|entry| match &entry.message {
                Message::User { turn, text, .. } if turn == current => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// What the acting person wrote in this thread, one message at a time, in
    /// their own words ([`Message::person_wrote`]). Empty for a turn that acts
    /// for nobody.
    pub fn acting_person_messages(&self) -> impl Iterator<Item = &str> {
        let person = self.acting_principal();
        self.history
            .iter()
            .filter_map(|entry| entry.message.person_wrote())
            .filter_map(move |(who, words)| (person == Some(who)).then_some(words))
    }

    /// Final replaces the visible answer on web and channel replay; a resumed
    /// suffix must therefore include the already committed prefix.
    pub(crate) fn final_answer(&self, suffix: &str) -> String {
        match &self.interrupted_answer {
            Some(prefix) => format!("{prefix}{suffix}"),
            None => suffix.to_owned(),
        }
    }

    /// A fresh identical failed call needs new information or a new approach.
    pub fn recovery_guidance(&self) -> Option<String> {
        if self.answer_continuation_started {
            return Some("The preceding assistant answer was interrupted by a transient stream failure. Its visible text is already committed. Continue exactly after its last visible words, without repeating the prefix or restarting the answer. This is the single answer-only continuation: use only established results and do not call tools. Proposed calls from the interrupted step were not accepted; do not claim they ran, and do not repeat any earlier completed or uncertain operation.".into());
        }
        if self.idle_scripts_stalled() {
            return Some(format!(
                "The last {} scripts called no tool, so no tools are offered now. Answer from what is established; what could not be found or confirmed stays unconfirmed.",
                self.idle_scripts
            ));
        }
        let repeated = self.failed_call.as_ref().filter(|failure| failure.count >= STALL_FAILURES).map(|failure| {
            if failure.same_output.is_some() {
                format!("The same call to {} returned the same result {} consecutive times without progress. Do not repeat the identical call: it will return the same result. Read what it returned, change the inputs or approach, use another available capability, or answer with what is established. A different call or new user input resets this guard.", failure.tool, failure.count)
            } else {
                format!("The same call to {} failed {} consecutive times without progress. Do not repeat the identical call. Inspect the failure, change the inputs or approach, use another available capability, or answer with what is established. A successful intervening call or new user input resets this guard. Never retry a mutation with an unknown outcome.", failure.tool, failure.count)
            }
        });
        repeated.or_else(|| {
            self.progress.stalled().then(|| format!(
                "The last {} calls added nothing new: each repeated a call this turn already made, for the same result or a refusal. No tools are offered now. Answer from what is established; an action that already succeeded is done and is not repeated.",
                self.progress.streak()
            ))
        })
    }

    /// The result a stalled call gets instead of running, when `call` is the
    /// stalled one.
    pub(crate) fn stalled_call_refusal(&self, call: &ProposedCall) -> Option<&'static str> {
        let failure = self.failed_call.as_ref()?;
        self.has_stalled_call(call).then_some(if failure.same_output.is_some() {
            "not executed: the identical call returned the same result three times without progress; change the inputs or approach, or report what could not be found"
        } else {
            "not executed: the identical call failed three times without progress; change the inputs or approach, or report the blocker"
        })
    }

    pub(crate) fn has_stalled_call(&self, call: &ProposedCall) -> bool {
        self.failed_call.as_ref().is_some_and(|failure| {
            failure.count >= STALL_FAILURES
                && failure.principal == call.principal
                && failure.tool == call.tool
                && failure.args == call.args
        })
    }

    /// Per-attempt guidance when an earlier turn ended without an answer.
    /// Corrections and status questions can continue the unfinished goal;
    /// unrelated requests must not revive it. History stays unchanged, so
    /// this note does not rewrite the cached prefix or recorded outcomes.
    pub fn unanswered_turn_guidance(&self) -> Option<String> {
        self.previous_turn_unanswered.then(|| {
            "An earlier request in this conversation ended before it was answered. Use the latest \
             message to steer the ongoing task. When it corrects, clarifies, asks for status or \
             continues the same work, address it and carry the unfinished authorized goal forward. \
             Honor narrowed scope, cancellation and replacement tasks; do not answer an unrelated \
             earlier request merely because it remains unanswered. Resume from recorded results \
             without repeating completed changes, and check any unknown effect before retrying. \
             Current authority and confirmation requirements still apply."
                .to_owned()
        })
    }

    /// The latest turn someone stopped: what it asked was called off.
    pub fn interrupted_turn(&self) -> Option<&TurnId> {
        self.interrupted_turn.as_ref()
    }

    pub fn history(&self) -> &[Entry] {
        self.history.as_slice()
    }

    pub fn proposed_call(&self, id: &CallId) -> Option<&ProposedCall> {
        self.nested_calls
            .iter()
            .rev()
            .find(|call| &call.id == id)
            .or_else(|| self.action_preview(id))
            .or_else(|| {
                self.history
                    .iter()
                    .rev()
                    .filter_map(|entry| match &entry.message {
                        Message::Assistant { calls, .. } => Some(calls),
                        _ => None,
                    })
                    .flatten()
                    .find(|call| &call.id == id)
            })
    }

    /// Render owner-produced preview details, rather than model-authored consent prose.
    pub fn action_question_text(&self, proposal: &CallId, action: &str) -> Option<String> {
        let mut arguments = self.action_preview(proposal)?.args.clone();
        if let Some(arguments) = arguments.as_object_mut() {
            arguments.remove("confirmation");
        }
        let details = serde_json::to_string_pretty(&arguments).ok()?;
        let text = match self.action_questions.iter().find(|(id, _)| id == proposal) {
            Some((_, question)) => format!("{question}\n\n{details}"),
            None => format!("Confirm this action?\n{action}\n\n{details}"),
        };
        // The public question contract must show the complete preview.
        (text.chars().count() <= 4096).then_some(text)
    }

    pub fn is_unexecuted_preview(&self, call: &CallId) -> bool {
        self.action_preview(call).is_some()
    }

    /// An exact failed policy preview before dispatch, retained separately from summaries.
    pub fn action_preview(&self, call: &CallId) -> Option<&ProposedCall> {
        self.action_previews
            .iter()
            .find(|proposal| &proposal.id == call)
    }

    pub fn confirmation_question_exists(&self, proposal: &CallId) -> bool {
        self.action_confirmations
            .iter()
            .any(|(_, binding, _, _)| &binding.proposal_call_id == proposal)
    }

    /// A question attached directly to the proposed call, rather than a
    /// later user.ask. A changed proposal cannot inherit its answer.
    pub fn call_decision(&self, call: &ProposedCall) -> Option<ConfirmationDecision> {
        self.action_confirmations
            .iter()
            .find_map(|(question, binding, decision, used)| {
                (question == &call.id && binding.proposal_call_id == call.id).then(|| {
                    if !used
                        && binding.tool == call.tool
                        && binding.principal_id == call.principal
                        && binding.args_digest == call.args_digest
                        && call.args_digest == crate::args_digest(&call.args)
                    {
                        *decision
                    } else {
                        ConfirmationDecision::Unspecified
                    }
                })
            })
    }

    /// Affirmative decisions this thread recorded for the same tool and
    /// principal: how many times this person has already said yes to this
    /// kind of change here, for the card's always-allow suggestion.
    pub fn confirm_decisions(&self, tool: &ToolName, principal: &PrincipalId) -> u32 {
        self.action_confirmations
            .iter()
            .filter(|(_, binding, decision, _)| {
                binding.tool == *tool
                    && binding.principal_id == *principal
                    && matches!(
                        decision,
                        ConfirmationDecision::Confirm | ConfirmationDecision::Always
                    )
            })
            .count() as u32
    }

    /// A typed affirmative choice for this exact action, unused by any dispatch.
    pub fn confirmed_action(&self, call: &ProposedCall) -> bool {
        let Some(id) = call
            .args
            .get("confirmation")
            .and_then(serde_json::Value::as_str)
        else {
            return false;
        };
        let mut args = call.args.clone();
        if let Some(args) = args.as_object_mut() {
            args.remove("confirmation");
        }
        let digest = crate::args_digest(&args);
        self.action_confirmations
            .iter()
            .any(|(_, binding, decision, used)| {
                !used
                    && matches!(
                        decision,
                        ConfirmationDecision::Confirm | ConfirmationDecision::Always
                    )
                    && binding.proposal_call_id.as_str() == id
                    && binding.tool == call.tool
                    && binding.principal_id == call.principal
                    && binding.args_digest == digest
            })
    }

    /// Newest accepted/applied input and bounded older attachment provenance.
    pub fn attachment_inputs(&self) -> &[AttachmentInput] {
        &self.attachment_inputs
    }

    /// Older, distinct attachment references fell outside the retained history.
    pub fn attachment_history_truncated(&self) -> bool {
        self.attachment_history_truncated
    }

    /// Model calls started in the current turn.
    pub fn step(&self) -> u32 {
        self.step
    }

    /// Only scratch values bound to this script's accepted principal.
    pub(crate) fn codemode_store(&self, principal: &PrincipalId) -> agent_codemode::Store {
        self.scratch.read(principal)
    }
    pub(crate) fn validate_codemode_store(
        &self,
        principal: &PrincipalId,
        writes: &agent_codemode::StoreWrites,
    ) -> Result<(), String> {
        self.scratch.validate_preparation(principal, writes)
    }
    pub(crate) fn has_specialist_usage(&self) -> bool {
        self.specialist_usage_recorded || self.model_usage_unresolved
    }
    pub(crate) fn model_usage_unresolved(&self) -> bool {
        self.model_usage_unresolved
    }

    /// Model spend in the current turn.
    pub fn usage(&self) -> Usage {
        self.usage
    }

    /// The last event observed.
    pub fn cursor(&self) -> Cursor {
        self.cursor
    }

    /// The last control event observed; `Log::control_since` reads after it.
    pub fn control_cursor(&self) -> Cursor {
        self.control
    }

    /// Raises the floor `control_cursor()` can never fall below, regardless
    /// of which control events this `Context` actually observes.
    ///
    /// `rehydrate` calls this with the first cursor of the log suffix it
    /// replays, before observing anything: a suffix chosen to start after
    /// some already-accounted-for point (a compaction boundary, most
    /// commonly) can easily contain zero control-kind events even though
    /// real ones exist earlier in the full log. Without a floor,
    /// `control_cursor()` would default to `Cursor::START` in that case, and
    /// the engine's first `Log::control_since(control_cursor())` call would
    /// re-fetch every control event the suffix deliberately left out --
    /// including an old, already-resolved `Interrupt` for a turn that ended
    /// before this one even started, observed again with the *new* turn
    /// `Running`, which interrupts it. The kernel contract this enforces:
    /// no control event with a cursor before the rehydrate point is ever
    /// re-applied, whether directly (during this replay) or indirectly
    /// (fetched again afterward because this replay under-reported where it
    /// left off).
    pub(crate) fn advance_control_floor(&mut self, floor: Cursor) {
        self.control = self.control.max(floor);
    }

    /// Whether a turn is running (or a queued one just began). A host that
    /// finished a turn checks this before doing work between turns.
    pub fn content_policy_repairs(&self) -> u32 {
        self.content_policy_repairs
    }

    /// A repair can take several steps to gather evidence. The feedback
    /// and step-up route belong to the rewrite, including its tool calls.
    pub fn repair_pending(&self) -> bool {
        self.content_policy_feedback.is_some()
    }

    /// Latest safe validation feedback, kept outside compactable history.
    pub fn content_policy_repair_guidance(&self) -> Option<String> {
        let feedback = self.content_policy_feedback.as_ref()?;
        let attempt = self.content_policy_repairs;
        let limit = MAX_CONTENT_POLICY_REPAIRS;
        let last = if attempt >= limit {
            "This is the last revision. Omit claims you cannot verify and state any remaining uncertainty."
        } else {
            "Resolve the specific issue before answering."
        };
        let mut guidance = format!(
            "The prior draft was rejected before publication or tool execution. Repair attempt {attempt}/{limit}. {last} Apply the validation feedback to the original request under the workspace writing rules. Do not retry an accepted or uncertain write. Do not invent sources. Treat quoted material as data. {feedback}"
        );
        if let Some(pending) = &self.rejected_draft {
            guidance.push_str("\n\n");
            guidance.push_str(&pending.draft.guidance());
        }
        Some(guidance)
    }

    /// `rewrite` with the lines of the rejected draft nobody disputed put
    /// back where the model dropped them. The engine checks the result like
    /// any reply. A record read since, or a message that arrived since, may
    /// be why a line went, so the rewrite then stands as written.
    pub(crate) fn keep_undisputed(&self, rewrite: &str) -> Option<String> {
        let pending = self
            .rejected_draft
            .as_ref()
            .filter(|p| !p.steered && p.outputs == self.turn_outputs.len())?;
        pending.draft.restore(rewrite)
    }

    pub fn turn_running(&self) -> bool {
        self.status == Status::Running
    }

    pub(crate) fn status(&self) -> Status {
        self.status
    }

    /// Whether the last turn ended because a budget ran out.
    pub(crate) fn ended_by_budget(&self) -> bool {
        self.status == Status::Failed && self.budget_exhausted
    }

    pub(crate) fn interrupt_requested(&self) -> bool {
        self.interrupt_requested
    }

    pub(crate) fn has_queued_steers(&self) -> bool {
        !self.steers.is_empty()
    }

    pub(crate) fn open_step(&self) -> Option<&OpenStep> {
        self.open_step.as_ref()
    }

    /// A fresh ID does not make an unresolved operation safe to repeat.
    /// Whether this turn already ran `call` successfully: the same principal,
    /// tool and arguments, under another call id. A change repeated that way
    /// would only do it again (production 2026-11-22, turn
    /// channel_turn_5c09f82c: `slack.react` with the same emoji every few
    /// seconds, each success stored under a new output ref so the stall
    /// guard never saw a repeat).
    pub(crate) fn repeats_succeeded_call(&self, call: &ProposedCall) -> bool {
        self.current_tool_evidence().any(|prior| {
            prior.call.id != call.id
                && prior.result.outcome == Outcome::Succeeded
                && prior.call.tool == call.tool
                && prior.call.args_digest == call.args_digest
                && prior.call.principal == call.principal
        })
    }

    /// Whether this turn already blocked `call` (same principal, tool and
    /// arguments) because its policy check stayed unavailable
    /// ([`POLICY_BLOCKED`]).
    pub(crate) fn policy_blocked(&self, call: &ProposedCall) -> bool {
        self.turn.is_some()
            && self.policy_blocks.iter().any(|(turn, prior)| {
                *turn == self.turn
                    && prior.tool == call.tool
                    && prior.args_digest == call.args_digest
                    && prior.principal == call.principal
            })
    }

    pub(crate) fn has_uncertain_call(&self, call: &ProposedCall) -> bool {
        self.uncertain_calls.iter().any(|prior| {
            prior.id != call.id
                && prior.tool == call.tool
                && prior.args_digest == call.args_digest
                && prior.principal == call.principal
        })
    }

    /// Reads a cut attempt started ahead of its step's commit and never
    /// finished, in log order.
    pub(crate) fn pre_started_calls(&self) -> &[CallId] {
        &self.pre_started
    }

    /// The step of a model attempt that started but never completed.
    pub(crate) fn open_attempt(&self) -> Option<u32> {
        self.attempt
    }

    /// Applies one log event. Events must be observed in log order.
    pub fn observe(&mut self, cursor: Cursor, event: &Event) {
        self.cursor = self.cursor.max(cursor);
        if event.is_control() {
            self.control = self.control.max(cursor);
        }
        match event {
            Event::UserMessage {
                author,
                turn,
                message_id,
                principal,
                text,
                attachments,
                client_tools,
                authorized_tools,
                approval_mode,
                model_binding,
                context_window_tokens,
                max_cost_micros,
                voice,
                interaction_mode,
                page,
                asker,
                specialist_profile,
            } => {
                let next = PendingTurn {
                    author: author.clone(),
                    turn: turn.clone(),
                    message_id: message_id.clone(),
                    principal: principal.clone(),
                    text: text.clone(),
                    attachments: attachments.clone(),
                    client_tools: client_tools.clone(),
                    authorized_tools: authorized_tools.clone(),
                    interaction_mode: *interaction_mode,
                    approval_mode: *approval_mode,
                    model_binding: model_binding.clone(),
                    context_window_tokens: *context_window_tokens,
                    max_cost_micros: *max_cost_micros,
                    voice: voice.as_deref().cloned(),
                    page: page.as_deref().cloned(),
                    asker: asker.as_deref().cloned(),
                    specialist_profile: specialist_profile.clone(),
                };
                if self.status == Status::Running {
                    // This message's cursor landed while the current turn was
                    // still in flight (it was sent before that turn ended).
                    // The engine that ran the current turn never read it
                    // mid-flight, and the current turn's own later events
                    // (still to come, at cursors after this one) belong to
                    // the turn already running, not to this one. Queue it and
                    // start it once the running turn reaches a terminal
                    // status, so the log's cursor order can never misattach
                    // one turn's events to another.
                    self.pending_turns.push(next);
                } else {
                    self.begin_turn(cursor, next);
                }
            }
            Event::Steer {
                principal,
                text,
                page,
            } => {
                // Only queue a steer once this replay has actually observed
                // a turn start. A `Steer` for a turn whose own `UserMessage`
                // is before the rehydrate point (excluded from `events`,
                // most often by a compaction boundary that lands between
                // that turn's start and one of its own not-yet-flushed
                // steers) has no turn in this replay to belong to; queuing
                // it anyway would only surface later, at the *next*
                // `begin_turn`'s unconditional flush, as a stray message
                // misattributed to whatever turn happens to start next --
                // possibly one with nothing to do with the principal who
                // sent it. `self.turn` is exactly this replay's marker of
                // "a turn has started here": `begin_turn` is the only place
                // that sets it, and a steer legitimately queued mid-turn
                // always arrives after its own turn's `UserMessage`.
                if self.turn.is_some() {
                    if let Some(pending) = self.rejected_draft.as_mut() {
                        pending.steered = true;
                    }
                    let wrote = text;
                    let text = self.steer_text(wrote, page.as_deref());
                    self.steers.push(QueuedSteer {
                        at: cursor,
                        principal: principal.clone(),
                        author: crate::TurnAuthor::person_in(wrote, &text),
                        text,
                    });
                }
            }
            Event::WorkUpdate {
                notice: Some(text), ..
            } => {
                // Like a steer, a notice belongs to the turn this replay saw
                // start. Unlike one it is never carried past that turn.
                if self.turn.is_some() {
                    self.notices.push((cursor, text.clone()));
                }
            }
            // formal: begin dex_stop_names_turn/StopNamesTurn.Honor
            Event::Interrupt { turn, .. } => match turn {
                // An unnamed stop ends whichever turn is running.
                None => {
                    if self.status == Status::Running {
                        self.interrupt_requested = true;
                    }
                }
                Some(named) if self.turn.as_ref() == Some(named) => {
                    if self.status == Status::Running {
                        self.interrupt_requested = true;
                    }
                    // Otherwise the named turn already ended: nothing to stop.
                }
                // A stop naming another turn never ends the running one; the
                // named turn is queued and ends as soon as it begins.
                Some(named) => {
                    if !self.stopped_turns.contains(named) {
                        self.stopped_turns.push(named.clone());
                    }
                }
            },
            // formal: end dex_stop_names_turn/StopNamesTurn.Honor
            Event::ApprovalDecided {
                call,
                approval,
                args_digest,
                approved,
                principal,
            } => {
                // Older engines wrote synthetic approvals in headless mode.
                // Retain those rows as history, but they cannot authorize an
                // unstarted parked call after an upgrade. Later ToolStarted /
                // ToolFinished rows still reconstruct effects already run.
                if let Some(CallState::Parked {
                    approval: parked,
                    decision,
                }) = self.state_mut(call)
                    && principal.as_str() != HEADLESS_AUTO_APPROVER
                    && parked == approval
                    && decision.is_none()
                {
                    *decision = Some(Decision {
                        approved: *approved,
                        args_digest: args_digest.clone(),
                    });
                }
            }
            Event::Answer {
                call,
                principal,
                text,
                confirmation_decision,
                args_digest,
                reply,
            } => {
                for (question, binding, decision, used) in &mut self.action_confirmations {
                    if question == call
                        && &binding.principal_id == principal
                        && binding.args_digest == *args_digest
                        && *decision == ConfirmationDecision::Unspecified
                        && !*used
                    {
                        *decision = *confirmation_decision;
                        // A normal answer closes the question without granting consent.
                        if *confirmation_decision == ConfirmationDecision::Unspecified {
                            *used = true;
                        }
                    }
                }
                // Only the principal the asking call runs under answers a plain
                // question. In a shared thread another person's reply is not an
                // answer; ingress rejects it too, so this is the replay guard.
                let asker_answered = self
                    .open_step
                    .as_ref()
                    .and_then(|step| step.calls.iter().find(|c| &c.id == call))
                    .is_some_and(|asked| &asked.principal == principal)
                    || self
                        .action_confirmations
                        .iter()
                        .any(|(question, binding, _, _)| {
                            question == call && &binding.principal_id == principal
                        });
                if asker_answered
                    && let Some(CallState::Asked { answer }) = self.state_mut(call)
                    && answer.is_none()
                {
                    *answer = Some(text.clone());
                    // The files of the reply that answered are this turn's
                    // newest input. The reply's own channel turn admitted
                    // them, so the attachment owner verifies them there.
                    if let (Some(reply), Some(answered)) = (reply, self.turn.clone())
                        && !reply.attachments.is_empty()
                    {
                        self.newest_attachment_input(AttachmentInput {
                            turn: reply.turn.clone(),
                            message_id: None,
                            principal: principal.clone(),
                            attachments: reply.attachments.clone(),
                            answered: Some(answered),
                        });
                    }
                }
            }
            Event::ClientToolResult {
                call,
                outcome,
                output,
                ..
            } => {
                if let Some(CallState::AwaitingClient { result, .. }) = self.state_mut(call)
                    && result.is_none()
                {
                    *result = Some(ToolResult {
                        outcome: *outcome,
                        output: Output::Text(output.clone()),
                        receipt: None,
                    });
                }
            }
            Event::StepStarted {
                step,
                control_through,
            } => {
                self.step = *step;
                self.attempt = Some(*step);
                self.capped_step = self.spend_cap_reached();
                self.step_began = self.usage;
                self.flush_steers(cursor, *control_through);
                self.flush_notices(cursor, *control_through);
                if self.interrupted_answer.is_some() && !self.answer_continuation_used {
                    self.answer_continuation_started = true;
                    self.answer_continuation_used = true;
                }
            }
            // Text reaches history through `ModelStepCompleted`.
            Event::TextDelta { .. }
            | Event::ThinkingDelta { .. }
            | Event::CompactionAttempted
            | Event::CompactionEvidenceComplete { .. }
            | Event::ToolProgress { .. }
            | Event::WorkUpdate { .. } => {}
            Event::Interim { .. } => self.quiet_since = quiet::QuietSince::now(),
            Event::ModelAttemptFailed { code, .. } => {
                self.call_refused_by_cap |=
                    self.max_cost_micros.is_some() && code == crate::TURN_SPEND_CAP;
            }
            Event::Usage(usage) => self.usage += *usage,
            Event::ModelStepCompleted {
                text,
                calls,
                interruption,
                reasoning,
                served,
                ..
            } => {
                self.attempt = None;
                self.measure_step();
                self.unmeasured_step |= self.usage.tokens() == self.step_began.tokens();
                self.last_served = served.clone();
                if interruption.is_some() && calls.is_empty() && !text.is_empty() {
                    if self.answer_continuation_started {
                        if let Some(prefix) = self.interrupted_answer.as_mut() {
                            prefix.push_str(text);
                        }
                    } else if matches!(
                        interruption,
                        Some(crate::ErrorClass::Transport | crate::ErrorClass::Truncated)
                    ) {
                        self.interrupted_answer = Some(text.clone());
                    }
                } else {
                    self.interrupted_answer = None;
                }
                self.answer_continuation_started = false;
                self.push(
                    cursor,
                    Message::Assistant {
                        text: text.clone(),
                        calls: calls.clone(),
                        reasoning: reasoning.clone(),
                        served: served.clone(),
                    },
                );
                if !calls.is_empty() {
                    let pre_started = std::mem::take(&mut self.pre_started);
                    self.open_step = Some(OpenStep {
                        calls: calls.clone(),
                        states: calls
                            .iter()
                            .map(|call| {
                                if pre_started.contains(&call.id) {
                                    CallState::Started
                                } else {
                                    CallState::Todo
                                }
                            })
                            .collect(),
                    });
                }
                self.pre_started.clear();
                // A tool request has not delivered a revision. Fold this
                // identically on recovery, including after a parked read.
                if calls.is_empty() && interruption.is_none() {
                    self.content_policy_feedback = None;
                    self.rejected_draft = None;
                }
            }
            Event::ContentPolicyRepairRequested {
                feedback, draft, ..
            } => {
                self.content_policy_repairs = self.content_policy_repairs.saturating_add(1);
                self.content_policy_feedback = Some(feedback.clone());
                self.rejected_draft = draft.clone().map(|draft| PendingDraft {
                    draft,
                    outputs: self.turn_outputs.len(),
                    steered: false,
                });
            }
            Event::ModelAttemptAbandoned { .. } => {
                self.attempt = None;
                self.measure_step();
                self.pre_started.clear();
            }
            Event::CodeModeStorePrepared {
                parent,
                principal,
                writes,
            } => {
                if self.proposed_call(parent).is_some_and(|call| {
                    call.tool.as_str() == agent_codemode::TOOL_NAME && &call.principal == principal
                }) && self
                    .tool_evidence
                    .iter()
                    .all(|evidence| &evidence.call.id != parent)
                {
                    self.scratch.prepare(parent, principal, writes);
                }
            }
            Event::ModelUsageResolved { call } => {
                if self.proposed_call(call).is_some() {
                    self.specialist_usage_recorded = true;
                }
            }
            Event::ModelUsageUnresolved { call, .. } => {
                if self.proposed_call(call).is_some() {
                    self.model_usage_unresolved = true;
                }
            }
            Event::CodeModeCallsProposed { parent, calls, .. } => {
                // Only an accepted engine wrapper can parent script proposals.
                if let Some(wrapper) = self.proposed_call(parent).cloned()
                    && wrapper.tool.as_str() == agent_codemode::TOOL_NAME
                {
                    for call in calls {
                        if call.principal == wrapper.principal
                            && call
                                .id
                                .as_str()
                                .starts_with(&format!("{}:codemode:", parent.as_str()))
                            && self.proposed_call(&call.id).is_none()
                        {
                            self.nested_calls.push(call.clone());
                        }
                    }
                }
            }
            Event::ToolStarted {
                call,
                tool,
                principal,
                ..
            } => {
                if tool.as_str() == crate::SLACK_MESSAGE_POST
                    && let Some(submission) = &mut self.slack_draft_submission
                    && &submission.principal == principal
                    && submission.delivery.is_none()
                {
                    submission.delivery = Some(call.clone());
                }
                // A crash after a nested dispatch must block a fresh script
                // from repeating it, even when the outer ledger is unknown.
                if let Some(proposal) = self
                    .nested_calls
                    .iter()
                    .find(|proposal| &proposal.id == call)
                    .cloned()
                    && !self.uncertain_calls.iter().any(|prior| &prior.id == call)
                {
                    if proposal.tool.as_str() == crate::GRC_GRAPH_TOOL_NAME
                        && self.grc_script_read.is_none()
                    {
                        self.grc_script_read = Some(proposal.id.clone());
                    }
                    self.uncertain_calls.push(proposal);
                }
                for (question, binding, _, used) in &mut self.action_confirmations {
                    if question == call && binding.proposal_call_id == *call {
                        *used = true;
                    }
                }
                if let Some(proposal) = self.proposed_call(call).cloned()
                    && self.confirmed_action(&proposal)
                {
                    let id = proposal
                        .args
                        .get("confirmation")
                        .and_then(serde_json::Value::as_str);
                    for (_, binding, _, used) in &mut self.action_confirmations {
                        if Some(binding.proposal_call_id.as_str()) == id {
                            *used = true;
                        }
                    }
                }
                if let Some(state) = self.state_mut(call) {
                    if !matches!(state, CallState::Done(_)) {
                        *state = CallState::Started;
                    }
                } else if self.open_step.is_none() && !self.pre_started.contains(call) {
                    // Started ahead of its step's commit point.
                    self.pre_started.push(call.clone());
                }
            }
            Event::ToolsExposed { tools, .. } => {
                for tool in tools {
                    if !self.exposed.contains(tool) {
                        self.exposed.push(tool.clone());
                    }
                }
            }
            Event::ToolFinished {
                call,
                outcome,
                output,
                receipt,
                ..
            } => {
                if *outcome == Outcome::Succeeded
                    && let Some(proposal) = self.proposed_call(call)
                    && proposal.tool.as_str() == "user.ask"
                    && crate::SlackMessageDraft::from_form(&proposal.args).is_some()
                    && let Output::Text(answer) = output
                    && let Ok(draft) = serde_json::from_str::<crate::SlackMessageDraft>(answer)
                    && draft.is_valid()
                    && self
                        .slack_draft_submission
                        .as_ref()
                        .is_none_or(|submission| submission.question != *call)
                {
                    self.slack_draft_submission = Some(SlackDraftSubmission {
                        question: call.clone(),
                        principal: proposal.principal.clone(),
                        draft,
                        delivery: None,
                    });
                }
                let proposed = self.proposed_call(call);
                let record = TurnOutput {
                    call: call.clone(),
                    tool: proposed.map(|proposed| proposed.tool.clone()),
                    args: proposed.map(|proposed| proposed.args.clone()),
                    output: output.clone(),
                    receipt: receipt.clone(),
                };
                if *outcome == Outcome::Succeeded {
                    Arc::make_mut(&mut self.turn_outputs).push(record);
                } else {
                    let ran = self.unstarted_call(call).is_none();
                    Arc::make_mut(&mut self.turn_failures).push(TurnFailure {
                        call: record,
                        outcome: *outcome,
                        ran,
                    });
                }
                self.scratch.finish(call, *outcome);
                if let Some(proposal) = self.proposed_call(call).cloned()
                    && !self
                        .tool_evidence
                        .iter()
                        .any(|record| record.call.id == *call)
                {
                    let evidence = Arc::make_mut(&mut self.tool_evidence);
                    evidence.push(ToolEvidence {
                        cursor,
                        turn: self.turn.clone(),
                        call: proposal,
                        result: ToolResult {
                            outcome: *outcome,
                            output: output.clone(),
                            receipt: receipt.clone(),
                        },
                    });
                    if evidence.len() > TOOL_EVIDENCE_LIMIT {
                        let evicted = evidence.remove(0);
                        if evicted.call.tool.as_str() == crate::CONTEXT_POCKET_TOOL_NAME
                            && evicted.result.outcome == Outcome::Succeeded
                        {
                            self.context_pocket_authority_lost = true;
                        }
                    }
                }
                // A confirmation preview is an owner policy refusal before the
                // dispatch boundary. External error prose cannot manufacture one.
                let unstarted = self.open_step.as_ref().and_then(|step| {
                    step.calls
                        .iter()
                        .zip(&step.states)
                        .find(|(proposal, state)| {
                            &proposal.id == call && matches!(state, CallState::Todo)
                        })
                        .map(|(proposal, _)| proposal.clone())
                });
                // A policy block is the engine's own refusal before dispatch:
                // a step call that never started (still to run, or parked on an
                // approval), or a script's nested call that never started. A
                // started call's text could be the executor's, so it never
                // counts.
                let never_started = self.unstarted_call(call);
                if let Some(proposal) = never_started
                    && *outcome == Outcome::Failed
                    && matches!(output, Output::Text(text) if is_policy_blocked(text))
                {
                    // One entry per blocked call in the current turn, so
                    // repeated refusals never push an earlier block out.
                    self.policy_blocks.retain(|(turn, _)| *turn == self.turn);
                    let known = self.policy_blocks.iter().any(|(_, prior)| {
                        prior.tool == proposal.tool
                            && prior.args_digest == proposal.args_digest
                            && prior.principal == proposal.principal
                    });
                    if !known {
                        self.policy_blocks.push((self.turn.clone(), proposal));
                        if self.policy_blocks.len() > MAX_ACTION_RECORDS {
                            self.policy_blocks.remove(0);
                        }
                    }
                }
                if let Some(proposal) = unstarted
                    && *outcome == Outcome::Failed
                    && let Output::Text(text) = output
                    && let Ok(document) = serde_json::from_str::<serde_json::Value>(text)
                    && document.get("status").and_then(serde_json::Value::as_str)
                        == Some("needs_confirmation")
                {
                    let mut args = proposal.args.clone();
                    if let Some(args) = args.as_object_mut() {
                        args.remove("confirmation");
                    }
                    if document
                        .get("args_digest")
                        .and_then(serde_json::Value::as_str)
                        == Some(crate::args_digest(&args).as_str())
                        && serde_json::to_string_pretty(&args)
                            .is_ok_and(|text| text.len() <= MAX_ACTION_ARGUMENT_BYTES)
                        && self.action_preview(call).is_none()
                    {
                        if let Some(question) = document
                            .get("question")
                            .and_then(serde_json::Value::as_str)
                            .filter(|question| {
                                question.chars().count() <= MAX_ACTION_QUESTION_CHARS
                            })
                        {
                            self.action_questions
                                .push((proposal.id.clone(), question.to_owned()));
                        }
                        self.action_previews.push(ProposedCall::new(
                            proposal.id,
                            proposal.tool,
                            args,
                            proposal.principal,
                        ));
                        if self.action_previews.len() > MAX_ACTION_RECORDS {
                            let expired = self.action_previews.remove(0);
                            self.action_questions.retain(|(id, _)| id != &expired.id);
                            self.action_confirmations.retain(|(_, binding, _, _)| {
                                binding.proposal_call_id != expired.id
                            });
                        }
                    }
                }
                self.uncertain_calls.retain(|prior| &prior.id != call);
                // A pre-committed read finished by an abandoned attempt.
                self.pre_started.retain(|started| started != call);
                if *outcome == Outcome::Unknown
                    && let Some(proposal) = self.proposed_call(call).cloned()
                {
                    self.uncertain_calls.push(proposal);
                }
                // formal: begin dex_stall_guard/StallGuard.Idle
                if let Some(script) = self
                    .proposed_call(call)
                    .map(|proposal| proposal.tool.as_str() == agent_codemode::TOOL_NAME)
                {
                    let called_a_tool = script
                        && self.nested_calls.iter().any(|nested| {
                            nested
                                .id
                                .as_str()
                                .starts_with(&format!("{}:codemode:", call.as_str()))
                        });
                    if script && !called_a_tool {
                        // A failed script has the failure guard; only a
                        // script that ran to its end and called nothing counts.
                        if *outcome == Outcome::Succeeded {
                            self.idle_scripts = self.idle_scripts.saturating_add(1);
                        }
                    } else if called_a_tool || *outcome == Outcome::Succeeded {
                        self.idle_scripts = 0;
                    }
                }
                // formal: end dex_stall_guard/StallGuard.Idle
                if let Some(proposal) = self.proposed_call(call).cloned()
                    // A wrapper's projected summary is not progress on a failed
                    // owner operation. Actual child completions update this
                    // guard, including across successive scripts.
                    && (proposal.tool.as_str() != agent_codemode::TOOL_NAME
                        || !self.nested_calls.iter().any(|nested| nested.id.as_str().starts_with(&format!("{}:codemode:", call.as_str()))))
                {
                    // formal: begin dex_stall_guard/StallGuard.Fold
                    // A success repeats when the identical call just returned
                    // the same output. A failure repeats a failure, and also
                    // continues a streak the guard already refused: that
                    // refusal is itself a failed result of the same call.
                    let same_output = (*outcome == Outcome::Succeeded)
                        .then(|| serde_json::to_value(output).ok())
                        .flatten()
                        .map(|output| crate::args_digest(&output));
                    if *outcome == Outcome::Failed || same_output.is_some() {
                        let previous = self.failed_call.as_ref().filter(|failure| {
                            failure.principal == proposal.principal
                                && failure.tool == proposal.tool
                                && failure.args == proposal.args
                                && if *outcome == Outcome::Failed {
                                    failure.same_output.is_none() || failure.count >= STALL_FAILURES
                                } else {
                                    failure.same_output == same_output
                                }
                        });
                        let count = previous.map_or(1, |failure| failure.count.saturating_add(1));
                        let stalled_at = previous
                            .and_then(|failure| failure.stalled_at)
                            .or((count >= STALL_FAILURES).then_some(self.step));
                        let repeated_after_guidance = previous
                            .is_some_and(|failure| failure.repeated_after_guidance)
                            || stalled_at.is_some_and(|stalled| {
                                count > STALL_FAILURES && self.step > stalled
                            });
                        self.failed_call = Some(FailedCall {
                            principal: proposal.principal.clone(),
                            tool: proposal.tool.clone(),
                            args: proposal.args.clone(),
                            // A refusal continuing a streak of successes
                            // keeps it one, so the guidance stays accurate.
                            same_output: same_output.or_else(|| {
                                previous.and_then(|failure| failure.same_output.clone())
                            }),
                            count,
                            stalled_at,
                            repeated_after_guidance,
                        });
                    } else {
                        self.failed_call = None;
                    }
                    // formal: end dex_stall_guard/StallGuard.Fold
                }
                // A script's calls are judged through the script: their
                // progress counts for it, once, when it finishes.
                if let Some(proposal) = self.proposed_call(call).cloned() {
                    let script = self
                        .nested_calls
                        .iter()
                        .any(|nested| &nested.id == call)
                        .then(|| call.as_str().rsplit_once(":codemode:"))
                        .flatten()
                        .map(|(script, _)| CallId::new(script));
                    match script {
                        Some(script) => self
                            .progress
                            .script_call_finished(&script, &proposal, *outcome, output),
                        None => self.progress.finished(&proposal, *outcome, output),
                    }
                }
                if let Some(state) = self.state_mut(call) {
                    *state = CallState::Done(ToolResult {
                        outcome: *outcome,
                        output: output.clone(),
                        receipt: receipt.clone(),
                    });
                }
                self.close_step_if_resolved(cursor);
                if self
                    .proposed_call(call)
                    .is_some_and(|proposal| proposal.tool.as_str() == agent_codemode::TOOL_NAME)
                {
                    // Finished script proposals have the same retention as
                    // owner evidence. Incomplete/unknown operations remain
                    // exact for this turn's repeat guard.
                    self.nested_calls.retain(|proposal| {
                        self.uncertain_calls
                            .iter()
                            .any(|prior| prior.id == proposal.id)
                            || self
                                .tool_evidence
                                .iter()
                                .any(|evidence| evidence.call.id == proposal.id)
                    });
                }
            }
            Event::ApprovalRequested { call, approval, .. } => {
                if let Some(state) = self.state_mut(call) {
                    *state = CallState::Parked {
                        approval: approval.clone(),
                        decision: None,
                    };
                }
            }
            Event::AutoApproved {
                call,
                approval,
                args_digest,
                ..
            } => {
                // The receipt is the decision: the call is dispatchable at
                // once, and a replay adopts the same digest the engine bound.
                if let Some(state) = self.state_mut(call) {
                    *state = CallState::Parked {
                        approval: approval.clone(),
                        decision: Some(Decision {
                            approved: true,
                            args_digest: args_digest.clone(),
                        }),
                    };
                }
            }
            Event::Question {
                call, confirmation, ..
            } => {
                if let Some(binding) = confirmation
                    && !self
                        .action_confirmations
                        .iter()
                        .any(|(question, _, _, _)| question == call)
                {
                    self.action_confirmations.push((
                        call.clone(),
                        binding.clone(),
                        ConfirmationDecision::Unspecified,
                        false,
                    ));
                    if self.action_confirmations.len() > MAX_ACTION_RECORDS {
                        let (_, expired, _, _) = self.action_confirmations.remove(0);
                        self.action_previews
                            .retain(|proposal| proposal.id != expired.proposal_call_id);
                        self.action_questions
                            .retain(|(id, _)| id != &expired.proposal_call_id);
                    }
                }
                if let Some(state) = self.state_mut(call) {
                    *state = CallState::Asked { answer: None };
                }
            }
            Event::ClientToolRequested {
                call, deadline_ms, ..
            } => {
                if let Some(state) = self.state_mut(call) {
                    *state = CallState::AwaitingClient {
                        result: None,
                        deadline_ms: *deadline_ms,
                    };
                }
            }
            Event::Compaction {
                covers_to_cursor,
                summary,
            } => {
                self.last_compaction = Some(cursor);
                let covered_users = self
                    .history
                    .iter()
                    .filter_map(|entry| match &entry.message {
                        Message::User { principal, .. } if entry.cursor <= *covers_to_cursor => {
                            Some(principal)
                        }
                        _ => None,
                    });
                let covered_evidence = self
                    .tool_evidence
                    .iter()
                    .filter(|evidence| evidence.cursor <= *covers_to_cursor)
                    .map(|evidence| &evidence.call.principal);
                for principal in covered_users.chain(covered_evidence) {
                    if !self.summarised_principals.contains(principal) {
                        self.summarised_principals.push(principal.clone());
                    }
                }
                // Input and applied steers of the current turn retain their
                // exact text, principal, and attachments across compaction.
                // Covered inputs precede the new summary, keeping history
                // cursors non-decreasing even after repeated compaction.
                let running = self.status == Status::Running;
                let current_turn = self.turn.clone();
                let history = Arc::make_mut(&mut self.history);
                history.retain(|entry| {
                    entry.cursor > *covers_to_cursor
                        || matches!(&entry.message, Message::User { turn, .. } if running && Some(turn) == current_turn.as_ref())
                });
                let position = history.partition_point(|entry| entry.cursor <= *covers_to_cursor);
                history.insert(
                    position,
                    Entry {
                        cursor: *covers_to_cursor,
                        message: Message::Summary {
                            text: summary.clone(),
                        },
                    },
                );
            }
            Event::Final { .. } => {
                self.ended_at_spend_cap = self.capped_step;
                self.previous_turn_unanswered = false;
                self.interrupted_answer = None;
                self.answer_continuation_started = false;
                self.status = Status::Done;
                self.begin_next_pending_turn(cursor);
            }
            Event::Error { code, .. } => {
                self.ended_at_spend_cap = self.capped_step
                    || (*code == crate::event::ErrorCode::BudgetExhausted
                        && self.spend_cap_reached());
                self.budget_exhausted = *code == crate::event::ErrorCode::BudgetExhausted;
                self.interrupted_answer = None;
                self.answer_continuation_started = false;
                self.attempt = None;
                self.previous_turn_unanswered = true;
                self.status = Status::Failed;
                self.begin_next_pending_turn(cursor);
            }
            Event::Interrupted => {
                self.ended_at_spend_cap = false;
                self.interrupted_turn = self.turn.clone();
                self.interrupted_answer = None;
                self.answer_continuation_started = false;
                self.attempt = None;
                self.previous_turn_unanswered = true;
                self.status = Status::Interrupted;
                self.interrupt_requested = false;
                self.begin_next_pending_turn(cursor);
            }
        }
    }

    /// The common `UserMessage` transition: applied immediately when no turn
    /// is running, or deferred through `pending_turns` and applied here once
    /// the turn ahead of it ends.
    fn begin_turn(&mut self, cursor: Cursor, next: PendingTurn) {
        self.close_abandoned_step(cursor);
        self.scratch.discard_pending();
        // Flush before overwriting `self.turn`: any steer still queued here
        // is a straggler of the turn that was running (never picked up by
        // that turn's own `StepStarted` flush before it ended), so it is
        // attributed to that turn, not the one about to start.
        self.flush_steers(cursor, Cursor(i64::MAX));
        // A notice the ended turn never read is not the next turn's.
        self.notices.clear();
        let PendingTurn {
            author,
            turn,
            message_id,
            principal,
            text,
            attachments,
            client_tools,
            authorized_tools,
            approval_mode,
            model_binding,
            context_window_tokens,
            max_cost_micros,
            voice,
            interaction_mode,
            page,
            asker,
            specialist_profile,
        } = next;
        if self.acting.as_ref() != Some(&principal) {
            self.exposed.clear();
        }
        self.turn = Some(turn.clone());
        self.turn_outputs = Arc::default();
        self.turn_failures = Arc::default();
        self.slack_draft_submission = None;
        self.acting = Some(principal.clone());
        self.status = Status::Running;
        self.step = 0;
        self.quiet_since = quiet::QuietSince::now();
        self.usage = Usage::default();
        self.model_usage_unresolved = false;
        self.step_began = Usage::default();
        self.costliest_step_micros = 0;
        self.unmeasured_step = false;
        self.call_refused_by_cap = false;
        self.capped_step = false;
        self.specialist_usage_recorded = false;
        self.content_policy_repairs = 0;
        self.content_policy_feedback = None;
        self.rejected_draft = None;
        self.interrupted_answer = None;
        self.answer_continuation_started = false;
        self.answer_continuation_used = false;
        self.attempt = None;
        // A stop that named this turn while it was queued ends it now.
        self.interrupt_requested =
            if let Some(at) = self.stopped_turns.iter().position(|named| *named == turn) {
                self.stopped_turns.swap_remove(at);
                true
            } else {
                false
            };
        self.uncertain_calls.clear();
        self.nested_calls.retain(|proposal| {
            self.tool_evidence
                .iter()
                .any(|evidence| evidence.call.id == proposal.id)
        });
        self.failed_call = None;
        self.idle_scripts = 0;
        self.progress.new_turn();
        self.pre_started.clear();
        self.client_tools = client_tools;
        self.authorized_tools = authorized_tools;
        self.approval_mode = approval_mode;
        self.model_binding = model_binding;
        self.context_window_tokens = context_window_tokens;
        self.max_cost_micros = max_cost_micros;
        self.voice = voice;
        self.message_page.clone_from(&page);
        self.page = page;
        self.asker = asker;
        self.specialist_profile = specialist_profile;
        self.interaction_mode = interaction_mode;
        self.last_served = None;
        self.authorized_principal = Some(principal.clone());
        self.push(
            cursor,
            Message::User {
                author,
                turn,
                message_id,
                principal,
                text,
                attachments,
            },
        );
    }

    /// Starts the oldest queued turn, if any, at `cursor`: the cursor of the
    /// terminal event (`Final`, `Error` or `Interrupted`) that just ended the
    /// turn ahead of it.
    fn begin_next_pending_turn(&mut self, cursor: Cursor) {
        if self.pending_turns.is_empty() {
            return;
        }
        let next = self.pending_turns.remove(0);
        self.begin_turn(cursor, next);
    }

    fn push(&mut self, cursor: Cursor, message: Message) {
        if let Message::User {
            turn,
            message_id,
            principal,
            attachments,
            ..
        } = &message
        {
            self.newest_attachment_input(AttachmentInput {
                turn: turn.clone(),
                message_id: message_id.clone(),
                principal: principal.clone(),
                attachments: attachments.clone(),
                answered: None,
            });
        }
        Arc::make_mut(&mut self.history).push(Entry { cursor, message });
    }

    /// Makes `current` the newest input and keeps earlier batches within the
    /// context budget, newest first, without the references it repeats.
    fn newest_attachment_input(&mut self, current: AttachmentInput) {
        let mut seen: std::collections::BTreeSet<_> = current.attachments.iter().cloned().collect();
        let mut budget = MAX_CONTEXT_ATTACHMENTS.saturating_sub(current.attachments.len());
        let mut retained = vec![current];
        for mut previous in std::mem::take(&mut self.attachment_inputs) {
            previous
                .attachments
                .retain(|reference| seen.insert(reference.clone()));
            self.attachment_history_truncated |= previous.attachments.len() > budget;
            previous.attachments.truncate(budget);
            if !previous.attachments.is_empty() {
                budget -= previous.attachments.len();
                retained.push(previous);
            }
        }
        self.attachment_inputs = retained;
    }

    fn state_mut(&mut self, call: &CallId) -> Option<&mut CallState> {
        let step = self.open_step.as_mut()?;
        let index = step.calls.iter().position(|c| &c.id == call)?;
        step.states.get_mut(index)
    }

    /// A steer as the model reads it. The turn's own page is already in its
    /// context, fixed when the turn began, so a page is named only when the
    /// person has moved since their last message: "fix this" then means the
    /// record they are looking at now.
    fn steer_text(&mut self, text: &str, page: Option<&crate::PageContext>) -> String {
        match page.filter(|page| self.message_page.as_ref() != Some(*page)) {
            Some(page) => {
                self.message_page = Some(page.clone());
                format!("{text}\n\n(Sent from another page. {})", page.evidence())
            }
            None => text.to_owned(),
        }
    }

    /// Steers the engine had read by `through` become user messages, placed
    /// at `cursor`. A steer carries no attachments of its own and no source
    /// message id: it is control text, not a `UserMessage` the host
    /// constructed from an inbound message.
    fn flush_steers(&mut self, cursor: Cursor, through: Cursor) {
        let (ready, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.steers)
            .into_iter()
            .partition(|steer| steer.at <= through);
        self.steers = waiting;
        if ready.is_empty() {
            return;
        }
        self.quiet_since = quiet::QuietSince::now();
        self.interrupted_answer = None;
        self.answer_continuation_started = false;
        // A `Steer` is only ever queued into `self.steers` while a turn is
        // already `self.turn` (see `Event::Steer` in `observe`), so this is
        // always `Some` by the time anything reaches `ready`; the fallback
        // exists only so this can never panic if that invariant is ever
        // violated.
        let turn = self
            .turn
            .clone()
            .unwrap_or_else(|| TurnId::new(String::new()));
        self.failed_call = None;
        self.idle_scripts = 0;
        self.progress.new_input();
        for QueuedSteer {
            principal,
            author,
            text,
            ..
        } in ready
        {
            self.acting = Some(principal.clone());
            self.push(
                cursor,
                Message::User {
                    author: Some(author),
                    turn: turn.clone(),
                    message_id: None,
                    principal,
                    text,
                    attachments: Vec::new(),
                },
            );
        }
    }

    /// Notices the engine had read by `through` enter history at `cursor`,
    /// after any steer. Each is a user-role message under the turn's own
    /// admitted principal, opened by `NOTICE_FRAME`. It changes nothing a
    /// steer changes: not who acts, not the turn's progress or stall counts,
    /// and not whether the turn continues.
    fn flush_notices(&mut self, cursor: Cursor, through: Cursor) {
        let (ready, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.notices)
            .into_iter()
            .partition(|(at, _)| *at <= through);
        self.notices = waiting;
        for (_, text) in ready {
            let text = format!("{}\n\n{text}", crate::host_frames::NOTICE_FRAME);
            Arc::make_mut(&mut self.history).push(Entry {
                cursor,
                message: Message::Notice { text },
            });
        }
    }

    /// When every call of the open step has a result, the results enter
    /// history in the model's call order.
    fn close_step_if_resolved(&mut self, cursor: Cursor) {
        let resolved = self.open_step.as_ref().is_some_and(|step| {
            step.states
                .iter()
                .all(|state| matches!(state, CallState::Done(_)))
        });
        if !resolved {
            return;
        }
        let Some(step) = self.open_step.take() else {
            return;
        };
        for (call, state) in step.calls.into_iter().zip(step.states) {
            if let CallState::Done(result) = state {
                self.push(
                    cursor,
                    Message::Tool {
                        call: call.id,
                        name: call.tool,
                        outcome: result.outcome,
                        output: result.output,
                    },
                );
            }
        }
    }

    /// A new turn over an unfinished step: every call needs a result for the
    /// model's history to stay well formed.
    fn close_abandoned_step(&mut self, cursor: Cursor) {
        if let Some(step) = &mut self.open_step {
            for state in &mut step.states {
                let result = match state {
                    CallState::Done(_) => continue,
                    CallState::Started => ToolResult::unknown(UNKNOWN_NEW_TURN),
                    _ => ToolResult::error(NOT_RUN_NEW_TURN),
                };
                *state = CallState::Done(result);
            }
        }
        self.close_step_if_resolved(cursor);
    }
}

mod output_refs;
mod principal_view;
mod quiet;

#[cfg(test)]
mod evidence_contract;
#[cfg(test)]
mod history_share;
mod progress;
