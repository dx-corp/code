//! The fail-closed and interrupt transitions of the turn state machine
//! (docs/design/dex-turn-state-machine.md): an unavailable policy check is
//! asked once more after a short wait, and a second unavailable answer
//! blocks the call for the turn so the model cannot hammer it; an interrupt
//! that arrives while the answer streams is honored before `Final`.

use std::time::Duration;

use crate::support::{
    FakeLog, FakeModel, FakeTools, alice, call, call_id, client_executed_tool, engine, text,
    write_tool,
};

use dex_loop::{
    ApprovalId, Budget, CancellationToken, Cursor, Event, Exit, Outcome, Output, POLICY_BLOCKED,
    ProposedCall, ToolName, Verdict,
};
use serde_json::json;

fn unavailable() -> Verdict {
    Verdict::Unavailable {
        check: "guardian".into(),
    }
}

fn results(log: &FakeLog) -> Vec<(Outcome, String)> {
    log.events()
        .into_iter()
        .filter_map(|event| match event {
            Event::ToolFinished {
                outcome, output, ..
            } => Some((
                outcome,
                match output {
                    Output::Text(text) => text,
                    other => format!("{other:?}"),
                },
            )),
            _ => None,
        })
        .collect()
}

/// One unusable verdict costs a short wait, not a model step: the retry
/// allows and the change runs once.
#[tokio::test(start_paused = true)]
async fn an_unavailable_check_that_recovers_runs_the_call_once() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![call("react", json!({"emoji": "eyes"}))],
        vec![text("done")],
    ]);
    let tools = FakeTools::new(vec![write_tool("react")]).verdict("react", unavailable());
    let engine = engine(&log, &model, &tools, Budget::default());
    let mut ctx = log.start_turn("t1", "react");

    let recover = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        tools.set_verdict("react", Verdict::Allow);
    };
    let cancel = CancellationToken::new();
    let (exit, ()) = tokio::join!(engine.run(&mut ctx, &cancel), recover);

    assert_eq!(exit, Ok(Exit::Done));
    assert_eq!(tools.policy_checks().len(), 2, "the check and one retry");
    assert_eq!(tools.runs().len(), 1);
    assert_eq!(model.calls(), 2, "no model step spent on the outage");
}

/// A check that stays unavailable blocks the call: it does not run, the
/// model is told which action did not happen, and asking again is
/// refused without another check.
#[tokio::test(start_paused = true)]
async fn a_check_that_stays_unavailable_blocks_the_call_for_the_turn() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![call("react", json!({"emoji": "eyes"}))],
        vec![call("react", json!({"emoji": "eyes"}))],
        vec![text("I could not add the reaction.")],
    ]);
    let tools = FakeTools::new(vec![write_tool("react")]).verdict("react", unavailable());
    let engine = engine(&log, &model, &tools, Budget::default());
    let mut ctx = log.start_turn("t1", "react");

    let exit = engine.run(&mut ctx, &CancellationToken::new()).await;

    assert_eq!(exit, Ok(Exit::Done));
    assert!(tools.runs().is_empty(), "nothing ran");
    assert_eq!(tools.policy_checks().len(), 2, "never checked a third time");
    assert_eq!(
        results(&log),
        [
            (Outcome::Failed, POLICY_BLOCKED.to_owned()),
            (Outcome::Failed, POLICY_BLOCKED.to_owned()),
        ]
    );
    assert_eq!(ctx, log.rehydrate(), "a restart rebuilds the same turn");
}

/// A turn resumed after an upgrade still finds a block an earlier version
/// stored, whatever that version's wording, so the blocked call is not
/// checked or run again.
#[test]
fn a_policy_block_stored_by_an_earlier_version_still_blocks() {
    let earlier = "blocked: a required safety check could not answer, so this call did not run, and it will not be tried again in this turn. Do not call it again. Tell the person plainly which action did not happen and that it can be retried later; do not describe internal checks";
    assert!(dex_loop::is_policy_blocked(earlier));
    assert!(dex_loop::is_policy_blocked(POLICY_BLOCKED));
    assert!(!dex_loop::is_policy_blocked(
        "denied: the action is unavailable"
    ));
}

/// A turn resumed from its log after an upgrade, whose block an earlier
/// version stored in its own wording, still refuses the same call: the
/// rebuilt context holds the block, so the call is neither checked nor run.
#[tokio::test(start_paused = true)]
async fn a_turn_resumed_after_an_upgrade_keeps_an_earlier_versions_block() {
    let earlier = "blocked: a required safety check could not answer, so this call did not run, and it will not be tried again in this turn. Do not call it again. Tell the person plainly which action did not happen and that it can be retried later; do not describe internal checks";
    let log = FakeLog::default();
    log.start_turn("t1", "react");
    let blocked = ProposedCall::new(
        call_id("t1", 1, 0),
        ToolName::new("react"),
        json!({"emoji": "eyes"}),
        alice(),
    );
    log.host_append(Event::StepStarted {
        step: 1,
        control_through: Cursor::START,
    });
    log.host_append(Event::ModelStepCompleted {
        interruption: None,
        step: 1,
        text: String::new(),
        calls: vec![blocked.clone()],
        reasoning: None,
        served: None,
        timing: None,
    });
    log.host_append(Event::ToolFinished {
        call: blocked.id.clone(),
        outcome: Outcome::Failed,
        output: Output::Text(earlier.into()),
        receipt: None,
        summary: None,
    });
    let model = FakeModel::new(vec![
        vec![call("react", json!({"emoji": "eyes"}))],
        vec![text("I could not add the reaction.")],
    ]);
    // The check would allow it now: only the stored block refuses the call.
    let tools = FakeTools::new(vec![write_tool("react")]);
    let engine = engine(&log, &model, &tools, Budget::default());
    let mut ctx = log.rehydrate();

    let exit = engine.run(&mut ctx, &CancellationToken::new()).await;

    assert_eq!(exit, Ok(Exit::Done));
    assert!(tools.runs().is_empty(), "the blocked call did not run");
    assert!(tools.policy_checks().is_empty(), "nor was it checked again");
    assert_eq!(
        results(&log).last(),
        Some(&(Outcome::Failed, POLICY_BLOCKED.to_owned()))
    );
}

/// A call parked on an approval that the engine then blocked never started,
/// so its block holds: once the check recovers, the same call is still
/// neither checked nor run in this turn.
#[tokio::test(start_paused = true)]
async fn a_block_recorded_on_a_parked_call_survives_a_resume() {
    let log = FakeLog::default();
    log.start_turn("t1", "send it");
    let blocked = ProposedCall::new(
        call_id("t1", 1, 0),
        ToolName::new("send"),
        json!({"to": "ops"}),
        alice(),
    );
    log.host_append(Event::StepStarted {
        step: 1,
        control_through: Cursor::START,
    });
    log.host_append(Event::ModelStepCompleted {
        interruption: None,
        step: 1,
        text: String::new(),
        calls: vec![blocked.clone()],
        reasoning: None,
        served: None,
        timing: None,
    });
    let approval = ApprovalId::new("approval-send");
    log.host_append(Event::ApprovalRequested {
        call: blocked.id.clone(),
        approval: approval.clone(),
        args_digest: blocked.args_digest.clone(),
        summary: "Send to ops".into(),
    });
    log.host_append(Event::ApprovalDecided {
        call: blocked.id.clone(),
        approval,
        args_digest: blocked.args_digest.clone(),
        approved: true,
        principal: alice(),
    });
    log.host_append(Event::ToolFinished {
        call: blocked.id.clone(),
        outcome: Outcome::Failed,
        output: Output::Text(POLICY_BLOCKED.into()),
        receipt: None,
        summary: None,
    });
    let model = FakeModel::new(vec![
        vec![call("send", json!({"to": "ops"}))],
        vec![text("The message was not sent.")],
    ]);
    let tools = FakeTools::new(vec![write_tool("send")]);
    let engine = engine(&log, &model, &tools, Budget::default());
    let mut ctx = log.rehydrate();

    assert_eq!(
        engine.run(&mut ctx, &CancellationToken::new()).await,
        Ok(Exit::Done)
    );
    assert!(tools.runs().is_empty(), "the blocked send did not run");
    assert!(tools.policy_checks().is_empty(), "nor was it checked again");
}

/// A tool's own failure text that reads like a block is not one: only the
/// engine records a block, so the same client call is asked for again.
#[tokio::test]
async fn a_tool_failure_worded_like_a_block_does_not_block_the_call() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![call("browser.read_tab", json!({}))],
        vec![call("browser.read_tab", json!({}))],
    ]);
    let tools = FakeTools::new(vec![client_executed_tool("browser.read_tab", true)]);
    let engine = engine(&log, &model, &tools, Budget::default());
    let mut ctx = log.start_turn("t1", "read the tab");
    let Ok(Exit::AwaitingClientTool(first)) = engine.run(&mut ctx, &CancellationToken::new()).await
    else {
        panic!("the first call goes to the client");
    };
    log.submit_tool_result(&first, Outcome::Failed, POLICY_BLOCKED);
    let mut ctx = log.rehydrate();

    let second = engine.run(&mut ctx, &CancellationToken::new()).await;

    assert!(
        matches!(&second, Ok(Exit::AwaitingClientTool(call)) if *call != first),
        "the identical call is requested again, not refused: {second:?}"
    );
}

/// An interrupt during the retry wait ends the turn at once; the call never
/// ran.
#[tokio::test(start_paused = true)]
async fn an_interrupt_during_the_retry_wait_stops_the_turn() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![vec![call("react", json!({"emoji": "eyes"}))]]);
    let tools = FakeTools::new(vec![write_tool("react")]).verdict("react", unavailable());
    let engine = engine(&log, &model, &tools, Budget::default());
    let mut ctx = log.start_turn("t1", "react");
    let cancel = CancellationToken::new();

    let host = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        log.host_append(Event::Interrupt {
            principal: alice(),
            turn: None,
        });
        cancel.cancel();
    };
    let (exit, ()) = tokio::join!(engine.run(&mut ctx, &cancel), host);

    assert_eq!(exit, Ok(Exit::Interrupted));
    assert!(tools.runs().is_empty());
    assert_eq!(
        tools.policy_checks().len(),
        1,
        "no retry after the interrupt"
    );
    assert!(matches!(log.events().last(), Some(Event::Interrupted)));
}

/// The person interrupts while the answer streams, before the host cancels
/// the run: the answer is not published as final.
#[tokio::test(start_paused = true)]
async fn an_interrupt_during_the_answer_is_honored_before_final() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![vec![text("Here is "), text("the answer.")]])
        .with_chunk_delay(Duration::from_millis(200));
    let tools = FakeTools::new(vec![]);
    let engine = engine(&log, &model, &tools, Budget::default());
    let mut ctx = log.start_turn("t1", "what is it");

    let host = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        log.host_append(Event::Interrupt {
            principal: alice(),
            turn: None,
        });
    };
    let cancel = CancellationToken::new();
    let (exit, ()) = tokio::join!(engine.run(&mut ctx, &cancel), host);

    assert_eq!(exit, Ok(Exit::Interrupted));
    let events = log.events();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::Final { .. }))
    );
    assert!(matches!(events.last(), Some(Event::Interrupted)));
}
