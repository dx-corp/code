//! A person's message can join the running turn of their private thread
//! (docs/formal/dex_message_redirect). An answer written before the message
//! arrived is never published as if it covered it.

use crate::support::{self, FakeLog, FakeModel, FakeTools, alice, strings, text, view};

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use dex_loop::{Budget, CancellationToken, Event, Exit, ToolName};

fn budget() -> Budget {
    Budget {
        max_steps: 10,
        max_tokens: 1_000_000,
        max_cost_micros: 1_000_000,
        wall: Duration::from_secs(30),
    }
}

/// The person sends one more message while the finished answer is being
/// checked: after the model's last word and before publication.
struct MessageDuringTheCheck {
    log: FakeLog,
    sent: AtomicBool,
    asked: Mutex<Vec<String>>,
}

impl dex_loop::FinalCheck for MessageDuringTheCheck {
    fn check<'a>(
        &'a self,
        _: &'a dex_loop::ThreadId,
        asked: &'a str,
        reply: String,
        _: &'a [dex_loop::TurnOutput],
        _: &'a [ToolName],
    ) -> futures_util::future::BoxFuture<'a, dex_loop::FinalReply> {
        self.asked.lock().expect("asked").push(asked.to_owned());
        if !self.sent.swap(true, Ordering::SeqCst) {
            self.log.host_append(Event::Steer {
                principal: alice(),
                text: "and is staging behind?".into(),
                page: None,
            });
        }
        Box::pin(async move { reply.into() })
    }
}

fn finals(log: &FakeLog) -> Vec<String> {
    log.events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Final { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn an_answer_checked_before_a_new_message_is_not_published_on_a_private_thread() {
    assert_eq!(
        support::thread().context_profile(),
        dex_loop::ThreadContextProfile::Workspace,
        "the scenario thread is a private workspace thread"
    );
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![text("Prod is current.")],
        vec![text("Prod is current. Staging is two releases behind.")],
    ]);
    let tools = FakeTools::new(vec![]);
    let check = Arc::new(MessageDuringTheCheck {
        log: log.clone(),
        sent: AtomicBool::new(false),
        asked: Mutex::default(),
    });
    let engine = support::engine(&log, &model, &tools, budget()).with_final_check(check.clone());
    let mut ctx = log.start_turn("t1", "is prod current?");

    let fenced = engine
        .run(&mut ctx, &CancellationToken::new())
        .await
        .expect_err("the answer was written before the person's second message");
    assert!(
        fenced
            .reason
            .contains("guidance arrived before publication"),
        "{}",
        fenced.reason
    );
    assert_eq!(finals(&log), Vec::<String>::new(), "nothing stale is shown");

    // The runtime hands the thread to an engine that reads the log again.
    let mut ctx = log.rehydrate();
    assert_eq!(
        engine.run(&mut ctx, &CancellationToken::new()).await,
        Ok(Exit::Done)
    );
    assert_eq!(
        finals(&log),
        strings(&["Prod is current. Staging is two releases behind."])
    );
    assert_eq!(
        view(&model.seen()[1]).last().map(String::as_str),
        Some("user:and is staging behind?"),
        "the new message is the newest thing the model reads"
    );
    assert_eq!(
        check
            .asked
            .lock()
            .expect("asked")
            .last()
            .map(String::as_str),
        Some("is prod current?\nand is staging behind?"),
        "the published answer is checked against both messages"
    );
    assert_eq!(log.rehydrate(), ctx);
}

/// A whole answer, and one the provider cut off: the message commits after
/// the engine last looked for one, so only the log can tell the answer is
/// stale. The thread is picked up again and the message is answered.
#[tokio::test]
async fn a_message_that_lands_as_the_answer_is_published_is_read_and_answered() {
    let cut = Err(dex_loop::ModelError {
        class: dex_loop::ErrorClass::Unknown,
        message: "stream failed".into(),
    });
    for first in [
        vec![text("Prod is current.")],
        vec![text("Prod is"), cut.clone()],
    ] {
        let log = FakeLog::default();
        let model = FakeModel::new(vec![first, vec![text("Both are current.")]]);
        let tools = FakeTools::new(vec![]);
        let engine = support::engine(&log, &model, &tools, budget());
        let mut ctx = log.start_turn("t1", "is prod current?");
        log.lands_before_reply(Event::Steer {
            principal: alice(),
            text: "and is staging behind?".into(),
            page: None,
        });

        let fenced = engine
            .run(&mut ctx, &CancellationToken::new())
            .await
            .expect_err("the answer was written before the message");
        assert!(
            fenced
                .reason
                .contains("guidance arrived before publication"),
            "{}",
            fenced.reason
        );
        assert_eq!(finals(&log), Vec::<String>::new(), "nothing stale is shown");

        let mut ctx = log.rehydrate();
        assert_eq!(
            engine.run(&mut ctx, &CancellationToken::new()).await,
            Ok(Exit::Done)
        );
        assert_eq!(
            view(&model.seen()[1]).last().map(String::as_str),
            Some("user:and is staging behind?")
        );
        assert_eq!(finals(&log), strings(&["Both are current."]));
        assert_eq!(log.rehydrate(), ctx);
    }
}
