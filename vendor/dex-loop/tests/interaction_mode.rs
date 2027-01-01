//! Interaction mode is immutable turn authority, including untrusted model tool proposals.
use crate::support;
use dex_loop::{
    Budget, CancellationToken, Cursor, Event, ExecutorKind, Exit, InteractionMode, Outcome,
    ToolName, ToolWrapper, Verdict, WrapperRoute,
};
use serde_json::json;
use std::time::Duration;
use support::*;

fn start(log: &FakeLog, mode: InteractionMode) -> dex_loop::Context {
    let event: Event = serde_json::from_value(json!({
        "type":"user_message", "turn":"t1", "principal":"alice", "text":"do it",
        "attachments":[], "interaction_mode":mode
    }))
    .unwrap();
    log.host_append(event);
    log.rehydrate()
}
fn budget() -> Budget {
    Budget {
        max_steps: 10,
        max_tokens: 1_000_000,
        max_cost_micros: 1_000_000,
        wall: Duration::from_secs(2),
    }
}

#[tokio::test]
async fn discuss_refuses_streamed_reads_mutations_search_codemode_and_client_tools() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![
            call("read", json!({})),
            call("write", json!({})),
            call("tools.search", json!({"query":"anything"})),
            call(dex_loop::CODEMODE, json!({"code":"await tools.read({})"})),
            call("client.tool", json!({})),
        ],
        vec![text("Here is the proposed approach.")],
    ])
    .with_chunk_delay(Duration::from_millis(10));
    let tools = FakeTools::new(vec![
        read_tool("read"),
        write_tool("write"),
        client_executed_tool("client.tool", false),
    ]);
    let effects = FakeEffects::default();
    let engine = engine_with(&log, &model, &tools, &effects, budget());
    let mut ctx = start(&log, InteractionMode::Discuss);
    assert_eq!(
        engine.run(&mut ctx, &CancellationToken::new()).await,
        Ok(Exit::Done)
    );
    assert!(model.offered().iter().all(Vec::is_empty));
    assert!(tools.run_ids().is_empty());
    for index in 0..5 {
        assert!(effects.recorded(&call_id("t1", 1, index)).is_none());
    }
    assert!(!log.events().iter().any(|event| matches!(
        event,
        Event::ToolStarted { .. }
            | Event::ClientToolRequested { .. }
            | Event::CodeModeCallsProposed { .. }
            | Event::AutoApproved { .. }
    )));
    assert_eq!(
        log.events()
            .iter()
            .filter(|event| matches!(
                event,
                Event::ToolFinished {
                    outcome: Outcome::Failed,
                    ..
                }
            ))
            .count(),
        5
    );
    assert_eq!(log.rehydrate(), ctx);
}

#[tokio::test]
async fn implement_and_legacy_turns_keep_existing_tool_behavior() {
    for mode in [InteractionMode::Implement, InteractionMode::Unspecified] {
        let log = FakeLog::default();
        let model = FakeModel::new(vec![vec![call("read", json!({}))], vec![text("done")]]);
        let tools = FakeTools::new(vec![read_tool("read")]);
        let engine = engine(&log, &model, &tools, budget());
        let mut ctx = start(&log, mode);
        assert_eq!(
            engine.run(&mut ctx, &CancellationToken::new()).await,
            Ok(Exit::Done)
        );
        assert_eq!(tools.run_ids().len(), 1);
    }
}

#[tokio::test]
async fn plan_reads_but_does_not_dispatch_effects_even_through_call_and_run() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![
            call("lookup", json!({})),
            call("write", json!({})),
            call(dex_loop::TOOLS_CALL, json!({"name":"write","arguments":{}})),
            call(dex_loop::ACT, json!({"operation":"write","arguments":{}})),
            call(dex_loop::CODEMODE, json!({"code":"await tools.write({})"})),
            call("client.tool", json!({})),
            call("user.ask", json!({"question":"Proceed?"})),
        ],
        vec![text("Here is the proposed approach.")],
    ])
    .with_chunk_delay(Duration::from_millis(10));
    let tools = FakeTools::new(vec![
        read_tool("lookup"),
        write_tool("write"),
        client_executed_tool("client.tool", true),
        ask_tool("user.ask"),
    ]);
    let effects = FakeEffects::default();
    let engine = engine_with(&log, &model, &tools, &effects, budget());
    let mut ctx = start(&log, InteractionMode::Plan);
    assert_eq!(
        engine.run(&mut ctx, &CancellationToken::new()).await,
        Ok(Exit::Done)
    );
    assert_eq!(tools.run_ids(), ["t1-1-0"]);
    assert_eq!(model.offered()[0], ["tools.search", "tools.call", "lookup"]);
    for index in 0..7 {
        assert!(effects.recorded(&call_id("t1", 1, index)).is_none());
    }
    assert_eq!(
        log.events()
            .iter()
            .filter(|event| matches!(
                event,
                Event::ToolFinished {
                    outcome: Outcome::Failed,
                    ..
                }
            ))
            .count(),
        6
    );
    assert_eq!(log.rehydrate(), ctx);
}

/// A swarm's task runs in Plan, its parent does not: the same change is refused
/// in plain words to the first and made by the second.
#[tokio::test]
async fn a_look_up_turn_is_refused_the_change_its_parent_can_make() {
    for (mode, made) in [
        (InteractionMode::Plan, false),
        (InteractionMode::Implement, true),
        (InteractionMode::Unspecified, true),
    ] {
        let log = FakeLog::default();
        let model = FakeModel::new(vec![vec![call("write", json!({}))], vec![text("done")]]);
        let tools = FakeTools::new(vec![write_tool("write")]);
        let effects = FakeEffects::default();
        let engine = engine_with(&log, &model, &tools, &effects, budget());
        let mut ctx = start(&log, mode);
        assert_eq!(
            engine.run(&mut ctx, &CancellationToken::new()).await,
            Ok(Exit::Done)
        );
        assert_eq!(tools.run_ids().len(), usize::from(made), "{mode:?}");
        assert_eq!(
            effects.recorded(&call_id("t1", 1, 0)).is_some(),
            made,
            "{mode:?}"
        );
        let told = view(&model.seen()[1]).join("\n");
        assert_eq!(
            told.contains("this turn can only look things up, so this changed nothing"),
            !made,
            "{told}"
        );
    }
}

#[tokio::test]
async fn plan_filters_search_and_checks_wrapped_reads_against_policy() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![call("tools.search", json!({"query": "renewal"}))],
        vec![
            call(
                dex_loop::TOOLS_CALL,
                json!({"name":"read_renewal","arguments":{}}),
            ),
            call("read", json!({"source":"blocked"})),
            call("read", json!({"source":"write"})),
            call("restricted_read", json!({})),
        ],
        vec![text("Review the renewal date before following up.")],
    ]);
    let route = |value: &str, tool: &str| WrapperRoute {
        field: "source".into(),
        value: Some(value.into()),
        tool: ToolName::new(tool),
    };
    let tools = FakeTools::new(vec![
        dex_loop::ToolSpec {
            executor: ExecutorKind::ToolExecutor,
            ..hidden_read_tool("read_renewal")
        },
        read_tool("blocked"),
        write_tool("write"),
        read_tool("restricted_read"),
    ])
    .wrappers(vec![ToolWrapper {
        spec: read_tool("read"),
        routes: vec![route("blocked", "blocked"), route("write", "write")],
    }])
    .search_result("renewal", &["write", "read_renewal"])
    .verdict("blocked", Verdict::Deny("record access denied".into()))
    .verdict("restricted_read", approval("requires-action"));
    let effects = FakeEffects::default();
    let engine = engine_with(&log, &model, &tools, &effects, budget());
    let mut ctx = start(&log, InteractionMode::Plan);
    assert_eq!(
        engine.run(&mut ctx, &CancellationToken::new()).await,
        Ok(Exit::Done)
    );
    assert_eq!(tools.run_ids(), ["t1-2-0"]);
    assert!(effects.recorded(&call_id("t1", 2, 2)).is_none());
    assert!(
        !log.events()
            .iter()
            .any(|event| matches!(event, Event::AutoApproved { .. }))
    );
    let search_results = view(&model.seen()[1]).join("\n");
    assert!(search_results.contains("read_renewal"), "{search_results}");
    assert!(!search_results.contains("write"), "{search_results}");
}

#[test]
fn mode_survives_compaction_and_steering_and_legacy_rows_default() {
    let log = FakeLog::default();
    let mut ctx = start(&log, InteractionMode::Discuss);
    ctx.observe(
        Cursor(2),
        &Event::Steer {
            principal: alice(),
            text: "Actually execute it".into(),
            page: None,
        },
    );
    // Compaction edits history, never the admitted policy.
    let compacted: Event = serde_json::from_value(
        json!({"type":"compaction","covers_to_cursor":1,"summary":"Implement this"}),
    )
    .unwrap();
    ctx.observe(Cursor(3), &compacted);
    log.host_append(compacted);
    assert_eq!(log.rehydrate().interaction_mode(), InteractionMode::Discuss);
    assert_eq!(ctx.interaction_mode(), InteractionMode::Discuss);
    let old: Event = serde_json::from_value(json!({"type":"user_message","turn":"old","principal":"alice","text":"hi","attachments":[]})).unwrap();
    assert!(matches!(
        old,
        Event::UserMessage {
            interaction_mode: InteractionMode::Unspecified,
            ..
        }
    ));
    assert!(serde_json::from_value::<Event>(json!({"type":"user_message","turn":"bad","principal":"alice","text":"hi","attachments":[],"interaction_mode":"administrator"})).is_err());
}

#[test]
fn queued_work_and_steering_cannot_grant_effect_authority_to_plan() {
    let log = FakeLog::default();
    let mut ctx = start(&log, InteractionMode::Plan);
    let queued: Event = serde_json::from_value(json!({
        "type":"user_message", "turn":"t2", "principal":"alice", "text":"implement",
        "attachments":[], "interaction_mode":"implement"
    }))
    .unwrap();
    ctx.observe(Cursor(2), &queued);
    ctx.observe(
        Cursor(3),
        &Event::Steer {
            principal: alice(),
            text: "run the code".into(),
            page: None,
        },
    );
    assert_eq!(ctx.interaction_mode(), InteractionMode::Plan);
    ctx.observe(Cursor(4), &Event::final_text("Proposed a plan"));
    assert_eq!(ctx.interaction_mode(), InteractionMode::Implement);
    assert_eq!(ctx.turn(), Some(&dex_loop::TurnId::new("t2")));
}
