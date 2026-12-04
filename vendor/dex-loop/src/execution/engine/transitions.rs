//! The turn's state machine (docs/design/dex-turn-state-machine.md): the
//! typed phase a turn is in, one structured log line per transition, a
//! warning while a turn stays in one phase too long, and the interrupt
//! transition.
//!
//! The thread log is the state. The phase is a projection of the context
//! the log folds into, so a warm engine and a rehydrated one agree, and every
//! transition is an event already persisted to the log.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{
    Engine, Exit, NOT_RUN_INTERRUPTED, Prefetch, READ_INTERRUPTED, UNKNOWN_INTERRUPTED, finished,
};
use crate::Cursor;
use crate::compaction::Compactor;
use crate::context::{CallState, Context, Status};
use crate::event::{ErrorCode, Event, ToolResult};
use crate::ports::{Effects, Fenced, Log, Model, Tools};
use crate::sanitize::Sanitizer;

/// How long a turn may stay in one phase before the engine warns
/// (`dex_turn_stuck`, routed to staff). Longer than any one model call or
/// tool deadline a healthy turn spends in a phase.
pub(super) const STUCK_AFTER: Duration = Duration::from_secs(5 * 60);

/// Where a turn stands. Derived from the context, never stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnPhase {
    /// No turn is running.
    Idle,
    /// The message is in the log; no model call has started.
    Accepted,
    /// A model call that may use tools is streaming, or the turn is between
    /// model calls.
    Planning,
    /// The open step's calls are dispatching.
    AwaitingTool,
    /// A question to the person is open.
    AwaitingPerson,
    /// A call waits for the client that declared its tool.
    AwaitingClient,
    /// Legacy: a call parked for an approval nobody decided.
    Parked,
    /// The answer-only model call: no tools are offered.
    Answering,
    Final,
    Interrupted,
    BudgetExhausted,
    Failed,
}

impl TurnPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            TurnPhase::Idle => "idle",
            TurnPhase::Accepted => "accepted",
            TurnPhase::Planning => "planning",
            TurnPhase::AwaitingTool => "awaiting_tool",
            TurnPhase::AwaitingPerson => "awaiting_person",
            TurnPhase::AwaitingClient => "awaiting_client",
            TurnPhase::Parked => "parked",
            TurnPhase::Answering => "answering",
            TurnPhase::Final => "final",
            TurnPhase::Interrupted => "interrupted",
            TurnPhase::BudgetExhausted => "budget_exhausted",
            TurnPhase::Failed => "failed",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            TurnPhase::Final
                | TurnPhase::Interrupted
                | TurnPhase::BudgetExhausted
                | TurnPhase::Failed
        )
    }
}

/// The phase this engine last logged and when it entered it.
#[derive(Debug, Default)]
pub(super) struct PhaseClock(
    Mutex<Option<(TurnPhase, Instant)>>,
    /// Every phase entered, in order (tests only).
    #[cfg(test)]
    Mutex<Vec<TurnPhase>>,
);

impl PhaseClock {
    /// Records `phase`; returns the phase it replaced and how long that
    /// lasted, when it changed.
    fn enter(&self, phase: TurnPhase) -> Option<(Option<TurnPhase>, Duration)> {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        match *held {
            Some((current, _)) if current == phase => None,
            previous => {
                *held = Some((phase, now));
                #[cfg(test)]
                self.1
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(phase);
                Some((
                    previous.map(|(phase, _)| phase),
                    previous.map_or(Duration::ZERO, |(_, since)| now - since),
                ))
            }
        }
    }

    fn current(&self) -> Option<(TurnPhase, Duration)> {
        let held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        held.map(|(phase, since)| (phase, since.elapsed()))
    }
}

/// Whether `event` ends the turn.
fn ends_turn(event: &Event) -> bool {
    matches!(
        event,
        Event::Final { .. } | Event::Error { .. } | Event::Interrupted
    )
}

/// The log's name for an event (`step_started`, `tool_finished`, ...).
fn event_kind(event: &Event) -> String {
    serde_json::to_value(event)
        .ok()
        .and_then(|value| value.get("type")?.as_str().map(str::to_owned))
        .unwrap_or_else(|| "usage".to_owned())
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
    /// Runs the current turn from wherever `ctx` stands until it finishes,
    /// parks, or is interrupted. `ctx` is usually fresh from `rehydrate`; the
    /// same call resumes after a restart, an approval, or an answer.
    ///
    /// The host appends `Interrupt` and then cancels `cancel`. `Err(Fenced)`
    /// means a write was refused and nothing more was appended.
    pub async fn run<'e>(
        &'e self,
        ctx: &mut Context,
        cancel: &'e CancellationToken,
    ) -> Result<Exit, Fenced> {
        self.enter_run(ctx);
        // Boxed: `select!` keeps its futures inline, and the step future is
        // large. Inline, it overflowed a 2 MB test thread in debug builds
        // (platform-api-legacy audits::request_work).
        let steps = Box::pin(self.run_steps(ctx, cancel));
        tokio::select! {
            biased;
            exit = steps => exit,
            never = self.watch_stuck() => match never {},
        }
    }

    /// The phase `ctx` stands in.
    pub fn phase(&self, ctx: &Context) -> TurnPhase {
        match ctx.status() {
            Status::Idle => return TurnPhase::Idle,
            Status::Done => return TurnPhase::Final,
            Status::Interrupted => return TurnPhase::Interrupted,
            Status::Failed if ctx.ended_by_budget() => return TurnPhase::BudgetExhausted,
            Status::Failed => return TurnPhase::Failed,
            Status::Running => {}
        }
        if let Some(step) = ctx.open_step() {
            let waiting = |state: &CallState| match state {
                CallState::Asked { answer: None } => Some(TurnPhase::AwaitingPerson),
                CallState::Parked { decision: None, .. } => Some(TurnPhase::Parked),
                CallState::AwaitingClient { result: None, .. } => Some(TurnPhase::AwaitingClient),
                _ => None,
            };
            return step
                .states
                .iter()
                .find_map(waiting)
                .unwrap_or(TurnPhase::AwaitingTool);
        }
        if let Some(step) = ctx.open_attempt() {
            // Discuss offers no tools at all: its model call is the answer.
            return if ctx.answer_continuation_started()
                || self.tools_withheld(ctx, step)
                || !ctx.interaction_mode().tools_allowed()
            {
                TurnPhase::Answering
            } else {
                TurnPhase::Planning
            };
        }
        if ctx.step() == 0 {
            TurnPhase::Accepted
        } else {
            TurnPhase::Planning
        }
    }

    /// The phase after `event`. A terminal event names its phase itself: a
    /// queued turn may already have started in the context.
    fn phase_after(&self, ctx: &Context, event: &Event) -> TurnPhase {
        match event {
            Event::Final { .. } => TurnPhase::Final,
            Event::Error {
                code: ErrorCode::BudgetExhausted,
                ..
            } => TurnPhase::BudgetExhausted,
            Event::Error { .. } => TurnPhase::Failed,
            Event::Interrupted => TurnPhase::Interrupted,
            _ => self.phase(ctx),
        }
    }

    /// One line when this run takes the turn: `admitted` for a turn that has
    /// not called the model yet, `resumed` (with the phase the log ended in)
    /// for one a previous run left running.
    fn enter_run(&self, ctx: &Context) {
        let from = self.phase(ctx);
        self.clock.enter(from);
        if from == TurnPhase::Idle || from.is_terminal() {
            return;
        }
        let state = if from == TurnPhase::Accepted {
            "admitted"
        } else {
            "resumed"
        };
        tracing::info!(
            event = "dex_turn_state",
            state,
            from = from.as_str(),
            reason = "run",
            step = ctx.step(),
            in_state_ms = 0u64,
            "dex turn state"
        );
    }

    /// Folds a batch the log accepted into `ctx` and logs its transitions.
    /// A batch that ends the turn moves it once, to its terminal phase: the
    /// phases its earlier events would project never happened.
    pub(super) fn observe_batch(&self, ctx: &mut Context, cursors: Vec<Cursor>, events: &[Event]) {
        let ends_at = events.iter().position(ends_turn);
        for (index, (cursor, event)) in cursors.into_iter().zip(events).enumerate() {
            ctx.observe(cursor, event);
            if ends_at.is_none_or(|end| index >= end) {
                self.note_transition(ctx, event);
            }
        }
    }

    /// One line per transition: the phase, the one it left, the event that
    /// moved it and how long the turn spent in the phase it left.
    pub(super) fn note_transition(&self, ctx: &Context, event: &Event) {
        let phase = self.phase_after(ctx, event);
        let Some((from, lasted)) = self.clock.enter(phase) else {
            return;
        };
        tracing::info!(
            event = "dex_turn_state",
            state = phase.as_str(),
            from = from.map_or("none", TurnPhase::as_str),
            reason = %event_kind(event),
            step = ctx.step(),
            in_state_ms = u64::try_from(lasted.as_millis()).unwrap_or(u64::MAX),
            "dex turn state"
        );
    }

    /// Warns once per `STUCK_AFTER` while the turn stays in one phase, so a
    /// stuck turn reads as "in state X for Y seconds". Never returns.
    async fn watch_stuck(&self) -> std::convert::Infallible {
        let mut warned: Option<(TurnPhase, u64)> = None;
        loop {
            tokio::time::sleep(STUCK_AFTER / 5).await;
            let Some((phase, lasted)) = self.clock.current() else {
                continue;
            };
            let periods = lasted.as_secs() / STUCK_AFTER.as_secs();
            if periods == 0 || phase.is_terminal() || warned == Some((phase, periods)) {
                continue;
            }
            warned = Some((phase, periods));
            tracing::warn!(
                event = "dex_turn_stuck",
                state = phase.as_str(),
                in_state_ms = u64::try_from(lasted.as_millis()).unwrap_or(u64::MAX),
                threshold_ms = u64::try_from(STUCK_AFTER.as_millis()).unwrap_or(u64::MAX),
                "dex turn stuck in one state"
            );
        }
    }

    /// Every call without a result gets one, then `Interrupted`.
    // formal: begin dex_turn_state/TurnStateMachine.HonorInterrupt
    pub(super) async fn interrupt(
        &self,
        ctx: &mut Context,
        prefetch: &Prefetch<'_>,
    ) -> Result<Exit, Fenced> {
        let mut events: Vec<Event> = ctx
            .open_step()
            .map(|step| {
                step.calls
                    .iter()
                    .zip(&step.states)
                    .enumerate()
                    .filter_map(|(index, (call, state))| match state {
                        CallState::Done(_) => None,
                        // Only this attempt's admitted local reads enter prefetch.
                        // Do not reinterpret an older started call using a changed catalog.
                        CallState::Started if prefetch.started.contains(&index) => {
                            Some(finished(call, ToolResult::error(READ_INTERRUPTED)))
                        }
                        CallState::Started => {
                            Some(finished(call, ToolResult::unknown(UNKNOWN_INTERRUPTED)))
                        }
                        _ => Some(finished(call, ToolResult::error(NOT_RUN_INTERRUPTED))),
                    })
                    .collect()
            })
            .unwrap_or_default();
        events.push(Event::Interrupted);
        prefetch.reads.drive(self.emit(ctx, events)).await?;
        Ok(Exit::Interrupted)
    }
    // formal: end dex_turn_state/TurnStateMachine.HonorInterrupt
}

#[cfg(test)]
mod tests;
