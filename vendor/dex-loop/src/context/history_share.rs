use super::{Context, Cursor, Message};
use crate::event::{ApprovalMode, Event, PrincipalId, ThreadId, TurnId};

fn user(text: &str) -> Event {
    Event::UserMessage {
        interaction_mode: crate::InteractionMode::Unspecified,
        turn: TurnId::new("t1"),
        message_id: None,
        principal: PrincipalId::new("alice"),
        text: text.into(),
        attachments: vec![],
        client_tools: vec![],
        authorized_tools: Vec::new(),
        model_binding: None,
        context_window_tokens: None,
        voice: None,
        approval_mode: ApprovalMode::Interactive,
        page: None,
        specialist_profile: None,
        asker: None,
    }
}

#[test]
fn a_model_projection_shares_history_until_a_steer_is_written() {
    let mut ctx = Context::new(ThreadId {
        org: "org".into(),
        workspace: "ws".into(),
        thread: "t".into(),
    });
    ctx.observe(Cursor(1), &user("hello"));
    let mut projected = ctx.clone();
    assert!(std::sync::Arc::ptr_eq(&ctx.history, &projected.history));
    projected.observe(
        Cursor(2),
        &Event::StepStarted {
            step: 1,
            control_through: Cursor(1),
        },
    );
    assert!(std::sync::Arc::ptr_eq(&ctx.history, &projected.history));
    assert_eq!(ctx.history().len(), 1);

    let mut steered = ctx.clone();
    steered.observe(
        Cursor(3),
        &Event::Steer {
            principal: PrincipalId::new("alice"),
            text: "more".into(),
        },
    );
    assert!(std::sync::Arc::ptr_eq(&ctx.history, &steered.history));
    steered.observe(
        Cursor(4),
        &Event::StepStarted {
            step: 1,
            control_through: Cursor(3),
        },
    );
    assert!(!std::sync::Arc::ptr_eq(&ctx.history, &steered.history));
    assert_eq!(ctx.history().len(), 1);
    assert_eq!(steered.history().len(), 2);
    let Message::User { text, .. } = &steered.history()[1].message else {
        panic!("steer was not written into the projected history");
    };
    assert_eq!(text, "more");
}

#[test]
fn model_projections_share_tool_records_until_another_completion() {
    use crate::{CallId, Outcome, Output, ProposedCall, ToolName};
    use std::sync::Arc;

    let mut ctx = Context::new(ThreadId {
        org: "org".into(),
        workspace: "ws".into(),
        thread: "t".into(),
    });
    ctx.observe(Cursor(1), &user("look up both records"));
    let proposal = |id: &str| {
        ProposedCall::new(
            CallId::new(id),
            ToolName::new("owner.read"),
            serde_json::json!({"id":id}),
            PrincipalId::new("alice"),
        )
    };
    ctx.observe(
        Cursor(2),
        &Event::ModelStepCompleted {
            interruption: None,
            step: 1,
            text: String::new(),
            calls: vec![proposal("a"), proposal("b")],
            reasoning: None,
            served: None,
            timing: None,
        },
    );
    let result = |id: &str, outcome| Event::ToolFinished {
        call: CallId::new(id),
        outcome,
        output: Output::Text(id.to_owned()),
        receipt: None,
        summary: None,
    };
    ctx.observe(Cursor(3), &result("a", Outcome::Succeeded));
    let first = ctx.clone();
    assert!(Arc::ptr_eq(&first.tool_evidence, &ctx.tool_evidence));
    assert!(Arc::ptr_eq(&first.turn_outputs, &ctx.turn_outputs));
    ctx.observe(Cursor(4), &result("b", Outcome::Failed));
    assert_eq!(first.tool_evidence().len(), 1);
    assert!(first.turn_failures().is_empty());
    assert_eq!(ctx.tool_evidence().len(), 2);
    assert_eq!(ctx.turn_failures().len(), 1);
    assert!(Arc::ptr_eq(&first.turn_outputs, &ctx.turn_outputs));

    let projected = ctx.for_model(crate::Budget::default().remaining(
        1,
        ctx.usage(),
        std::time::Duration::ZERO,
    ));
    assert!(Arc::ptr_eq(&projected.tool_evidence, &ctx.tool_evidence));
    assert!(Arc::ptr_eq(&projected.turn_outputs, &ctx.turn_outputs));
    assert!(Arc::ptr_eq(&projected.turn_failures, &ctx.turn_failures));
}
