//! A model request whose result could not be confirmed takes a fresh step;
//! it never ends the turn as `model_failed`.

use super::*;

fn unconfirmed() -> Result<dex_loop::ModelChunk, ModelError> {
    Err(ModelError {
        class: dex_loop::ErrorClass::DispatchUnknown,
        message: "dispatch_unknown: the model request may have run".into(),
    })
}

#[tokio::test]
async fn an_unconfirmed_model_request_takes_a_fresh_step() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![vec![unconfirmed()], vec![text("Here is the answer.")]]);
    let tools = FakeTools::new(vec![write_tool("update")]);
    let engine = engine(&log, &model, &tools, budget());
    let mut ctx = log.start_turn("t1", "explain");
    assert_eq!(
        engine.run(&mut ctx, &CancellationToken::new()).await,
        Ok(Exit::Done)
    );
    assert_eq!(model.calls(), 2);
    assert_eq!(
        log.shapes_after(1),
        strings(&[
            "step:1",
            "abandoned:1",
            "step:2",
            "delta:Here is the answer.",
            "completed:Here is the answer.:[]",
            "final:Here is the answer.",
        ])
    );
    assert!(tools.runs().is_empty());
    assert_eq!(ctx, log.rehydrate());
}

// The live failure: the runtime restarted mid-step after the Gateway
// recorded the attempt as unconfirmed. The resumed turn answered
// `model_failed` / `dispatch_unknown` without asking the model again.
#[tokio::test]
async fn a_turn_resumed_after_an_unconfirmed_attempt_takes_a_fresh_step() {
    let log = FakeLog::default();
    log.start_turn("t1", "explain");
    log.host_append(Event::StepStarted {
        step: 1,
        control_through: Cursor(1),
    });
    log.host_append(Event::ModelAttemptFailed {
        step: 1,
        provider: "anthropic".into(),
        model: "claude".into(),
        code: "dispatch_unknown".into(),
        elapsed_ms: 180_000,
        then: dex_loop::AttemptNext::Abandon,
        gateway: Some(dex_loop::GatewayAttemptFailure {
            failing_dependency: None,
            retry_disposition: dex_loop::GatewayRetryDisposition::DispatchUnknown,
            record_id: None,
        }),
    });
    let model = FakeModel::new(vec![vec![text("Here is the answer.")]]);
    let tools = FakeTools::new(vec![write_tool("update")]);
    let engine = engine(&log, &model, &tools, budget());
    let mut ctx = log.rehydrate();
    assert_eq!(
        engine.run(&mut ctx, &CancellationToken::new()).await,
        Ok(Exit::Done)
    );
    assert_eq!(model.calls(), 1);
    assert!(
        !log.events()
            .iter()
            .any(|event| matches!(event, Event::Error { .. })),
        "{:?}",
        log.shapes()
    );
    assert!(
        matches!(log.events().last(), Some(Event::Final { text, .. }) if text == "Here is the answer.")
    );
    assert_eq!(ctx, log.rehydrate());
}
