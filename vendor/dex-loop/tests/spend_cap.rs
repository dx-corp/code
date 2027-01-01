//! One turn's own spend cap: near it the turn stops using tools and answers
//! with what it has, and it never ends in an error while an answer still fits.
use dex_loop::{Budget, CancellationToken, Context, Engine, Event, Exit, Lexicon, rehydrate};
use serde_json::json;

use crate::support::*;

const DOLLAR: u64 = 1_000_000;

/// A turn whose every tool step costs `step`, under `cap`; its answer costs `answer`.
async fn run(
    cap: Option<u64>,
    tool_steps: usize,
    step: u64,
    answer: u64,
) -> (FakeLog, FakeModel, Result<Exit, dex_loop::Fenced>) {
    let log = FakeLog::default();
    let mut message = user_message("capped", "look into it");
    if let Event::UserMessage {
        max_cost_micros, ..
    } = &mut message
    {
        *max_cost_micros = cap;
    }
    log.host_append(message);
    let mut scripts: Vec<_> = (0..tool_steps)
        .map(|n| vec![call("lookup", json!({"n": n})), usage(1_000, 10, step)])
        .collect();
    scripts.push(vec![
        text("What I found, and what I did not get to."),
        usage(1_000, 10, answer),
    ]);
    let model = FakeModel::new(scripts);
    let engine = Engine::new(
        log.clone(),
        model.clone(),
        FakeTools::new(vec![read_tool("lookup")]),
        FakeEffects::default(),
        Lexicon::default(),
        Budget {
            max_cost_micros: u64::MAX,
            ..Budget::default()
        },
    );
    let mut ctx = log.rehydrate();
    let ran = engine.run(&mut ctx, &CancellationToken::new()).await;
    assert_eq!(ctx, log.rehydrate(), "a resume sees the same cap and spend");
    (log, model, ran)
}

#[tokio::test]
async fn a_turn_near_its_cap_answers_with_no_more_tools() {
    // $1.00 at $0.20 a step: after two steps $0.60 is left, after three $0.40.
    // The answer and the check of it are each held a quarter more than the
    // costliest step, $0.50 together.
    let (log, model, ran) = run(Some(DOLLAR), 3, DOLLAR / 5, DOLLAR / 5).await;
    assert_eq!(ran, Ok(Exit::Done));
    let offered = model.offered();
    assert_eq!(offered.len(), 4);
    assert!(offered[..3].iter().all(|tools| !tools.is_empty()));
    assert!(offered[3].is_empty(), "the answer is offered no tool");
    let ctx = log.rehydrate();
    assert!(ctx.ended_at_spend_cap());
    assert_eq!(ctx.usage().cost_micros, DOLLAR * 4 / 5);
}

#[tokio::test]
async fn a_turn_without_a_cap_keeps_working_and_one_under_its_cap_is_untouched() {
    for cap in [None, Some(100 * DOLLAR)] {
        let (log, model, ran) = run(cap, 6, DOLLAR, DOLLAR).await;
        assert_eq!(ran, Ok(Exit::Done));
        assert!(model.offered().iter().all(|tools| !tools.is_empty()));
        assert!(!log.rehydrate().ended_at_spend_cap());
    }
}

#[tokio::test]
async fn a_turn_fails_only_when_not_even_its_answer_fits() {
    let (log, model, ran) = run(Some(DOLLAR), 1, 3 * DOLLAR, DOLLAR).await;
    assert_eq!(ran, Ok(Exit::Failed));
    assert_eq!(model.calls(), 1, "nothing is spent past the cap");
    assert!(log.rehydrate().ended_at_spend_cap());
}

#[tokio::test]
async fn a_step_that_reports_no_usage_ends_the_work() {
    let log = FakeLog::default();
    let mut message = user_message("capped", "look into it");
    if let Event::UserMessage {
        max_cost_micros, ..
    } = &mut message
    {
        *max_cost_micros = Some(100 * DOLLAR);
    }
    log.host_append(message);
    let model = FakeModel::new(vec![
        vec![call("lookup", json!({"n": 1}))],
        vec![text("What I found."), usage(1_000, 10, 1)],
    ]);
    let engine = Engine::new(
        log.clone(),
        model.clone(),
        FakeTools::new(vec![read_tool("lookup")]),
        FakeEffects::default(),
        Lexicon::default(),
        Budget::default(),
    );
    let mut ctx = rehydrate(thread(), &log.entries());
    assert_eq!(
        engine.run(&mut ctx, &CancellationToken::new()).await,
        Ok(Exit::Done)
    );
    assert!(model.offered()[1].is_empty());
    assert!(ctx.ended_at_spend_cap());
}

/// A turn that proposes `writes` changes in one step, each reviewed at `review`.
async fn write_under(cap: Option<u64>, writes: usize, review: u64) -> (FakeTools, Context) {
    let log = FakeLog::default();
    let mut message = user_message("capped", "change them");
    if let Event::UserMessage {
        max_cost_micros, ..
    } = &mut message
    {
        *max_cost_micros = cap;
    }
    log.host_append(message);
    let mut step: Vec<_> = (0..writes)
        .map(|n| call("change", json!({"n": n})))
        .collect();
    step.push(usage(1_000, 10, DOLLAR / 10));
    let tools = FakeTools::new(vec![write_tool("change")]).with_review_cost("change", review);
    let engine = Engine::new(
        log.clone(),
        FakeModel::new(vec![
            step,
            vec![text("What changed."), usage(1_000, 10, DOLLAR / 10)],
        ]),
        tools.clone(),
        FakeEffects::default(),
        Lexicon::default(),
        Budget {
            max_cost_micros: u64::MAX,
            ..Budget::default()
        },
    );
    let mut ctx = log.rehydrate();
    assert_eq!(
        engine.run(&mut ctx, &CancellationToken::new()).await,
        Ok(Exit::Done)
    );
    assert_eq!(ctx, log.rehydrate(), "a resume counts the same reviews");
    (tools, ctx)
}

#[tokio::test]
async fn a_change_whose_review_does_not_fit_is_not_made() {
    // $1.00: the step costs $0.10 and $0.25 is kept for the answer and its check,
    // so $0.65 is left for reviews at $0.30 each. The third does not fit.
    let (tools, ctx) = write_under(Some(DOLLAR), 3, DOLLAR * 3 / 10).await;
    assert_eq!(tools.runs().len(), 2);
    assert_eq!(ctx.usage().cost_micros, DOLLAR * 8 / 10);
}

#[tokio::test]
async fn reviews_count_with_no_cap_and_refuse_nothing() {
    let (tools, ctx) = write_under(None, 3, DOLLAR * 3 / 10).await;
    assert_eq!(tools.runs().len(), 3);
    assert_eq!(ctx.usage().cost_micros, DOLLAR * 11 / 10);
}

/// A check that costs more than it is allowed, as the gateway would refuse it.
struct Unaffordable;

const UNCHECKED: &str = "Not double-checked.";

impl dex_loop::FinalCheck for Unaffordable {
    fn defers_publication(&self) -> bool {
        true
    }

    fn reflect_metered<'a>(
        &'a self,
        _: &'a dex_loop::ThreadId,
        _: &'a str,
        _: &'a str,
        _: &'a [dex_loop::TurnOutput],
        _: &'a [dex_loop::TurnFailure],
        _: &'a [dex_loop::ToolName],
    ) -> futures_util::future::BoxFuture<'a, dex_loop::Reflection> {
        Box::pin(async {
            dex_loop::Reflection {
                unchecked: (dex_loop::ReviewSpend::left() == Some(0)).then_some(UNCHECKED),
                ..Default::default()
            }
        })
    }

    fn check<'a>(
        &'a self,
        _: &'a dex_loop::ThreadId,
        _: &'a str,
        reply: String,
        _: &'a [dex_loop::TurnOutput],
        _: &'a [dex_loop::ToolName],
    ) -> futures_util::future::BoxFuture<'a, dex_loop::FinalReply> {
        Box::pin(async move { reply.into() })
    }
}

/// An answer that used the last of the cap is published, and says that it was
/// not checked.
#[tokio::test]
async fn an_answer_is_never_held_back_for_a_check_that_does_not_fit() {
    let log = FakeLog::default();
    let mut message = user_message("capped", "look into it");
    if let Event::UserMessage {
        max_cost_micros, ..
    } = &mut message
    {
        *max_cost_micros = Some(DOLLAR);
    }
    log.host_append(message);
    let engine = Engine::new(
        log.clone(),
        FakeModel::new(vec![vec![text("What I found."), usage(1_000, 10, DOLLAR)]]),
        FakeTools::new(vec![read_tool("lookup")]),
        FakeEffects::default(),
        Lexicon::default(),
        Budget {
            max_cost_micros: u64::MAX,
            ..Budget::default()
        },
    )
    .with_final_check(std::sync::Arc::new(Unaffordable));
    let mut ctx = log.rehydrate();
    assert_eq!(
        engine.run(&mut ctx, &CancellationToken::new()).await,
        Ok(Exit::Done)
    );
    assert!(log.events().iter().any(|event| matches!(
        event,
        Event::Final { text, .. } if text == "What I found.\n\nNot double-checked."
    )));
}
