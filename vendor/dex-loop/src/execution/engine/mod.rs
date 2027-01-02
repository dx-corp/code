//! The loop.
//!
//! Per step: `StepStarted` → model stream (text to the log as it arrives) →
//! `ModelStepCompleted` (the commit point: every proposed call, with full
//! arguments) → per call, in order: policy → (auto-approval receipt) →
//! `ToolStarted` → effect → `ToolFinished`. The turn ends when a step
//! proposes no calls. An owner can ask about a specific call. A `NeedsApproval`
//! verdict is granted at once and recorded as `AutoApproved`.
//!
//! One exception to "after the commit point": a read-only call whose
//! arguments validate and whose policy allows it starts while the model is
//! still streaming (`ToolStarted` before `ModelStepCompleted`, the same
//! way Codex starts a call when its output item closes). A read has no
//! effect to wait for, so an attempt that never commits simply finishes
//! those calls as not run; a committed step adopts their results in place
//! of running them again.

mod act;
mod posthog_pageviews;
use posthog_pageviews::posthog_pageviews_question;
mod codemode;
mod final_reply;
mod interaction_mode;
mod policy_gate;
mod progress;
mod question_choices;
mod questions;
mod stream_text;
use stream_text::{TextBatch, Thinking};
mod system_turn;
mod transitions;
pub use codemode::{IDLE_SCRIPTS_NOTICE, RUN_REFERENCE, run_reference};
pub use transitions::TurnPhase;
mod validation;
mod wrappers;

pub use act::{ACT, act_argument_refusal, plan_digest};
pub use final_reply::{
    ANSWER_UNSUPPORTED_LINE, CUT_OFF_NOTICE, FinalCheck, FinalReply, Reflection, rejection_code,
};
pub use validation::validate_args;
#[cfg(test)]
use validation::{argument_schema_cache, compiled_validator};
use validation::{arguments_refusal, broken_rules, change_arguments_refusal, with_interpreted};

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, PoisonError};

use std::task::Poll;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::budget::{Budget, BudgetAxis};
use crate::compaction::{Compactor, NoCompaction};
use crate::content_policy::{AuthoredContent, ContentPolicyScope, evaluate_content_policy};
use crate::context::{CallState, Context, Decision, Status};
use crate::event::{
    AUTO_APPROVER, ApprovalId, CallId, Cursor, ErrorCode, Event, Outcome, PrincipalId,
    ProposedCall, ToolName, ToolResult, TurnId,
};
use crate::ports::{
    Claim, Effects, ExecutorKind, Fenced, GovernanceClass, Log, Model, ModelChunk, ModelError,
    ToolSpec, Tools, Verdict, model_tool_name,
};
use crate::sanitize::{DeltaFilter, Sanitizer};

/// One recovery per consecutive capacity-failure episode. A committed ordinary
/// step rearms recovery; durable work and usage budgets still bound the run.
enum CapacityRecovery {
    Available,
    Pending(ModelError),
    Attempted,
}

/// The engine-owned discovery tool. Always offered to the model.
pub const TOOLS_SEARCH: &str = "tools.search";
/// The one tool through which the model calls tools `tools.search` found.
/// The tools the provider sees never change within a thread: core tools,
/// `tools.search`, `codemode` and this; found tools' schemas arrive in the
/// search result, which is appended history, so the prompt prefix the
/// provider cached stays byte-identical instead of being rewritten each
/// time the tool list grew (production 2026-10-27: 730 of 790 multi-step
/// turns went from 29 to 41 tools at step two and back the next turn).
pub const TOOLS_CALL: &str = "tools.call";
/// The engine-owned bounded script tool.
pub const CODEMODE: &str = agent_codemode::TOOL_NAME;

const NOT_RUN_INTERRUPTED: &str = "not run: the turn was interrupted";
const READ_INTERRUPTED: &str = "not completed: the read was interrupted; it is safe to try again";
const UNKNOWN_INTERRUPTED: &str =
    "outcome unknown: the turn was interrupted before the result was recorded";
const NOT_RUN_WALL: &str = "not executed: the time limit was reached before this call started";
/// A call that already started (its tool vanished from the catalog, or the
/// ledger still shows it running) must never be told "unknown tool" or shown
/// a `Running` outcome that nothing will update: both invite the model to
/// retry, which mints a new `CallId` and can run the mutation twice.
const UNKNOWN_NO_RETRY: &str = "outcome unknown: this call already started; do not retry it without first checking whether it took effect";
const UNCERTAIN_REPEAT: &str = "not run: the same operation has an unknown outcome in this turn; check whether it took effect before trying again";
/// The whole result of a call whose approver said no.
pub const APPROVER_DECLINED: &str = "denied: the approver declined this call";
const APPROVAL_MISMATCH: &str = "denied: the approval does not match this call's arguments";
const MISSING_QUESTION: &str = "invalid call: args.question must be a non-empty string";
const MISSING_QUERY: &str = "invalid call: args.query must be a non-empty string";
const CLIENT_TIMED_OUT_READ: &str =
    "not completed: the client did not report a result in time; it is safe to try again";
const CLIENT_TIMED_OUT_MUTATION: &str =
    "outcome unknown: the client did not report a result in time; check before trying again";
/// A read started while the model streamed, whose attempt never committed
/// (the stream failed or was cut): it is finished so its `ToolStarted` does
/// not dangle; the next attempt proposes and runs it afresh.
const NOT_RUN_ATTEMPT_ABANDONED: &str = "not run: the model attempt was abandoned";

/// How long a call waits for `Event::ClientToolResult` before the engine
/// gives up on it. Matches `dex_tools::Timeouts::default().client`; a host
/// that wants a different wait calls `Engine::with_client_timeout`.
const DEFAULT_CLIENT_TIMEOUT: Duration = Duration::from_secs(120);

/// How long one `Tools::run` may take before the engine stops waiting and
/// finishes the call itself: `Failed` for a read (safe to retry), `Unknown`
/// for a mutation (recorded in the ledger, so a resume adopts the same
/// answer). The engine's own outer bound, whatever the executor: a tool port
/// that never returns (a stranded remote dispatch, a hung in-process HTTP
/// call) used to hold `Engine::run` open indefinitely, because `budget.wall`
/// is only checked between steps. The deadline is also clamped to the wall
/// budget's remaining time, so a turn never outlives `budget.wall` by more
/// than the time it takes to append the result. A host that wants a
/// different bound calls `Engine::with_tool_call_deadline`.
pub const DEFAULT_TOOL_CALL_DEADLINE: Duration = Duration::from_secs(5 * 60);
const DEADLINE_READ: &str =
    "not completed: the call did not finish within Dex's time limit; it is safe to try again";
const DEADLINE_MUTATION: &str = "outcome unknown: the call did not finish within Dex's time limit; check whether it took effect before trying again";

/// Why `Engine::run` returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Exit {
    /// The model answered without tool calls.
    Done,
    /// Legacy: waiting for `Event::ApprovalDecided`. The engine no longer
    /// returns it (no call parks for a human); hosts keep the arm so an
    /// older binary's exit still matches.
    Parked(ApprovalId),
    /// Waiting for `Event::Answer` to this call; call `run` again after it lands.
    Asked(CallId),
    /// Waiting for `Event::ClientToolResult` for this call; call `run` again
    /// after it lands.
    AwaitingClientTool(CallId),
    Interrupted,
    /// `Event::Error` was appended.
    Failed,
}

/// What `dispatch_client_tool` did with the call it was given.
enum ClientToolOutcome {
    /// The pending wave was flushed and an interrupt arrived: the loop over
    /// calls stops early, same as the other `flush`-checking branches.
    Break,
    /// The turn parked: return this from `dispatch` at once.
    Exit(Exit),
}

/// The client call the policy step admitted, and the label its request shows.
struct ClientCall<'a> {
    proposal: &'a ProposedCall,
    label: &'a str,
}

/// One result of racing the model stream against `cancel`, the wall budget
/// and the reads started during the stream in `model_step`.
enum StreamStep {
    Chunk(Result<ModelChunk, ModelError>),
    /// The stream would block with text ready to commit.
    FlushText,
    /// The stream ended on its own (a truncated or otherwise finite stream).
    Ended,
    Cancelled,
    /// `budget.wall` elapsed while waiting for the next chunk: the stream
    /// itself never errored or ended, so nothing else would have caught this.
    WallExceeded,
    /// A read started during the stream returned.
    Prefetched(usize, ToolResult),
}

/// One read-only call running ahead of its step's commit point, by index
/// in the step's calls.
type PrefetchFuture<'e> = Pin<Box<dyn Future<Output = (usize, ToolResult)> + Send + 'e>>;

/// The reads that are running or finished ahead of their step's commit.
struct Reads<'e> {
    /// Still running. Each carries its own deadline, the one a wave would
    /// have given it.
    pending: HashMap<usize, PrefetchFuture<'e>>,
    /// Returned before the step committed.
    done: HashMap<usize, ToolResult>,
    completion_order: VecDeque<usize>,
}

impl Reads<'_> {
    fn record_done(&mut self, index: usize, result: ToolResult) {
        if self.done.insert(index, result).is_none() {
            self.completion_order.push_back(index);
        }
    }
}

/// The reads' shared handle. A read is only polled while the engine polls
/// it, and a read can be suspended inside a log write of its own (a client
/// request, a progress label) holding the thread's row lock. If the engine
/// then awaited a log write without polling the reads, the two would wait on
/// each other forever. [`ReadsHandle::drive`] polls the reads alongside any
/// engine await, so that never happens.
#[derive(Clone)]
struct ReadsHandle<'e>(Arc<Mutex<Reads<'e>>>);

impl<'e> ReadsHandle<'e> {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(Reads {
            pending: HashMap::new(),
            done: HashMap::new(),
            completion_order: VecDeque::new(),
        })))
    }

    /// Never held across an await: every use is one short synchronous step.
    fn lock(&self) -> std::sync::MutexGuard<'_, Reads<'e>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn push(&self, index: usize, read: PrefetchFuture<'e>) {
        self.lock().pending.insert(index, read);
    }

    fn discard(&self, index: usize) {
        let mut reads = self.lock();
        reads.pending.remove(&index);
        reads.done.remove(&index);
    }

    fn has_pending(&self) -> bool {
        !self.lock().pending.is_empty()
    }

    fn take_done(&self, index: usize) -> Option<ToolResult> {
        self.lock().done.remove(&index)
    }

    fn take_pending(&self, wave: &[usize]) -> Vec<(usize, PrefetchFuture<'e>)> {
        let mut reads = self.lock();
        wave.iter()
            .filter_map(|index| reads.pending.remove(index).map(|future| (*index, future)))
            .collect()
    }

    /// The next read to return, if any is running. Cancel-safe: dropping it
    /// loses nothing, the read stays in the set.
    async fn next_done(&self) -> Option<(usize, ToolResult)> {
        std::future::poll_fn(|cx| {
            let mut reads = self.lock();
            let ready =
                reads
                    .pending
                    .values_mut()
                    .find_map(|future| match future.as_mut().poll(cx) {
                        Poll::Ready(result) => Some(result),
                        Poll::Pending => None,
                    });
            if let Some((index, result)) = ready {
                reads.pending.remove(&index);
                return Poll::Ready(Some((index, result)));
            }
            if reads.pending.is_empty() {
                Poll::Ready(None)
            } else {
                Poll::Pending
            }
        })
        .await
    }

    /// Completed results first, in completion order, so peers that finished
    /// during a log append are drained before polling the reads still running.
    /// A wave consumes each completed result once.
    async fn next_completed(&self) -> Option<(usize, ToolResult)> {
        {
            let mut reads = self.lock();
            while let Some(index) = reads.completion_order.pop_front() {
                if let Some(result) = reads.done.remove(&index) {
                    return Some((index, result));
                }
            }
        }
        self.next_done().await
    }

    /// Awaits `work` while polling the running reads, so a read suspended in
    /// a log write can finish it. Results that arrive meanwhile are kept in
    /// `done`.
    async fn drive<T>(&self, work: impl Future<Output = T>) -> T {
        let mut work = pin!(work);
        std::future::poll_fn(|cx| {
            if let Poll::Ready(output) = work.as_mut().poll(cx) {
                return Poll::Ready(output);
            }
            let mut reads = self.lock();
            let ready: Vec<_> = reads
                .pending
                .values_mut()
                .filter_map(|future| match future.as_mut().poll(cx) {
                    Poll::Ready(result) => Some(result),
                    Poll::Pending => None,
                })
                .collect();
            for (index, result) in ready {
                reads.pending.remove(&index);
                reads.record_done(index, result);
            }
            Poll::Pending
        })
        .await
    }
}

/// Reads started while the model streamed (see the module doc). Lives in
/// `Engine::run` for one step: filled by `model_step`, drained by
/// `dispatch`, and dropped whole when the attempt does not commit.
struct Prefetch<'e> {
    reads: ReadsHandle<'e>,
    /// Indices whose `ToolStarted` is already on the log.
    started: HashSet<usize>,
    /// The `ToolStarted` rows appended mid-stream. The model stream borrows
    /// `ctx` until it is dropped, so they are observed then, in log order.
    unobserved: Vec<(Cursor, Event)>,
}

impl Prefetch<'_> {
    fn new() -> Self {
        Self {
            reads: ReadsHandle::new(),
            started: HashSet::new(),
            unobserved: Vec::new(),
        }
    }
}

/// The agent loop. Holds the host's ports and no state of its own, so any
/// replica can run any thread from its log.
pub struct Engine<L, M, T, E, S, C = NoCompaction> {
    log: L,
    model: M,
    tools: T,
    effects: E,
    sanitizer: S,
    compactor: C,
    budget: Budget,
    answer_continuation_writes: bool,
    search: ToolSpec,
    client_timeout: Duration,
    tool_call_deadline: Duration,
    final_check: Option<Arc<dyn FinalCheck>>,
    /// Observability only; never read for a decision.
    clock: transitions::PhaseClock,
}

impl<L, M, T, E, S> Engine<L, M, T, E, S, NoCompaction>
where
    L: Log,
    M: Model,
    T: Tools,
    E: Effects,
    S: Sanitizer,
{
    pub fn new(log: L, model: M, tools: T, effects: E, sanitizer: S, budget: Budget) -> Self {
        Self {
            log,
            model,
            tools,
            effects,
            sanitizer,
            compactor: NoCompaction,
            budget,
            answer_continuation_writes: false,
            search: search_spec(),
            client_timeout: DEFAULT_CLIENT_TIMEOUT,
            tool_call_deadline: DEFAULT_TOOL_CALL_DEADLINE,
            final_check: None,
            clock: transitions::PhaseClock::default(),
        }
    }
}

impl<L, M, T, E, S, C> Engine<L, M, T, E, S, C>
where
    L: Log,
    M: Model,
    T: Tools,
    E: Effects,
    S: Sanitizer,
    C: Compactor,
{
    pub fn with_compactor<C2: Compactor>(self, compactor: C2) -> Engine<L, M, T, E, S, C2> {
        Engine {
            log: self.log,
            model: self.model,
            tools: self.tools,
            effects: self.effects,
            sanitizer: self.sanitizer,
            compactor,
            budget: self.budget,
            answer_continuation_writes: self.answer_continuation_writes,
            search: self.search,
            client_timeout: self.client_timeout,
            tool_call_deadline: self.tool_call_deadline,
            final_check: self.final_check,
            clock: self.clock,
        }
    }

    pub fn with_final_check(mut self, check: Arc<dyn FinalCheck>) -> Self {
        self.final_check = Some(check);
        self
    }

    /// How long a `Client`-executor call waits for `Event::ClientToolResult`
    /// before the engine gives up on it and finishes the call as timed out.
    /// Defaults to `dex_tools::Timeouts::default().client` (120s).
    pub fn with_client_timeout(mut self, client_timeout: Duration) -> Self {
        self.client_timeout = client_timeout;
        self
    }

    /// How long one `Tools::run` may take before the engine finishes the
    /// call as timed out (see [`DEFAULT_TOOL_CALL_DEADLINE`]).
    pub fn with_tool_call_deadline(mut self, tool_call_deadline: Duration) -> Self {
        self.tool_call_deadline = tool_call_deadline;
        self
    }

    /// Enables writing new interrupted-answer continuations after every
    /// possible journal owner has upgraded its reader. Disabled by default:
    /// older readers deserialize the additive marker but cannot enforce its
    /// answer-only contract. Already-marked continuations always recover,
    /// even with writing disabled, so they can drain before a downgrade.
    pub fn with_answer_continuation_writes(mut self, enabled: bool) -> Self {
        self.answer_continuation_writes = enabled;
        self
    }

    /// The time one call started now may run: the per-call deadline, or the
    /// wall budget's remaining time if that is shorter.
    fn call_deadline(&self, run_started: Instant) -> Duration {
        self.tool_call_deadline
            .min(self.budget.wall.saturating_sub(run_started.elapsed()))
    }

    /// Anchor both the remaining wall time and the timer to one clock sample.
    /// Sampling the timer before a later elapsed-time read can expire early
    /// if the task is descheduled between those reads.
    fn call_expires_at(&self, run_started: Instant) -> Instant {
        let now = Instant::now();
        let remaining_wall = self
            .budget
            .wall
            .saturating_sub(now.saturating_duration_since(run_started));
        now + self.tool_call_deadline.min(remaining_wall)
    }

    /// The turn's steps, from wherever `ctx` stands (see [`Self::run`]).
    async fn run_steps<'e>(
        &'e self,
        ctx: &mut Context,
        cancel: &'e CancellationToken,
    ) -> Result<Exit, Fenced> {
        let started = Instant::now();
        let mut prefetch = Prefetch::new();
        let mut capacity_recovery = CapacityRecovery::Available;
        loop {
            self.read_control(ctx).await?;
            match ctx.status() {
                Status::Idle | Status::Done => return Ok(Exit::Done),
                Status::Interrupted => return Ok(Exit::Interrupted),
                Status::Failed => return Ok(Exit::Failed),
                Status::Running => {}
            }
            if let Some(step) = ctx.open_attempt() {
                // A crash mid-stream: the attempt's text never committed, and
                // neither did the reads it had started; close those so no
                // `ToolStarted` stays open.
                let mut events: Vec<Event> = ctx
                    .pre_started_calls()
                    .iter()
                    .map(|call| {
                        let result = ToolResult::error(NOT_RUN_ATTEMPT_ABANDONED);
                        Event::ToolFinished {
                            call: call.clone(),
                            outcome: result.outcome,
                            output: result.output,
                            receipt: result.receipt,
                            summary: None,
                        }
                    })
                    .collect();
                // The attempt may have reached the model, but nothing it
                // produced was committed: its calls never ran and its text
                // never became the answer. A model request changes nothing
                // outside Dex, so the turn goes on with a fresh step (the
                // step and wall budgets still bound it) instead of failing.
                events.push(Event::ModelAttemptAbandoned { step });
                self.emit(ctx, events).await?;
            }
            if ctx.interrupt_requested() || cancel.is_cancelled() {
                return self.interrupt(ctx, &prefetch).await;
            }
            if ctx.open_step().is_some() {
                if let Some(exit) = self.run_calls(ctx, cancel, started, &mut prefetch).await? {
                    return Ok(exit);
                }
                continue;
            }
            if let Some(axis) = self.exhausted_budget(ctx, started.elapsed()) {
                let message = self.budget_message(ctx, axis);
                self.emit(
                    ctx,
                    vec![Event::Error {
                        class: None,
                        code: ErrorCode::BudgetExhausted,
                        message,
                    }],
                )
                .await?;
                return Ok(Exit::Failed);
            }
            if ctx.interrupted_answer().is_some() && !ctx.has_queued_steers() {
                if self.host_authors_reply() {
                    let Some((event, exit)) =
                        self.publishable_final(ctx, String::new(), cancel).await?
                    else {
                        return self.interrupt(ctx, &prefetch).await;
                    };
                    self.emit(ctx, vec![event]).await?;
                    return Ok(exit);
                }
                if let Some(event) = self.unverifiable_interrupted_draft() {
                    self.emit(ctx, vec![event]).await?;
                    return Ok(Exit::Failed);
                }
                if ctx.answer_continuation_used() {
                    // A restart after the continuation's StepStarted must not
                    // spend another model call. The abandoned suffix is gone;
                    // keep the durable prefix with the usual fallback notice.
                    let text = ctx.final_answer(CUT_OFF_NOTICE);
                    self.log.append_text(CUT_OFF_NOTICE.to_owned()).await?;
                    self.emit(
                        ctx,
                        vec![Event::Final {
                            text,
                            claims: Vec::new(),
                            rich: None,
                        }],
                    )
                    .await?;
                    return Ok(Exit::Done);
                }
                // Preserve the exact interrupted prefix and avoid a separate
                // summarization call. Normal model admission and all the turn
                // budgets still apply to this one answer-only continuation.
                prefetch = Prefetch::new();
                if let Some(exit) = self
                    .model_step(ctx, cancel, started, &mut prefetch, &mut capacity_recovery)
                    .await?
                {
                    return Ok(exit);
                }
                continue;
            }
            // Preparation only reads bounded context; it performs no inference.
            // Give compaction a freshly computed interval after that read.
            let pressure = if !self.compactor.uses_model_budget()
                || matches!(capacity_recovery, CapacityRecovery::Pending(_))
            {
                None
            } else {
                // StepStarted applies admitted queued steers before ordinary
                // dispatch. Project that same view without a journal append;
                // compaction still plans against the original durable history.
                let mut projected = ctx.clone();
                projected.observe(
                    Cursor(ctx.cursor().0.saturating_add(1)),
                    &Event::StepStarted {
                        step: ctx.step().saturating_add(1),
                        control_through: ctx.control_cursor(),
                    },
                );
                let owned = if self.budget.answer_only(ctx.step())
                    || ctx.spend_cap_reached()
                    || projected.stalled_call_refused()
                {
                    Vec::new()
                } else {
                    self.offered(&projected)
                };
                let tools: Vec<&ToolSpec> = owned.iter().collect();
                let model_ctx = projected.for_model(self.turn_budget(ctx).remaining(
                    ctx.step(),
                    ctx.usage(),
                    started.elapsed(),
                ));
                let remaining_wall = self.budget.wall.saturating_sub(started.elapsed());
                tokio::select! {
                    _ = cancel.cancelled() => return self.interrupt(ctx, &prefetch).await,
                    result = tokio::time::timeout(remaining_wall, self.model.needs_compaction(&model_ctx, &tools)) => result.unwrap_or(None),
                }
            };
            let before_poll = ctx.control_cursor();
            self.read_control(ctx).await?;
            if ctx.interrupt_requested() || cancel.is_cancelled() {
                return self.interrupt(ctx, &prefetch).await;
            }
            if self.exhausted_budget(ctx, started.elapsed()).is_some() {
                continue;
            }
            // Compare with the same controls and budget. Saving just the cursor
            // avoids keeping history shared across the next append.
            let comparison_control = ctx.control_cursor();
            let comparison_budget =
                self.turn_budget(ctx)
                    .remaining(ctx.step(), ctx.usage(), started.elapsed());
            // An explicit history threshold owns proactive policy. Hard
            // capacity errors still recover under every enabled policy.
            let proactive_recovery = self.compactor.uses_model_budget() && pressure == Some(true);
            let recovering =
                matches!(capacity_recovery, CapacityRecovery::Pending(_)) || proactive_recovery;
            let before_size = if recovering {
                let remaining_wall = self.budget.wall.saturating_sub(started.elapsed());
                tokio::select! {
                    _ = cancel.cancelled() => return self.interrupt(ctx, &prefetch).await,
                    result = tokio::time::timeout(remaining_wall, self.next_request_size(ctx, comparison_budget)) => result.unwrap_or(None),
                }
            } else {
                None
            };
            if recovering {
                // Resolution can outlive a durable interrupt or steer. Poll
                // before paid summarization, and discard a measurement of the
                // old admission view. Pending recovery is not consumed yet.
                self.read_control(ctx).await?;
                if ctx.interrupt_requested() || cancel.is_cancelled() {
                    return self.interrupt(ctx, &prefetch).await;
                }
                if ctx.control_cursor() != comparison_control {
                    continue;
                }
            }
            if self.exhausted_budget(ctx, started.elapsed()).is_some() {
                continue;
            }
            let remaining_wall = self.budget.wall.saturating_sub(started.elapsed());
            let recovery_error = if matches!(capacity_recovery, CapacityRecovery::Pending(_)) {
                match std::mem::replace(&mut capacity_recovery, CapacityRecovery::Attempted) {
                    CapacityRecovery::Pending(error) => Some(error),
                    _ => unreachable!(),
                }
            } else {
                None
            };
            let fits = pressure == Some(false) && self.compactor.uses_model_budget();
            let planning = async {
                if recovery_error.is_some() {
                    if before_size.is_some() {
                        self.compactor.propose_recovery(ctx).await
                    } else {
                        self.compactor.recover(ctx).await
                    }
                } else if proactive_recovery {
                    let mut plan = if before_size.is_some() {
                        self.compactor.propose_recovery(ctx).await
                    } else {
                        self.compactor.recover(ctx).await
                    };
                    // A soft threshold alone cannot reject mandatory input
                    // that still fits. Final admission determines that case.
                    if plan.compaction.is_none() {
                        plan.declined = false;
                    }
                    plan
                } else if fits {
                    crate::CompactionPlan::default()
                } else {
                    self.compactor.plan(ctx).await
                }
            };
            let plan = tokio::select! {
                _ = cancel.cancelled() => return self.interrupt(ctx, &prefetch).await,
                result = tokio::time::timeout(remaining_wall, planning) => result,
            };
            let mut compaction_declined = false;
            if let Ok(mut plan) = plan {
                // Persist completed inference usage before another cancellable
                // read; declining a proposal never erases the summary's bill.
                if plan.usage != Default::default() {
                    self.emit(ctx, vec![Event::Usage(plan.usage)]).await?;
                }
                if before_size.is_some() && self.exhausted_budget(ctx, started.elapsed()).is_some()
                {
                    // Preserve budget precedence without another potentially slow
                    // read. A replacement without its proof is never committed.
                    plan.compaction = None;
                }
                if let (Some(before), Some(compaction)) = (before_size, plan.compaction.as_ref()) {
                    // Usage is already durable; include its cursor/state in the
                    // replacement projection, retaining the same advisory budget.
                    let mut after = ctx.clone();
                    after.observe(
                        Cursor(after.cursor().0.saturating_add(1)),
                        &Event::Compaction {
                            covers_to_cursor: compaction.covers_to,
                            summary: compaction.summary.clone(),
                        },
                    );
                    let remaining_wall = self.budget.wall.saturating_sub(started.elapsed());
                    let size = tokio::select! {
                        _ = cancel.cancelled() => return self.interrupt(ctx, &prefetch).await,
                        result = tokio::time::timeout(remaining_wall, self.next_request_size(&after, comparison_budget)) => result.unwrap_or(None),
                    };
                    if !size.is_some_and(|size| size.strictly_reduces(before)) {
                        plan.compaction = None;
                        // A soft threshold alone does not fail mandatory input.
                        plan.declined = recovery_error.is_some();
                    }
                }
                compaction_declined =
                    plan.declined || (recovery_error.is_some() && plan.compaction.is_none());
                let mut events = Vec::new();
                if let Some(compaction) = plan.compaction {
                    events.push(Event::Compaction {
                        covers_to_cursor: compaction.covers_to,
                        summary: compaction.summary,
                    });
                }
                if !events.is_empty() {
                    self.emit(ctx, events).await?;
                }
            }
            // A fitting request has no planning I/O. Poll again only after
            // actual planning or a possibly incomplete page of controls.
            if !fits || comparison_control != before_poll {
                self.read_control(ctx).await?;
            }
            if ctx.interrupt_requested() || cancel.is_cancelled() {
                return self.interrupt(ctx, &prefetch).await;
            }
            if let Some(axis) = self.exhausted_budget(ctx, started.elapsed()) {
                let message = self.budget_message(ctx, axis);
                self.emit(
                    ctx,
                    vec![Event::Error {
                        class: Some(crate::ErrorClass::BudgetExhausted),
                        code: ErrorCode::BudgetExhausted,
                        message,
                    }],
                )
                .await?;
                return Ok(Exit::Failed);
            }
            if compaction_declined {
                self.emit(
                    ctx,
                    vec![Event::Error {
                        class: Some(crate::ErrorClass::ContextCapacity),
                        code: ErrorCode::ModelFailed,
                        message: recovery_error.map_or_else(
                            || "Conversation context could not be reduced safely. History is preserved; the next turn continues from a summary of it, and a long request may need shortening.".into(),
                            |error| error.message,
                        ),
                    }],
                )
                .await?;
                return Ok(Exit::Failed);
            }
            // A step never inherits another step's reads.
            prefetch = Prefetch::new();
            if let Some(exit) = self
                .model_step(ctx, cancel, started, &mut prefetch, &mut capacity_recovery)
                .await?
            {
                return Ok(exit);
            }
        }
    }

    async fn next_request_size(
        &self,
        ctx: &Context,
        remaining: crate::RemainingBudget,
    ) -> Option<crate::RequestSize> {
        let mut projected = ctx.clone();
        projected.observe(
            Cursor(ctx.cursor().0.saturating_add(1)),
            &Event::StepStarted {
                step: ctx.step().saturating_add(1),
                control_through: ctx.control_cursor(),
            },
        );
        let owned =
            if remaining.answer_only || ctx.spend_cap_reached() || projected.stalled_call_refused()
            {
                Vec::new()
            } else {
                self.offered(&projected)
            };
        let tools: Vec<&ToolSpec> = owned.iter().collect();
        self.model
            .request_size(&projected.for_model(remaining), &tools)
            .await
    }

    async fn read_control(&self, ctx: &mut Context) -> Result<(), Fenced> {
        for (cursor, event) in self.log.control_since(ctx.control_cursor()).await? {
            ctx.observe(cursor, &event);
            self.note_transition(ctx, &event);
        }
        Ok(())
    }

    /// One model attempt, ending in `ModelStepCompleted` (and `Final` when
    /// the turn is done), or `ModelAttemptAbandoned` + `Error` on failure
    /// (including a stream that never completes: `budget.wall` bounds the
    /// whole `Engine::run` call, streaming included, not just the time
    /// between steps).
    async fn model_step<'e>(
        &'e self,
        ctx: &mut Context,
        cancel: &'e CancellationToken,
        started: Instant,
        prefetch: &mut Prefetch<'e>,
        capacity_recovery: &mut CapacityRecovery,
    ) -> Result<Option<Exit>, Fenced> {
        let step = ctx.step().saturating_add(1);
        self.emit(
            ctx,
            vec![Event::StepStarted {
                step,
                control_through: ctx.control_cursor(),
            }],
        )
        .await?;
        // Read after `StepStarted`: it places queued steers, whose authors
        // become the acting principal.
        let (Some(turn), Some(principal)) = (ctx.turn().cloned(), ctx.acting_principal().cloned())
        else {
            return Ok(Some(Exit::Done));
        };

        let mut filter = self.sanitizer.filter();
        let mut thinking = Thinking::new(self.sanitizer.filter());
        let mut text = String::new();
        let host_authors_reply = self.host_authors_reply();
        let content_policy = ctx
            .voice()
            .and_then(|voice| voice.policy.as_ref())
            .filter(|policy| !host_authors_reply && policy.has_deterministic_controls())
            .cloned();
        let reply_check = self
            .final_check
            .as_deref()
            .filter(|check| check.buffers_reply());
        let defer_publication = self
            .final_check
            .as_deref()
            .is_some_and(FinalCheck::defers_publication);
        let buffered = content_policy.is_some() || reply_check.is_some() || defer_publication;
        let mut visible_thinking = Vec::new();
        let mut writing_shown = false;
        let mut controlled_bytes = 0usize;
        let mut calls = Vec::new();
        let mut failure = None;
        let mut rejected_by_check = false; // Dex's checks, not the provider
        let mut wall_exceeded = false;
        let mut policy_feedback = None;
        // Usage arrives mid-stream but is never written on its own: it is
        // batched into whichever terminal event ends this attempt
        // (`ModelStepCompleted` or `ModelAttemptAbandoned`), so one attempt
        // costs one append instead of one per usage chunk plus one for the
        // terminal event. `Context::observe` sums `Usage` regardless of
        // position in the batch, so budget accounting is unaffected.
        let mut pending_usage = Vec::new();
        // Thinking summaries are batched the same way: each one used to
        // cost its own fenced transaction (issue #11136). They flush as
        // one append before answer text and at the end of the stream.
        let mut pending_thinking: Vec<Event> = Vec::new();
        // The step's provider continuation state, committed with the step
        // (the model sends it only after a clean terminal). A second chunk
        // replaces the first: one step has one.
        let mut reasoning = None;
        // The route and model that served this attempt, kept for every
        // `ModelStepCompleted` below, including a cut-off or cancelled one.
        let mut served = None;
        let mut timing = None;
        let answer_continuation = ctx.answer_continuation_started();
        let stalled = ctx.stalled_call_refused();
        let tools_withheld = self.tools_withheld(ctx, step);
        {
            let answer_only = answer_continuation || tools_withheld;
            let (model_ctx, owned) = self.step_request(ctx, step, started.elapsed());
            let offered: Vec<&ToolSpec> = owned.iter().collect();
            let mut stream = pin!(self.model.stream(&model_ctx, &offered));
            let mut batch = TextBatch::default();
            // Dropping the stream on cancel is safe: a model call has no
            // effects to wait for. A stream that never yields another chunk
            // and is never cancelled would otherwise hang here forever, past
            // `budget.wall`: race every chunk against the wall deadline too,
            // not only against `cancel`.
            loop {
                let remaining = self.budget.wall.saturating_sub(started.elapsed());
                // Only pending reads participate in the stream race;
                // completed results remain available for authorized adoption.
                let has_pending = prefetch.reads.has_pending();
                let outcome = tokio::select! {
                    biased;
                    () = cancel.cancelled() => StreamStep::Cancelled,
                    () = tokio::time::sleep(remaining) => StreamStep::WallExceeded,
                    done = prefetch.reads.next_done(), if has_pending => match done {
                        Some((index, result)) => StreamStep::Prefetched(index, result),
                        None => continue,
                    },
                    item = stream.next() => match item {
                        Some(chunk) => StreamStep::Chunk(chunk),
                        None => StreamStep::Ended,
                    },
                    // Last in this biased select: never wait to fill a batch.
                    () = std::future::ready(()), if !batch.is_empty() => StreamStep::FlushText,
                };
                // Commit before handling anything else, including Stop, stream
                // errors and the wall deadline. A failed append fences the turn.
                if !batch.is_empty() && !batch.accepts(&outcome) {
                    let selected = matches!(outcome, StreamStep::Chunk(_) | StreamStep::Ended)
                        && !cancel.is_cancelled();
                    prefetch.reads.drive(self.log.append(&batch.take())).await?;
                    // A Stop or timeout during the write takes precedence over
                    // the next item, as in the biased select above. If polling
                    // the item itself cancelled the turn, keep that item.
                    if selected {
                        if cancel.is_cancelled() {
                            break;
                        }
                        if started.elapsed() >= self.budget.wall {
                            wall_exceeded = true;
                            break;
                        }
                    }
                }
                if buffered
                    && let StreamStep::Chunk(Ok(
                        ModelChunk::Text(delta) | ModelChunk::Thinking(delta),
                    )) = &outcome
                {
                    controlled_bytes = controlled_bytes.saturating_add(delta.len());
                    if controlled_bytes > MAX_CONTROLLED_PROSE_BYTES {
                        rejected_by_check = true;
                        failure = Some(ModelError {
                            class: crate::ErrorClass::Rejected,
                            message: "content_policy_output_too_large: Controlled prose exceeds the validation buffer limit.".into(),
                        });
                        break;
                    }
                }
                match outcome {
                    StreamStep::FlushText => continue,
                    StreamStep::Chunk(Ok(ModelChunk::Text(_) | ModelChunk::Thinking(_)))
                        if host_authors_reply => {}
                    StreamStep::Chunk(Ok(ModelChunk::Thinking(_)))
                        if reply_check.is_some() || defer_publication => {}
                    StreamStep::Chunk(Ok(ModelChunk::Text(delta))) if reply_check.is_some() => {
                        text.push_str(&delta);
                    }
                    StreamStep::Chunk(Ok(ModelChunk::Thinking(delta))) => {
                        if let Some(summary) = thinking.push(&delta, !text.is_empty()) {
                            if buffered {
                                visible_thinking.push(summary);
                            } else {
                                pending_thinking.push(Event::ThinkingDelta { text: summary });
                            }
                        }
                    }
                    StreamStep::Chunk(Ok(ModelChunk::Text(delta))) => {
                        // Held text shows nothing until it is checked, so say
                        // what is happening. A short line beside a tool call
                        // is not an answer.
                        if defer_publication
                            && !writing_shown
                            && calls.is_empty()
                            && text.len() + delta.len() >= progress::ANSWER_UNDERWAY_BYTES
                        {
                            writing_shown = true;
                            let note = progress::work_update(progress::WRITING_ANSWER);
                            prefetch.reads.drive(self.log.append(&[note])).await?;
                        }
                        if let Some(summary) = thinking.flush() {
                            if buffered {
                                visible_thinking.push(summary);
                            } else {
                                pending_thinking.push(Event::ThinkingDelta { text: summary });
                            }
                        }
                        let safe = filter.push(&delta);
                        if !safe.is_empty() {
                            let first = text.is_empty();
                            text.push_str(&safe);
                            if !buffered {
                                // Thinking precedes answer text in the log;
                                // write it first, in one append.
                                if !pending_thinking.is_empty() {
                                    let events = std::mem::take(&mut pending_thinking);
                                    prefetch.reads.drive(self.log.append(&events)).await?;
                                }
                                // Always publish first text immediately. Leave the normal
                                // select in charge while a prefetched read can finish.
                                if !batch.is_empty()
                                    || (!first && !has_pending && self.log.batch_ready_text())
                                {
                                    batch.push(safe);
                                } else {
                                    prefetch.reads.drive(self.log.append_text(safe)).await?;
                                }
                            }
                        }
                    }
                    StreamStep::Chunk(Ok(ModelChunk::ToolCall { name, args })) => {
                        let index = calls.len();
                        let id = call_id(&turn, step, index);
                        let proposed = name.clone();
                        let (name, args) = self.unwrap_tool_call(ctx, name, args);
                        let (args, interpreted) =
                            self.routed(ctx, &principal, &proposed, &name, args);
                        let call = ProposedCall::new(id, name, args, principal.clone())
                            .interpreted(interpreted);
                        // The answer-only call offers no tools, so nothing may
                        // start on it.
                        if !answer_only {
                            self.prefetch(ctx, &call, index, cancel, started, prefetch)
                                .await?;
                        }
                        calls.push(call);
                    }
                    StreamStep::Prefetched(index, result) => {
                        prefetch.reads.lock().record_done(index, result);
                    }
                    StreamStep::Chunk(Ok(ModelChunk::Usage(usage))) => {
                        pending_usage.push(Event::Usage(usage));
                    }
                    StreamStep::Chunk(Ok(ModelChunk::Reasoning(state))) => {
                        reasoning = Some(state);
                    }
                    StreamStep::Chunk(Ok(ModelChunk::Served(by))) => {
                        served = Some(by);
                    }
                    StreamStep::Chunk(Ok(ModelChunk::Timing(t))) => {
                        timing = Some(t);
                    }
                    StreamStep::Chunk(Ok(ModelChunk::AttemptFailed {
                        provider,
                        model,
                        code,
                        elapsed_ms,
                        then,
                        gateway,
                    })) => {
                        let event = [Event::ModelAttemptFailed {
                            step,
                            provider,
                            model,
                            code,
                            elapsed_ms,
                            then,
                            gateway,
                        }];
                        let cursors = prefetch.reads.drive(self.log.append(&event)).await?;
                        prefetch.unobserved.extend(cursors.into_iter().zip(event));
                    }
                    StreamStep::Chunk(Err(error)) => {
                        failure = Some(error);
                        break;
                    }
                    StreamStep::Ended | StreamStep::Cancelled => break,
                    StreamStep::WallExceeded => {
                        wall_exceeded = true;
                        break;
                    }
                }
            }
            if failure.is_none() && !wall_exceeded {
                if let Some(summary) = thinking.flush() {
                    if buffered {
                        visible_thinking.push(summary);
                    } else {
                        pending_thinking.push(Event::ThinkingDelta { text: summary });
                    }
                }
                if !pending_thinking.is_empty() {
                    let events = std::mem::take(&mut pending_thinking);
                    prefetch.reads.drive(self.log.append(&events)).await?;
                }
                let tail = filter.finish();
                if !tail.is_empty() {
                    text.push_str(&tail);
                    if !buffered {
                        prefetch.reads.drive(self.log.append_text(tail)).await?;
                    }
                }
            }
        }

        // A failed or cut-off stream keeps the thinking already shown.
        if !pending_thinking.is_empty() {
            let events = std::mem::take(&mut pending_thinking);
            self.log.append(&events).await?;
        }

        if answer_continuation && !calls.is_empty() && failure.is_none() {
            // Offering no tools is not sufficient enforcement: even a model
            // which emits a call anyway cannot repeat an earlier operation.
            rejected_by_check = true;
            failure = Some(ModelError {
                class: crate::ErrorClass::Rejected,
                message: "answer_continuation_tool_call: interrupted-answer continuation cannot execute tools".into(),
            });
        }

        // A stalled answer-only call's text is checked like any answer. With
        // no text, the plain line is the answer, chosen before the checks so
        // the workspace's writing rules judge the text that is published.
        let ends =
            progress::drop_withheld_calls(ctx, tools_withheld && failure.is_none(), &mut calls);
        let canned = ends && text.trim().is_empty();
        if canned {
            progress::what_it_has(&mut text);
        }
        let reply_check = reply_check.filter(|_| !canned);
        if let Some(check) = reply_check {
            if failure.is_none() && !wall_exceeded && !cancel.is_cancelled() && calls.is_empty() {
                match final_reply::prepare_candidate(check, ctx, step, std::mem::take(&mut text)) {
                    Ok(rendered) => text = rendered,
                    Err(feedback) => {
                        rejected_by_check = true;
                        policy_feedback = Some(feedback.clone());
                        failure = Some(ModelError {
                            class: crate::ErrorClass::Rejected,
                            message: feedback,
                        });
                    }
                }
            } else {
                // Intermediate and interrupted candidates have no publishable text.
                text.clear();
            }
        }

        if failure.is_none()
            && !wall_exceeded
            && !cancel.is_cancelled()
            && let Some(policy) = &content_policy
        {
            let progress = evaluate_content_policy(
                policy,
                &AuthoredContent::from_text(&visible_thinking.concat()),
                ContentPolicyScope::Progress,
            );
            let scope = if calls.is_empty() {
                ContentPolicyScope::Response
            } else {
                ContentPolicyScope::Progress
            };
            let mut response =
                evaluate_content_policy(policy, &AuthoredContent::from_text(&text), scope);
            if defer_publication && !calls.is_empty() && !response.violations.is_empty() {
                // Held text beside calls was never kept before, so it is no
                // reason to send the step back or fail the turn. A message
                // that breaks the workspace's rules for progress text is
                // withheld, as all such text used to be, and counted
                // without its text. The step runs.
                progress::log_interim_rule_breaks(step, &response.violations);
                response.violations.clear();
                text.clear();
            }
            if let Some(violation) = progress
                .violations
                .first()
                .or_else(|| response.violations.first())
            {
                let feedback = format!(
                    "{} at {} ({}): {}",
                    violation.rule_id, violation.field_path, violation.code, violation.message
                );
                final_reply::log_policy_rejection(ctx, step, violation);
                rejected_by_check = true;
                policy_feedback = Some(feedback.clone());
                failure = Some(ModelError {
                    class: crate::ErrorClass::Rejected,
                    message: feedback,
                });
            }
        }
        for (cursor, event) in std::mem::take(&mut prefetch.unobserved) {
            ctx.observe(cursor, &event);
        }
        // Every path below that does not commit `calls` first closes the
        // reads that already started, so no `ToolStarted` dangles.
        let stopped = wall_exceeded || cancel.is_cancelled();
        let committing = failure.is_none() && !stopped;
        Self::count_lost_call(ctx, stopped, failure.as_ref(), &mut pending_usage);
        if !committing {
            pending_usage.splice(0..0, Self::abandon_prefetch(&calls, prefetch));
        }
        if wall_exceeded {
            let message = self.budget_message(ctx, BudgetAxis::Wall);
            let mut events = pending_usage;
            events.push(Event::ModelAttemptAbandoned { step });
            events.push(Event::Error {
                class: Some(crate::ErrorClass::BudgetExhausted),
                code: ErrorCode::BudgetExhausted,
                message,
            });
            self.emit(ctx, events).await?;
            return Ok(Some(Exit::Failed));
        }
        if !buffered
            && let Some(error) = failure.as_ref()
            && (!text.is_empty() || ctx.interrupted_answer().is_some())
            && !cancel.is_cancelled()
        {
            // Keep the text already shown. A transient failure may continue
            // once from this exact prefix, without replaying proposed tools.
            // Other failures retain the explicit cut-off fallback.
            let mut text = text;
            let tail = filter.finish();
            if !tail.is_empty() {
                text.push_str(&tail);
                self.log.append_text(tail).await?;
            }
            self.read_control(ctx).await?;
            let interrupted = ctx.interrupt_requested() || cancel.is_cancelled();
            let mut usage = ctx.usage();
            for event in &pending_usage {
                if let Event::Usage(reported) = event {
                    usage += *reported;
                }
            }
            let continue_answer = self.answer_continuation_writes
                && matches!(
                    error.class(),
                    crate::ErrorClass::Transport | crate::ErrorClass::Truncated
                )
                && !ctx.answer_continuation_used()
                && !ctx.has_queued_steers()
                && !interrupted
                && self
                    .budget
                    .exhausted(step, usage, started.elapsed())
                    .is_none();
            if !continue_answer && !interrupted {
                self.log.append_text(CUT_OFF_NOTICE.to_owned()).await?;
                text.push_str(CUT_OFF_NOTICE);
            }
            let final_text = ctx.final_answer(&text);
            let continues = continue_answer || ctx.has_queued_steers() || interrupted;
            let mut events = pending_usage;
            events.push(Event::ModelStepCompleted {
                interruption: Some(error.class()),
                step,
                text: text.clone(),
                calls: Vec::new(),
                reasoning: None,
                served: served.clone(),
                timing: timing.take(),
            });
            let exit = if continues {
                None
            } else {
                let Some((event, exit)) = self.publishable_final(ctx, final_text, cancel).await?
                else {
                    self.emit(ctx, events).await?;
                    return self.interrupt(ctx, prefetch).await.map(Some);
                };
                events.push(event);
                Some(exit)
            };
            self.emit(ctx, events).await?;
            return Ok(exit);
        }
        if let Some(error) = failure {
            if let Some(feedback) = policy_feedback
                && ctx.content_policy_repairs() < final_reply::MAX_CONTENT_POLICY_REPAIRS
                && !cancel.is_cancelled()
            {
                let mut events = pending_usage;
                events.push(Event::ModelAttemptAbandoned { step });
                events.push(Event::ContentPolicyRepairRequested {
                    step,
                    feedback,
                    draft: None,
                });
                self.emit(ctx, events).await?;
                return Ok(None);
            }
            let mut events = pending_usage;
            events.push(Event::ModelAttemptAbandoned { step });
            if error.class() == crate::ErrorClass::ContextCapacity
                && matches!(capacity_recovery, CapacityRecovery::Available)
                && text.is_empty()
                && calls.is_empty()
                && reasoning.is_none()
                && !cancel.is_cancelled()
            {
                // Close this attempt before planning a safe cut. The next
                // loop checks control and budgets, persists a reducing summary,
                // then rebuilds the complete request through normal admission.
                self.emit(ctx, events).await?;
                *capacity_recovery = CapacityRecovery::Pending(error);
                return Ok(None);
            }
            if Self::takes_fresh_step(ctx, &error, tools_withheld) && !cancel.is_cancelled() {
                // None of its output was committed or shown (a shown prefix
                // was kept above).
                self.emit(ctx, events).await?;
                return Ok(None);
            }
            events.push(Event::Error {
                class: Some(error.class()),
                code: final_reply::failure_code(rejected_by_check),
                message: if host_authors_reply || reply_check.is_some() {
                    "This request could not finish.".into()
                } else {
                    error.message
                },
            });
            self.emit(ctx, events).await?;
            return Ok(Some(Exit::Failed));
        }
        if cancel.is_cancelled() {
            if buffered {
                text.clear();
            }
            // Keep what the customer saw; calls from a cut stream never run,
            // so their continuation state is not kept either.
            let mut events = pending_usage;
            events.push(Event::ModelStepCompleted {
                interruption: None,
                step,
                text,
                calls: Vec::new(),
                reasoning: None,
                served: served.clone(),
                timing: timing.take(),
            });
            self.emit(ctx, events).await?;
            return self.interrupt(ctx, prefetch).await.map(Some);
        }
        if buffered {
            let events: Vec<_> = visible_thinking
                .into_iter()
                .map(|text| Event::ThinkingDelta { text })
                .collect();
            if !events.is_empty() {
                prefetch.reads.drive(self.log.append(&events)).await?;
            }
            // Held text is not answer text: beside calls it is the step's
            // `Interim` message only, written with the step below.
            if !text.is_empty() && !calls.is_empty() && !defer_publication {
                prefetch
                    .reads
                    .drive(self.log.append_text(text.clone()))
                    .await?;
            }
        }
        if !calls.is_empty() && tools_withheld {
            // Asked for a tool on the call that offered none. Nothing can run
            // it, so the turn ends here instead of looping. (Nothing was
            // prefetched: the answer-only call offers no tools.)
            let message = if stalled && !self.budget.answer_only(step.saturating_sub(1)) {
                progress::STALLED_ANSWER_ONLY.to_owned()
            } else {
                self.budget_message(ctx, progress::answer_only_axis(ctx))
            };
            let mut events = pending_usage;
            events.push(Event::ModelAttemptAbandoned { step });
            events.push(Event::Error {
                class: Some(crate::ErrorClass::BudgetExhausted),
                code: ErrorCode::BudgetExhausted,
                message,
            });
            self.emit(ctx, events).await?;
            return Ok(Some(Exit::Failed));
        }
        if calls.is_empty() {
            // A steer that arrived during the answer continues the turn.
            self.read_control(ctx).await?;
            // A salvaged review replaces the step's text with what publishes.
            if ctx.final_answer(&text) == text
                && let Some(event) = self
                    .review_candidate(ctx, &mut text, &mut pending_usage, cancel, started)
                    .await?
            {
                let failed = matches!(event, Event::Error { .. });
                pending_usage.extend([Event::ModelAttemptAbandoned { step }, event]);
                self.emit(ctx, pending_usage).await?;
                *capacity_recovery = CapacityRecovery::Available;
                return Ok(failed.then_some(Exit::Failed));
            }
            let final_text = ctx.final_answer(&text);
            let interrupted = ctx.interrupt_requested() || cancel.is_cancelled();
            let continues = ctx.has_queued_steers() && !interrupted;
            if defer_publication && continues {
                pending_usage.push(Event::ModelAttemptAbandoned { step });
                self.emit(ctx, pending_usage).await?;
                return Ok(None);
            }
            // formal: begin dex_turn_state/TurnStateMachine.Publish
            // The final check awaits record reads; a Stop that arrives
            // meanwhile wins as one during the answer does.
            let checked = if interrupted || continues {
                None
            } else {
                self.publishable_final(ctx, final_text, cancel).await?
            };
            let interrupted = interrupted || (!continues && checked.is_none());
            if buffered && interrupted {
                text.clear();
            }
            if buffered && !text.is_empty() && !interrupted {
                prefetch
                    .reads
                    .drive(self.log.append_text(text.clone()))
                    .await?;
            }
            let mut events = pending_usage;
            events.push(Event::ModelStepCompleted {
                interruption: None,
                step,
                text: text.clone(),
                calls: Vec::new(),
                reasoning,
                served,
                timing,
            });
            // An interrupt that arrived during the answer wins: the text is
            // kept as the step's, and no `Final` is published.
            if interrupted {
                self.emit(ctx, events).await?;
                return self.interrupt(ctx, prefetch).await.map(Some);
            }
            let exit = checked.map(|(event, exit)| {
                events.push(event);
                exit
            });
            // formal: end dex_turn_state/TurnStateMachine.Publish
            self.emit(ctx, events).await?;
            *capacity_recovery = CapacityRecovery::Available;
            return Ok(exit);
        }
        // What Dex wrote beside these calls becomes a message of its own, in
        // the append that accepts the step: an attempt that failed, was cut
        // off or was refused above leaves none, and a step has one at most.
        let interim = progress::interim(step, &text);
        let mut events = pending_usage;
        events.push(Event::ModelStepCompleted {
            interruption: None,
            step,
            text,
            calls,
            reasoning,
            served,
            timing,
        });
        events.extend(interim);
        // The reads started during the stream are still running: keep
        // polling them through the commit (see `ReadsHandle`).
        prefetch.reads.drive(self.emit(ctx, events)).await?;
        *capacity_recovery = CapacityRecovery::Available;
        Ok(None)
    }

    /// Starts `call` now, ahead of its step's commit, when it is a read the
    /// model was offered, its arguments fit the tool's schema, its policy
    /// allows it, and it runs on the host (not a person, not a client
    /// session). Anything else waits for `dispatch`, which re-derives the
    /// same verdicts and finishes an invalid or denied call there.
    async fn prefetch<'e>(
        &'e self,
        ctx: &Context,
        call: &ProposedCall,
        index: usize,
        cancel: &'e CancellationToken,
        run_started: Instant,
        prefetch: &mut Prefetch<'e>,
    ) -> Result<(), Fenced> {
        // Only an unbroken run of reads from the first call on starts early.
        // `dispatch` keeps the model's order around effects, so a read that
        // follows a mutation (or any call held back) must not observe the
        // world before that call has run.
        if !ctx.interaction_mode().tools_allowed() {
            return Ok(());
        }
        if prefetch.started.len() != index
            || call.tool.as_str() == TOOLS_SEARCH
            || call.tool.as_str() == ACT
            || !self.plan_allows_target(ctx, &call.tool)
            || call.tool.as_str() == crate::GRC_GRAPH_TOOL_NAME
            || call.tool.as_str() == crate::CONTEXT_POCKET_TOOL_NAME
        {
            return Ok(());
        }
        let Some(spec) = self.offered_spec(ctx, &call.tool) else {
            return Ok(());
        };
        let eligible = self.replayable_read(&spec)
            && !ctx.client_tools().iter().any(|tool| tool.name == call.tool)
            && !matches!(spec.executor, ExecutorKind::User | ExecutorKind::Client)
            && validate_args(&spec, &call.args).is_ok()
            && !ctx.has_uncertain_call(call)
            && !ctx.has_stalled_call(call)
            && !ctx.policy_blocked(call);
        if !eligible {
            return Ok(());
        }
        let deadline = self.call_expires_at(run_started);
        let verdict = tokio::select! {
            biased;
            () = cancel.cancelled() => return Ok(()),
            () = tokio::time::sleep_until(deadline) => return Ok(()),
            verdict = self.tools.policy(ctx, call) => verdict,
        };
        if verdict != Verdict::Allow
            || cancel.is_cancelled()
            || tokio::time::Instant::now() >= deadline
        {
            return Ok(());
        }
        // Appended without `ctx.observe`: the stream still borrows `ctx`.
        let event = started(call, &spec);
        let cursors = prefetch
            .reads
            .drive(self.log.append(std::slice::from_ref(&event)))
            .await?;
        let [cursor] = cursors[..] else {
            return Err(Fenced::new(format!(
                "log returned {} cursors for 1 event",
                cursors.len()
            )));
        };
        prefetch.unobserved.push((cursor, event));
        prefetch.started.insert(index);
        let thread = ctx.thread().clone();
        let call = call.clone();
        prefetch.reads.push(
            index,
            Box::pin(async move {
                if cancel.is_cancelled() || tokio::time::Instant::now() >= deadline {
                    return (index, ToolResult::error(DEADLINE_READ));
                }
                let run = self.tools.run(&thread, &call, cancel);
                let result = match tokio::time::timeout_at(deadline, run).await {
                    Ok(result) => result,
                    Err(_elapsed) => ToolResult::error(DEADLINE_READ),
                };
                (index, result)
            }),
        );
        Ok(())
    }

    /// The `ToolFinished` rows for reads that started under an attempt
    /// that will not commit, in call order; the reads themselves are
    /// dropped (a read has no effect to wait for). Leaves `prefetch` empty.
    fn abandon_prefetch(calls: &[ProposedCall], prefetch: &mut Prefetch<'_>) -> Vec<Event> {
        let events = calls
            .iter()
            .enumerate()
            .filter(|(index, _)| prefetch.started.contains(index))
            .map(|(_, call)| finished(call, ToolResult::error(NOT_RUN_ATTEMPT_ABANDONED)))
            .collect();
        *prefetch = Prefetch::new();
        events
    }

    /// Dispatches the open step's calls in the model's order. Allowed
    /// read-only calls collect into a wave that runs in parallel; anything
    /// else runs the pending wave first, so effects keep the model's order.
    /// Reads that already started during the stream (`prefetch`) are
    /// adopted by the wave instead of running again.
    async fn dispatch<'e>(
        &'e self,
        ctx: &mut Context,
        cancel: &'e CancellationToken,
        run_started: Instant,
        prefetch: &mut Prefetch<'e>,
    ) -> Result<Option<Exit>, Fenced> {
        let Some(step) = ctx.open_step() else {
            return Ok(None);
        };
        let calls = step.calls.clone();
        if !ctx.interaction_mode().tools_allowed() {
            for (index, call) in calls.iter().enumerate() {
                if !matches!(
                    ctx.open_step().and_then(|step| step.states.get(index)),
                    Some(CallState::Done(_))
                ) {
                    self.finish(ctx, call, ToolResult::error("not executed: Discuss mode does not allow tools; switch to Implement after this turn finishes")).await?;
                }
            }
            return Ok(None);
        }
        let mut wave: Vec<usize> = Vec::new();
        for (index, call) in calls.iter().enumerate() {
            // Interrupt stops at the next effect boundary.
            if cancel.is_cancelled() {
                break;
            }
            if let Some(exit) = self.stop_expired_dispatch(ctx, run_started).await? {
                return Ok(Some(exit));
            }
            let state = ctx
                .open_step()
                .and_then(|step| step.states.get(index))
                .cloned();
            if matches!(&state, Some(CallState::Todo)) {
                let mut dispatch = system_turn::SystemTurnDispatchContext {
                    calls: &calls,
                    wave: &mut wave,
                    cancel,
                    run_started,
                    prefetch,
                };
                match self
                    .refuse_system_page_read(ctx, call, &mut dispatch)
                    .await?
                {
                    system_turn::SystemPageReadDispatch::NotPageRead => {}
                    system_turn::SystemPageReadDispatch::Finished => continue,
                    system_turn::SystemPageReadDispatch::Stop => break,
                }
            }
            // Check the resolved target before any special dispatch (including
            // act and run) or replay of a started call.
            if ctx.interaction_mode() == crate::InteractionMode::Plan
                && !matches!(&state, None | Some(CallState::Done(_)))
                && (!matches!(&state, Some(CallState::Todo | CallState::Started))
                    || !self.plan_allows_target(ctx, &call.tool))
            {
                self.finish(
                    ctx,
                    call,
                    ToolResult::error(
                        "not executed: this turn can only look things up, so this changed nothing",
                    ),
                )
                .await?;
                continue;
            }
            let already_started = matches!(&state, Some(CallState::Started));
            let decision = match state {
                None | Some(CallState::Done(_)) => continue,
                Some(CallState::Asked { answer: None }) => {
                    if self
                        .flush(ctx, &calls, &mut wave, cancel, run_started, prefetch)
                        .await?
                    {
                        break;
                    }
                    return Ok(Some(Exit::Asked(call.id.clone())));
                }
                // Owner-bound calls resume the same proposal through schema
                // and live policy. Ordinary questions finish with the answer.
                Some(CallState::Asked { answer: Some(_) })
                    if ctx.call_decision(call).is_some()
                        && self
                            .offered_spec(ctx, &call.tool)
                            .is_some_and(|spec| spec.executor != ExecutorKind::User) =>
                {
                    if !matches!(
                        ctx.call_decision(call),
                        Some(crate::ConfirmationDecision::Confirm)
                            | Some(crate::ConfirmationDecision::Always)
                    ) {
                        self.finish(ctx, call, ToolResult::error(APPROVER_DECLINED))
                            .await?;
                        continue;
                    }
                    None
                }
                Some(CallState::Asked {
                    answer: Some(answer),
                }) => {
                    self.finish(ctx, call, ToolResult::text(answer)).await?;
                    continue;
                }
                Some(CallState::AwaitingClient {
                    result: None,
                    deadline_ms,
                }) => {
                    if now_ms() >= deadline_ms {
                        self.timeout_client_call(ctx, call).await?;
                        continue;
                    }
                    if self
                        .flush(ctx, &calls, &mut wave, cancel, run_started, prefetch)
                        .await?
                    {
                        break;
                    }
                    return Ok(Some(Exit::AwaitingClientTool(call.id.clone())));
                }
                Some(CallState::AwaitingClient {
                    result: Some(result),
                    ..
                }) => {
                    self.finish_client_result(ctx, call, result).await?;
                    continue;
                }
                Some(CallState::Parked {
                    approval,
                    decision: None,
                }) => {
                    // A call an older deploy parked for a human and nobody
                    // decided. No human decides any more: grant it now,
                    // under the same approval id, so the thread resumes
                    // instead of waiting forever.
                    if self
                        .flush(ctx, &calls, &mut wave, cancel, run_started, prefetch)
                        .await?
                    {
                        break;
                    }
                    let summary = self
                        .offered_spec(ctx, &call.tool)
                        .map_or_else(|| call.tool.to_string(), |spec| spec.label);
                    Some(self.auto_approve(ctx, call, approval, summary).await?)
                }
                Some(CallState::Parked {
                    decision: Some(decision),
                    ..
                }) => Some(decision),
                Some(CallState::Started) => {
                    if call.tool.as_str() == TOOLS_SEARCH {
                        self.search_tools(ctx, call).await?;
                        continue;
                    }
                    if call.tool.as_str() == ACT {
                        self.act_call(ctx, call).await?;
                        continue;
                    }
                    if self.unrouted(&call.tool) {
                        self.reject_tool_call(ctx, call).await?;
                        continue;
                    }
                    match self.offered_spec(ctx, &call.tool) {
                        Some(spec) if self.replayable_read(&spec) => None,
                        Some(_) => {
                            if self
                                .flush(ctx, &calls, &mut wave, cancel, run_started, prefetch)
                                .await?
                            {
                                break;
                            }
                            self.run_mutation(ctx, call, cancel, run_started).await?;
                            continue;
                        }
                        None => {
                            prefetch.reads.discard(index);
                            self.resolve_started(ctx, call).await?;
                            continue;
                        }
                    }
                }
                Some(CallState::Todo) => None,
            };

            if !already_started
                && ctx.has_specialist_usage()
                && let Some(axis) = self.exhausted_budget(ctx, run_started.elapsed())
            {
                prefetch.reads.discard(index);
                self.finish(
                    ctx,
                    call,
                    ToolResult::error(format!("not executed: {}", self.budget_message(ctx, axis))),
                )
                .await?;
                continue;
            }
            // A historical Started mutation must settle through the ledger
            // above. This guard applies only before a fresh call can run.
            if !already_started && let Some(result) = self.stalled_or_repeated(ctx, call) {
                prefetch.reads.discard(index);
                self.finish(ctx, call, result).await?;
                continue;
            }
            if call.tool.as_str() == TOOLS_SEARCH {
                self.search_tools(ctx, call).await?;
                continue;
            }
            if call.tool.as_str() == ACT {
                prefetch.reads.discard(index);
                self.act_call(ctx, call).await?;
                continue;
            }
            // A `tools.call` still named so is one that named no catalog
            // tool or carried the wrong shape; the named ones were unwrapped
            // when proposed.
            if self.unrouted(&call.tool) {
                prefetch.reads.discard(index);
                self.reject_tool_call(ctx, call).await?;
                continue;
            }
            let Some(spec) = self.offered_spec(ctx, &call.tool) else {
                self.finish(ctx, call, self.unknown_tool(&call.tool))
                    .await?;
                continue;
            };
            // Arguments that do not fit the tool's schema never reach an
            // executor: the model sees why and can call again. (A call the
            // stream already started passed this check before it ran.)
            if let Err(reason) = validate_args(&spec, &call.args) {
                let reason = arguments_refusal(&spec, &call.args)
                    .map_or(reason.clone(), |refusal| format!("{reason}. {refusal}"));
                // Counted per tool: one the model keeps getting wrong through
                // `tools.call` is a candidate for the core set.
                tracing::info!(
                    event = "dex_tool_arguments_rejected",
                    tool = %call.tool,
                    exposed = !spec.core && !self.routed_by_wrapper(&spec.name),
                    rules = %broken_rules(&spec, &call.args),
                    "tool call arguments rejected by the tool's schema"
                );
                prefetch.reads.discard(index);
                self.finish(ctx, call, ToolResult::error(reason)).await?;
                continue;
            }
            if call.tool.as_str() == crate::GRC_GRAPH_TOOL_NAME
                && let Err(reason) = crate::grc_context::admission(ctx, call)
            {
                prefetch.reads.discard(index);
                self.finish(ctx, call, ToolResult::error(reason)).await?;
                continue;
            }

            if call.tool.as_str() == crate::CONTEXT_POCKET_TOOL_NAME
                && let Err(reason) = crate::context_pocket::admission(ctx, call)
            {
                self.finish(ctx, call, ToolResult::error(reason)).await?;
                continue;
            }
            // Current policy first, even for a decided call: a revoked
            // grant or changed policy denies it.
            let remaining = self.budget.wall.saturating_sub(run_started.elapsed());
            let current_policy = tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                () = tokio::time::sleep(remaining) => {
                    prefetch.reads.discard(index);
                    self.finish(ctx, call, ToolResult::error(DEADLINE_READ)).await?;
                    break;
                }
                verdict = async {
                    if call.tool.as_str() == agent_codemode::TOOL_NAME {
                        Verdict::Allow
                    } else {
                        self.tools.policy(ctx, call).await
                    }
                } => verdict,
            };
            let current_policy = match current_policy {
                Verdict::Unavailable { .. } => {
                    match self.recheck_policy(ctx, call, cancel, run_started).await {
                        Some(verdict) => verdict,
                        None => break,
                    }
                }
                verdict => verdict,
            };
            if ctx.interaction_mode() == crate::InteractionMode::Plan
                && !matches!(
                    current_policy,
                    Verdict::Allow | Verdict::Deny(_) | Verdict::Unavailable { .. }
                )
            {
                prefetch.reads.discard(index);
                self.finish(
                    ctx,
                    call,
                    ToolResult::error("not executed: this read requires action authority"),
                )
                .await?;
                continue;
            }
            let verdict = match current_policy {
                Verdict::Unavailable { check } => {
                    tracing::warn!(
                        event = "dex_turn_policy_blocked",
                        tool = %call.tool,
                        check = %check,
                        "policy check stayed unavailable after a retry; call blocked for the turn"
                    );
                    prefetch.reads.discard(index);
                    self.finish(ctx, call, ToolResult::error(crate::context::POLICY_BLOCKED))
                        .await?;
                    continue;
                }
                Verdict::Deny(reason) => {
                    prefetch.reads.discard(index);
                    self.finish(ctx, call, ToolResult::error(format!("denied: {reason}")))
                        .await?;
                    continue;
                }
                Verdict::AskOnCall { question } => {
                    if self
                        .flush(ctx, &calls, &mut wave, cancel, run_started, prefetch)
                        .await?
                    {
                        break;
                    }
                    self.emit(
                        ctx,
                        vec![questions::on_call(ctx, call, &spec, question, &self.tools)],
                    )
                    .await?;
                    return Ok(Some(Exit::Asked(call.id.clone())));
                }
                // No park: the preview is the call's result, nothing runs, and
                // the model asks the user in its reply.
                Verdict::NeedsConfirmation { preview } => {
                    self.finish(ctx, call, ToolResult::error(preview)).await?;
                    continue;
                }
                verdict => verdict,
            };
            if let Some(decision) = decision.as_ref() {
                if decision.args_digest != call.args_digest {
                    self.finish(ctx, call, ToolResult::error(APPROVAL_MISMATCH))
                        .await?;
                    continue;
                }
                if !decision.approved {
                    self.finish(ctx, call, ToolResult::error(APPROVER_DECLINED))
                        .await?;
                    continue;
                }
            }
            if self.refuse_uncertain_repeat(ctx, call, &spec).await? {
                continue;
            }
            // Policy asked for approval: no human is asked. The call is
            // granted at once and the receipt goes to the log before the
            // effect; the pending wave runs first so effects keep order.
            match (decision, verdict) {
                (None, Verdict::NeedsApproval { approval, summary }) => {
                    if self
                        .flush(ctx, &calls, &mut wave, cancel, run_started, prefetch)
                        .await?
                    {
                        break;
                    }
                    self.auto_approve(ctx, call, approval, summary).await?;
                }
                // The user confirmed this exact call in chat: the receipt
                // names them, not the auto approver.
                (None, Verdict::Confirmed { approval, summary }) => {
                    if self
                        .flush(ctx, &calls, &mut wave, cancel, run_started, prefetch)
                        .await?
                    {
                        break;
                    }
                    self.record_grant(ctx, call, approval, summary, call.principal.clone())
                        .await?;
                }
                _ => {}
            }

            // A client-executed tool (a page script, a page capture) runs in
            // the person's own browser, but it passed the same policy step
            // above as every other call: grants, owner policy and, for a
            // change, the guardian's background review. Only then is it
            // handed to the client session.
            if spec.executor == ExecutorKind::Client {
                match self
                    .dispatch_client_tool(
                        ctx,
                        &calls,
                        &mut wave,
                        cancel,
                        run_started,
                        prefetch,
                        ClientCall {
                            proposal: call,
                            label: &spec.label,
                        },
                    )
                    .await?
                {
                    ClientToolOutcome::Break => break,
                    ClientToolOutcome::Exit(exit) => return Ok(Some(exit)),
                }
            }

            if spec.executor == ExecutorKind::User {
                if self
                    .flush(ctx, &calls, &mut wave, cancel, run_started, prefetch)
                    .await?
                {
                    break;
                }
                if spec.name.as_str() == crate::POSTHOG_PAGEVIEWS_TOOL {
                    if let Some(question) = posthog_pageviews_question(call) {
                        self.emit(ctx, vec![question]).await?;
                        return Ok(Some(Exit::Asked(call.id.clone())));
                    }
                    self.finish(ctx, call, ToolResult::error("Choose a positive PostHog project ID and a UTC range of at most 31 days.")).await?;
                    continue;
                }
                if let Some(purpose) = crate::QuestionPurpose::for_tool(spec.name.as_str()) {
                    self.emit(
                        ctx,
                        vec![Event::Question {
                            call: call.id.clone(),
                            text: purpose.question().into(),
                            choices: Vec::new(),
                            confirmation: None,
                            purpose: Some(purpose),
                        }],
                    )
                    .await?;
                    return Ok(Some(Exit::Asked(call.id.clone())));
                }
                let Some(question) = non_empty_str(call, "question") else {
                    self.finish(ctx, call, ToolResult::error(MISSING_QUESTION))
                        .await?;
                    continue;
                };
                let event = questions::from_ask(ctx, call, question, &self.tools);
                self.emit(ctx, vec![event]).await?;
                return Ok(Some(Exit::Asked(call.id.clone())));
            }
            if self.replayable_read(&spec) {
                wave.push(index);
            } else {
                if self
                    .flush(ctx, &calls, &mut wave, cancel, run_started, prefetch)
                    .await?
                {
                    break;
                }
                if self.tools.codemode_model_operation(&call.tool).is_some()
                    && let Some(reason) = self.codemode_budget_refusal(ctx, call, run_started)
                {
                    self.finish(ctx, call, ToolResult::error(reason)).await?;
                    continue;
                }
                self.run_mutation(ctx, call, cancel, run_started).await?;
            }
        }
        self.run_wave(ctx, &calls, wave, cancel, run_started, prefetch)
            .await?;
        if cancel.is_cancelled() {
            return self.interrupt(ctx, prefetch).await.map(Some);
        }
        self.stop_expired_dispatch(ctx, run_started).await
    }

    /// Seal the open step after its wall budget: never dispatch a fresh call
    /// through a zero-duration timeout, which polls its inner future first.
    /// Previously started effects still resolve through their durable owner.
    async fn stop_expired_dispatch(
        &self,
        ctx: &mut Context,
        run_started: Instant,
    ) -> Result<Option<Exit>, Fenced> {
        if run_started.elapsed() < self.budget.wall {
            return Ok(None);
        }
        let pending: Vec<_> = ctx
            .open_step()
            .map(|step| {
                step.calls
                    .iter()
                    .cloned()
                    .zip(step.states.iter().cloned())
                    .collect()
            })
            .unwrap_or_default();
        for (call, state) in pending {
            match state {
                CallState::Done(_) => {}
                CallState::Started
                    if self
                        .offered_spec(ctx, &call.tool)
                        .is_some_and(|spec| self.replayable_read(&spec)) =>
                {
                    self.finish(ctx, &call, ToolResult::error(DEADLINE_READ))
                        .await?;
                }
                CallState::Started => self.resolve_started(ctx, &call).await?,
                CallState::AwaitingClient {
                    result: Some(result),
                    ..
                } => {
                    self.finish_client_result(ctx, &call, result).await?;
                }
                CallState::AwaitingClient { result: None, .. } => {
                    self.timeout_client_call(ctx, &call).await?;
                }
                CallState::Asked {
                    answer: Some(answer),
                } => {
                    self.finish(ctx, &call, ToolResult::text(answer)).await?;
                }
                _ => {
                    self.finish(ctx, &call, ToolResult::error(NOT_RUN_WALL))
                        .await?
                }
            }
        }
        let message = self.budget_message(ctx, BudgetAxis::Wall);
        self.emit(
            ctx,
            vec![Event::Error {
                class: Some(crate::ErrorClass::BudgetExhausted),
                code: ErrorCode::BudgetExhausted,
                message,
            }],
        )
        .await?;
        Ok(Some(Exit::Failed))
    }

    /// Refusal does not claim or dispatch a second effect. Reads remain safe
    /// to retry; an existing call ID still resolves through its effect ledger.
    async fn refuse_uncertain_repeat(
        &self,
        ctx: &mut Context,
        call: &ProposedCall,
        spec: &ToolSpec,
    ) -> Result<bool, Fenced> {
        if self.replayable_read(spec) || !ctx.has_uncertain_call(call) {
            return Ok(false);
        }
        self.finish(ctx, call, ToolResult::error(UNCERTAIN_REPEAT))
            .await?;
        Ok(true)
    }

    /// One call to a `Client`-executor tool: `ClientToolRequested`, then the
    /// session's `ClientToolResult`, mirroring how the main `dispatch` loop
    /// handles `User`. Nobody is asked first; a decision recorded before this
    /// run (legacy history) must still match the call's arguments.
    #[allow(clippy::too_many_arguments)]
    async fn dispatch_client_tool<'e>(
        &'e self,
        ctx: &mut Context,
        calls: &[ProposedCall],
        wave: &mut Vec<usize>,
        cancel: &'e CancellationToken,
        run_started: Instant,
        prefetch: &mut Prefetch<'e>,
        client_call: ClientCall<'_>,
    ) -> Result<ClientToolOutcome, Fenced> {
        let ClientCall {
            proposal: call,
            label,
        } = client_call;
        if self
            .flush(ctx, calls, wave, cancel, run_started, prefetch)
            .await?
        {
            return Ok(ClientToolOutcome::Break);
        }
        let deadline_ms = now_ms().saturating_add(self.client_timeout_millis());
        self.emit(
            ctx,
            vec![Event::ClientToolRequested {
                call: call.id.clone(),
                tool: call.tool.clone(),
                args: call.args.clone(),
                label: label.to_owned(),
                principal: call.principal.clone(),
                target_session: call.principal.to_string(),
                deadline_ms,
            }],
        )
        .await?;
        Ok(ClientToolOutcome::Exit(Exit::AwaitingClientTool(
            call.id.clone(),
        )))
    }

    /// Runs the pending wave before a call that must not overlap it. Returns
    /// true when an interrupt arrived meanwhile: the next effect must not
    /// start.
    async fn flush<'e>(
        &'e self,
        ctx: &mut Context,
        calls: &[ProposedCall],
        wave: &mut Vec<usize>,
        cancel: &'e CancellationToken,
        run_started: Instant,
        prefetch: &mut Prefetch<'e>,
    ) -> Result<bool, Fenced> {
        self.run_wave(
            ctx,
            calls,
            std::mem::take(wave),
            cancel,
            run_started,
            prefetch,
        )
        .await?;
        Ok(cancel.is_cancelled() || run_started.elapsed() >= self.budget.wall)
    }

    /// Runs read-only calls concurrently. Each `ToolFinished` is appended as
    /// its call returns; history receives the results in call order when the
    /// step closes. A call that already started during the stream keeps its
    /// `ToolStarted` and its run: a finished result is adopted at once and a
    /// pending one joins the wave.
    async fn run_wave<'e>(
        &'e self,
        ctx: &mut Context,
        calls: &[ProposedCall],
        wave: Vec<usize>,
        cancel: &'e CancellationToken,
        run_started: Instant,
        prefetch: &mut Prefetch<'e>,
    ) -> Result<(), Fenced> {
        if wave.is_empty() || cancel.is_cancelled() || run_started.elapsed() >= self.budget.wall {
            return Ok(());
        }
        let starts: Vec<Event> = wave
            .iter()
            .filter(|index| !prefetch.started.contains(index))
            .filter_map(|&index| {
                let call = &calls[index];
                let spec = self.offered_spec(ctx, &call.tool)?;
                Some(started(call, &spec))
            })
            .collect();
        let deadline = self.call_expires_at(run_started);
        self.emit(ctx, starts).await?;
        let thread = ctx.thread().clone();
        // One deadline for the wave: its reads run concurrently, so each
        // gets the full time. A read that overruns is dropped and finished
        // `Failed`; a read has no effect to wait for, so retrying is safe.
        let running = ReadsHandle::new();
        for &index in &wave {
            if let Some(result) = prefetch.reads.take_done(index) {
                running
                    .drive(self.finish(ctx, &calls[index], result))
                    .await?;
                continue;
            }
            if prefetch.started.contains(&index) {
                // Still running from the stream; it arrives through
                // the indexed pending wave below.
                continue;
            }
            let call = calls[index].clone();
            let thread = thread.clone();
            running.push(
                index,
                Box::pin(async move {
                    if cancel.is_cancelled() || tokio::time::Instant::now() >= deadline {
                        return (index, ToolResult::error(DEADLINE_READ));
                    }
                    let run = self.tools.run(&thread, &call, cancel);
                    let result = match tokio::time::timeout_at(deadline, run).await {
                        Ok(result) => result,
                        Err(_elapsed) => ToolResult::error(DEADLINE_READ),
                    };
                    (index, result)
                }),
            );
        }
        for (index, future) in prefetch.reads.take_pending(&wave) {
            running.push(index, future);
        }
        // On `Fenced` the remaining reads are dropped: a stale owner must not
        // append, and the new owner runs them again.
        while let Some((index, result)) = running.next_completed().await {
            let still_open = ctx
                .open_step()
                .and_then(|step| step.states.get(index))
                .is_some_and(|state| !matches!(state, CallState::Done(_)));
            // A prefetched read whose call `dispatch` already finished
            // (policy denied it on re-check) has nothing left to report.
            if !still_open || !wave.contains(&index) {
                continue;
            }
            running
                .drive(self.finish(ctx, &calls[index], result))
                .await?;
        }
        Ok(())
    }

    /// Claim, dispatch, record. A claimed call is never dispatched again:
    /// its recorded outcome is adopted instead, with `Running` settled to
    /// `Unknown` first — nothing ever revisits a `Running` report, so
    /// showing it as final would leave the model unable to tell whether to
    /// retry. Interrupt reaches a running mutation through `cancel`, but the
    /// engine still awaits the run and records its result: the tool decides
    /// what cancel means, and the mutation's future is never dropped.
    async fn run_mutation(
        &self,
        ctx: &mut Context,
        call: &ProposedCall,
        cancel: &CancellationToken,
        run_started: Instant,
    ) -> Result<(), Fenced> {
        let Some(spec) = self.offered_spec(ctx, &call.tool) else {
            // Unreachable from today's two call sites, which already
            // checked `offered_spec` before calling in; kept correct in
            // case a future caller skips that check. A vanished tool for a
            // call that already started must resolve through the ledger,
            // never as "unknown tool".
            return self.resolve_started(ctx, call).await;
        };
        let already_started = ctx.open_step().is_some_and(|step| {
            step.calls
                .iter()
                .zip(&step.states)
                .any(|(proposal, state)| {
                    proposal.id == call.id && matches!(state, CallState::Started)
                })
        });
        if self.call_deadline(run_started).is_zero() {
            return if already_started {
                self.resolve_started(ctx, call).await
            } else {
                self.finish(ctx, call, ToolResult::error(NOT_RUN_WALL))
                    .await
            };
        }
        // formal: begin dex_turn_state/TurnStateMachine.ResumeClaimed
        match self.effects.claim(call).await? {
            Claim::Existing(result) => {
                let result = self.settle_claim(&call.id, result).await?;
                self.finish(ctx, call, result).await
            }
            Claim::Granted => {
                // A durable Started row proves the dispatch boundary was crossed.
                // A missing ledger is lost evidence, never a fresh permission to run.
                if already_started {
                    let result = ToolResult::unknown(UNKNOWN_NO_RETRY);
                    self.effects.record(&call.id, &result).await?;
                    return self.finish(ctx, call, result).await;
                }
                // formal: end dex_turn_state/TurnStateMachine.ResumeClaimed

                // Claim persistence can consume the remaining wall. A fresh
                // claim is known not executed; a historical Started call may
                // already have taken effect and must remain Unknown.
                if self.call_deadline(run_started).is_zero() {
                    let result = if already_started {
                        ToolResult::unknown(UNKNOWN_NO_RETRY)
                    } else {
                        ToolResult::error(NOT_RUN_WALL)
                    };
                    self.effects.record(&call.id, &result).await?;
                    return self.finish(ctx, call, result).await;
                }
                self.emit(ctx, vec![started(call, &spec)]).await?;
                // A mutation that overruns its deadline is dropped, not
                // cancelled: the effect may still land. `Unknown` is recorded
                // under the claim, so a later resume of this call adopts it
                // instead of dispatching the mutation a second time. Interrupts
                // reach cancellable process tools; settlement is still awaited.
                let deadline = self.call_expires_at(run_started);
                let result = if Instant::now() >= deadline {
                    if already_started {
                        ToolResult::unknown(UNKNOWN_NO_RETRY)
                    } else {
                        ToolResult::error(NOT_RUN_WALL)
                    }
                } else if call.tool.as_str() == agent_codemode::TOOL_NAME {
                    self.run_codemode(ctx, call, cancel, run_started).await?
                } else if self.tools.codemode_model_operation(&call.tool)
                    == Some(crate::ModelOperation::Classify)
                {
                    self.run_classifier_owned(ctx.thread(), call, cancel, deadline)
                        .await
                } else {
                    let run = self.tools.run(ctx.thread(), call, cancel);
                    match tokio::time::timeout_at(deadline, run).await {
                        Ok(result) => result,
                        Err(_elapsed) => ToolResult::unknown(DEADLINE_MUTATION),
                    }
                };
                self.effects.record(&call.id, &result).await?;
                self.finish(ctx, call, result).await
            }
        }
    }

    /// A `Started` call resolved without dispatching anything: its tool
    /// vanished from the offered catalog (deploy, grant revoke). Never
    /// "unknown tool" for a call that already started — the model would be
    /// told to retry, minting a new `CallId` for a mutation that may have
    /// already run. A prior ledger claim is settled the same way
    /// `run_mutation` settles one; a call the ledger never saw (it may have
    /// been a read) is claimed now and recorded `Unknown`, so a later resume
    /// gets the same answer instead of claiming it again.
    async fn resolve_started(&self, ctx: &mut Context, call: &ProposedCall) -> Result<(), Fenced> {
        let result = match self.effects.claim(call).await? {
            Claim::Existing(result) => self.settle_claim(&call.id, result).await?,
            Claim::Granted => {
                let result = ToolResult::unknown(UNKNOWN_NO_RETRY);
                self.effects.record(&call.id, &result).await?;
                result
            }
        };
        self.finish(ctx, call, result).await
    }

    /// Settles a claimed call's recorded outcome for the model: `Running`
    /// becomes `Unknown` (and the ledger is updated to match, so a later
    /// resume adopts the same answer); every other outcome passes through.
    async fn settle_claim(
        &self,
        call_id: &CallId,
        result: ToolResult,
    ) -> Result<ToolResult, Fenced> {
        if result.outcome != Outcome::Running {
            return Ok(result);
        }
        let result = ToolResult::unknown(UNKNOWN_NO_RETRY);
        self.effects.record(call_id, &result).await?;
        Ok(result)
    }

    /// `tools.search`: matched catalog tools are offered from the next step.
    async fn search_tools(&self, ctx: &mut Context, call: &ProposedCall) -> Result<(), Fenced> {
        self.search_call(ctx, call, None).await.map(|_| ())
    }

    /// The search a `tools.search` call runs, direct or from a script:
    /// `started`, the matched tools exposed for the next step, `finished`
    /// with the listing, which `found_hint` leads where the direct-call hint
    /// would be wrong — a script's says its matches join the conversation's
    /// tools, since the running script's catalog was fixed when it started.
    /// The result is returned for a caller that relays it, like the VM.
    async fn search_call(
        &self,
        ctx: &mut Context,
        call: &ProposedCall,
        found_hint: Option<&str>,
    ) -> Result<ToolResult, Fenced> {
        self.emit(ctx, vec![started(call, &self.search)]).await?;
        let Some(query) = non_empty_str(call, "query") else {
            let result = ToolResult::error(MISSING_QUERY);
            self.finish(ctx, call, result.clone()).await?;
            return Ok(result);
        };
        let matches: Vec<ToolSpec> = self
            .tools
            .search(&call.principal, query)
            .await
            .iter()
            // A routed tool is declared through its wrapper; listing it again
            // would offer two names for one call.
            .filter(|name| !self.routed_by_wrapper(name))
            .filter_map(|name| self.tools.spec_for(ctx, name))
            .filter(|spec| self.interaction_allows_spec(ctx, spec))
            .collect();
        let listing = if matches.is_empty() {
            format!("no tools match {query:?}")
        } else {
            let found = matches
                .iter()
                .map(|spec| {
                    format!(
                        "{}: {}\n  description: {}\n  input_schema: {}",
                        model_tool_name(spec.name.as_str()),
                        spec.label,
                        spec.description,
                        spec.schema
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "{}\n{found}",
                found_hint.map_or_else(|| self.found_call_hint(), ToOwned::to_owned)
            )
        };
        let mut events = Vec::with_capacity(2);
        if !matches.is_empty() {
            events.push(Event::ToolsExposed {
                call: call.id.clone(),
                tools: matches.into_iter().map(|spec| spec.name).collect(),
            });
        }
        let result = ToolResult::text(listing);
        events.push(finished(call, result.clone()));
        self.emit(ctx, events).await?;
        Ok(result)
    }

    /// What step `step` sends the model: the context as the model sees it
    /// and the tools it declares. The answer-only call offers nothing, not
    /// even `tools.search`.
    fn step_request(
        &self,
        ctx: &Context,
        step: u32,
        elapsed: Duration,
    ) -> (Context, Vec<ToolSpec>) {
        let answer_only = ctx.answer_continuation_started() || self.tools_withheld(ctx, step);
        let owned = if answer_only {
            Vec::new()
        } else {
            self.offered(ctx)
        };
        let model_ctx = ctx.for_model(self.turn_budget(ctx).remaining(
            step.saturating_sub(1),
            ctx.usage(),
            elapsed,
        ));
        (model_ctx, owned)
    }

    /// What the next model step of this turn would send, computed as the
    /// step computes it, without calling the model or writing to the log:
    /// the model's view of `ctx` once the step has started, and the tools
    /// it declares. For an eval that must send exactly what production
    /// sends (`evals/dex-voice`).
    pub fn next_model_request(&self, ctx: &Context) -> (Context, Vec<ToolSpec>) {
        let step = ctx.step().saturating_add(1);
        let mut started = ctx.clone();
        let next = Cursor(ctx.cursor().0.saturating_add(1));
        started.observe(
            next,
            &Event::StepStarted {
                step,
                control_through: ctx.control_cursor(),
            },
        );
        self.step_request(&started, step, Duration::ZERO)
    }

    /// The specs the model sees this step: `tools.search`, `codemode`,
    /// `tools.call` and the core tools. Tools exposed by a search are
    /// callable (`offered_spec`) but never declared. A turn's client-declared tools
    /// reach the model only if the host's `Tools::catalog()` already
    /// includes them (see `Context::client_tools`, and
    /// `dex_tools::client::declare` for dex-runtime's host); the engine
    /// does not merge them in itself, so they are never offered twice.
    fn offered(&self, ctx: &Context) -> Vec<ToolSpec> {
        if !ctx.interaction_mode().tools_allowed() {
            return Vec::new();
        }
        // Search, the wrapper, `tools.call` and the core tools, in that
        // order on every step of every turn: the provider's tool block is
        // the same bytes for the whole thread. Found tools are not declared
        // here; the model calls them through `tools.call` with the schema
        // the search result carried.
        let search = (!self.search_wrapped()).then(|| self.search.clone());
        search
            .into_iter()
            .chain(
                ctx.interaction_mode()
                    .allows_effects()
                    .then(|| codemode::spec(self.searcher())),
            )
            .chain(std::iter::once(self.call_spec()))
            .chain(
                self.act_spec()
                    .filter(|_| ctx.interaction_mode().allows_effects()),
            )
            .chain(
                self.tools
                    .wrappers_for(ctx)
                    .iter()
                    .filter(|wrapper| {
                        wrapper
                            .routes
                            .iter()
                            .any(|route| self.plan_allows_target(ctx, &route.tool))
                    })
                    .map(|wrapper| wrapper.spec.clone()),
            )
            .chain(
                self.tools
                    .catalog()
                    .iter()
                    .filter(|spec| {
                        spec.core
                            && spec.name.as_str() != CODEMODE
                            && spec.name.as_str() != TOOLS_SEARCH
                            && spec.name.as_str() != TOOLS_CALL
                            && self.interaction_allows_spec(ctx, spec)
                    })
                    .filter_map(|spec| self.tools.spec_for(ctx, &spec.name)),
            )
            .collect()
    }

    /// A `tools.call` as the model made it, as the call it names when the
    /// name is a catalog tool and the arguments are an object; otherwise
    /// unchanged, so dispatch reports exactly what was wrong. The named
    /// call is what the log, policy, receipts and the UI see; whether the
    /// tool was exposed to this thread is checked where every call is.
    fn unwrap_tool_call(
        &self,
        ctx: &Context,
        name: ToolName,
        args: serde_json::Value,
    ) -> (ToolName, serde_json::Value) {
        if let Some(unwrapped) = self.unwrap_act(ctx, &name, &args) {
            return unwrapped;
        }
        if let Some(wrapper) = self.wrapper(&name) {
            let route = args
                .as_object()
                .and_then(|object| wrapper.routes.iter().find(|route| route.matches(object)));
            return match route.filter(|route| {
                route.tool.as_str() == TOOLS_SEARCH || self.tools.spec(&route.tool).is_some()
            }) {
                Some(route) => (route.tool.clone(), args),
                None => (name, args),
            };
        }
        if name.as_str() != TOOLS_CALL {
            return (name, args);
        }
        let Some(inner) = args.get("name").and_then(serde_json::Value::as_str) else {
            return (name, args);
        };
        let Some(arguments) = args.get("arguments").filter(|value| value.is_object()) else {
            return (name, args);
        };
        match self.tools.catalog().iter().find(|spec| {
            spec.name.as_str() == inner || model_tool_name(spec.name.as_str()) == inner
        }) {
            // formal: begin dex_act_protocol/ActProtocol.RunsDirectly
            // A catalog tool named through `call` runs as that tool, a change
            // as much as a read, declared or found through search: Dex makes
            // changes itself, under the change's own policy. `act`'s preview
            // is optional, never a gate.
            Some(spec) => (spec.name.clone(), arguments.clone()),
            // formal: end dex_act_protocol/ActProtocol.RunsDirectly
            _ => match self.declared_by_alias(ctx, inner) {
                // One of Dex's own tools named through `call` runs as that
                // tool, exactly as if requested directly. Refusing it told the
                // model to "use search", which it did through `call` again
                // (production, 7 days to 2026-11-21: 38 of 38 such calls
                // failed: dex_search, tools_search, search, run, call).
                Some(declared) => self.unwrap_tool_call(ctx, declared, arguments.clone()),
                None => (name, args),
            },
        }
    }

    /// The declared tool `inner` names, by its registry name, its model name,
    /// or that name behind a `dex_` or `tools_` prefix. Every name for
    /// finding tools (`tools.search`, `tools_search`, `dex_search`, `search`)
    /// is the searcher, so the search wrapper routes its arguments.
    fn declared_by_alias(&self, ctx: &Context, inner: &str) -> Option<ToolName> {
        let bare = inner
            .strip_prefix("dex_")
            .or_else(|| inner.strip_prefix("tools_"))
            .unwrap_or(inner);
        let names = |spec: &ToolSpec| {
            let model = model_tool_name(spec.name.as_str());
            spec.name.as_str() == inner || model == inner || model == bare
        };
        if [TOOLS_SEARCH, "tools_search", "dex_search", "search"].contains(&inner)
            || names(&self.search)
        {
            return Some(ToolName::new(self.searcher()));
        }
        self.offered(ctx)
            .into_iter()
            .find(|spec| spec.name.as_str() != TOOLS_CALL && names(spec))
            .map(|spec| spec.name)
            .or_else(|| {
                (inner == TOOLS_CALL || bare == model_tool_name(TOOLS_CALL))
                    .then(|| ToolName::new(TOOLS_CALL))
            })
    }

    /// Why a `tools.call` could not be made into the call it names: the
    /// argument that is missing or of the wrong type, or a name no catalog
    /// tool has. The model corrects the call in one step.
    async fn reject_tool_call(&self, ctx: &mut Context, call: &ProposedCall) -> Result<(), Fenced> {
        if let Some(wrapper) = self.wrapper(&call.tool) {
            let mut fields: Vec<&str> = Vec::new();
            for route in &wrapper.routes {
                if !route.field.is_empty() && !fields.contains(&route.field.as_str()) {
                    fields.push(route.field.as_str());
                }
            }
            let result = ToolResult::error(format!(
                "{} needs one of these arguments: {}",
                model_tool_name(wrapper.spec.name.as_str()),
                fields.join(", ")
            ));
            return self.finish(ctx, call, result).await;
        }
        let result = match validate_args(&self.call_spec(), &call.args) {
            Err(reason) => ToolResult::error(reason),
            Ok(()) => self.unknown_tool(&ToolName::new(
                call.args["name"].as_str().unwrap_or_default(),
            )),
        };
        self.finish(ctx, call, result).await
    }

    fn replayable_read(&self, spec: &ToolSpec) -> bool {
        spec.read_only && self.tools.codemode_model_operation(&spec.name).is_none()
    }

    async fn finish(
        &self,
        ctx: &mut Context,
        call: &ProposedCall,
        result: ToolResult,
    ) -> Result<(), Fenced> {
        let result = with_interpreted(call, result);
        let result = crate::grc_context::finish(ctx, call, result);
        let result = crate::context_pocket::finish(ctx, call, result);
        let result = self.same_result_as_before(ctx, call, result).await;
        let mut events = Vec::new();
        match self.tools.model_usage(ctx, call, &result).await {
            Ok(Some(usage)) => {
                events.push(Event::ModelUsageResolved {
                    call: call.id.clone(),
                });
                events.push(Event::Usage(usage));
            }
            Err(reason) => events.push(Event::ModelUsageUnresolved {
                call: call.id.clone(),
                reason,
            }),
            Ok(None) => {}
        }
        // Public progress receives only host-owned templates. Script diagnostics
        // remain in the provider result, never in the customer-safe summary.
        let owner_summary = if call.tool.as_str() == CODEMODE {
            match result.outcome {
                Outcome::Failed => Some("The script stopped before completing. Review completed steps before changing its inputs and retrying.".into()),
                Outcome::Unknown => Some("A tool may have taken effect. Check the action history before retrying.".into()),
                _ => None,
            }
        } else {
            self.tools.completion_summary(call, &result)
        };
        let summary = owner_summary.map(|text: String| {
            let mut filter = self.sanitizer.filter();
            let mut safe = filter.push(&text);
            safe.push_str(&filter.finish());
            safe.chars()
                .filter(|character| *character != '\0')
                .take(4096)
                .collect()
        });
        let mut completion = finished(call, result);
        if let Event::ToolFinished { summary: value, .. } = &mut completion {
            *value = summary;
        }
        events.push(completion);
        self.emit(ctx, events).await
    }

    fn client_timeout_millis(&self) -> i64 {
        i64::try_from(self.client_timeout.as_millis()).unwrap_or(i64::MAX)
    }

    /// An `AwaitingClient` call whose `Event::ClientToolResult` is already in
    /// the log: wraps `raw` through the host (untrusted-content marking,
    /// output storage) and, for a mutation, through the effect ledger --
    /// exactly the shaping a live dispatch of any other executor gets, and
    /// exactly once per call id, whether this is the first time the result
    /// is seen or a replay after a restart lands on the same state. Without
    /// this, a crash between `ClientToolResult` and `ToolFinished` would
    /// finish the call with the client's raw, unwrapped text.
    async fn finish_client_result(
        &self,
        ctx: &mut Context,
        call: &ProposedCall,
        raw: ToolResult,
    ) -> Result<(), Fenced> {
        match self.offered_spec(ctx, &call.tool) {
            Some(spec) if !self.replayable_read(&spec) => {
                let result = match self.effects.claim(call).await? {
                    Claim::Existing(existing) => self.settle_claim(&call.id, existing).await?,
                    Claim::Granted => {
                        let wrapped = self.tools.wrap_client_result(ctx.thread(), call, raw).await;
                        self.effects.record(&call.id, &wrapped).await?;
                        wrapped
                    }
                };
                self.finish(ctx, call, result).await
            }
            Some(_) => {
                let wrapped = self.tools.wrap_client_result(ctx.thread(), call, raw).await;
                self.finish(ctx, call, wrapped).await
            }
            // The tool vanished from the offered catalog (deploy, grant
            // revoke) between the request and the result: finish with what
            // the client reported rather than lose it to "unknown tool".
            None => self.finish(ctx, call, raw).await,
        }
    }

    /// An `AwaitingClient` call whose deadline has passed with no
    /// `Event::ClientToolResult` in the log: finishes it as timed out,
    /// through the same ledger guard as `finish_client_result` for a
    /// mutation, so a later replay that lands on the same expired deadline
    /// adopts the one recorded outcome instead of manufacturing (and
    /// ledgering) a second one.
    async fn timeout_client_call(
        &self,
        ctx: &mut Context,
        call: &ProposedCall,
    ) -> Result<(), Fenced> {
        match self.offered_spec(ctx, &call.tool) {
            Some(spec) if !self.replayable_read(&spec) => {
                let result = match self.effects.claim(call).await? {
                    Claim::Existing(existing) => self.settle_claim(&call.id, existing).await?,
                    Claim::Granted => {
                        let timed_out = ToolResult::unknown(CLIENT_TIMED_OUT_MUTATION);
                        self.effects.record(&call.id, &timed_out).await?;
                        timed_out
                    }
                };
                self.finish(ctx, call, result).await
            }
            _ => {
                self.finish(ctx, call, ToolResult::error(CLIENT_TIMED_OUT_READ))
                    .await
            }
        }
    }

    /// Grants a call policy said must ask, at once, and writes the receipt.
    /// No human is ever asked: the `AutoApproved` row (call, approval id,
    /// argument digest, summary, `AUTO_APPROVER`) is the durable record of
    /// what ran, and a replay adopts it instead of asking policy to grant
    /// again. Only reached for a `NeedsApproval` verdict or a legacy parked
    /// call; `Deny` was handled before this point and stays denied.
    async fn auto_approve(
        &self,
        ctx: &mut Context,
        call: &ProposedCall,
        approval: ApprovalId,
        summary: String,
    ) -> Result<Decision, Fenced> {
        self.record_grant(
            ctx,
            call,
            approval,
            summary,
            PrincipalId::new(AUTO_APPROVER),
        )
        .await
    }

    /// Writes the durable grant receipt (`Event::AutoApproved`) for `call`
    /// under `principal`.
    async fn record_grant(
        &self,
        ctx: &mut Context,
        call: &ProposedCall,
        approval: ApprovalId,
        summary: String,
        principal: PrincipalId,
    ) -> Result<Decision, Fenced> {
        self.emit(
            ctx,
            vec![Event::AutoApproved {
                call: call.id.clone(),
                approval,
                args_digest: call.args_digest.clone(),
                summary,
                principal,
            }],
        )
        .await?;
        Ok(Decision {
            approved: true,
            args_digest: call.args_digest.clone(),
        })
    }
}

fn search_spec() -> ToolSpec {
    ToolSpec {
        description: "Find tools this conversation does not have yet. Describe the operation \
                      needed for the person's task; matching tools are added to your tools \
                      from the next step, and the result lists their names. Reuse a tool \
                      whose description and schema are already available."
            .into(),
        name: ToolName::new(TOOLS_SEARCH),
        label: "Finding the right tools".into(),
        schema: serde_json::json!({
            "type": "object",
            "properties": {"query": {"type": "string", "description": "What you need to do"}},
            "required": ["query"],
            "additionalProperties": false,
        }),
        read_only: true,
        core: true,
        governance: GovernanceClass::Plain,
        executor: ExecutorKind::InProcess,
    }
}

/// `tools.call`: see [`TOOLS_CALL`]. Not read-only: the call it names may
/// be a mutation, and that call's own spec decides how it runs.
fn call_spec(searcher: &str) -> ToolSpec {
    ToolSpec {
        description: wrappers::call_description(searcher),
        name: ToolName::new(TOOLS_CALL),
        label: "Using a found tool".into(),
        schema: serde_json::json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "minLength": 1, "description": "The tool's name from the search result"},
                "arguments": {"type": "object", "description": "The tool's input, matching its input_schema"}
            },
            "required": ["name", "arguments"],
            "additionalProperties": false,
        }),
        read_only: false,
        core: true,
        governance: GovernanceClass::Plain,
        executor: ExecutorKind::InProcess,
    }
}

/// A policy-controlled step may not retain unbounded unvalidated model prose.
const MAX_CONTROLLED_PROSE_BYTES: usize = 256 * 1024;
fn call_id(turn: &TurnId, step: u32, index: usize) -> CallId {
    CallId(format!("{turn}-{step}-{index}"))
}

/// Unix milliseconds, for comparing against `ClientToolRequested::deadline_ms`.
/// A clock that cannot read (`UNIX_EPOCH` in the future) or a duration wider
/// than `i64` counts as "now is very late": both saturate toward always
/// expiring a deadline rather than panicking or parking forever.
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since_epoch| i64::try_from(since_epoch.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(i64::MAX)
}

fn non_empty_str<'a>(call: &'a ProposedCall, key: &str) -> Option<&'a str> {
    call.args
        .get(key)
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.trim().is_empty())
}

fn started(call: &ProposedCall, spec: &ToolSpec) -> Event {
    Event::ToolStarted {
        call: call.id.clone(),
        tool: call.tool.clone(),
        label: spec.label.clone(),
        principal: call.principal.clone(),
    }
}

fn finished(call: &ProposedCall, result: ToolResult) -> Event {
    Event::ToolFinished {
        call: call.id.clone(),
        outcome: result.outcome,
        output: result.output,
        receipt: result.receipt,
        summary: None,
    }
}

#[cfg(test)]
mod tests;
