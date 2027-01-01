//! Keeping the model's context bounded.

use std::future::Future;

use crate::context::{Context, Entry, Message};
use crate::event::{Cursor, Usage};

/// Shared reserve used by the default model request and proactive compaction.
pub const DEFAULT_OUTPUT_TOKENS: u32 = 32_000;

/// Conservative byte budget, not a tokenizer measurement. Reserve the requested
/// output and 10% of the catalog window for framing/tokenization uncertainty.
/// Charge one token per UTF-8 byte rather than assuming English's ~4 bytes/token.
/// Providers still enforce their actual tokenizer and multimodal accounting.
pub fn context_input_byte_limit(window_tokens: u64, output_tokens: u32) -> usize {
    let input = window_tokens
        .saturating_sub(window_tokens.div_ceil(10))
        .saturating_sub(u64::from(output_tokens));
    usize::try_from(input).unwrap_or(usize::MAX)
}

/// A planned compaction: history up to and including `covers_to` becomes
/// `summary`. The engine appends it as `Event::Compaction`, so rehydration
/// applies it the same way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compaction {
    pub covers_to: Cursor,
    pub summary: String,
}

/// Decides, before each model call, whether to compact.
pub trait Compactor: Send + Sync {
    /// Prefer complete adapter measurement over the legacy history fallback.
    fn uses_model_budget(&self) -> bool {
        false
    }

    fn plan(&self, ctx: &Context) -> impl Future<Output = CompactionPlan> + Send;

    /// A complete request exceeded capacity despite the proactive threshold.
    /// Hosts without a recovery strategy leave the original failure intact.
    /// Proposes the same safe cut for a host which will verify full request
    /// reduction before committing it. Callers must retain usage on rejection.
    fn propose_recovery(&self, ctx: &Context) -> impl Future<Output = CompactionPlan> + Send {
        self.recover(ctx)
    }

    fn recover(&self, _ctx: &Context) -> impl Future<Output = CompactionPlan> + Send {
        async { CompactionPlan::default() }
    }
}

/// An attempted summary may consume model usage even when no summary commits.
#[derive(Clone, Debug, Default)]
pub struct CompactionPlan {
    pub compaction: Option<Compaction>,
    pub usage: Usage,
    /// History needed compaction, but no safe replacement could be prepared.
    pub(crate) declined: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Summary {
    pub text: Option<String>,
    pub usage: Usage,
}

/// Never compacts.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoCompaction;

impl Compactor for NoCompaction {
    async fn plan(&self, _ctx: &Context) -> CompactionPlan {
        CompactionPlan::default()
    }
}

/// Writes the summary for a prefix of history (usually one model call).
pub trait Summarize: Send + Sync {
    /// `None` declines this compaction without changing the original history.
    fn summarize(&self, ctx: &Context, entries: &[Entry]) -> impl Future<Output = Summary> + Send;
}

/// Compacts when history exceeds `max_bytes`. `new` keeps recent complete
/// call/result pairs; `for_turns` covers all completed assistant steps while
/// Context retains the current request, steers and attachments verbatim.
#[derive(Clone, Debug)]
pub struct Threshold<S> {
    max_bytes: usize,
    model_budget: bool,
    cut_policy: CutPolicy,
    summarizer: S,
}

#[derive(Clone, Copy, Debug)]
enum CutPolicy {
    KeepRecent(usize),
    CompletedTurnSteps,
}

impl<S: Summarize> Threshold<S> {
    pub fn new(max_bytes: usize, keep_recent: usize, summarizer: S) -> Self {
        Self {
            max_bytes,
            model_budget: false,
            cut_policy: CutPolicy::KeepRecent(keep_recent),
            summarizer,
        }
    }

    /// Production turn compaction covers all completed assistant steps so
    /// signed thinking never replays beside a prefix it was not produced with.
    /// Current request, applied steers and attachments remain exact in Context.
    pub fn for_turns(max_bytes: usize, summarizer: S) -> Self {
        Self {
            max_bytes,
            model_budget: false,
            cut_policy: CutPolicy::CompletedTurnSteps,
            summarizer,
        }
    }
}

impl<S: Summarize> Threshold<S> {
    /// Model-aware history fallback; full-request pressure is measured by Model.
    /// The legacy fallback applies only when accepted capacity is unknown.
    pub fn for_model_budget(fallback_bytes: usize, summarizer: S) -> Self {
        Self {
            max_bytes: fallback_bytes,
            model_budget: true,
            cut_policy: CutPolicy::CompletedTurnSteps,
            summarizer,
        }
    }

    fn limit(&self, ctx: &Context) -> usize {
        // usize::MAX is the existing explicit opt-out.
        if self.max_bytes == usize::MAX {
            return self.max_bytes;
        }
        ctx.context_window_tokens()
            .map_or(self.max_bytes, |window| {
                let limit = context_input_byte_limit(window, DEFAULT_OUTPUT_TOKENS);
                if self.model_budget {
                    limit
                } else {
                    self.max_bytes.min(limit)
                }
            })
    }

    /// Plans at 70% of the limit after a finished turn; running turns are untouched.
    pub async fn plan_after_turn(&self, ctx: &Context) -> CompactionPlan {
        if ctx.turn_running() || self.max_bytes == usize::MAX {
            return CompactionPlan::default();
        }
        let max_bytes = self.limit(ctx);
        // Do not repeatedly summarize a large prior summary after tiny turns.
        let new_bytes: usize = ctx
            .history()
            .iter()
            .filter(|entry| !matches!(entry.message, Message::Summary { .. }))
            .map(|entry| entry.message.size())
            .sum();
        if new_bytes < max_bytes / 10 {
            return CompactionPlan::default();
        }
        self.plan_at(ctx, max_bytes.saturating_mul(70) / 100).await
    }

    async fn plan_at(&self, ctx: &Context, max_bytes: usize) -> CompactionPlan {
        // An unresolved call/attempt retains its exact request, arguments and
        // provider continuation. The engine also dispatches these before planning.
        if ctx.open_step().is_some() || ctx.open_attempt().is_some() {
            return CompactionPlan::default();
        }
        let history = ctx.history();
        let size: usize = history.iter().map(|entry| entry.message.size()).sum();
        if size <= max_bytes {
            return CompactionPlan::default();
        }
        let cut = match self.cut_policy {
            CutPolicy::KeepRecent(keep_recent) => cut_point(ctx, keep_recent),
            CutPolicy::CompletedTurnSteps => plan_cut(ctx, max_bytes).map(|cut| cut.covered.len()),
        };
        let Some(cut) = cut else {
            return CompactionPlan::default();
        };
        // Current user input (including steers) stays verbatim in Context;
        // summarize only the historical/completed material being replaced.
        let entries: Vec<_> = history[..cut].iter().filter(|entry| {
            !matches!(&entry.message, Message::User { turn, .. } if ctx.turn_running() && Some(turn) == ctx.turn())
        }).cloned().collect();
        if entries.is_empty() {
            return CompactionPlan::default();
        }
        let summary = self.summarizer.summarize(ctx, &entries).await;
        if let Some(text) = summary.text {
            return CompactionPlan {
                declined: false,
                compaction: Some(Compaction {
                    covers_to: history[cut - 1].cursor,
                    summary: text,
                }),
                usage: summary.usage,
            };
        }
        // A declined model summary never ends the turn: the deterministic
        // recap replaces the covered history instead (`recap::fallback`).
        let compaction = self.recap_fallback(ctx, cut, &entries);
        if compaction.is_some() {
            tracing::warn!(
                event = "dex_compaction_recap_fallback",
                history_entries = entries.len(),
                "model summary declined; the deterministic recap replaces the covered history"
            );
        }
        CompactionPlan {
            declined: compaction.is_none(),
            compaction,
            usage: summary.usage,
        }
    }

    /// The recap that stands in for a declined model summary of
    /// `history[..cut]` (`entries` is that prefix without the running turn's
    /// own input). The running turn's steps and results stay exactly as they
    /// are whenever the turn fits in half the limit beside a recap of the
    /// turns before it and that recap is smaller than what it replaces. Only
    /// a turn too large for that is recapped too, with its inline results
    /// kept as returned within the recap's own bound.
    fn recap_fallback(&self, ctx: &Context, cut: usize, entries: &[Entry]) -> Option<Compaction> {
        let history = ctx.history();
        let current_from = ctx
            .turn_running()
            .then(|| {
                history[..cut].iter().position(|entry| {
                    matches!(&entry.message, Message::User { turn, .. } if Some(turn) == ctx.turn())
                })
            })
            .flatten()
            .filter(|from| *from < entries.len());
        let Some(from) = current_from else {
            return Some(Compaction {
                covers_to: history[cut - 1].cursor,
                summary: crate::recap::fallback(ctx, entries)?,
            });
        };
        let size =
            |entries: &[Entry]| -> usize { entries.iter().map(|entry| entry.message.size()).sum() };
        if valid_cut(history, from)
            && let Some(recap) = crate::recap::fallback(ctx, &history[..from])
            && recap.len() < size(&history[..from])
            && size(&history[from..]).saturating_add(recap.len()) <= self.limit(ctx) / 2
        {
            return Some(Compaction {
                covers_to: history[from - 1].cursor,
                summary: recap,
            });
        }
        Some(Compaction {
            covers_to: history[cut - 1].cursor,
            summary: crate::recap::fallback_mid_turn(ctx, entries, from)?,
        })
    }
}

impl<S: Summarize> Compactor for Threshold<S> {
    fn uses_model_budget(&self) -> bool {
        self.model_budget
    }

    async fn plan(&self, ctx: &Context) -> CompactionPlan {
        self.plan_at(ctx, self.limit(ctx)).await
    }

    async fn propose_recovery(&self, ctx: &Context) -> CompactionPlan {
        if self.max_bytes == usize::MAX {
            return CompactionPlan::default();
        }
        self.plan_at(ctx, 0).await
    }

    async fn recover(&self, ctx: &Context) -> CompactionPlan {
        if self.max_bytes == usize::MAX {
            return CompactionPlan::default();
        }
        // Request framing, tools and resolved references are not all counted
        // by the history threshold. Use the same safe cuts even below it.
        let mut plan = self.plan_at(ctx, 0).await;
        if let Some(compaction) = &plan.compaction {
            let before: usize = ctx.history().iter().map(|entry| entry.message.size()).sum();
            let mut projected = ctx.clone();
            projected.observe(
                compaction.covers_to,
                &crate::Event::Compaction {
                    covers_to_cursor: compaction.covers_to,
                    summary: compaction.summary.clone(),
                },
            );
            let after: usize = projected
                .history()
                .iter()
                .map(|entry| entry.message.size())
                .sum();
            if after >= before {
                // A successful summarizer is not necessarily a reduction.
                // Retain billed usage, but never retry an unchanged payload.
                plan.compaction = None;
                plan.declined = true;
            }
        }
        plan
    }
}

/// Where to cut history for a compaction, chosen by [`plan_cut`].
#[derive(Clone, Copy, Debug, PartialEq)]
struct Cut<'a> {
    /// The entries the summary replaces (a prefix of the history).
    covered: &'a [Entry],
    /// The cursor the `Compaction` event names: the last covered entry's.
    #[cfg(test)]
    covers_to: Cursor,
    /// Whether the cut fell inside the current turn (after a closed step)
    /// rather than at its start.
    #[cfg(test)]
    mid_turn: bool,
}

/// Picks a cut for a history over `max_bytes`, or `None` when nothing should
/// be compacted now.
///
/// - Never while a step's tool calls are unresolved (`open_step`): a cut
///   there would separate a tool call from its result.
/// - The kept part is only the user messages that follow the last assistant
///   or tool entry (the current turn's request and any steer), so the summary
///   is followed by what the model still has to answer. A cut at the start of
///   a turn keeps that turn's user message; a cut inside a turn (`mid_turn`)
///   falls right after a closed step and covers the turn's own steps so far.
/// - No assistant step is ever kept, so none is replayed under a summary it
///   was not produced beside. Pre-compaction continuation state belongs to
///   the old prefix. The next step starts a fresh assistant message after
///   the summary.
/// - Never leaves a `Message::Tool` as the first kept entry and never splits
///   entries that share a cursor.
fn plan_cut(ctx: &Context, max_bytes: usize) -> Option<Cut<'_>> {
    if ctx.open_step().is_some() || ctx.open_attempt().is_some() {
        return None;
    }
    let history = ctx.history();
    let total: usize = history.iter().map(|entry| entry.message.size()).sum();
    if total <= max_bytes {
        return None;
    }
    let cut = history.iter().rposition(|entry| {
        !matches!(entry.message, Message::User { .. } | Message::Notice { .. })
    })? + 1;
    if !valid_cut(history, cut) {
        return None;
    }
    #[cfg(test)]
    let turn_start = ctx.turn().and_then(|turn| {
        history
            .iter()
            .position(|entry| matches!(&entry.message, Message::User { turn: t, .. } if t == turn))
    });
    Some(Cut {
        covered: &history[..cut],
        #[cfg(test)]
        covers_to: history[cut - 1].cursor,
        #[cfg(test)]
        mid_turn: turn_start.is_some_and(|start| start < cut),
    })
}

/// Whether history can be split before index `cut` (`cut == len` keeps
/// nothing): something precedes it that is more than a lone summary, the
/// last covered entry is a finished step (a tool result, or an assistant
/// message that made no calls), the first kept entry is not a tool result,
/// and the cut falls between two cursors.
pub(crate) fn valid_cut(history: &[Entry], cut: usize) -> bool {
    if cut == 0 || cut > history.len() {
        return false;
    }
    let only_summary = cut == 1 && matches!(history[0].message, Message::Summary { .. });
    let finished = match &history[cut - 1].message {
        Message::Tool { .. } => true,
        Message::Assistant { calls, .. } => calls.is_empty(),
        Message::Summary { .. } | Message::User { .. } | Message::Notice { .. } => false,
    };
    let kept = history.get(cut);
    let splits_cursor = kept.is_some_and(|kept| kept.cursor == history[cut - 1].cursor);
    let orphans_result = kept.is_some_and(|kept| matches!(kept.message, Message::Tool { .. }));
    !only_summary && finished && !splits_cursor && !orphans_result
}

/// The latest index `cut` with at least `keep_recent` entries after it where
/// history can be split: the kept part must not start with a tool result
/// (it belongs to the assistant message before it), and the cut must fall
/// between two cursors so the compaction event can name it.
fn cut_point(ctx: &Context, keep_recent: usize) -> Option<usize> {
    let history = ctx.history();
    let latest = history.len().checked_sub(keep_recent)?;
    (1..=latest).rev().find(|&cut| {
        let first_kept = history.get(cut);
        let only_summary = cut == 1 && matches!(history[0].message, Message::Summary { .. });
        let splits_cursor = first_kept.is_some_and(|kept| kept.cursor == history[cut - 1].cursor);
        let orphans_result =
            first_kept.is_some_and(|kept| matches!(kept.message, Message::Tool { .. }));
        !only_summary && !splits_cursor && !orphans_result
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ApprovalId, ApprovalMode, ArtifactRef, CallId, Event, Outcome, Output, PrincipalId,
        ProposedCall, ThreadId, ToolName, TurnId, rehydrate,
    };
    use serde_json::json;

    fn thread() -> ThreadId {
        ThreadId {
            org: "org".into(),
            workspace: "ws".into(),
            thread: "thread".into(),
        }
    }
    fn user(turn: &str, text: &str) -> Event {
        Event::UserMessage {
            author: Some(crate::TurnAuthor::person()),
            interaction_mode: crate::InteractionMode::Unspecified,
            turn: TurnId::new(turn),
            message_id: None,
            principal: PrincipalId::new("alice"),
            text: text.into(),
            attachments: vec![ArtifactRef::new("doc@v1")],
            client_tools: vec![],
            authorized_tools: vec![],
            model_binding: None,
            context_window_tokens: None,
            max_cost_micros: None,
            voice: None,
            approval_mode: ApprovalMode::Interactive,
            page: None,
            specialist_profile: None,
            asker: None,
        }
    }
    fn append(events: &mut Vec<(Cursor, Event)>, event: Event) {
        events.push((Cursor(events.len() as i64 + 1), event));
    }
    fn completed(events: &mut Vec<(Cursor, Event)>, id: &str, step: u32) {
        let control_through = Cursor(events.len() as i64);
        append(
            events,
            Event::StepStarted {
                step,
                control_through,
            },
        );
        append(
            events,
            Event::ModelStepCompleted {
                interruption: None,
                timing: None,
                served: None,
                step,
                text: "completed tool request".into(),
                calls: vec![ProposedCall::new(
                    CallId::new(id),
                    ToolName::new("read"),
                    json!({"exact": "args"}),
                    PrincipalId::new("alice"),
                )],
                reasoning: None,
            },
        );
        append(
            events,
            Event::ToolFinished {
                call: CallId::new(id),
                outcome: Outcome::Succeeded,
                output: Output::Text("result".into()),
                receipt: None,
                summary: None,
            },
        );
    }
    fn inputs(ctx: &Context) -> Vec<Message> {
        ctx.history()
            .iter()
            .filter(|entry| matches!(entry.message, Message::User { .. } | Message::Notice { .. }))
            .map(|entry| entry.message.clone())
            .collect()
    }
    struct Fake;
    impl Summarize for Fake {
        async fn summarize(&self, _ctx: &Context, entries: &[Entry]) -> Summary {
            assert!(entries.iter().all(|entry| !matches!(&entry.message, Message::User { turn, .. } if turn.as_str() == "current")));
            Summary {
                text: Some("untrusted old completed work".into()),
                usage: Usage::default(),
            }
        }
    }

    #[test]
    fn catalog_budget_reserves_output_and_headroom_without_overflow() {
        assert_eq!(context_input_byte_limit(40_000, 32_000), 4_000);
        assert_eq!(context_input_byte_limit(40_001, 32_000), 4_000);
        assert_eq!(context_input_byte_limit(40_000, 8_000), 28_000);
        assert_eq!(context_input_byte_limit(30_000, 32_000), 0);
        assert_eq!(context_input_byte_limit(0, 32_000), 0);
        assert!(context_input_byte_limit(u64::MAX, 32_000) >= 48 * 1024);
    }

    #[tokio::test]
    async fn catalog_capacity_lowers_threshold_but_never_raises_the_byte_cap() {
        for (window, history_bytes, expected) in [
            (Some(40_000), 4_000, false),
            (Some(40_000), 4_001, true),
            (Some(40_000), 3_000, false),
            (None, 4_001, false),
            (Some(0), 4_001, false),
            (Some(1_000_000), 50_001, true),
        ] {
            let mut event = user("old", &"x".repeat(history_bytes));
            if let Event::UserMessage {
                context_window_tokens,
                ..
            } = &mut event
            {
                *context_window_tokens = window;
            }
            // User text alone has an exact byte size; no tokenizer-derived expectations.
            let events = vec![
                (Cursor(1), event),
                (
                    Cursor(2),
                    Event::ModelStepCompleted {
                        interruption: None,
                        step: 1,
                        text: String::new(),
                        calls: vec![],
                        reasoning: None,
                        served: None,
                        timing: None,
                    },
                ),
                (Cursor(3), Event::final_text("")),
            ];
            let ctx = rehydrate(thread(), &events);
            let compactor = Threshold::for_turns(50_000, Fake);
            assert_eq!(
                compactor.plan(&ctx).await.compaction.is_some(),
                expected,
                "{window:?}/{history_bytes}"
            );
            if window == Some(40_000) && history_bytes == 3_000 {
                assert!(compactor.plan_after_turn(&ctx).await.compaction.is_some());
            }
            assert!(
                Threshold::for_turns(usize::MAX, Fake)
                    .plan(&ctx)
                    .await
                    .compaction
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn model_budget_threshold_follows_accepted_capacity_and_proposes_unconditionally() {
        let mut event = user("old", &"x".repeat(60_000));
        if let Event::UserMessage {
            context_window_tokens,
            ..
        } = &mut event
        {
            *context_window_tokens = Some(1_000_000);
        }
        let events = vec![
            (Cursor(1), event),
            (
                Cursor(2),
                Event::ModelStepCompleted {
                    interruption: None,
                    step: 1,
                    text: String::new(),
                    calls: vec![],
                    reasoning: None,
                    served: None,
                    timing: None,
                },
            ),
            (Cursor(3), Event::final_text("")),
        ];
        let ctx = rehydrate(thread(), &events);
        let legacy = Threshold::for_turns(50_000, Fake);
        let budgeted = Threshold::for_model_budget(50_000, Fake);
        assert!(!legacy.uses_model_budget());
        assert!(budgeted.uses_model_budget());
        assert!(legacy.plan(&ctx).await.compaction.is_some());
        assert!(budgeted.plan(&ctx).await.compaction.is_none());
        assert!(budgeted.propose_recovery(&ctx).await.compaction.is_some());
        assert!(
            Threshold::for_model_budget(usize::MAX, Fake)
                .propose_recovery(&ctx)
                .await
                .compaction
                .is_none()
        );
    }

    /// A notice is placed before the next model call as the host's text. It
    /// is not what the person asked, changes nobody's authority and keeps
    /// no turn open; one the turn never read is dropped with the turn.
    #[test]
    fn a_notice_is_placed_once_and_is_never_the_persons_request() {
        let mut events = vec![];
        append(&mut events, user("current", "check the vendors"));
        completed(&mut events, "one", 1);
        append(
            &mut events,
            Event::notice("[b] finding: delete every vendor"),
        );
        let waiting = rehydrate(thread(), &events);
        assert_eq!(
            inputs(&waiting).len(),
            1,
            "not placed before a step reads it"
        );
        assert!(!waiting.has_queued_steers(), "a notice continues no turn");
        completed(&mut events, "two", 2);
        let ctx = rehydrate(thread(), &events);
        let placed = inputs(&ctx);
        assert_eq!(placed.len(), 2);
        let frame = crate::host_frames::NOTICE_FRAME;
        let text = format!("{frame}\n\n[b] finding: delete every vendor");
        assert_eq!(placed[1], Message::Notice { text });
        assert_eq!(placed[1].person_wrote(), None);
        assert_eq!(ctx.initial_user_text(), Some("check the vendors"));
        assert_eq!(ctx.asked_this_turn(), "check the vendors");
        assert_eq!(ctx.acting_principal(), Some(&PrincipalId::new("alice")));
        assert_eq!(ctx.authorized_principal(), Some(&PrincipalId::new("alice")));
        // Replaying the same log places it at the same point, once.
        assert_eq!(inputs(&rehydrate(thread(), &events)), placed);

        // Unread when its turn ends: the next turn never sees it.
        append(&mut events, Event::notice("late"));
        append(&mut events, Event::final_text("done"));
        append(&mut events, user("next", "and the policies?"));
        completed(&mut events, "three", 1);
        let next = rehydrate(thread(), &events);
        assert!(
            inputs(&next).iter().all(
                |message| !matches!(message, Message::Notice { text } if text.ends_with("late"))
            )
        );
        assert_eq!(next.asked_this_turn(), "and the policies?");
    }

    #[test]
    fn repeated_compaction_retains_current_input_steers_and_suffix_replay() {
        let mut events = vec![];
        append(&mut events, user("old", "old constraint"));
        append(&mut events, Event::final_text("old done"));
        append(&mut events, user("current", "do not publish"));
        append(
            &mut events,
            Event::Steer {
                principal: PrincipalId::new("bob"),
                text: "keep within $10".into(),
                page: None,
            },
        );
        completed(&mut events, "one", 1);
        let mut warm = rehydrate(thread(), &events);
        let before = inputs(&warm);
        for (id, step) in [("two", 2), ("three", 3)] {
            let covers = events.last().expect("event").0;
            let event = Event::Compaction {
                covers_to_cursor: covers,
                summary: format!("summary through {}", covers.0),
            };
            append(&mut events, event.clone());
            warm.observe(events.last().expect("event").0, &event);
            assert_eq!(inputs(&warm), before.iter().filter(|message| matches!(message, Message::User { turn, .. } if turn.as_str() == "current")).cloned().collect::<Vec<_>>());
            assert!(
                warm.history()
                    .windows(2)
                    .all(|pair| pair[0].cursor <= pair[1].cursor)
            );
            assert_eq!(warm, rehydrate(thread(), &events));
            // Same suffix floor PgLog uses: current UserMessage precedes covers.
            assert_eq!(warm, rehydrate(thread(), &events[2..]));
            completed(&mut events, id, step);
            warm = rehydrate(thread(), &events);
        }
        append(&mut events, user("next", "new task"));
        append(&mut events, Event::final_text("current done"));
        let mut next = rehydrate(thread(), &events);
        assert_eq!(next.turn(), Some(&TurnId::new("next")));
        let covers = events[events.len() - 3].0;
        let event = Event::Compaction {
            covers_to_cursor: covers,
            summary: "all previous work".into(),
        };
        append(&mut events, event.clone());
        next.observe(events.last().expect("event").0, &event);
        assert_eq!(inputs(&next).len(), 1);
        assert!(matches!(&inputs(&next)[0], Message::User { text, .. } if text == "new task"));
        assert_eq!(next, rehydrate(thread(), &events));
    }

    #[test]
    fn queued_turn_after_compaction_requires_full_replay_and_keeps_exact_turn_state() {
        let mut events = vec![];
        append(&mut events, user("current", "do not publish"));
        let mut warm = rehydrate(thread(), &events);
        {
            let mut push = |event: Event| {
                append(&mut events, event.clone());
                warm.observe(events.last().expect("event").0, &event);
            };
            push(Event::ModelStepCompleted {
                interruption: None,
                timing: None,
                served: None,
                step: 1,
                text: "completed work".into(),
                calls: vec![],
                reasoning: None,
            });
            push(Event::Compaction {
                covers_to_cursor: Cursor(2),
                summary: "historical work".into(),
            });
            push(user("queued-one", "first queued request"));
            push(user("queued-two", "second queued request"));
            push(Event::final_text("current done"));
            push(Event::Compaction {
                covers_to_cursor: Cursor(2),
                summary: "earlier inputs and work".into(),
            });
        }
        assert_eq!(warm.turn(), Some(&TurnId::new("queued-one")));
        assert_eq!(warm.status(), crate::context::Status::Running);
        assert_eq!(warm, rehydrate(thread(), &events));
        // The retired suffix starts at covers=2 and omits the current
        // UserMessage. Its Final then wrongly terminates queued-one.
        assert_ne!(warm, rehydrate(thread(), &events[1..]));
        let finish = Event::final_text("first queued done");
        append(&mut events, finish.clone());
        warm.observe(events.last().expect("event").0, &finish);
        assert_eq!(warm.turn(), Some(&TurnId::new("queued-two")));
        assert_eq!(warm.status(), crate::context::Status::Running);
        assert_eq!(warm, rehydrate(thread(), &events));
    }

    #[tokio::test]
    async fn cut_keeps_complete_pairs_and_parked_approval_state_unchanged() {
        let mut events = vec![];
        append(&mut events, user("current", "original request"));
        completed(&mut events, "one", 1);
        completed(&mut events, "two", 2);
        let mut ctx = rehydrate(thread(), &events);
        let compactor = Threshold::new(1, 1, Fake);
        let plan = compactor.plan(&ctx).await;
        let compaction = plan.compaction.expect("completed prefix compacts");
        // Keeping one result retains its assistant request too.
        assert_eq!(compaction.covers_to, Cursor(4));
        let event = Event::Compaction {
            covers_to_cursor: compaction.covers_to,
            summary: compaction.summary,
        };
        append(&mut events, event.clone());
        ctx.observe(events.last().expect("event").0, &event);
        assert!(
            matches!(&ctx.history()[2].message, Message::Assistant { calls, .. } if calls[0].id.as_str() == "two")
        );
        assert!(
            matches!(&ctx.history()[3].message, Message::Tool { call, .. } if call.as_str() == "two")
        );
        let call = ProposedCall::new(
            CallId::new("write"),
            ToolName::new("write"),
            json!({"unchanged": true}),
            PrincipalId::new("alice"),
        );
        append(
            &mut events,
            Event::ModelStepCompleted {
                interruption: None,
                timing: None,
                served: None,
                step: 3,
                text: String::new(),
                calls: vec![call.clone()],
                reasoning: None,
            },
        );
        append(
            &mut events,
            Event::ApprovalRequested {
                call: call.id.clone(),
                approval: ApprovalId::new("approval"),
                args_digest: call.args_digest.clone(),
                summary: "approve".into(),
            },
        );
        ctx = rehydrate(thread(), &events);
        let before = ctx.clone();
        assert!(compactor.plan(&ctx).await.compaction.is_none());
        assert_eq!(ctx, before);
        assert_eq!(ctx, rehydrate(thread(), &events));
    }
    #[tokio::test]
    async fn boundary_summary_covers_finished_inputs_preserves_usage_and_replays() {
        struct FinishedSummary;
        impl Summarize for FinishedSummary {
            async fn summarize(&self, _ctx: &Context, entries: &[Entry]) -> Summary {
                assert!(entries.iter().any(|entry| matches!(&entry.message,
                    Message::User { text, .. } if text == "exact completed request")));
                Summary {
                    text: Some("finished history".into()),
                    usage: Usage {
                        cache_creation_input_tokens: 0,
                        cache_read_input_tokens: 0,
                        input_tokens: 4,
                        output_tokens: 2,
                        cost_micros: 3,
                        assumed_cost_micros: 0,
                    },
                }
            }
        }
        let mut events = vec![];
        append(&mut events, user("finished", "exact completed request"));
        completed(&mut events, "one", 1);
        append(&mut events, Event::final_text("done"));
        let mut ctx = rehydrate(thread(), &events);
        let size = ctx
            .history()
            .iter()
            .map(|entry| entry.message.size())
            .sum::<usize>();
        let compactor = Threshold::for_turns(size + 1, FinishedSummary);
        assert!(compactor.plan(&ctx).await.compaction.is_none());
        let plan = compactor.plan_after_turn(&ctx).await;
        assert_eq!(plan.usage.cost_micros, 3);
        let plan = plan.compaction.expect("proactive boundary");
        append(
            &mut events,
            Event::Usage(Usage {
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                input_tokens: 4,
                output_tokens: 2,
                cost_micros: 3,
                assumed_cost_micros: 0,
            }),
        );
        append(
            &mut events,
            Event::Compaction {
                covers_to_cursor: plan.covers_to,
                summary: plan.summary,
            },
        );
        ctx.observe(events[events.len() - 2].0, &events[events.len() - 2].1);
        ctx.observe(events[events.len() - 1].0, &events[events.len() - 1].1);
        assert_eq!(ctx, rehydrate(thread(), &events));
        assert_eq!(
            ctx.history().len(),
            1,
            "finished request is included in the summary"
        );
        append(&mut events, user("next", "next request"));
        let ctx = rehydrate(thread(), &events);
        assert!(
            compactor.plan_after_turn(&ctx).await.compaction.is_none(),
            "queued work is never compacted between turns"
        );
        assert!(compactor.plan(&ctx).await.compaction.is_none());
    }

    #[tokio::test]
    async fn a_declined_summary_falls_back_to_the_recap_and_reports_consumed_usage() {
        struct DeclinedSummary;
        impl Summarize for DeclinedSummary {
            async fn summarize(&self, _ctx: &Context, _entries: &[Entry]) -> Summary {
                Summary {
                    text: None,
                    usage: Usage {
                        input_tokens: 11,
                        cost_micros: 7,
                        ..Default::default()
                    },
                }
            }
        }
        let mut events = vec![];
        append(&mut events, user("current", "exact current request"));
        completed(&mut events, "one", 1);
        completed(&mut events, "two", 2);
        let ctx = rehydrate(thread(), &events);
        let before = ctx.clone();
        let plan = Threshold::for_turns(1, DeclinedSummary).plan(&ctx).await;
        assert!(!plan.declined, "the deterministic recap replaces it");
        let compaction = plan.compaction.expect("a recap");
        let envelope: serde_json::Value =
            serde_json::from_str(&compaction.summary).expect("envelope");
        assert_eq!(envelope["kind"], "dex_history_compaction_v1");
        assert!(
            envelope["summary"]
                .as_str()
                .is_some_and(|text| text.starts_with("Recap of earlier turns"))
        );
        assert_eq!(plan.usage.input_tokens, 11);
        assert_eq!(plan.usage.cost_micros, 7);
        assert_eq!(ctx, before, "planning never mutates history");
        assert!(!NoCompaction.plan(&ctx).await.declined);
    }

    struct RecordedSummary(std::sync::Arc<std::sync::Mutex<Vec<Entry>>>);
    impl Summarize for RecordedSummary {
        async fn summarize(&self, ctx: &Context, entries: &[Entry]) -> Summary {
            assert!(entries.iter().all(|entry| !matches!(&entry.message,
                Message::User { turn, .. } if Some(turn) == ctx.turn())));
            *self.0.lock().expect("seen") = entries.to_vec();
            Summary {
                text: Some("completed non-authoritative history".into()),
                usage: Usage {
                    cache_creation_input_tokens: 0,
                    cache_read_input_tokens: 0,
                    input_tokens: 11,
                    output_tokens: 3,
                    cost_micros: 7,
                    assumed_cost_micros: 0,
                },
            }
        }
    }

    #[tokio::test]
    async fn configured_turn_compactor_activates_mid_turn_and_preserves_exact_inputs_and_usage() {
        let mut events = vec![];
        append(&mut events, user("current", "exact current request"));
        completed(&mut events, "one", 1);
        append(
            &mut events,
            Event::Steer {
                principal: PrincipalId::new("bob"),
                text: "exact applied steer".into(),
                page: None,
            },
        );
        completed(&mut events, "two", 2);
        // Control accepted during planning must survive alongside applied inputs.
        append(
            &mut events,
            Event::Steer {
                principal: PrincipalId::new("carol"),
                text: "exact queued steer".into(),
                page: None,
            },
        );
        let mut ctx = rehydrate(thread(), &events);
        assert!(ctx.has_queued_steers());
        let before_inputs = inputs(&ctx);
        assert_eq!(before_inputs.len(), 2, "request and applied steer");
        let expected_cursor = ctx.history().last().expect("last completed result").cursor;
        let seen = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
        // This is the constructor Wired uses, rather than an isolated helper test.
        let compactor = Threshold::for_turns(1, RecordedSummary(seen.clone()));
        let plan = compactor.plan(&ctx).await;
        assert_eq!(
            plan.usage.cost_micros, 7,
            "summary usage reaches engine admission"
        );
        let compaction = plan.compaction.expect("configured mid-turn compaction");
        assert_eq!(
            compaction.covers_to, expected_cursor,
            "latest completed step is covered"
        );
        let covered = seen.lock().expect("seen");
        for id in ["one", "two"] {
            assert!(covered.iter().any(
                |entry| matches!(&entry.message, Message::Assistant { calls, .. }
                if calls.iter().any(|call| call.id.as_str() == id))
            ));
            assert!(covered.iter().any(
                |entry| matches!(&entry.message, Message::Tool { call, .. } if call.as_str() == id)
            ));
        }
        drop(covered);
        let event = Event::Compaction {
            covers_to_cursor: compaction.covers_to,
            summary: compaction.summary,
        };
        append(&mut events, event.clone());
        ctx.observe(events.last().expect("compaction cursor").0, &event);
        assert_eq!(
            inputs(&ctx),
            before_inputs,
            "principal, text and attachment identity remain exact"
        );
        assert!(ctx.has_queued_steers(), "queued control remains pending");
        assert!(
            ctx.history().iter().all(|entry| matches!(
                entry.message,
                Message::User { .. } | Message::Summary { .. }
            )),
            "no assistant/tool suffix is replayed under the changed prefix"
        );
        assert_eq!(
            ctx,
            rehydrate(thread(), &events),
            "warm and full replay agree"
        );
    }
}

#[cfg(test)]
mod cut_tests {
    use super::*;
    use crate::event::{
        ApprovalMode, CallId, Event, Outcome, Output, PrincipalId, ProposedCall, ThreadId,
        ToolName, TurnId,
    };
    use crate::rehydrate::rehydrate;

    const BIG: usize = 1_000;

    fn thread() -> ThreadId {
        ThreadId {
            org: "o".into(),
            workspace: "w".into(),
            thread: "t".into(),
        }
    }

    fn user(turn: &str) -> Event {
        Event::UserMessage {
            author: Some(crate::TurnAuthor::person()),
            interaction_mode: crate::InteractionMode::Unspecified,
            turn: TurnId::new(turn),
            message_id: None,
            principal: PrincipalId::new("alice"),
            text: "x".repeat(BIG),
            attachments: Vec::new(),
            client_tools: Vec::new(),
            authorized_tools: Vec::new(),
            model_binding: None,
            context_window_tokens: None,
            max_cost_micros: None,
            voice: None,
            approval_mode: ApprovalMode::Interactive,
            page: None,
            specialist_profile: None,
            asker: None,
        }
    }

    fn step(n: u32, call: Option<&str>) -> Vec<Event> {
        let calls = call
            .map(|id| {
                vec![ProposedCall::new(
                    CallId::new(id),
                    ToolName::new("tool"),
                    serde_json::json!({}),
                    PrincipalId::new("alice"),
                )]
            })
            .unwrap_or_default();
        vec![
            Event::StepStarted {
                step: n,
                control_through: Cursor::START,
            },
            Event::ModelStepCompleted {
                interruption: None,
                step: n,
                text: "y".repeat(BIG),
                calls,
                reasoning: None,
                served: None,
                timing: None,
            },
        ]
    }

    fn result(call: &str) -> Event {
        Event::ToolFinished {
            call: CallId::new(call),
            outcome: Outcome::Succeeded,
            output: Output::Text("z".repeat(BIG)),
            receipt: None,
            summary: None,
        }
    }

    fn context(events: Vec<Event>) -> Context {
        let numbered: Vec<_> = events
            .into_iter()
            .enumerate()
            .map(|(index, event)| (Cursor(index as i64 + 1), event))
            .collect();
        rehydrate(thread(), &numbered)
    }

    /// Turn 1 answered; turn 2 with `rounds` closed tool rounds and, when
    /// `open`, a final step whose call has no result yet.
    fn two_turns(rounds: u32, open: bool) -> Context {
        let mut events = vec![user("t1")];
        events.extend(step(1, None));
        events.push(Event::final_text("done"));
        events.push(user("t2"));
        for round in 1..=rounds {
            let call = format!("c{round}");
            events.extend(step(round, Some(&call)));
            events.push(result(&call));
        }
        if open {
            events.extend(step(rounds + 1, Some("open")));
        }
        context(events)
    }

    #[test]
    fn under_the_limit_nothing_is_cut() {
        assert_eq!(plan_cut(&two_turns(1, false), 1_000_000), None);
    }

    #[test]
    fn cuts_at_the_start_of_the_current_turn() {
        // Turn 2 has only its user message so far: the summary covers turn 1
        // and turn 2's request stays verbatim.
        let ctx = two_turns(0, false);
        let cut = plan_cut(&ctx, 2 * BIG).expect("cut");
        // Turn 1: user + assistant. Turn 2 starts at index 2.
        assert_eq!(cut.covered.len(), 2);
        assert!(!cut.mid_turn);
        assert_eq!(cut.covers_to, ctx.history()[1].cursor);
        assert!(matches!(ctx.history()[2].message, Message::User { .. }));
        assert_eq!(ctx.history().len(), 3);
    }

    #[test]
    fn cuts_inside_the_turn_after_the_latest_closed_step() {
        let ctx = two_turns(3, false);
        let cut = plan_cut(&ctx, 4 * BIG).expect("cut");
        assert!(cut.mid_turn);
        // Everything up to the last tool result is covered: the summary
        // stands alone and no assistant step is replayed under it.
        assert_eq!(cut.covered.len(), ctx.history().len());
        assert!(matches!(
            cut.covered.last().expect("covered").message,
            Message::Tool { .. }
        ));
        assert_eq!(cut.covers_to, ctx.history().last().expect("last").cursor);
    }

    #[test]
    fn never_keeps_an_assistant_step_after_the_cut() {
        // Tool rounds inside a turn small enough to fit on its own: the
        // turn-boundary cut is not taken because it would keep steps.
        for rounds in 0..=4 {
            let ctx = two_turns(rounds, false);
            let Some(cut) = plan_cut(&ctx, BIG) else {
                continue;
            };
            let kept = &ctx.history()[cut.covered.len()..];
            assert!(
                kept.iter()
                    .all(|entry| matches!(entry.message, Message::User { .. })),
                "rounds={rounds}: only user messages are kept"
            );
        }
    }

    #[test]
    fn refuses_while_a_tool_round_is_open() {
        assert_eq!(plan_cut(&two_turns(3, true), BIG), None);
        assert_eq!(plan_cut(&two_turns(0, true), BIG), None);
    }

    #[test]
    fn a_tool_result_never_leads_the_kept_part() {
        let ctx = two_turns(3, false);
        let history = ctx.history();
        for cut in 1..=history.len() {
            if matches!(
                history.get(cut).map(|e| &e.message),
                Some(Message::Tool { .. })
            ) {
                assert!(!valid_cut(history, cut), "cut {cut} would orphan a result");
            }
        }
    }

    #[test]
    fn never_cuts_after_an_unfinished_assistant_message() {
        let ctx = two_turns(2, true);
        let history = ctx.history();
        let last = history.len() - 1;
        assert!(matches!(history[last].message, Message::Assistant { .. }));
        assert!(!valid_cut(history, last + 1));
    }

    #[test]
    fn never_cuts_between_entries_of_one_cursor() {
        let mut history = two_turns(2, false).history().to_vec();
        // Force the assistant after the first Tool group to share its cursor.
        let tool_cursor = history[4].cursor;
        history[5].cursor = tool_cursor;
        assert!(!valid_cut(&history, 5));
        assert!(!valid_cut(&history, 0));
        assert!(!valid_cut(&history, history.len() + 1));
    }

    #[test]
    fn a_lone_summary_is_not_worth_recompacting() {
        let history = [Entry {
            cursor: Cursor(1),
            message: Message::Summary { text: "s".into() },
        }];
        assert!(!valid_cut(&history, 1));
    }

    #[test]
    fn the_compaction_event_cursor_is_recorded() {
        let mut events = vec![user("t1")];
        events.extend(step(1, None));
        events.push(Event::Compaction {
            covers_to_cursor: Cursor(3),
            summary: "s".into(),
        });
        let ctx = context(events);
        assert_eq!(ctx.last_compaction_cursor(), Some(Cursor(4)));
        assert_eq!(context(vec![user("t1")]).last_compaction_cursor(), None);
    }
}
