//! The turn's phase (docs/design/dex-turn-state-machine.md) is a projection
//! of its log: every prefix of the log rehydrates to one phase, and a turn
//! walks the phases in the order the design gives.

use crate::support::{self, FakeLog, FakeModel, FakeTools, ask_tool, call, read_tool, text};

use dex_loop::{
    Budget, CancellationToken, Event, Exit, InteractionMode, Output, TurnPhase, rehydrate,
};
use serde_json::json;

/// The phases every prefix of `log` rehydrates to, consecutive repeats
/// collapsed.
fn walked(engine: &support::TestEngine, log: &FakeLog) -> Vec<TurnPhase> {
    let entries = log.entries();
    let mut phases: Vec<TurnPhase> = Vec::new();
    for end in 1..=entries.len() {
        let phase = engine.phase(&rehydrate(support::thread(), &entries[..end]));
        if phases.last() != Some(&phase) {
            phases.push(phase);
        }
    }
    phases
}

#[tokio::test]
async fn a_read_then_an_answer_walks_planning_tool_planning_final() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![call("lookup", json!({"key": "a"}))],
        vec![text("done")],
    ]);
    let tools = FakeTools::new(vec![read_tool("lookup")]);
    let engine = support::engine(&log, &model, &tools, Budget::default());
    let mut ctx = log.start_turn("t1", "look it up");
    assert_eq!(engine.phase(&ctx), TurnPhase::Accepted);

    let exit = engine
        .run(&mut ctx, &CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(exit, Exit::Done);
    assert_eq!(engine.phase(&ctx), TurnPhase::Final);
    assert_eq!(
        walked(&engine, &log),
        [
            TurnPhase::Accepted,
            TurnPhase::Planning,
            TurnPhase::AwaitingTool,
            TurnPhase::Planning,
            TurnPhase::Final,
        ]
    );
}

#[tokio::test]
async fn a_question_pauses_in_awaiting_person() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![vec![call(
        "ask_human",
        json!({"question": "Which account?"}),
    )]]);
    let tools = FakeTools::new(vec![ask_tool("ask_human")]);
    let engine = support::engine(&log, &model, &tools, Budget::default());
    let mut ctx = log.start_turn("t1", "fix it");

    let exit = engine
        .run(&mut ctx, &CancellationToken::new())
        .await
        .unwrap();

    assert!(matches!(exit, Exit::Asked(_)), "{exit:?}");
    assert_eq!(engine.phase(&ctx), TurnPhase::AwaitingPerson);
    assert_eq!(engine.phase(&log.rehydrate()), TurnPhase::AwaitingPerson);
}

#[tokio::test]
async fn an_exhausted_step_budget_is_its_own_terminal_phase() {
    let log = FakeLog::default();
    // Asks for a tool on every call, the answer-only one included.
    let model = FakeModel::new(
        (0..4)
            .map(|index| vec![call("lookup", json!({"key": index}))])
            .collect(),
    );
    let tools = FakeTools::new(vec![read_tool("lookup")]);
    let budget = Budget {
        max_steps: 2,
        ..Budget::default()
    };
    let engine = support::engine(&log, &model, &tools, budget);
    let mut ctx = log.start_turn("t1", "keep looking");

    let exit = engine
        .run(&mut ctx, &CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(exit, Exit::Failed);
    let phases = walked(&engine, &log);
    assert_eq!(
        phases.last(),
        Some(&TurnPhase::BudgetExhausted),
        "{phases:?}"
    );
    assert!(phases.contains(&TurnPhase::Answering), "{phases:?}");
}

#[tokio::test]
async fn a_discuss_turn_answers_without_planning() {
    // Discuss offers no tools, so its first model call is the answer.
    let log = FakeLog::default();
    let model = FakeModel::new(vec![vec![text("Here is the approach.")]]);
    let tools = FakeTools::new(vec![read_tool("lookup")]);
    let engine = support::engine(&log, &model, &tools, Budget::default());
    let event: Event = serde_json::from_value(json!({
        "type": "user_message", "turn": "t1", "principal": "alice", "text": "talk it through",
        "attachments": [], "interaction_mode": InteractionMode::Discuss
    }))
    .unwrap();
    log.host_append(event);
    let mut ctx = log.rehydrate();

    let exit = engine
        .run(&mut ctx, &CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(exit, Exit::Done);
    let phases = walked(&engine, &log);
    assert_eq!(
        phases[..2],
        [TurnPhase::Accepted, TurnPhase::Answering],
        "{phases:?}"
    );
    assert!(!phases.contains(&TurnPhase::AwaitingTool), "{phases:?}");
}

#[tokio::test]
async fn a_read_returning_the_same_stored_content_again_stops_counting_as_progress() {
    // Each stored result gets a new reference; the content is the same, so
    // the repeats teach the turn nothing: the third identical result makes
    // the stall guard refuse the fourth call, and the fifth call is the
    // answer. With a new reference counted as a new result, neither fires.
    let log = FakeLog::default();
    let mut steps: Vec<_> = (0..5)
        .map(|_| vec![call("lookup", json!({"key": "a"}))])
        .collect();
    steps.push(vec![text("done")]);
    let model = FakeModel::new(steps);
    let tools = FakeTools::new(vec![read_tool("lookup")]).same_stored_outputs();
    let engine = support::engine(&log, &model, &tools, Budget::default());
    let mut ctx = log.start_turn("t1", "look it up");

    let exit = engine
        .run(&mut ctx, &CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(exit, Exit::Done);
    let offered = model.offered();
    assert!(
        offered[..4].iter().all(|tools| !tools.is_empty()),
        "{offered:?}"
    );
    assert!(
        offered[4].is_empty(),
        "the fifth call offers no tools: {offered:?}"
    );
    let refs: Vec<_> = log
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::ToolFinished {
                output: Output::Ref(reference),
                ..
            } => Some(reference),
            _ => None,
        })
        .collect();
    assert_eq!(refs.len(), 3, "the fourth call was refused: {refs:?}");
    assert!(
        refs.iter().all(|reference| reference == &refs[0]),
        "{refs:?}"
    );
    assert_eq!(log.rehydrate(), ctx);
}

#[tokio::test]
async fn a_read_cycling_through_four_stored_results_stops_counting_as_progress() {
    // A, B, C, D are new; the second A, B and C are not, so the eighth
    // model call offers no tools.
    let log = FakeLog::default();
    let mut steps: Vec<_> = (0..8)
        .map(|_| vec![call("lookup", json!({"key": "a"}))])
        .collect();
    steps.push(vec![text("done")]);
    let model = FakeModel::new(steps);
    let tools = FakeTools::new(vec![read_tool("lookup")]).stored_contents(&["A", "B", "C", "D"]);
    let engine = support::engine(&log, &model, &tools, Budget::default());
    let mut ctx = log.start_turn("t1", "look it up");

    let exit = engine
        .run(&mut ctx, &CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(exit, Exit::Done);
    let offered = model.offered();
    assert!(
        offered[..7].iter().all(|tools| !tools.is_empty()),
        "{offered:?}"
    );
    assert!(offered[7].is_empty(), "{offered:?}");
    assert_eq!(log.rehydrate(), ctx);
}
