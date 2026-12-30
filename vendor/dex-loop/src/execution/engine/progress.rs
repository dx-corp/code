//! The engine's side of the no-progress detector
//! (docs/design/dex-turn-state-machine.md, Progress): an answer-only call
//! that proposes tools after the turn stopped making progress ends the turn
//! with what it has, not with an error. Also the lines a surface shows while
//! an answer is held back: what Dex is doing, never what it found.

use super::Engine;
use crate::budget::BudgetAxis;
use crate::compaction::Compactor;
use crate::content_policy::{AuthoredContent, ContentPolicyScope, evaluate_content_policy};
use crate::context::Context;
use crate::event::{Event, Outcome, Output, ProposedCall, ToolResult};
use crate::ports::{Effects, Log, Model, Tools};
use crate::sanitize::{DeltaFilter, Sanitizer};
use crate::voice_check::line_sentences;
use crate::{TurnContentPolicy, chat_style};

/// What a surface shows while an answer that is checked before it is shown is
/// being written, then checked. Fixed lines: they say what Dex is doing and
/// nothing about what it found.
pub(super) const WRITING_ANSWER: &str = "Writing your answer.";
pub(super) const CHECKING_ANSWER: &str = "Checking the answer against your records.";

/// Text a step writes before it counts as an answer. A lead-in to a tool call
/// is shorter, and a work update would stay over that call's own label.
pub(super) const ANSWER_UNDERWAY_BYTES: usize = 200;

pub(super) fn work_update(line: &str) -> Event {
    Event::WorkUpdate {
        text: line.to_owned(),
    }
}

/// The bounds of a lead-in line, in characters: shorter is a fragment, longer
/// is a paragraph. The same bounds as the Slack status line.
const LEAD_IN_MIN_CHARS: usize = 8;
const LEAD_IN_MAX_CHARS: usize = 140;

/// Held text beside a tool call that is longer than this is a draft, not a
/// lead-in, and shows nothing.
const LEAD_IN_MAX_BYTES: usize = 1024;

/// Keeps `delta` of a held step's text for [`lead_in_update`], until there is
/// more of it than a lead-in holds.
pub(super) fn collect_lead_in(lead_in: &mut String, delta: &str) {
    if lead_in.len() <= LEAD_IN_MAX_BYTES {
        lead_in.push_str(delta);
    }
}

/// What Dex does before it answers, as the verb and its "-ing" form. A
/// lead-in is recognised by one of these in an opening that states intent
/// ("Checking…", "I'll check…", "Let me check…").
const ACTIVITIES: &[(&str, &str)] = &[
    ("check", "checking"),
    ("double-check", "double-checking"),
    ("cross-check", "cross-checking"),
    ("look", "looking"),
    ("read", "reading"),
    ("review", "reviewing"),
    ("compare", "comparing"),
    ("search", "searching"),
    ("pull", "pulling"),
    ("gather", "gathering"),
    ("fetch", "fetching"),
    ("get", "getting"),
    ("grab", "grabbing"),
    ("list", "listing"),
    ("open", "opening"),
    ("load", "loading"),
    ("scan", "scanning"),
    ("collect", "collecting"),
    ("query", "querying"),
    ("inspect", "inspecting"),
    ("examine", "examining"),
    ("trace", "tracing"),
    ("match", "matching"),
    ("map", "mapping"),
    ("verify", "verifying"),
    ("start", "starting"),
    ("work", "working"),
    ("run", "running"),
    ("prepare", "preparing"),
    ("draft", "drafting"),
    ("create", "creating"),
    ("update", "updating"),
    ("add", "adding"),
    ("remove", "removing"),
    ("assign", "assigning"),
    ("apply", "applying"),
    ("fix", "fixing"),
    ("send", "sending"),
    ("save", "saving"),
];

/// Words that order the work and say nothing about it; skipped when looking
/// for the opening.
const ORDERING: &[&str] = &["first", "next", "now", "then", "also", "just"];

/// Words that carry a result even inside a statement of intent: a count in
/// words, or a clause that says what was found or why.
const RESULT_WORDS: &[&str] = &[
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "dozen",
    "twenty",
    "thirty",
    "forty",
    "fifty",
    "hundred",
    "thousand",
    "several",
    "no",
    "none",
    "nothing",
    "because",
    "since",
    "but",
    "however",
    "although",
    "though",
    "so",
    "why",
    "already",
    "found",
    "shows",
    "showed",
    "confirmed",
    "means",
    "turns",
];

/// The line a held step shows before its tool calls run: the first sentence
/// of `text`, the customer-safe text the model wrote beside those calls, when
/// it says what Dex is about to do. `None` shows nothing new.
///
/// The line has not been through the answer review, so it may not state a
/// fact. It is kept only when it is plain words (letters, spaces, commas,
/// apostrophes and hyphens: no digit, link, markup or internal id), opens
/// with a recognised statement of intent, and holds no word that carries a
/// result. Anything else is dropped, including honest lines this does not
/// recognise.
pub(super) fn lead_in_update(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let sentences = line_sentences(line);
    let line = sentences
        .first()?
        .trim()
        .trim_end_matches(['.', '…'])
        .trim_end();
    // The closing period is counted.
    let chars = line.chars().count().saturating_add(1);
    let plain = line
        .chars()
        .all(|c| c.is_alphabetic() || matches!(c, ' ' | ',' | '\'' | '’' | '-'));
    if !(LEAD_IN_MIN_CHARS..=LEAD_IN_MAX_CHARS).contains(&chars)
        || !plain
        || !chat_style::internal_ids(line).is_empty()
    {
        return None;
    }
    let lower = line.to_lowercase().replace('’', "'");
    let carries_result = lower
        .split(|c: char| !c.is_alphabetic() && c != '\'')
        .any(|word| RESULT_WORDS.contains(&word));
    if carries_result || !states_intent(&lower) {
        return None;
    }
    Some(format!("{line}."))
}

/// Whether lowercased `line` opens by saying what Dex is doing or about to do.
fn states_intent(line: &str) -> bool {
    let opening: Vec<&str> = line
        .split([' ', ','])
        .filter(|word| !word.is_empty() && !ORDERING.contains(word))
        .take(5)
        .collect();
    match opening.as_slice() {
        ["i'll", verb, ..]
        | ["i", "will", verb, ..]
        | ["let", "me", verb, ..]
        | ["going", "to", verb, ..]
        | ["i'm", "going", "to", verb, ..]
        | ["i", "am", "going", "to", verb, ..] => {
            ACTIVITIES.iter().any(|(activity, _)| activity == verb)
        }
        ["i'm", doing, ..] | ["i", "am", doing, ..] | [doing, ..] => {
            ACTIVITIES.iter().any(|(_, activity)| activity == doing)
        }
        [] => false,
    }
}

impl<L, M, T, E, S, C> Engine<L, M, T, E, S, C>
where
    S: Sanitizer,
{
    /// The work update for a held step's lead-in, `raw` as the model sent it:
    /// made customer-safe like any text the engine writes, reduced by
    /// [`lead_in_update`], and dropped when the workspace's writing rules for
    /// progress text reject it, or when the turn's mode runs no tools.
    pub(super) fn lead_in_note(
        &self,
        ctx: &Context,
        raw: &str,
        policy: &Option<TurnContentPolicy>,
    ) -> Option<Event> {
        if raw.len() > LEAD_IN_MAX_BYTES
            || raw.trim().is_empty()
            || !ctx.interaction_mode().tools_allowed()
        {
            return None;
        }
        let mut filter = self.sanitizer.filter();
        let mut safe = filter.push(raw);
        safe.push_str(&filter.finish());
        let line = lead_in_update(&safe)?;
        let allowed = policy.as_ref().is_none_or(|policy| {
            evaluate_content_policy(
                policy,
                &AuthoredContent::from_text(&line),
                ContentPolicyScope::Progress,
            )
            .violations
            .is_empty()
        });
        allowed.then(|| work_update(&line))
    }
}

impl<L, M, T, E, S, C> Engine<L, M, T, E, S, C> {
    pub(super) fn budget_message(&self, ctx: &Context, axis: BudgetAxis) -> String {
        if ctx.model_usage_unresolved() && matches!(axis, BudgetAxis::Tokens | BudgetAxis::Cost) {
            return "model usage is unavailable after an admitted call; reconcile it before further inference or effects".into();
        }
        let budget = &self.budget;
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
                ctx.usage().cost_micros,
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
        self.budget.answer_only(step.saturating_sub(1)) || ctx.stalled_call_refused()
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
