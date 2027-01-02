//! `dex-loop`: the one Dex agent loop, shared by every surface.
//!
//! The loop appends the user's message, streams the model, commits the
//! proposed tool calls to the log, dispatches them (allowed read-only calls
//! in one parallel wave, mutations one at a time through the effect ledger,
//! all in the model's order), appends the results, and repeats until the
//! model answers without tool calls. Every step is an event in the thread's
//! log; the log is the only state.
//!
//! The crate holds no I/O. The host supplies the ports:
//! [`Log`], `Model`, `Tools`, [`Effects`], [`Sanitizer`], and optionally
//! a `Compactor`. It never spawns tasks; parallel tool calls are polled
//! concurrently inside [`Engine::run`].
//!
//! ```text
//! host: append UserMessage
//! ctx = rehydrate(thread, log)          // same code path warm or after a crash
//! engine.run(&mut ctx, &cancel) -> Exit // Done | Parked | Asked | Interrupted | Failed
//! host: on approve/answer, append the decision and call run again
//! ```

#[cfg(test)]
extern crate self as dex_loop;

/// The fakes `tests/support` defines, compiled once for every unit-test
/// module that drives the engine (one `#[path]` include per crate; two trip
/// clippy's `duplicate_mod`).
#[cfg(test)]
#[allow(dead_code)]
#[path = "../tests/support/mod.rs"]
mod test_support;

#[path = "contracts/action_request.rs"]
mod action_request;
#[path = "execution/arguments.rs"]
pub mod arguments;
#[path = "context/asker.rs"]
mod asker;
#[path = "execution/budget/mod.rs"]
mod budget;
#[path = "safety/chat_style.rs"]
pub mod chat_style;
#[path = "execution/codemode_output.rs"]
mod codemode_output;
#[path = "execution/codemode_state.rs"]
mod codemode_state;
#[path = "context/compaction.rs"]
mod compaction;
#[path = "safety/content_policy.rs"]
mod content_policy;
#[path = "context/mod.rs"]
mod context;
#[path = "execution/engine/mod.rs"]
mod engine;
#[path = "contracts/event.rs"]
mod event;
#[path = "contracts/flow.rs"]
mod flow;
// Field names and machine timestamps in text a person reads, and their
// plain-words rewrite.
#[path = "context/host_frames.rs"]
pub mod host_frames;
#[path = "safety/human_text.rs"]
pub mod human_text;
#[path = "context/page.rs"]
mod page;
#[path = "contracts/ports.rs"]
mod ports;
#[path = "context/recap.rs"]
mod recap;
#[path = "context/rehydrate.rs"]
mod rehydrate;
#[path = "contracts/rejected_draft.rs"]
mod rejected_draft;
#[path = "execution/review_spend.rs"]
mod review_spend;
#[path = "safety/sanitize.rs"]
mod sanitize;
#[path = "context/summary.rs"]
mod summary;
#[path = "context/turn_author.rs"]
mod turn_author;
#[path = "contracts/voice.rs"]
mod voice;
// Dex's voice standard as mechanical checks: what every surface holds a
// message Dex writes to before a person reads it.
#[path = "safety/voice_check.rs"]
pub mod voice_check;

#[cfg(feature = "testing")]
pub mod testing;

pub use action_request::{ActionRequest, ActionReversal, ActionSurface};
pub use asker::{AskerChannel, AskerFact, TurnAsker};
pub use budget::{Budget, BudgetAxis, RemainingBudget};
pub use compaction::{
    Compaction, CompactionPlan, Compactor, DEFAULT_OUTPUT_TOKENS, NoCompaction, Summarize, Summary,
    Threshold, context_input_byte_limit,
};
pub use content_policy::{
    AuthoredContent, AuthoredField, AuthoredFieldKind, ContentPolicyEvaluation, ContentPolicyScope,
    ContentPolicyViolation, evaluate_content_policy,
};
pub use context::{
    AttachmentInput, Context, Entry, MAX_CONTEXT_ATTACHMENTS, Message, POLICY_BLOCKED,
    SlackDraftSubmission, TOOL_EVIDENCE_LIMIT, ToolEvidence, TurnFailure, TurnOutput,
    is_policy_blocked,
};
pub use engine::{
    ACT, ANSWER_UNSUPPORTED_LINE, APPROVER_DECLINED, CODEMODE, CUT_OFF_NOTICE,
    DEFAULT_TOOL_CALL_DEADLINE, Engine, Exit, FinalCheck, FinalReply, IDLE_SCRIPTS_NOTICE,
    RUN_REFERENCE, Reflection, TOOLS_CALL, TOOLS_SEARCH, TurnPhase, act_argument_refusal,
    plan_digest, rejection_code, run_reference, validate_args,
};
pub use event::{
    AUTO_APPROVER, ActionConfirmation, AnswerClaim, AnswerReply, ApprovalId, ApprovalMode,
    ArtifactRef, AttemptNext, CONNECT_POSTHOG_TOOL, CallId, ClaimSource, ClientToolSpec,
    ConfirmationDecision, Cursor, ErrorClass, ErrorCode, Event, FinishReason,
    GatewayAttemptFailure, GatewayDependency, GatewayRetryDisposition, HEADLESS_AUTO_APPROVER,
    InteractionMode, MessageId, Outcome, Output, OutputRef, POSTHOG_SETUP_COMPLETE, PrincipalId,
    ProposedCall, ProviderReasoning, QuestionPurpose, ReceiptId, RichAction, RichBlocks,
    SLACK_MESSAGE_POST, ServedBy, SlackMessageDraft, SpecialistConnection, SpecialistProfile,
    StepTiming, ThreadContextProfile, ThreadId, ToolName, ToolResult, TurnId, Usage, args_digest,
};
pub use event::{
    COMPACTION_EVIDENCE_VERSION, POSTHOG_PAGEVIEWS_TOOL, POSTHOG_RESULT_PREFIX,
    PosthogPageviewQuestion, action_answer_event_id, posthog_query_event_id,
    posthog_setup_event_id,
};
pub use flow::{FlowFields, ModelFlow};
pub use managed_inference_contract::ManagedInferenceProviderBinding;
pub use page::{
    PageAdmission, PageCollection, PageContext, PageFilter, PageRead, PageRecord, is_record_id,
};
pub use ports::{
    ActOperation, Claim, Effects, ExecutorKind, FINAL_CHECK_EVIDENCE_BYTES,
    FINAL_CHECK_OUTPUT_TOKENS, Fenced, GovernanceClass, Log, Model, ModelChunk, ModelError,
    RequestSize, TURN_SPEND_CAP, ToolSpec, ToolWrapper, Tools, Verdict, WrapperRoute,
    model_tool_name,
};
pub use posthog_read_contract::ReadFailure as PosthogReadFailure;
pub use recap::{RECAP_HISTORY_BYTES, RECAP_REPLY_BYTES, recap_after_turn};
pub use rehydrate::rehydrate;
pub use rejected_draft::RejectedDraft;
pub use review_spend::{ReviewHold, ReviewSpend};
pub use sanitize::{DeltaFilter, Lexicon, LexiconFilter, Sanitizer};
pub use summary::ModelSummarizer;
pub use tokio_util::sync::CancellationToken;
pub use turn_author::{AskedIn, TurnAuthor};
pub use voice::{
    HeadingCase, ToneAdjustment, TurnBrandVoice, TurnContentPolicy, TurnVoice, TurnVoiceChoice,
    WritingRules,
};

pub use agent_codemode::{CodeLibrary, ModelBinding, ModelOperation, OutputBlock};
pub use codemode_output::validate_codemode_blocks;

#[path = "context/grc_context.rs"]
mod grc_context;
pub use grc_context::{GRC_CONTEXT_BYTES, GRC_GRAPH_TOOL_NAME, GrcGraphArguments};

#[path = "context/context_pocket.rs"]
mod context_pocket;
pub use context_pocket::{
    CONTEXT_POCKET_BYTES, CONTEXT_POCKET_RESULT_BYTES, CONTEXT_POCKET_TOOL_NAME,
};
