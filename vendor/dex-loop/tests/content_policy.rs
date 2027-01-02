//! Writing rules are enforced before model prose becomes visible or effects run.

use crate::support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dex_loop::{
    ApprovalMode, Budget, CancellationToken, Context, Event, Exit, TurnContentPolicy, TurnId,
    TurnVoice,
};
use futures_util::FutureExt as _;
use serde_json::json;
use support::*;

fn budget() -> Budget {
    Budget {
        max_steps: 10,
        max_tokens: 1_000_000,
        max_cost_micros: 1_000_000,
        wall: Duration::from_secs(30),
    }
}

fn start(log: &FakeLog, policy: TurnContentPolicy) -> Context {
    log.host_append(Event::UserMessage {
        author: Some(dex_loop::TurnAuthor::person()),
        interaction_mode: dex_loop::InteractionMode::Unspecified,
        turn: TurnId::new("policy-turn"),
        message_id: None,
        principal: alice(),
        text: "Prepare the update".into(),
        attachments: Vec::new(),
        client_tools: Vec::new(),
        authorized_tools: Vec::new(),
        model_binding: None,
        context_window_tokens: None,
        max_cost_micros: None,
        voice: Some(Box::new(TurnVoice {
            policy: Some(policy),
            tone: Vec::new(),
        })),
        approval_mode: ApprovalMode::Interactive,
        page: None,
        specialist_profile: None,
        asker: None,
    });
    log.rehydrate()
}

#[tokio::test]
async fn prohibited_text_split_across_chunks_never_leaks_or_dispatches_a_mutation() {
    let log = FakeLog::default();
    let rejected = vec![
        text("We fos"),
        text("ter growth."),
        call("update", json!({})),
        usage(3, 4, 7),
    ];
    let model = FakeModel::new(vec![rejected.clone(), rejected.clone(), rejected]);
    let tools = FakeTools::new(vec![write_tool("update")]);
    let mut ctx = start(
        &log,
        TurnContentPolicy {
            forbidden_terms: vec!["foster".into()],
            ..TurnContentPolicy::default()
        },
    );
    assert_eq!(
        engine(&log, &model, &tools, budget())
            .run(&mut ctx, &CancellationToken::new())
            .await,
        Ok(Exit::Failed)
    );
    assert!(
        log.text_writes().is_empty(),
        "unchecked text reached the visible log"
    );
    assert!(
        tools.runs().is_empty(),
        "a rejected step dispatched its mutation"
    );
    assert_eq!(ctx.usage().cost_micros, 21);
    assert_eq!(ctx, log.rehydrate());
}

#[tokio::test]
async fn guidance_only_policy_preserves_incremental_streaming() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![vec![text("Hel"), text("lo")]]);
    let tools = FakeTools::new(vec![]);
    let mut ctx = start(
        &log,
        TurnContentPolicy {
            response_guidance: "Keep it brief.".into(),
            ..TurnContentPolicy::default()
        },
    );
    assert_eq!(
        engine(&log, &model, &tools, budget())
            .run(&mut ctx, &CancellationToken::new())
            .await,
        Ok(Exit::Done)
    );
    assert_eq!(log.text_writes(), vec!["Hel", "lo"]);
}

#[tokio::test]
async fn prohibited_thinking_is_rejected_before_any_visible_prose() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![vec![
        thinking("fos"),
        thinking("ter"),
        text("Safe answer"),
        usage(2, 3, 5),
    ]]);
    let tools = FakeTools::new(vec![]);
    let mut ctx = start(
        &log,
        TurnContentPolicy {
            forbidden_terms: vec!["foster".into()],
            ..Default::default()
        },
    );
    assert_eq!(
        engine(&log, &model, &tools, budget())
            .run(&mut ctx, &CancellationToken::new())
            .await,
        Ok(Exit::Failed)
    );
    assert!(log.text_writes().is_empty());
    assert!(
        !log.events()
            .iter()
            .any(|event| matches!(event, Event::ThinkingDelta { .. } | Event::Final { .. }))
    );
    assert_eq!(ctx.usage().cost_micros, 5);
    assert_eq!(ctx, log.rehydrate());
}

#[tokio::test]
async fn partial_controlled_answer_is_not_published_as_a_cutoff_answer() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![vec![
        text("Deixic partial"),
        usage(2, 3, 5),
        Err(dex_loop::ModelError {
            class: dex_loop::ErrorClass::Truncated,
            message: "Stream ended early".into(),
        }),
    ]]);
    let tools = FakeTools::new(vec![]);
    let mut ctx = start(
        &log,
        TurnContentPolicy {
            required_terms: vec!["Deixic".into()],
            ..Default::default()
        },
    );
    assert_eq!(
        engine(&log, &model, &tools, budget())
            .run(&mut ctx, &CancellationToken::new())
            .await,
        Ok(Exit::Failed)
    );
    assert!(log.text_writes().is_empty());
    assert!(!log.events().iter().any(|event| matches!(
        event,
        Event::Final { .. } | Event::ModelStepCompleted { .. }
    )));
    assert_eq!(ctx.usage().cost_micros, 5);
    assert_eq!(ctx, log.rehydrate());
}

#[tokio::test]
async fn controlled_output_is_bounded_before_publication() {
    let log = FakeLog::default();
    let oversized = "x".repeat(256 * 1024 + 1);
    let model = FakeModel::new(vec![vec![text(&oversized)]]);
    let tools = FakeTools::new(vec![]);
    let mut ctx = start(
        &log,
        TurnContentPolicy {
            forbidden_terms: vec!["foster".into()],
            ..Default::default()
        },
    );
    assert_eq!(
        engine(&log, &model, &tools, budget())
            .run(&mut ctx, &CancellationToken::new())
            .await,
        Ok(Exit::Failed)
    );
    assert!(log.text_writes().is_empty());
    assert!(log.events().iter().any(|event| matches!(event, Event::Error { message, .. } if message.starts_with("content_policy_output_too_large:"))));
}

#[tokio::test]
async fn canceled_controlled_answer_leaves_no_unchecked_text_in_recovery() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![vec![text("Deixic partial"), usage(2, 3, 5)]]).hanging();
    let tools = FakeTools::new(vec![]);
    let mut ctx = start(
        &log,
        TurnContentPolicy {
            required_terms: vec!["Deixic".into()],
            ..Default::default()
        },
    );
    let engine = engine(&log, &model, &tools, budget());
    let cancel = CancellationToken::new();
    let (exit, ()) = tokio::join!(engine.run(&mut ctx, &cancel), async {
        tokio::time::sleep(Duration::from_millis(20)).await;
        cancel.cancel();
    });
    assert_eq!(exit, Ok(Exit::Interrupted));
    assert!(log.text_writes().is_empty());
    assert!(
        !log.events().iter().any(
            |event| matches!(event, Event::ModelStepCompleted { text, .. } if !text.is_empty())
        )
    );
    assert_eq!(ctx.usage().cost_micros, 5);
    assert_eq!(ctx, log.rehydrate());
}

#[tokio::test]
async fn rehydrated_policy_requires_final_terms_sources_and_response_word_limit() {
    for (policy, answer) in [
        (
            TurnContentPolicy {
                required_terms: vec!["Deixic".into()],
                ..Default::default()
            },
            "Evidence only",
        ),
        (
            TurnContentPolicy {
                require_citations: true,
                ..Default::default()
            },
            "No source",
        ),
        (
            TurnContentPolicy {
                allowed_citation_domains: vec!["example.com".into()],
                ..Default::default()
            },
            "[Source](https://evilexample.com/a)",
        ),
        (
            TurnContentPolicy {
                max_response_words: 1,
                ..Default::default()
            },
            "Too many words",
        ),
    ] {
        let log = FakeLog::default();
        start(&log, policy);
        let mut recovered = log.rehydrate();
        let model = FakeModel::new(vec![vec![text(answer)]]);
        let tools = FakeTools::new(vec![]);
        assert_eq!(
            engine(&log, &model, &tools, budget())
                .run(&mut recovered, &CancellationToken::new())
                .await,
            Ok(Exit::Failed)
        );
        assert!(log.text_writes().is_empty());
        assert_eq!(recovered, log.rehydrate());
    }
}

#[tokio::test]
async fn rejected_step_closes_prefetched_reads_without_committing_them_or_writes() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![vec![
        call("search", json!({"key": "a"})),
        text("fos"),
        text("ter"),
        call("update", json!({})),
        usage(2, 3, 5),
    ]])
    .with_chunk_delay(Duration::from_millis(5));
    let tools = FakeTools::new(vec![read_tool("search"), write_tool("update")]);
    let mut ctx = start(
        &log,
        TurnContentPolicy {
            forbidden_terms: vec!["foster".into()],
            ..Default::default()
        },
    );
    assert_eq!(
        engine(&log, &model, &tools, budget())
            .run(&mut ctx, &CancellationToken::new())
            .await,
        Ok(Exit::Failed)
    );
    assert!(log.text_writes().is_empty());
    assert_eq!(tools.run_ids(), vec!["policy-turn-1-0"]);
    assert_eq!(
        log.events()
            .iter()
            .filter(|event| matches!(event, Event::ToolStarted { .. }))
            .count(),
        1
    );
    assert_eq!(
        log.events()
            .iter()
            .filter(|event| matches!(event, Event::ToolFinished { .. }))
            .count(),
        1
    );
    assert!(
        !log.events()
            .iter()
            .any(|event| matches!(event, Event::ModelStepCompleted { .. }))
    );
    assert_eq!(ctx.usage().cost_micros, 5);
    assert_eq!(ctx, log.rehydrate());
}

#[tokio::test]
async fn compliant_controlled_answer_and_progress_are_published_after_validation() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![vec![
        thinking("Checking evidence."),
        text("Dei"),
        text("xic approved. [Source](https://docs.example.com/a)"),
        usage(2, 3, 5),
    ]]);
    let tools = FakeTools::new(vec![]);
    let mut ctx = start(
        &log,
        TurnContentPolicy {
            required_terms: vec!["Deixic".into()],
            require_citations: true,
            allowed_citation_domains: vec!["example.com".into()],
            max_response_words: 3,
            ..Default::default()
        },
    );
    assert_eq!(
        engine(&log, &model, &tools, budget())
            .run(&mut ctx, &CancellationToken::new())
            .await,
        Ok(Exit::Done)
    );
    assert_eq!(
        log.text_writes(),
        vec!["Deixic approved. [Source](https://docs.example.com/a)"]
    );
    assert!(log.events().iter().any(
        |event| matches!(event, Event::ThinkingDelta { text } if text == "Checking evidence.")
    ));
    assert_eq!(ctx, log.rehydrate());
}

#[tokio::test]
async fn rejected_draft_is_repaired_without_publishing_or_dispatching_rejected_calls() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![
            text("We foster growth."),
            call("update", json!({})),
            usage(3, 4, 7),
        ],
        vec![text("We support growth."), usage(5, 6, 11)],
    ]);
    let tools = FakeTools::new(vec![write_tool("update")]);
    let mut ctx = start(
        &log,
        TurnContentPolicy {
            forbidden_terms: vec!["foster".into()],
            ..Default::default()
        },
    );
    assert_eq!(
        engine(&log, &model, &tools, budget())
            .run(&mut ctx, &CancellationToken::new())
            .await,
        Ok(Exit::Done)
    );
    assert_eq!(log.text_writes(), vec!["We support growth."]);
    assert!(tools.runs().is_empty());
    assert_eq!(ctx.usage().cost_micros, 18);
    assert_eq!(ctx, log.rehydrate());
}

#[tokio::test]
async fn scoped_sentence_rule_rejects_long_draft_and_accepts_short_repair() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![text("This sentence has too many words.")],
        vec![text("Keep it brief.")],
    ]);
    let tools = FakeTools::new(vec![]);
    let policy: TurnContentPolicy = serde_json::from_value(
        json!({"guide_version":0, "response_rules":{"max_sentence_words":3}}),
    )
    .unwrap();
    let mut ctx = start(&log, policy);
    assert_eq!(
        engine(&log, &model, &tools, budget())
            .run(&mut ctx, &CancellationToken::new())
            .await,
        Ok(Exit::Done)
    );
    assert_eq!(log.text_writes(), vec!["Keep it brief."]);
}

#[tokio::test]
async fn repair_cap_survives_rehydration_and_never_restarts_the_allowance() {
    let log = FakeLog::default();
    let mut ctx = start(
        &log,
        TurnContentPolicy {
            forbidden_terms: vec!["foster".into()],
            ..Default::default()
        },
    );
    for step in [1, 2] {
        log.host_append(Event::StepStarted {
            step,
            control_through: ctx.control_cursor(),
        });
        log.host_append(Event::ModelAttemptAbandoned { step });
        log.host_append(Event::ContentPolicyRepairRequested {
            step,
            feedback: "forbidden_terms[0] at response".into(),
            draft: None,
        });
        ctx = log.rehydrate();
    }
    assert_eq!(ctx.content_policy_repairs(), 2);
    let model = FakeModel::new(vec![vec![text("foster"), call("update", json!({}))]]);
    let tools = FakeTools::new(vec![write_tool("update")]);
    assert_eq!(
        engine(&log, &model, &tools, budget())
            .run(&mut ctx, &CancellationToken::new())
            .await,
        Ok(Exit::Failed)
    );
    assert_eq!(ctx.content_policy_repairs(), 2);
    assert!(log.text_writes().is_empty());
    assert!(tools.runs().is_empty());
    assert_eq!(ctx, log.rehydrate());
}

struct BufferedDraft;

impl dex_loop::FinalCheck for BufferedDraft {
    fn buffers_reply(&self) -> bool {
        true
    }

    fn prepare_reply(&self, ctx: &Context, reply: String) -> Result<String, String> {
        assert_eq!(ctx.turn_outputs().len(), 1);
        if reply == "verified dex.read_attachment draft" {
            Ok("Rendered requirement and source link.".into())
        } else {
            Err("Return a draft backed by the read.".into())
        }
    }

    fn check<'a>(
        &'a self,
        _thread: &'a dex_loop::ThreadId,
        _asked: &'a str,
        reply: String,
        _outputs: &'a [dex_loop::TurnOutput],
        _held: &'a [dex_loop::ToolName],
    ) -> futures_util::future::BoxFuture<'a, dex_loop::FinalReply> {
        Box::pin(async move { reply.into() })
    }
}

#[tokio::test]
async fn buffered_draft_reads_then_repairs_before_publication() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![
            thinking("Private model reasoning."),
            text("Unverified progress."),
            call("read", json!({})),
        ],
        vec![text("bad draft")],
        vec![text("verified dex."), text("read_attachment draft")],
    ]);
    let tools = FakeTools::new(vec![read_tool("read")]);
    let mut ctx = start(&log, TurnContentPolicy::default());
    assert_eq!(
        dex_loop::Engine::new(
            log.clone(),
            model.clone(),
            tools.clone(),
            FakeEffects::default(),
            dex_loop::Lexicon::new([("dex.read_attachment", "Read an attachment")]),
            budget(),
        )
        .with_final_check(std::sync::Arc::new(BufferedDraft))
        .run(&mut ctx, &CancellationToken::new())
        .await,
        Ok(Exit::Done)
    );
    assert_eq!(tools.runs().len(), 1);
    assert_eq!(
        log.text_writes(),
        vec!["Rendered requirement and source link."]
    );
    assert!(
        log.events()
            .iter()
            .any(|event| matches!(event, Event::ContentPolicyRepairRequested { .. }))
    );
    assert!(log.events().iter().any(|event| matches!(
        event, Event::Final { text, .. } if text == "Rendered requirement and source link."
    )));
    assert!(!log.events().iter().any(|event| match event {
        Event::ThinkingDelta { .. } => true,
        Event::ModelStepCompleted { text, .. } => {
            text == "bad draft" || text == "Unverified progress."
        }
        _ => false,
    }));
    assert_eq!(ctx, log.rehydrate());
}

/// A check that rejects every draft, optionally salvaging the last one.
struct RejectsEveryDraft {
    salvage: bool,
}

impl dex_loop::FinalCheck for RejectsEveryDraft {
    fn buffers_reply(&self) -> bool {
        true
    }

    fn prepare_reply(&self, _ctx: &Context, _reply: String) -> Result<String, String> {
        Err("document_draft.source_unmatched: Copy exact text from the read.".into())
    }

    fn salvage_reply(&self, _ctx: &Context, reply: String) -> Option<String> {
        self.salvage
            .then(|| format!("Only what matched the read: {}", reply.len()))
    }

    fn check<'a>(
        &'a self,
        _thread: &'a dex_loop::ThreadId,
        _asked: &'a str,
        reply: String,
        _outputs: &'a [dex_loop::TurnOutput],
        _held: &'a [dex_loop::ToolName],
    ) -> futures_util::future::BoxFuture<'a, dex_loop::FinalReply> {
        Box::pin(async move { reply.into() })
    }
}

/// The production turn (trace 090d409f…): read, then three healthy final
/// answers that the grounding check rejects. Each is abandoned and repaired;
/// the third is never reported as an AI-service failure.
async fn three_rejected_drafts(salvage: bool) -> (FakeLog, Result<Exit, dex_loop::Fenced>) {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![call("read", json!({}))],
        vec![text("draft one")],
        vec![text("draft two")],
        vec![text("draft three")],
    ]);
    let tools = FakeTools::new(vec![read_tool("read")]);
    let mut ctx = start(&log, TurnContentPolicy::default());
    let exit = dex_loop::Engine::new(
        log.clone(),
        model.clone(),
        tools.clone(),
        FakeEffects::default(),
        dex_loop::Lexicon::default(),
        budget(),
    )
    .with_final_check(std::sync::Arc::new(RejectsEveryDraft { salvage }))
    .run(&mut ctx, &CancellationToken::new())
    .await;
    assert_eq!(ctx.content_policy_repairs(), 2);
    assert_eq!(ctx, log.rehydrate());
    (log, exit)
}

#[tokio::test]
async fn a_draft_the_check_cannot_back_ends_as_answer_unsupported_not_model_failed() {
    let (log, exit) = three_rejected_drafts(false).await;
    assert_eq!(exit, Ok(Exit::Failed));
    let errors: Vec<_> = log
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Error { code, class, .. } => Some((code, class)),
            _ => None,
        })
        .collect();
    assert_eq!(
        errors,
        [(
            dex_loop::ErrorCode::AnswerUnsupported,
            Some(dex_loop::ErrorClass::Rejected)
        )]
    );
    assert!(log.text_writes().is_empty());
}

#[tokio::test]
async fn the_last_rejected_draft_is_salvaged_instead_of_failing_the_turn() {
    let (log, exit) = three_rejected_drafts(true).await;
    assert_eq!(exit, Ok(Exit::Done));
    assert!(log.events().iter().any(|event| matches!(
        event, Event::Final { text, .. } if text == "Only what matched the read: 11"
    )));
    assert!(
        !log.events()
            .iter()
            .any(|event| matches!(event, Event::Error { .. }))
    );
    // Earlier drafts were still repaired, never published.
    assert!(
        !log.text_writes()
            .iter()
            .any(|text| text.starts_with("draft"))
    );
}

#[test]
fn the_answer_unsupported_line_meets_the_voice_standard() {
    assert!(dex_loop::voice_check::check(dex_loop::ANSWER_UNSUPPORTED_LINE).is_empty());
    assert!(!dex_loop::ANSWER_UNSUPPORTED_LINE.contains("AI service"));
}

/// A check whose records show the sync re-read is queued, not done: a reply
/// that says it is fixed disagrees with them.
struct QueuedNotDone;

const QUEUED_FACT: &str = "claims.mismatch: The re-read is queued, not finished.";

impl dex_loop::FinalCheck for QueuedNotDone {
    fn defers_publication(&self) -> bool {
        true
    }

    fn reflect<'a>(
        &'a self,
        _thread: &'a dex_loop::ThreadId,
        reply: &'a str,
        _outputs: &'a [dex_loop::TurnOutput],
        _held: &'a [dex_loop::ToolName],
    ) -> futures_util::future::BoxFuture<'a, Option<String>> {
        Box::pin(async move { reply.contains("fixed").then(|| QUEUED_FACT.to_owned()) })
    }

    fn check<'a>(
        &'a self,
        _thread: &'a dex_loop::ThreadId,
        _asked: &'a str,
        reply: String,
        _outputs: &'a [dex_loop::TurnOutput],
        _held: &'a [dex_loop::ToolName],
    ) -> futures_util::future::BoxFuture<'a, dex_loop::FinalReply> {
        Box::pin(async move { reply.into() })
    }
}

struct WaitingReviewer(tokio::sync::Notify);

impl dex_loop::FinalCheck for WaitingReviewer {
    fn defers_publication(&self) -> bool {
        true
    }

    fn reflect<'a>(
        &'a self,
        _thread: &'a dex_loop::ThreadId,
        _reply: &'a str,
        _outputs: &'a [dex_loop::TurnOutput],
        _held: &'a [dex_loop::ToolName],
    ) -> futures_util::future::BoxFuture<'a, Option<String>> {
        self.0.notify_one();
        Box::pin(std::future::pending())
    }

    fn check<'a>(
        &'a self,
        _thread: &'a dex_loop::ThreadId,
        _asked: &'a str,
        reply: String,
        _outputs: &'a [dex_loop::TurnOutput],
        _held: &'a [dex_loop::ToolName],
    ) -> futures_util::future::BoxFuture<'a, dex_loop::FinalReply> {
        Box::pin(async move { reply.into() })
    }
}

fn work_updates(log: &FakeLog) -> Vec<String> {
    log.events()
        .into_iter()
        .filter_map(|event| match event {
            Event::WorkUpdate { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

/// A held answer shows nothing until its check ends. The person sees what Dex
/// is doing instead, and never the draft.
#[tokio::test]
async fn a_held_answer_says_it_is_being_written_then_checked() {
    let answer = "The GitHub re-read is queued. ".repeat(10);
    let (half, rest) = answer.split_at(answer.len() / 2);
    let log = FakeLog::default();
    let model = FakeModel::new(vec![vec![text(half), text(rest)]]);
    let tools = FakeTools::new(Vec::new());
    let mut ctx = start(&log, TurnContentPolicy::default());
    let exit = engine(&log, &model, &tools, budget())
        .with_final_check(std::sync::Arc::new(QueuedNotDone))
        .run(&mut ctx, &CancellationToken::new())
        .await;
    assert_eq!(exit, Ok(Exit::Done));
    assert_eq!(
        work_updates(&log),
        [
            "Writing your answer.",
            "Checking the answer against your records."
        ]
    );
    let events = log.events();
    let checking = events
        .iter()
        .rposition(|event| matches!(event, Event::WorkUpdate { .. }))
        .unwrap();
    let shown = events
        .iter()
        .position(|event| matches!(event, Event::TextDelta { .. } | Event::Final { .. }))
        .unwrap();
    assert!(checking < shown, "the answer shows only after the check");
}

/// An answer shown as it is written needs no note about itself.
#[tokio::test]
async fn a_streamed_answer_writes_no_work_update() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![vec![text(&"All four checks pass. ".repeat(20))]]);
    let tools = FakeTools::new(Vec::new());
    let mut ctx = start(&log, TurnContentPolicy::default());
    let exit = engine(&log, &model, &tools, budget())
        .run(&mut ctx, &CancellationToken::new())
        .await;
    assert_eq!(exit, Ok(Exit::Done));
    assert!(work_updates(&log).is_empty());
}

const LEAD_IN: &str = "Checking who still has admin access in Okta.";
const HELD_ANSWER: &str = "The GitHub re-read is queued.";

/// One held turn: `first` is the model's first step, then it answers.
async fn held_turn(
    first: Vec<Result<dex_loop::ModelChunk, dex_loop::ModelError>>,
    check: std::sync::Arc<dyn dex_loop::FinalCheck>,
    policy: TurnContentPolicy,
    budget: Budget,
) -> (FakeLog, FakeTools, Context) {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![first, vec![text(HELD_ANSWER)]]);
    let tools = FakeTools::new(vec![read_tool("read")]);
    let mut ctx = start(&log, policy);
    let _exit = dex_loop::Engine::new(
        log.clone(),
        model,
        tools.clone(),
        FakeEffects::default(),
        dex_loop::Lexicon::new([
            ("dex.read_attachment", "your attachment"),
            ("oktapus", "the directory"),
        ]),
        budget,
    )
    .with_final_check(check)
    .run(&mut ctx, &CancellationToken::new())
    .await;
    (log, tools, ctx)
}

async fn held_lead_in(lead_in: &str) -> (FakeLog, FakeTools, Context) {
    held_turn(
        vec![text(lead_in), call("read", json!({}))],
        std::sync::Arc::new(QueuedNotDone),
        TurnContentPolicy::default(),
        budget(),
    )
    .await
}

fn interims(log: &FakeLog) -> Vec<String> {
    log.events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Interim { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

const SO_FAR: &str = "Okta has 4 admins, 1 without MFA. Checking the access review next.";

/// What Dex writes beside its lookups on a held turn is kept as a message of
/// its own, results and numbers included. It is written with the step that
/// was accepted, once. It is not answer text: nothing streams it and `Final`
/// does not carry it. The model reads it back, so the answer can build on it.
#[tokio::test]
async fn a_held_step_keeps_what_dex_wrote_beside_its_lookups_as_a_message() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![
            text("Okta has 4 admins, 1 without MFA. "),
            text("Checking the access review next."),
            call("read", json!({})),
            call("read", json!({"again": true})),
        ],
        vec![text(HELD_ANSWER)],
    ]);
    let tools = FakeTools::new(vec![read_tool("read")]);
    let mut ctx = start(&log, TurnContentPolicy::default());
    let exit = engine(&log, &model, &tools, budget())
        .with_final_check(std::sync::Arc::new(QueuedNotDone))
        .run(&mut ctx, &CancellationToken::new())
        .await;
    assert_eq!(exit, Ok(Exit::Done));
    assert_eq!(tools.runs().len(), 2);
    assert_eq!(interims(&log), [SO_FAR]);
    assert_eq!(
        work_updates(&log),
        ["Checking the answer against your records."],
        "the message is not also a status line"
    );
    let events = log.events();
    let accepted = events
        .iter()
        .position(
            |event| matches!(event, Event::ModelStepCompleted { calls, .. } if !calls.is_empty()),
        )
        .unwrap();
    let (Event::ModelStepCompleted { step, .. }, Event::Interim { step: of, .. }) =
        (&events[accepted], &events[accepted + 1])
    else {
        panic!("the message follows the step that wrote it");
    };
    assert_eq!(step, of);
    let steps: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Event::ModelStepCompleted { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(steps, [SO_FAR, HELD_ANSWER]);
    assert_eq!(log.text_writes().concat(), HELD_ANSWER);
    assert!(events.iter().any(|event| matches!(
        event, Event::Final { text, .. } if text == HELD_ANSWER
    )));
    assert!(
        view(&model.seen()[1])
            .iter()
            .any(|message| message.contains("4 admins")),
        "the model wrote its answer without reading its own message back"
    );

    // A restart rebuilds the same turn from the log. The step is not run
    // again, so other words can never replace the message a person read.
    let rows = log.len();
    let mut again = log.rehydrate();
    assert_eq!(ctx, again);
    let other_words = FakeModel::new(vec![vec![
        text("Different words for the same step."),
        call("read", json!({})),
    ]]);
    let exit = engine(&log, &other_words, &tools, budget())
        .with_final_check(std::sync::Arc::new(QueuedNotDone))
        .run(&mut again, &CancellationToken::new())
        .await;
    assert_eq!(exit, Ok(Exit::Done));
    assert_eq!(log.len(), rows);
    assert_eq!(other_words.calls(), 0);
    assert_eq!(interims(&log), [SO_FAR]);
}

/// The message is made customer-safe like any text the engine writes.
#[tokio::test]
async fn a_message_is_shown_in_customer_wording() {
    let (log, tools, _) = held_lead_in("Checking dex.read_attachment against Okta").await;
    assert_eq!(tools.runs().len(), 1);
    assert_eq!(interims(&log), ["Checking your attachment against Okta"]);
}

/// An attempt that fails after it proposed its first call was never
/// accepted: it leaves no message, and the step that replaces it leaves its
/// own.
#[tokio::test]
async fn an_attempt_that_fails_after_its_first_call_leaves_no_message() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![
            text("Okta has 9 admins."),
            call("read", json!({})),
            Err(dex_loop::ModelError {
                class: dex_loop::ErrorClass::DispatchUnknown,
                message: "the connection dropped".into(),
            }),
        ],
        vec![text(LEAD_IN), call("read", json!({}))],
        vec![text(HELD_ANSWER)],
    ]);
    let tools = FakeTools::new(vec![read_tool("read")]);
    let mut ctx = start(&log, TurnContentPolicy::default());
    let exit = engine(&log, &model, &tools, budget())
        .with_final_check(std::sync::Arc::new(QueuedNotDone))
        .run(&mut ctx, &CancellationToken::new())
        .await;
    assert_eq!(exit, Ok(Exit::Done));
    assert_eq!(interims(&log), [LEAD_IN]);
    assert!(
        !log.events().iter().any(|event| matches!(
            event,
            Event::Interim { text, .. } | Event::ModelStepCompleted { text, .. }
                if text.contains("9 admins")
        )),
        "the failed attempt's words were kept"
    );
}

/// A step that goes straight to its lookups leaves no message.
#[tokio::test]
async fn a_held_step_with_no_text_leaves_no_message() {
    let (log, tools, _) = held_turn(
        vec![call("read", json!({}))],
        std::sync::Arc::new(QueuedNotDone),
        TurnContentPolicy::default(),
        budget(),
    )
    .await;
    assert_eq!(tools.runs().len(), 1);
    assert!(interims(&log).is_empty());
    assert_eq!(
        work_updates(&log),
        ["Checking the answer against your records."]
    );
}

/// Text with no tool call is the answer however it reads: it is held and
/// reviewed, and shown only as the answer.
#[tokio::test]
async fn an_answer_that_reads_like_a_lead_in_is_still_held() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![vec![text(LEAD_IN)]]);
    let tools = FakeTools::new(Vec::new());
    let mut ctx = start(&log, TurnContentPolicy::default());
    let exit = engine(&log, &model, &tools, budget())
        .with_final_check(std::sync::Arc::new(QueuedNotDone))
        .run(&mut ctx, &CancellationToken::new())
        .await;
    assert_eq!(exit, Ok(Exit::Done));
    assert!(interims(&log).is_empty());
    assert_eq!(
        work_updates(&log),
        ["Checking the answer against your records."]
    );
    let events = log.events();
    let checking = events
        .iter()
        .position(|event| matches!(event, Event::WorkUpdate { .. }))
        .unwrap();
    let shown = events
        .iter()
        .position(|event| matches!(event, Event::TextDelta { .. } | Event::Final { .. }))
        .unwrap();
    assert!(checking < shown, "the answer shows only after the check");
    assert_eq!(log.text_writes().concat(), LEAD_IN);
}

/// Held text beside calls was never kept, so a message that breaks one of
/// the workspace's rules for progress text is withheld as before: nothing
/// shows, the step is not sent back to be written again and the turn ends
/// with its answer.
#[tokio::test]
async fn a_held_message_that_breaks_a_workspace_rule_is_withheld_and_the_step_runs() {
    let (log, tools, _) = held_turn(
        vec![text(LEAD_IN), call("read", json!({}))],
        std::sync::Arc::new(QueuedNotDone),
        TurnContentPolicy {
            forbidden_terms: vec!["okta".into()],
            ..TurnContentPolicy::default()
        },
        budget(),
    )
    .await;
    assert_eq!(tools.runs().len(), 1);
    assert!(interims(&log).is_empty());
    let events = log.events();
    assert!(!events.iter().any(|event| matches!(
        event,
        Event::ContentPolicyRepairRequested { .. } | Event::ModelAttemptAbandoned { .. }
    )));
    assert!(!events.iter().any(|event| matches!(
        event, Event::ModelStepCompleted { text, .. } if text.contains("Okta")
    )));
    assert!(events.iter().any(|event| matches!(
        event, Event::Final { text, .. } if text == HELD_ANSWER
    )));
}

/// The step that offers no tools runs none, so its text is not a message
/// about work under way.
#[tokio::test]
async fn the_answer_only_step_leaves_no_message() {
    let (log, tools, _) = held_turn(
        vec![text(LEAD_IN), call("read", json!({}))],
        std::sync::Arc::new(QueuedNotDone),
        TurnContentPolicy::default(),
        Budget {
            max_steps: 0,
            ..budget()
        },
    )
    .await;
    assert!(tools.runs().is_empty());
    assert!(interims(&log).is_empty());
    assert!(work_updates(&log).is_empty());
}

/// A check that also takes the reply as an unpublished candidate, or writes
/// the reply itself.
struct HostHandledReply {
    authors: bool,
}

impl dex_loop::FinalCheck for HostHandledReply {
    fn authors_reply(&self) -> bool {
        self.authors
    }

    fn buffers_reply(&self) -> bool {
        !self.authors
    }

    fn defers_publication(&self) -> bool {
        true
    }

    fn check<'a>(
        &'a self,
        _thread: &'a dex_loop::ThreadId,
        _asked: &'a str,
        reply: String,
        _outputs: &'a [dex_loop::TurnOutput],
        _held: &'a [dex_loop::ToolName],
    ) -> futures_util::future::BoxFuture<'a, dex_loop::FinalReply> {
        Box::pin(async move { reply.into() })
    }
}

/// Where the host renders or writes the reply, model prose beside a call is
/// a candidate or is discarded. Neither is a message.
#[tokio::test]
async fn a_host_handled_reply_leaves_no_message() {
    for authors in [false, true] {
        let (log, tools, _) = held_turn(
            vec![text(LEAD_IN), call("read", json!({}))],
            std::sync::Arc::new(HostHandledReply { authors }),
            TurnContentPolicy::default(),
            budget(),
        )
        .await;
        assert_eq!(tools.runs().len(), 1, "authors: {authors}");
        assert!(interims(&log).is_empty(), "authors: {authors}");
        assert!(
            !work_updates(&log).iter().any(|line| line == LEAD_IN),
            "authors: {authors}"
        );
    }
}

#[tokio::test]
async fn stopping_during_review_never_publishes_the_draft() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![vec![text("Unpublished draft")]]);
    let tools = FakeTools::new(Vec::new());
    let mut ctx = start(&log, TurnContentPolicy::default());
    let cancel = CancellationToken::new();
    let reviewer = std::sync::Arc::new(WaitingReviewer(tokio::sync::Notify::new()));
    let runner = engine(&log, &model, &tools, budget()).with_final_check(reviewer.clone());
    let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(runner.run(&mut ctx, &cancel), async {
            reviewer.0.notified().await;
            assert!(log.text_writes().is_empty());
            cancel.cancel();
        })
    })
    .await
    .expect("stopping cancels an in-flight review");
    assert_eq!(result, Ok(Exit::Interrupted));
    assert!(log.text_writes().is_empty());
    assert!(
        !log.events()
            .iter()
            .any(|event| matches!(event, Event::Final { .. }))
    );
}

#[tokio::test(start_paused = true)]
async fn a_review_that_exceeds_the_wall_budget_never_publishes_the_draft() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![vec![text("Unpublished draft")]]);
    let tools = FakeTools::new(Vec::new());
    let mut ctx = start(&log, TurnContentPolicy::default());
    let reviewer = std::sync::Arc::new(WaitingReviewer(tokio::sync::Notify::new()));
    let runner = engine(&log, &model, &tools, budget()).with_final_check(reviewer.clone());

    let result = runner.run(&mut ctx, &CancellationToken::new()).await;

    assert_eq!(result, Ok(Exit::Failed));
    assert!(reviewer.0.notified().now_or_never().is_some());
    assert!(log.text_writes().is_empty());
    assert!(log.events().iter().any(|event| matches!(
        event,
        Event::Error {
            code: dex_loop::ErrorCode::BudgetExhausted,
            ..
        }
    )));
}

async fn reflected(second: &str) -> (FakeLog, Result<Exit, dex_loop::Fenced>, Context) {
    reflected_within(second, budget()).await
}

async fn reflected_within(
    second: &str,
    budget: Budget,
) -> (FakeLog, Result<Exit, dex_loop::Fenced>, Context) {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![text("I fixed the GitHub sync.")],
        vec![text(second)],
    ]);
    let tools = FakeTools::new(Vec::new());
    let mut ctx = start(&log, TurnContentPolicy::default());
    let exit = dex_loop::Engine::new(
        log.clone(),
        model,
        tools,
        FakeEffects::default(),
        dex_loop::Lexicon::new([("dex.read_attachment", "Read an attachment")]),
        budget,
    )
    .with_final_check(std::sync::Arc::new(QueuedNotDone))
    .run(&mut ctx, &CancellationToken::new())
    .await;
    (log, exit, ctx)
}

/// Code never rewrites Dex's words: a reply whose claim disagrees with the
/// turn's records goes back to Dex with the fact, the draft is abandoned, and
/// the reply delivered is the one Dex wrote next.
#[tokio::test]
async fn a_mismatched_claim_is_reflected_and_dex_revises_its_own_reply() {
    let second = "The GitHub re-read is queued; I'll know once it finishes.";
    let (log, exit, ctx) = reflected(second).await;
    assert_eq!(exit, Ok(Exit::Done));
    let events = log.events();
    assert!(events.iter().any(|event| matches!(
        event, Event::ContentPolicyRepairRequested { feedback, .. } if feedback == QUEUED_FACT
    )));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::ModelAttemptAbandoned { .. }))
    );
    let finals: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Event::Final { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(finals, [second]);
    assert_eq!(log.text_writes().concat(), second);
    assert_eq!(ctx, log.rehydrate());
}

#[tokio::test]
async fn deferred_publication_keeps_customer_wording_in_deltas_and_final() {
    let (log, exit, _) = reflected("Use dex.read_attachment.").await;
    assert_eq!(exit, Ok(Exit::Done));
    assert_eq!(log.text_writes().concat(), "Use Read an attachment.");
    assert!(log.events().iter().any(|event| matches!(
        event, Event::Final { text, .. } if text == "Use Read an attachment."
    )));
}

#[tokio::test]
async fn a_grounded_buffered_reply_is_published_without_rewriting() {
    let grounded = "The GitHub re-read is queued.";
    let log = FakeLog::default();
    let mut ctx = start(&log, TurnContentPolicy::default());
    let exit = dex_loop::Engine::new(
        log.clone(),
        FakeModel::new(vec![vec![text(grounded)]]),
        FakeTools::new(Vec::new()),
        FakeEffects::default(),
        dex_loop::Lexicon::new([("dex.read_attachment", "Read an attachment")]),
        budget(),
    )
    .with_final_check(std::sync::Arc::new(QueuedNotDone))
    .run(&mut ctx, &CancellationToken::new())
    .await;
    assert_eq!(exit, Ok(Exit::Done));
    assert_eq!(log.text_writes().concat(), grounded);
    let events = log.events();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::ContentPolicyRepairRequested { .. }))
    );
    assert!(events.iter().any(|event| matches!(
        event, Event::Final { text, .. } if text == grounded
    )));
}

fn assert_withheld(log: &FakeLog) {
    assert!(log.text_writes().is_empty());
    let events = log.events();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::Final { .. }))
    );
    assert!(events.iter().any(|event| matches!(
        event,
        Event::Error {
            code: dex_loop::ErrorCode::AnswerUnsupported,
            ..
        }
    )));
}

#[tokio::test]
async fn a_mismatch_on_the_answer_only_step_is_withheld() {
    let (log, exit, _) = reflected_within(
        "unused",
        Budget {
            max_steps: 0,
            ..budget()
        },
    )
    .await;
    assert_eq!(exit, Ok(Exit::Failed));
    assert_withheld(&log);
    assert!(
        !log.events()
            .iter()
            .any(|event| matches!(event, Event::ContentPolicyRepairRequested { .. }))
    );
}

#[tokio::test]
async fn a_rewrite_that_still_disagrees_is_withheld_without_looping() {
    let (log, exit, ctx) = reflected("I fixed the GitHub sync, and the re-read is queued.").await;
    assert_eq!(exit, Ok(Exit::Failed));
    assert_withheld(&log);
    assert_eq!(ctx, log.rehydrate());
    assert_eq!(
        log.events()
            .iter()
            .filter(|event| matches!(event, Event::ContentPolicyRepairRequested { .. }))
            .count(),
        1
    );
}

/// A reviewer that rejects an unsupported completion claim and reports what its own model
/// call spent.
struct MeteredReviewer(dex_loop::Usage);

impl dex_loop::FinalCheck for MeteredReviewer {
    fn defers_publication(&self) -> bool {
        true
    }

    fn reflect_metered<'a>(
        &'a self,
        _thread: &'a dex_loop::ThreadId,
        _asked: &'a str,
        reply: &'a str,
        _outputs: &'a [dex_loop::TurnOutput],
        _failed: &'a [dex_loop::TurnFailure],
        _held: &'a [dex_loop::ToolName],
    ) -> futures_util::future::BoxFuture<'a, dex_loop::Reflection> {
        Box::pin(async move {
            dex_loop::Reflection {
                facts: reply.contains("fixed").then(|| QUEUED_FACT.to_owned()),
                usage: self.0,
                ..Default::default()
            }
        })
    }

    fn check<'a>(
        &'a self,
        _thread: &'a dex_loop::ThreadId,
        _asked: &'a str,
        reply: String,
        _outputs: &'a [dex_loop::TurnOutput],
        _held: &'a [dex_loop::ToolName],
    ) -> futures_util::future::BoxFuture<'a, dex_loop::FinalReply> {
        Box::pin(async move { reply.into() })
    }
}

/// The review's own spend is recorded in the turn's usage, and a review that
/// spends the rest of the token budget allows no rewrite: the draft is
/// withheld without another model step.
#[tokio::test]
async fn a_review_that_spends_the_budget_counts_and_allows_no_rewrite() {
    let draft = "I fixed the GitHub sync.";
    let spent = dex_loop::Usage {
        input_tokens: 2_000_000,
        output_tokens: 10,
        cost_micros: 5,
        ..Default::default()
    };
    let log = FakeLog::default();
    let mut ctx = start(&log, TurnContentPolicy::default());
    let exit = dex_loop::Engine::new(
        log.clone(),
        FakeModel::new(vec![vec![text(draft)], vec![text("unused")]]),
        FakeTools::new(Vec::new()),
        FakeEffects::default(),
        dex_loop::Lexicon::new([("dex.read_attachment", "Read an attachment")]),
        budget(),
    )
    .with_final_check(std::sync::Arc::new(MeteredReviewer(spent)))
    .run(&mut ctx, &CancellationToken::new())
    .await;
    assert_eq!(exit, Ok(Exit::Failed));
    assert_withheld(&log);
    let events = log.events();
    assert!(events.contains(&Event::Usage(spent)));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::ContentPolicyRepairRequested { .. }))
    );
    assert!(ctx.usage().input_tokens >= spent.input_tokens);
}

/// A review under budget still has its spend recorded before the rewrite.
#[tokio::test]
async fn a_review_under_budget_records_its_spend_and_asks_for_the_rewrite() {
    let second = "The GitHub re-read is queued.";
    let spent = dex_loop::Usage {
        input_tokens: 900,
        output_tokens: 40,
        cost_micros: 7,
        ..Default::default()
    };
    let log = FakeLog::default();
    let mut ctx = start(&log, TurnContentPolicy::default());
    let exit = dex_loop::Engine::new(
        log.clone(),
        FakeModel::new(vec![
            vec![text("I fixed the GitHub sync.")],
            vec![text(second)],
        ]),
        FakeTools::new(Vec::new()),
        FakeEffects::default(),
        dex_loop::Lexicon::new([("dex.read_attachment", "Read an attachment")]),
        budget(),
    )
    .with_final_check(std::sync::Arc::new(MeteredReviewer(spent)))
    .run(&mut ctx, &CancellationToken::new())
    .await;
    assert_eq!(exit, Ok(Exit::Done));
    let events = log.events();
    assert!(events.contains(&Event::Usage(spent)));
    assert!(events.iter().any(|event| matches!(
        event, Event::ContentPolicyRepairRequested { feedback, .. } if feedback == QUEUED_FACT
    )));
    assert!(events.iter().any(|event| matches!(
        event, Event::Final { text, .. } if text == second
    )));
}

/// A final check that holds the reply until the test releases it, like a
/// status check still reading records.
#[derive(Default)]
struct HeldFinalCheck {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    buffered: bool,
}

impl dex_loop::FinalCheck for HeldFinalCheck {
    fn buffers_reply(&self) -> bool {
        self.buffered
    }

    fn check<'a>(
        &'a self,
        _thread: &'a dex_loop::ThreadId,
        _asked: &'a str,
        reply: String,
        _outputs: &'a [dex_loop::TurnOutput],
        _held: &'a [dex_loop::ToolName],
    ) -> futures_util::future::BoxFuture<'a, dex_loop::FinalReply> {
        Box::pin(async move {
            self.entered.notify_one();
            self.release.notified().await;
            reply.into()
        })
    }
}

async fn stop_during_final_check(buffered: bool) -> FakeLog {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![vec![text("A checked answer")]]);
    let tools = FakeTools::new(Vec::new());
    let mut ctx = start(&log, TurnContentPolicy::default());
    let cancel = CancellationToken::new();
    let check = std::sync::Arc::new(HeldFinalCheck {
        buffered,
        ..HeldFinalCheck::default()
    });
    let runner = engine(&log, &model, &tools, budget()).with_final_check(check.clone());
    let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(runner.run(&mut ctx, &cancel), async {
            check.entered.notified().await;
            cancel.cancel();
            check.release.notify_one();
        })
    })
    .await
    .expect("the final check returns once released");
    assert_eq!(result, Ok(Exit::Interrupted));
    assert!(
        !log.events()
            .iter()
            .any(|event| matches!(event, Event::Final { .. }))
    );
    log
}

#[tokio::test]
async fn stopping_during_the_final_check_publishes_no_final() {
    stop_during_final_check(false).await;
}

/// A buffered draft is never shown when the turn stops during its check.
#[tokio::test]
async fn stopping_during_a_buffered_final_check_never_shows_the_draft() {
    let log = stop_during_final_check(true).await;
    assert!(log.text_writes().is_empty());
}

/// Records that disagree with unsupported drafts, and a salvage that keeps what
/// the records do not contradict (`None` when nothing is left).
struct SalvagingReviewer(Option<&'static str>);

impl dex_loop::FinalCheck for SalvagingReviewer {
    fn defers_publication(&self) -> bool {
        true
    }

    fn reflect_metered<'a>(
        &'a self,
        _thread: &'a dex_loop::ThreadId,
        _asked: &'a str,
        reply: &'a str,
        _outputs: &'a [dex_loop::TurnOutput],
        _failed: &'a [dex_loop::TurnFailure],
        _held: &'a [dex_loop::ToolName],
    ) -> futures_util::future::BoxFuture<'a, dex_loop::Reflection> {
        Box::pin(async move {
            if reply == "The read is queued." {
                return dex_loop::Reflection::default();
            }
            dex_loop::Reflection {
                facts: Some(QUEUED_FACT.to_owned()),
                retry_if_unsalvageable: true,
                reasons: [("answer_review", 1)].into(),
                disputed: vec![reply.to_owned()],
                ..Default::default()
            }
        })
    }

    fn salvage_reflected<'a>(
        &'a self,
        _ctx: &'a Context,
        _reply: String,
        reflection: &'a dex_loop::Reflection,
    ) -> futures_util::future::BoxFuture<'a, Option<String>> {
        assert_eq!(reflection.disputed.len(), 1);
        Box::pin(async move { self.0.map(str::to_owned) })
    }

    fn check<'a>(
        &'a self,
        _thread: &'a dex_loop::ThreadId,
        _asked: &'a str,
        reply: String,
        _outputs: &'a [dex_loop::TurnOutput],
        _held: &'a [dex_loop::ToolName],
    ) -> futures_util::future::BoxFuture<'a, dex_loop::FinalReply> {
        Box::pin(async move { format!("checked: {reply}").into() })
    }
}

async fn salvaged(
    salvage: Option<&'static str>,
    last: &'static str,
    limit: Budget,
) -> (FakeLog, Result<Exit, dex_loop::Fenced>) {
    let log = FakeLog::default();
    let mut ctx = start(&log, TurnContentPolicy::default());
    let exit = dex_loop::Engine::new(
        log.clone(),
        FakeModel::new(vec![
            vec![text("I fixed the GitHub sync.")],
            vec![text("I fixed it again.")],
            vec![text(last)],
        ]),
        FakeTools::new(Vec::new()),
        FakeEffects::default(),
        dex_loop::Lexicon::new([("dex.read_attachment", "Read an attachment")]),
        limit,
    )
    .with_final_check(std::sync::Arc::new(SalvagingReviewer(salvage)))
    .run(&mut ctx, &CancellationToken::new())
    .await;
    (log, exit)
}

/// The founder rule: never discard an answer the model wrote. When the
/// rewrite still disagrees, what the check can stand behind is published
/// through the final check, with a line saying what it left out.
#[tokio::test]
async fn the_last_reflection_disagreement_publishes_the_salvaged_reply() {
    let kept =
        "The GitHub re-read is queued.\n\n_I left out 1 statement your records contradicted._";
    let (log, exit) = salvaged(Some(kept), "unused", budget()).await;
    assert_eq!(exit, Ok(Exit::Done));
    let events = log.events();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Event::ContentPolicyRepairRequested { .. }))
            .count(),
        1
    );
    let finals: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Event::Final { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(finals, [format!("checked: {kept}")]);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::Error { .. }))
    );
    // Only the salvaged text was shown; the disputed drafts never were.
    assert_eq!(log.text_writes().concat(), kept);
}

#[tokio::test]
async fn an_empty_salvage_uses_only_the_remaining_repair_then_withholds() {
    for salvage in [None, Some("  \n ")] {
        let (log, exit) = salvaged(salvage, "Still unsupported.", budget()).await;
        assert_eq!(exit, Ok(Exit::Failed));
        assert_eq!(log.rehydrate().content_policy_repairs(), 2);
        assert_withheld(&log);
    }
}

#[tokio::test]
async fn a_last_repair_must_pass_review_and_fit_the_step_budget() {
    let corrected = "The read is queued.";
    let (log, exit) = salvaged(None, corrected, budget()).await;
    assert_eq!(exit, Ok(Exit::Done));
    assert_eq!(log.rehydrate().content_policy_repairs(), 2);
    assert_eq!(log.text_writes(), [corrected]);
    let (log, exit) = salvaged(
        None,
        corrected,
        Budget {
            max_steps: 1,
            ..budget()
        },
    )
    .await;
    assert_eq!(exit, Ok(Exit::Failed));
    assert_eq!(log.rehydrate().content_policy_repairs(), 1);
    assert_withheld(&log);
}

struct PolicyCheckedSalvage {
    become_compliant_after_repair: bool,
    salvage_count: AtomicUsize,
}

impl dex_loop::FinalCheck for PolicyCheckedSalvage {
    fn defers_publication(&self) -> bool {
        true
    }

    fn reflect<'a>(
        &'a self,
        _thread: &'a dex_loop::ThreadId,
        _reply: &'a str,
        _outputs: &'a [dex_loop::TurnOutput],
        _held: &'a [dex_loop::ToolName],
    ) -> futures_util::future::BoxFuture<'a, Option<String>> {
        Box::pin(async { Some("A claim needs another check.".into()) })
    }

    fn salvage_reflected<'a>(
        &'a self,
        _ctx: &'a Context,
        _reply: String,
        _reflection: &'a dex_loop::Reflection,
    ) -> futures_util::future::BoxFuture<'a, Option<String>> {
        let becomes_compliant = self.become_compliant_after_repair
            && self.salvage_count.fetch_add(1, Ordering::Relaxed) > 0;
        Box::pin(async move {
            Some(if becomes_compliant {
                "Supported answer.".into()
            } else {
                "Supported answer. forbidden".into()
            })
        })
    }

    fn check<'a>(
        &'a self,
        _thread: &'a dex_loop::ThreadId,
        _asked: &'a str,
        reply: String,
        _outputs: &'a [dex_loop::TurnOutput],
        _held: &'a [dex_loop::ToolName],
    ) -> futures_util::future::BoxFuture<'a, dex_loop::FinalReply> {
        Box::pin(async move { reply.into() })
    }
}

async fn run_policy_checked_salvage(
    become_compliant_after_repair: bool,
) -> (FakeLog, Result<Exit, dex_loop::Fenced>) {
    let log = FakeLog::default();
    let mut ctx = start(
        &log,
        TurnContentPolicy {
            forbidden_terms: vec!["forbidden".into()],
            ..Default::default()
        },
    );
    let model = FakeModel::new(vec![
        vec![text("Supported answer.")],
        vec![text("Supported answer.")],
        vec![text("Supported answer.")],
    ]);
    let exit = dex_loop::Engine::new(
        log.clone(),
        model,
        FakeTools::new(Vec::new()),
        FakeEffects::default(),
        dex_loop::Lexicon::new([("dex.read_attachment", "Read an attachment")]),
        budget(),
    )
    .with_final_check(std::sync::Arc::new(PolicyCheckedSalvage {
        become_compliant_after_repair,
        salvage_count: AtomicUsize::new(0),
    }))
    .run(&mut ctx, &CancellationToken::new())
    .await;
    (log, exit)
}

#[tokio::test]
async fn reflected_salvage_violations_use_the_remaining_policy_repair() {
    let (log, exit) = run_policy_checked_salvage(true).await;
    assert_eq!(exit, Ok(Exit::Done));
    let repairs: Vec<_> = log
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::ContentPolicyRepairRequested { feedback, .. } => Some(feedback),
            _ => None,
        })
        .collect();
    assert_eq!(repairs.len(), 2);
    assert!(repairs[1].contains("forbidden_terms"), "{repairs:?}");
    assert_eq!(log.text_writes(), ["Supported answer."]);
    assert!(!log.text_writes().concat().contains("forbidden"));
}

#[tokio::test]
async fn reflected_salvage_cannot_publish_after_policy_repairs_are_exhausted() {
    let (log, exit) = run_policy_checked_salvage(false).await;
    assert_eq!(exit, Ok(Exit::Failed));
    assert_eq!(
        log.events()
            .iter()
            .filter(|event| matches!(event, Event::ContentPolicyRepairRequested { .. }))
            .count(),
        2
    );
    assert_withheld(&log);
}

const ADMINS: &str = "Okta has 4 admins, and 1 of them has no MFA.";
const UNREAD: &str = "Disk encryption is passing.";
const NEXT: &str = "Turn on MFA for that admin first, because the account can reset passwords.";

/// A check that disputes one statement until it is gone, and keeps and marks
/// it when the rewrite still makes it.
struct DisputesOneStatement;

impl dex_loop::FinalCheck for DisputesOneStatement {
    fn defers_publication(&self) -> bool {
        true
    }

    fn reflect_metered<'a>(
        &'a self,
        _thread: &'a dex_loop::ThreadId,
        _asked: &'a str,
        reply: &'a str,
        _outputs: &'a [dex_loop::TurnOutput],
        _failed: &'a [dex_loop::TurnFailure],
        _held: &'a [dex_loop::ToolName],
    ) -> futures_util::future::BoxFuture<'a, dex_loop::Reflection> {
        Box::pin(async move {
            if !reply.contains(UNREAD) {
                return dex_loop::Reflection::default();
            }
            dex_loop::Reflection {
                facts: Some(format!("claims.mismatch: \"{UNREAD}\" was not read.")),
                unsure: vec![UNREAD.to_owned()],
                ..Default::default()
            }
        })
    }

    fn salvage_reflected<'a>(
        &'a self,
        _ctx: &'a Context,
        reply: String,
        _reflection: &'a dex_loop::Reflection,
    ) -> futures_util::future::BoxFuture<'a, Option<String>> {
        Box::pin(async move { Some(reply.replace(UNREAD, &format!("{UNREAD} (unconfirmed)"))) })
    }

    fn check<'a>(
        &'a self,
        _thread: &'a dex_loop::ThreadId,
        _asked: &'a str,
        reply: String,
        _outputs: &'a [dex_loop::TurnOutput],
        _held: &'a [dex_loop::ToolName],
    ) -> futures_util::future::BoxFuture<'a, dex_loop::FinalReply> {
        Box::pin(async move { reply.into() })
    }
}

async fn rewritten(
    steps: Vec<Vec<Result<dex_loop::ModelChunk, dex_loop::ModelError>>>,
    policy: TurnContentPolicy,
) -> (FakeLog, FakeModel, FakeTools, String) {
    let log = FakeLog::default();
    let model = FakeModel::new(steps);
    let tools = FakeTools::new(vec![read_tool("read")]);
    let mut ctx = start(&log, policy);
    let exit = engine(&log, &model, &tools, budget())
        .with_final_check(std::sync::Arc::new(DisputesOneStatement))
        .run(&mut ctx, &CancellationToken::new())
        .await;
    assert_eq!(exit, Ok(Exit::Done));
    assert_eq!(ctx, log.rehydrate());
    let answer = log
        .events()
        .into_iter()
        .find_map(|event| match event {
            Event::Final { text, .. } => Some(text),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        log.text_writes().concat(),
        answer,
        "only the answer was shown"
    );
    (log, model, tools, answer)
}

/// The rewrite starts from its own draft and may look up what is missing. A
/// paragraph nobody disputed is in the answer word for word, whether the
/// model kept it or, having read nothing new, left it out.
#[tokio::test]
async fn a_good_paragraph_survives_a_rewrite_word_for_word() {
    let draft = format!("{ADMINS}\n\n{UNREAD}\n\n{NEXT}");
    let settled = "Disk encryption is failing on 1 laptop.";
    for (last, looked_up) in [
        (format!("{ADMINS}\n\n{settled}\n\n{NEXT}"), true),
        (format!("{ADMINS}\n\n{settled}"), false),
    ] {
        let mut steps = vec![vec![text(&draft)]];
        if looked_up {
            steps.push(vec![call("read", json!({}))]);
        }
        steps.push(vec![text(&last)]);
        let (log, model, tools, answer) = rewritten(steps, TurnContentPolicy::default()).await;
        assert_eq!(answer, format!("{ADMINS}\n\n{settled}\n\n{NEXT}"));
        assert_eq!(tools.runs().len(), usize::from(looked_up));
        assert_eq!(model.calls(), 2 + usize::from(looked_up));
        assert!(log.events().iter().any(|event| matches!(
            event,
            Event::ContentPolicyRepairRequested { draft: Some(kept), .. }
                if kept.text == draft && kept.disputed == [UNREAD]
        )));
    }
}

/// Dex may correct a line nobody disputed. Its correction goes out alone: the
/// old words neither replace it nor stand beside it, with or without a read.
#[tokio::test]
async fn a_line_dex_reworded_is_never_changed_back() {
    let draft = format!("{ADMINS}\n\n{UNREAD}\n\nAll laptops are encrypted.");
    let last = format!("{ADMINS}\n\nNot all laptops are encrypted.");
    for looked_up in [false, true] {
        let mut steps = vec![vec![text(&draft)]];
        if looked_up {
            steps.push(vec![call("read", json!({}))]);
        }
        steps.push(vec![text(&last)]);
        let (_, _, _, answer) = rewritten(steps, TurnContentPolicy::default()).await;
        assert_eq!(answer, last, "looked up: {looked_up}");
    }
}

/// What Dex read while rewriting can be why a line went. Here the read shows
/// encryption failing, so "Nothing needs fixing" must not come back.
#[tokio::test]
async fn a_line_dropped_after_a_new_read_stays_out() {
    let draft = format!("{ADMINS}\n\n{UNREAD}\n\nNothing needs fixing.");
    let last = format!("{ADMINS}\n\nDisk encryption is failing on 1 laptop.");
    let steps = vec![
        vec![text(&draft)],
        vec![call("read", json!({}))],
        vec![text(&last)],
    ];
    let (_, _, tools, answer) = rewritten(steps, TurnContentPolicy::default()).await;
    assert_eq!(tools.runs().len(), 1);
    assert_eq!(answer, last);
}

/// A second failed check never starts another rewrite: the answer goes out
/// whole, with the statement that could not be confirmed marked.
#[tokio::test]
async fn a_second_failed_check_publishes_the_answer_instead_of_rewriting_again() {
    let draft = format!("{ADMINS}\n\n{UNREAD}\n\n{NEXT}");
    let steps = vec![
        vec![text(&draft)],
        vec![text(&format!("{ADMINS}\n\n{UNREAD}"))],
        vec![text("A third version.")],
    ];
    let (log, model, _, answer) = rewritten(steps, TurnContentPolicy::default()).await;
    assert_eq!(model.calls(), 2);
    assert_eq!(
        answer,
        format!("{ADMINS}\n\n{UNREAD} (unconfirmed)\n\n{NEXT}")
    );
    assert_eq!(log.rehydrate().content_policy_repairs(), 1);
}

/// A message that joins the turn may change what was asked, so the rewrite
/// stands as written.
#[tokio::test]
async fn a_message_during_the_rewrite_leaves_the_rewrite_as_written() {
    let draft = format!("{ADMINS}\n\n{UNREAD}\n\n{NEXT}");
    for steered in [false, true] {
        let log = FakeLog::default();
        start(&log, TurnContentPolicy::default());
        log.host_append(Event::ContentPolicyRepairRequested {
            step: 1,
            feedback: "claims.mismatch: not read.".into(),
            draft: Some(dex_loop::RejectedDraft {
                text: draft.clone(),
                disputed: vec![UNREAD.into()],
            }),
        });
        if steered {
            log.host_append(Event::Steer {
                principal: dex_loop::PrincipalId::new("user-1"),
                text: "Only the admins, please.".into(),
                page: None,
            });
        }
        let mut ctx = log.rehydrate();
        let guidance = ctx.content_policy_repair_guidance().unwrap();
        assert!(guidance.contains(&draft), "the rewrite had no draft");
        let model = FakeModel::new(vec![vec![text(ADMINS)]]);
        let tools = FakeTools::new(Vec::new());
        let exit = engine(&log, &model, &tools, budget())
            .with_final_check(std::sync::Arc::new(DisputesOneStatement))
            .run(&mut ctx, &CancellationToken::new())
            .await;
        assert_eq!(exit, Ok(Exit::Done));
        let want = if steered {
            ADMINS.to_owned()
        } else {
            format!("{ADMINS}\n\n{NEXT}")
        };
        assert_eq!(log.text_writes().concat(), want, "steered: {steered}");
    }
}

/// A line is put back only when the whole answer still meets the workspace's
/// writing rules. Otherwise the rewrite, which met them, goes out.
#[tokio::test]
async fn a_line_that_would_break_a_writing_rule_is_not_put_back() {
    let last =
        format!("{ADMINS}\n\nDisk encryption is failing on 1 laptop since its last restart.");
    let steps = vec![
        vec![text(&format!("{ADMINS}\n\n{UNREAD}\n\n{NEXT}"))],
        vec![text(&last)],
    ];
    let policy = TurnContentPolicy {
        max_response_words: 30,
        ..TurnContentPolicy::default()
    };
    let (_, model, _, answer) = rewritten(steps, policy).await;
    assert_eq!(model.calls(), 2);
    assert_eq!(answer, last);
}
