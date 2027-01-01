//! The engine's side of the no-progress detector
//! (docs/design/dex-turn-state-machine.md, Progress): an answer-only call
//! that proposes tools after the turn stopped making progress ends the turn
//! with what it has, not with an error. Also the fixed lines a surface shows
//! while an answer is held back, and the message a step leaves for what Dex
//! wrote beside its tool calls.

use std::time::Duration;

use super::Engine;
use crate::budget::{Budget, BudgetAxis};
use crate::chat_style;
use crate::compaction::Compactor;
use crate::context::Context;
use crate::event::{ErrorClass, Event, Outcome, Output, ProposedCall, ToolResult, Usage};
use crate::ports::{Effects, Log, Model, ModelError, Tools};
use crate::sanitize::Sanitizer;

/// What a surface shows while an answer that is checked before it is shown is
/// being written, then checked. Fixed lines: they say what Dex is doing and
/// nothing about what it found.
pub(super) const WRITING_ANSWER: &str = "Writing your answer.";
pub(super) const CHECKING_ANSWER: &str = "Checking the answer against your records.";

/// Text a step writes before it counts as an answer. A line beside a tool
/// call is usually shorter, and a work update would stay over that call's
/// own label.
pub(super) const ANSWER_UNDERWAY_BYTES: usize = 200;

pub(super) fn work_update(line: &str) -> Event {
    Event::WorkUpdate {
        text: line.to_owned(),
        notice: None,
    }
}

/// The message for what an accepted step wrote beside its tool calls, or
/// `None` when it wrote nothing. `text` is already customer-safe (the
/// engine's `Sanitizer`). Internal identifiers are taken out, the one fix
/// that needs no judgement; everything else is shown as Dex wrote it.
pub(super) fn interim(step: u32, text: &str) -> Option<Event> {
    let text = without_internal_ids(text.trim());
    (!text.is_empty()).then_some(Event::Interim { step, text })
}

/// What stands in for an internal identifier in a between-step message.
const A_RECORD: &str = "that record";

/// `text` with each internal identifier in its prose replaced. A word that
/// is or holds a link is left alone: an identifier inside a URL is not one a
/// person reads, and the link must keep working.
fn without_internal_ids(text: &str) -> String {
    text.split_inclusive(char::is_whitespace)
        .map(|word| {
            if word.contains("://") || word.contains("](") {
                return word.to_owned();
            }
            chat_style::internal_ids(word)
                .iter()
                .fold(word.to_owned(), |word, id| {
                    word.replace(id.as_str(), A_RECORD)
                })
        })
        .collect()
}

/// Counts, without their text, the workspace rules a held step's
/// between-step message broke. That message is withheld; the step runs.
pub(super) fn log_interim_rule_breaks(
    step: u32,
    violations: &[crate::content_policy::ContentPolicyViolation],
) {
    if let Some(first) = violations.first() {
        tracing::info!(
            event = "dex_interim_withheld",
            step,
            broken = violations.len(),
            code = %first.code,
            "a held between-step message broke a workspace rule and was withheld"
        );
    }
}

/// Why an answer-only call was: the turn's spend cap, or its steps.
pub(super) fn answer_only_axis(ctx: &Context) -> BudgetAxis {
    if ctx.spend_cap_reached() {
        BudgetAxis::Cost
    } else {
        BudgetAxis::Steps
    }
}

impl<L, M, T, E, S, C> Engine<L, M, T, E, S, C> {
    /// The engine's budget with the running turn's own spend cap.
    pub(super) fn turn_budget(&self, ctx: &Context) -> Budget {
        self.budget.capped(ctx.max_cost_micros())
    }

    /// Counts a call of a capped turn that was sent and reported no usage: it may
    /// have cost all it was allowed to. Nothing for a turn with no cap.
    pub(super) fn count_lost_call(
        ctx: &Context,
        stopped: bool,
        failure: Option<&ModelError>,
        pending: &mut Vec<Event>,
    ) {
        let lost = stopped || failure.is_some_and(|e| e.class() == ErrorClass::DispatchUnknown);
        let reported = pending.iter().any(|event| matches!(event, Event::Usage(_)));
        if let Some(left) = ctx.spend_left_micros()
            && lost
            && !reported
        {
            pending.push(Event::Usage(Usage {
                assumed_cost_micros: left,
                ..Usage::default()
            }));
        }
    }

    /// Whether a failed model call is followed by another step. A lost request
    /// changed nothing outside Dex; the step and wall budgets bound how many.
    /// One a capped turn did not send is followed by its answer, with no tools.
    pub(super) fn takes_fresh_step(
        ctx: &Context,
        error: &ModelError,
        tools_withheld: bool,
    ) -> bool {
        error.class() == ErrorClass::DispatchUnknown
            || (error.class() == ErrorClass::BudgetExhausted
                && ctx.max_cost_micros().is_some()
                && !tools_withheld)
    }

    pub(super) fn exhausted_budget(&self, ctx: &Context, elapsed: Duration) -> Option<BudgetAxis> {
        if ctx.model_usage_unresolved() {
            return Some(BudgetAxis::Cost);
        }
        self.turn_budget(ctx)
            .exhausted(ctx.step(), ctx.usage(), elapsed)
    }

    pub(super) fn budget_message(&self, ctx: &Context, axis: BudgetAxis) -> String {
        if ctx.model_usage_unresolved() && matches!(axis, BudgetAxis::Tokens | BudgetAxis::Cost) {
            return "model usage is unavailable after an admitted call; reconcile it before further inference or effects".into();
        }
        let budget = self.turn_budget(ctx);
        match axis {
            BudgetAxis::Steps => format!(
                "step budget exhausted: {} steps and the answer-only step after them",
                budget.max_steps
            ),
            BudgetAxis::Tokens => format!(
                "token budget exhausted: {} of {} tokens",
                ctx.usage().tokens(),
                budget.max_tokens
            ),
            BudgetAxis::Cost => format!(
                "cost budget exhausted: {} of {} micros",
                ctx.usage().budgeted_cost_micros(),
                budget.max_cost_micros
            ),
            BudgetAxis::Wall => format!("wall budget exhausted: {:?}", budget.wall),
        }
    }
}

/// The error when the answer-only call proposed tools after the stall
/// guard, not the no-progress detector, withheld them.
pub(super) const STALLED_ANSWER_ONLY: &str = "tool calls withheld: the turn's calls stopped making progress, and the answer-only step proposed another tool call instead of reporting the blocker";

/// Earlier stored results of the identical read compared with a fresh one:
/// as many distinct results as the detector keeps per call (`MAX_RESULTS` in
/// context/progress.rs), so a cycle through them is still seen.
const COMPARED_RESULTS: usize = 8;

/// The answer when the answer-only call after a run without progress
/// proposed tools and wrote nothing. It claims nothing about the work: the
/// steps it stopped may have failed.
pub(super) const NO_PROGRESS_ANSWER: &str =
    "I stopped: my last steps kept repeating without finding anything new. Tell me what to change.";

/// Whether the answer-only call, which proposed tools, ends the turn with
/// its text instead of an error: it does when the turn stopped making
/// progress (calls that added nothing, or a change asked for again after it
/// was done), even when the step budget ran out on the same step. A stall
/// is checked before the budget. The caller drops the proposed calls before
/// the reply checks, so a usable draft is published.
// formal: begin dex_turn_state/TurnStateMachine.AnswerOnlyIgnored
pub(super) fn ends_with_what_it_has(ctx: &Context) -> bool {
    ctx.no_progress_stalled() || ctx.repeated_change_stalled()
}
// formal: end dex_turn_state/TurnStateMachine.AnswerOnlyIgnored

/// Drops the calls of an answer-only call (`withheld`) that proposed tools
/// after the turn stopped making progress: nothing runs them, and its text is
/// the answer. Dropped before the reply checks, so a buffered draft is
/// rendered and checked like any final answer. Returns whether it did.
pub(super) fn drop_withheld_calls<Call>(
    ctx: &Context,
    withheld: bool,
    calls: &mut Vec<Call>,
) -> bool {
    let ends = withheld && !calls.is_empty() && ends_with_what_it_has(ctx);
    if ends {
        calls.clear();
    }
    ends
}

/// The text that ends such a turn: what the model wrote, or a plain line.
pub(super) fn what_it_has(text: &mut String) {
    if text.trim().is_empty() {
        NO_PROGRESS_ANSWER.clone_into(text);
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
    /// The step budget is spent, or the stall guard already refused the
    /// identical call: step `step` offers no tools and must answer.
    pub(super) fn tools_withheld(&self, ctx: &Context, step: u32) -> bool {
        self.budget.answer_only(step.saturating_sub(1))
            || ctx.spend_cap_reached()
            || ctx.stalled_call_refused()
    }

    /// `same_stored_result` for a call the model made itself. A script's
    /// reads were compared before the script was handed their result
    /// (`codemode_completed`), so the script resolves exactly what is recorded.
    pub(super) async fn same_result_as_before(
        &self,
        ctx: &Context,
        call: &ProposedCall,
        result: ToolResult,
    ) -> ToolResult {
        if call.id.as_str().contains(":codemode:") {
            return result;
        }
        self.same_stored_result(ctx, call, result).await
    }

    /// A read whose fresh stored output holds what an earlier identical read
    /// in this turn returned finishes with that earlier reference: results
    /// are compared by content, and each stored call gets a new reference.
    /// The model (or script) reads the same content either way, and the log
    /// records the earlier reference, so replay folds the same progress.
    pub(super) async fn same_stored_result(
        &self,
        ctx: &Context,
        call: &ProposedCall,
        result: ToolResult,
    ) -> ToolResult {
        let Output::Ref(fresh) = &result.output else {
            return result;
        };
        if result.outcome != Outcome::Succeeded
            || call.tool.as_str() == agent_codemode::TOOL_NAME
            || !self
                .tools
                .spec(&call.tool)
                .is_some_and(|spec| spec.read_only)
        {
            return result;
        }
        let mut earlier: Vec<(ProposedCall, ToolResult)> = Vec::new();
        for prior in ctx.current_tool_evidence().rev() {
            if earlier.len() >= COMPARED_RESULTS {
                break;
            }
            let distinct = matches!(&prior.result.output, Output::Ref(reference) if reference != fresh)
                && !earlier
                    .iter()
                    .any(|(_, seen)| seen.output == prior.result.output);
            if prior.call.id != call.id
                && prior.result.outcome == Outcome::Succeeded
                && prior.call.principal == call.principal
                && prior.call.tool == call.tool
                && prior.call.args_digest == call.args_digest
                && distinct
            {
                earlier.push((prior.call.clone(), prior.result.clone()));
            }
        }
        if earlier.is_empty() {
            return result;
        }
        match self.tools.same_stored_output(ctx, &earlier, fresh).await {
            Some(index) if index < earlier.len() => ToolResult {
                output: earlier.swap_remove(index).1.output,
                ..result
            },
            _ => result,
        }
    }
}
