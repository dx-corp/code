//! A channel reply that answers a question with files.

use super::*;

// A reply that answers with files makes them the turn's newest input, admitted
// on the reply's own channel turn. Another person's reply registers nothing.
#[tokio::test]
async fn an_answer_with_files_is_the_turns_newest_attachment_input() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![call("ask_user", json!({"question": "Which job?"}))],
        vec![text("the restore job")],
    ]);
    let tools = FakeTools::new(vec![ask_tool("ask_user")]);
    let engine = engine(&log, &model, &tools, budget());
    let mut ctx = log.start_turn("t1", "check the restore");
    let cancel = CancellationToken::new();
    assert_eq!(
        engine.run(&mut ctx, &cancel).await,
        Ok(Exit::Asked(call_id("t1", 1, 0)))
    );
    let reply = |turn: &str| {
        Some(dex_loop::AnswerReply {
            turn: TurnId::new(turn),
            attachments: vec![dex_loop::ArtifactRef::new("att_screenshot")],
        })
    };
    log.host_append(Event::Answer {
        call: call_id("t1", 1, 0),
        principal: PrincipalId::new("bob"),
        text: "this one".into(),
        confirmation_decision: dex_loop::ConfirmationDecision::Unspecified,
        args_digest: String::new(),
        reply: reply("channel_turn_bob"),
    });
    log.host_append(Event::Answer {
        call: call_id("t1", 1, 0),
        principal: alice(),
        text: "this one".into(),
        confirmation_decision: dex_loop::ConfirmationDecision::Unspecified,
        args_digest: String::new(),
        reply: reply("channel_turn_reply"),
    });
    assert_eq!(engine.run(&mut ctx, &cancel).await, Ok(Exit::Done));
    let newest = &ctx.attachment_inputs()[0];
    assert_eq!(newest.turn, TurnId::new("channel_turn_reply"));
    assert_eq!(newest.answered, Some(TurnId::new("t1")));
    assert_eq!(newest.principal, alice());
    assert_eq!(
        newest.attachments,
        vec![dex_loop::ArtifactRef::new("att_screenshot")]
    );
    assert!(
        ctx.attachment_inputs()
            .iter()
            .all(|input| input.turn != TurnId::new("channel_turn_bob")),
        "only the asked person's reply brings files"
    );
    assert_eq!(log.rehydrate(), ctx);
}
