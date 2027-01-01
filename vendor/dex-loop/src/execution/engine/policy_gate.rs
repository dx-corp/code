//! Fail-closed policy checks (docs/design/dex-turn-state-machine.md): a check
//! that could not answer is asked once more after a short wait; a second
//! unavailable answer blocks the call for the turn (`POLICY_BLOCKED`), so one
//! unusable verdict does not cost a model step and the model cannot hammer a
//! check that is down.

use std::time::Duration;

use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{Engine, Exit, Prefetch};
use crate::compaction::Compactor;
use crate::context::Context;
use crate::event::{Event, ProposedCall, Usage};
use crate::ports::{Effects, Fenced, Log, Model, Tools, Verdict};
use crate::review_spend::ReviewSpend;
use crate::sanitize::Sanitizer;

/// The wait before the one retry of an unavailable policy check: long enough
/// for a transient model or store hiccup, short against a turn.
pub(super) const POLICY_RETRY_AFTER: Duration = Duration::from_secs(2);

impl<L, M, T, E, S, C> Engine<L, M, T, E, S, C>
where
    L: Log,
    M: Model,
    T: Tools,
    E: Effects,
    S: Sanitizer,
    C: Compactor,
{
    /// Dispatches the open step's calls and adds what their safety reviews
    /// spent to the turn. A capped turn's reviews cannot spend what its answer
    /// needs; a change whose review does not fit is denied, never unreviewed.
    pub(super) async fn run_calls<'e>(
        &'e self,
        ctx: &mut Context,
        cancel: &'e CancellationToken,
        run_started: Instant,
        prefetch: &mut Prefetch<'e>,
    ) -> Result<Option<Exit>, Fenced> {
        let reviews = ReviewSpend::new(ctx.spend_left_before_answer_micros());
        let exit = reviews
            .scope(self.dispatch(ctx, cancel, run_started, prefetch))
            .await?;
        let spent = reviews.spent();
        if spent != Usage::default() && ctx.turn_running() {
            self.emit(ctx, vec![Event::Usage(spent)]).await?;
        }
        Ok(exit)
    }

    /// Asks policy again for `call` after `POLICY_RETRY_AFTER`. `None` when
    /// the turn was interrupted or its wall budget ran out while waiting:
    /// nothing ran, and the dispatch loop stops at this effect boundary.
    // formal: begin dex_turn_state/TurnStateMachine.CheckUnavailable
    pub(super) async fn recheck_policy(
        &self,
        ctx: &Context,
        call: &ProposedCall,
        cancel: &CancellationToken,
        run_started: Instant,
    ) -> Option<Verdict> {
        let remaining = self.budget.wall.saturating_sub(run_started.elapsed());
        if remaining <= POLICY_RETRY_AFTER {
            return Some(Verdict::Unavailable {
                check: "policy (no time left to retry)".into(),
            });
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => return None,
            () = tokio::time::sleep(POLICY_RETRY_AFTER) => {}
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            () = tokio::time::sleep(remaining.saturating_sub(POLICY_RETRY_AFTER)) => None,
            verdict = self.tools.policy(ctx, call) => Some(verdict),
        }
    }
    // formal: end dex_turn_state/TurnStateMachine.CheckUnavailable
}
