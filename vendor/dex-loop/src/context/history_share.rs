use super::{Context, Cursor, Message};
use crate::event::{ApprovalMode, Event, PrincipalId, ThreadId, TurnId};

fn user(text: &str) -> Event {
    Event::UserMessage {
        author: Some(crate::TurnAuthor::person()),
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
        max_cost_micros: None,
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
            page: None,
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

// "Fix this" sent from another page names that page once, until the person
// moves again. The turn's own page is already in its context.
#[test]
fn a_message_from_another_page_names_it() {
    let page = |id: &str| -> crate::PageContext {
        serde_json::from_value(serde_json::json!({
            "page": "page.test-detail", "route": format!("/tests/{id}")
        }))
        .expect("page")
    };
    let mut first = user("What is failing?");
    if let Event::UserMessage { page: from, .. } = &mut first {
        *from = Some(Box::new(page("a")));
    }
    let mut ctx = Context::new(ThreadId {
        org: "org".into(),
        workspace: "ws".into(),
        thread: "t".into(),
    });
    ctx.observe(Cursor(1), &first);
    for (cursor, text, from) in [
        (2, "same page", Some("a")),
        (3, "fix this", Some("b")),
        (4, "and this part", Some("b")),
        (5, "no page", None),
        (6, "back to this", Some("a")),
    ] {
        ctx.observe(
            Cursor(cursor),
            &Event::Steer {
                principal: PrincipalId::new("alice"),
                text: text.into(),
                page: from.map(|id| Box::new(page(id))),
            },
        );
    }
    ctx.observe(
        Cursor(7),
        &Event::StepStarted {
            step: 1,
            control_through: Cursor(6),
        },
    );
    let read: Vec<_> = ctx
        .history()
        .iter()
        .filter_map(|entry| match &entry.message {
            Message::User { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    let named = |text: &str, id: &str| {
        format!(
            "{text}\n\n(Sent from another page. {})",
            page(id).evidence()
        )
    };
    assert_eq!(
        read,
        [
            "What is failing?".to_owned(),
            "same page".into(),
            named("fix this", "b"),
            "and this part".into(),
            "no page".into(),
            named("back to this", "a"),
        ]
    );
    // The page is for the model. It is not something the person wrote.
    let wrote: Vec<_> = ctx.acting_person_messages().collect();
    assert_eq!(
        wrote,
        [
            "What is failing?",
            "same page",
            "fix this",
            "and this part",
            "no page",
            "back to this",
        ]
    );
}

// Runtimes of two versions read one log while a release rolls out. One that
// does not know a steer's newest field must still read the steer.
#[test]
fn a_steer_with_a_field_this_build_does_not_know_still_reads() {
    let event: Event = serde_json::from_value(serde_json::json!({
        "type": "steer", "principal": "alice", "text": "more", "a_later_field": {"x": 1}
    }))
    .expect("an unknown field is ignored");
    let Event::Steer { text, page, .. } = event else {
        panic!("a steer");
    };
    assert_eq!((text.as_str(), page), ("more", None));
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
