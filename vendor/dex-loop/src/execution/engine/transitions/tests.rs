//! The transitions this engine logs (`dex_turn_state`).
use crate::test_support as support;

use super::TurnPhase;
use crate::{Budget, CancellationToken, Exit};
use serde_json::json;
use support::*;

fn logged(engine: &TestEngine) -> Vec<TurnPhase> {
    engine
        .clock
        .1
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

#[tokio::test]
async fn an_answer_only_step_goes_straight_from_answering_to_final() {
    // The answer-only step's completion and `Final` are one batch: no model
    // call happens between them, so no `planning` transition is logged.
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![call("lookup", json!({"key": "a"}))],
        vec![text("done")],
    ]);
    let tools = FakeTools::new(vec![read_tool("lookup")]);
    let budget = Budget {
        max_steps: 1,
        ..Budget::default()
    };
    let engine = engine(&log, &model, &tools, budget);
    let mut ctx = log.start_turn("t1", "look it up");

    let exit = engine
        .run(&mut ctx, &CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(exit, Exit::Done);
    assert_eq!(
        logged(&engine),
        [
            TurnPhase::Accepted,
            TurnPhase::Planning,
            TurnPhase::AwaitingTool,
            TurnPhase::Planning,
            TurnPhase::Answering,
            TurnPhase::Final,
        ]
    );
}
