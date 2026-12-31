//! Unit tests of the engine module's private helpers.

use super::*;

mod search_spec_tests {
    use super::*;

    #[test]
    fn the_always_on_search_description_is_task_scoped_and_small() {
        let spec = search_spec();
        assert!(
            spec.description
                .contains("operation needed for the person's task"),
            "{}",
            spec.description
        );
        assert!(
            spec.description
                .contains("Reuse a tool whose description and schema are already available"),
            "{}",
            spec.description
        );
        assert!(
            !spec.description.contains("CC6"),
            "no catalog content in the always-on text"
        );
        // Sent on every step: keep the whole description small.
        assert!(spec.description.len() / 4 <= 70, "{}", spec.description);
    }
}

mod lead_in_tests {
    use super::super::progress::lead_in_update;

    #[test]
    fn a_statement_of_intent_is_kept_as_one_closed_sentence() {
        for (text, line) in [
            (
                "Checking who still has admin access in Okta.",
                "Checking who still has admin access in Okta.",
            ),
            (
                "I'll check your AWS findings, then the open exceptions. After that, the owners.",
                "I'll check your AWS findings, then the open exceptions.",
            ),
            (
                "Let me pull the access review",
                "Let me pull the access review.",
            ),
            (
                "First, I’ll compare those accounts with your access review.",
                "First, I’ll compare those accounts with your access review.",
            ),
            (
                "I'm going to look at the device list...",
                "I'm going to look at the device list.",
            ),
            (
                "Now reading the vendor's security report.",
                "Now reading the vendor's security report.",
            ),
            (
                "\n\n  Checking the access review.\nAdmins lack MFA.",
                "Checking the access review.",
            ),
        ] {
            assert_eq!(lead_in_update(text).as_deref(), Some(line), "{text}");
        }
    }

    #[test]
    fn a_line_that_is_not_a_statement_of_intent_is_dropped() {
        for text in [
            "",
            "   \n",
            "Nothing is failing in Okta.",
            "According to Okta, the admins lack MFA.",
            "Missing MFA on the Okta admins.",
            "I'll note that the admins lack MFA.",
            "I checked Okta and the admins lack MFA.",
            "The admins lack MFA.",
            "Checking Okta, so far every admin has MFA.",
            "Checking `okta_admins`.",
            "Checking Okta (admins).",
            "Checking Okta: admins lack MFA.",
            "Checking Okta!",
        ] {
            assert_eq!(lead_in_update(text), None, "{text}");
        }
    }
}

mod argument_schema_cache_tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn argument_schema_compiles_once_per_document() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": { "q": { "type": "string" } },
            "required": ["q"]
        });
        let first = compiled_validator(&schema).expect("schema");
        let second = compiled_validator(&schema).expect("same schema");
        assert!(Arc::ptr_eq(&first, &second));
        assert!(
            first
                .iter_errors(&serde_json::json!({"q": "one"}))
                .next()
                .is_none()
        );
        assert!(
            first
                .iter_errors(&serde_json::json!({"q": "two"}))
                .next()
                .is_none()
        );
        assert!(first.iter_errors(&serde_json::json!({})).next().is_some());
        let other = compiled_validator(&serde_json::json!({"type": "object"})).expect("object");
        assert!(!Arc::ptr_eq(&first, &other));

        let invalid = serde_json::json!({"type": 1});
        let key: [u8; 32] = Sha256::digest(serde_json::to_vec(&invalid).unwrap()).into();
        assert!(compiled_validator(&invalid).is_err());
        assert!(
            !argument_schema_cache()
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(&key)
        );
    }
}

mod tool_continuation {
    use crate::test_support::{
        FakeEffects, FakeLog, FakeModel, FakeSummarizer, FakeTools, alice, approval, call, call_id,
        output_for, strings, text, write_tool,
    };
    use crate::{
        Budget, CancellationToken, Context, Cursor, Engine, Event, Exit, Fenced, Lexicon, Log,
        Message, Model, ModelChunk, ModelError, Threshold, ToolSpec,
    };
    use futures_util::Stream;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct PagedLog {
        log: FakeLog,
        reads_after_tool: Arc<AtomicUsize>,
    }

    impl Log for PagedLog {
        async fn append(&self, events: &[Event]) -> Result<Vec<Cursor>, Fenced> {
            self.log.append(events).await
        }

        async fn append_text(&self, text: String) -> Result<(), Fenced> {
            self.log.append_text(text).await
        }

        async fn control_since(&self, after: Cursor) -> Result<Vec<(Cursor, Event)>, Fenced> {
            if matches!(self.log.events().last(), Some(Event::ToolFinished { .. })) {
                self.reads_after_tool.fetch_add(1, Ordering::Relaxed);
            }
            let mut page = self.log.control_since(after).await?;
            page.truncate(1);
            Ok(page)
        }
    }

    struct Fits {
        model: FakeModel,
        stop: Option<FakeLog>,
    }

    impl Model for Fits {
        async fn needs_compaction(&self, ctx: &Context, _: &[&ToolSpec]) -> Option<bool> {
            if let Some(log) = &self.stop
                && matches!(
                    ctx.history().last().map(|e| &e.message),
                    Some(Message::Tool { .. })
                )
            {
                log.host_append(Event::Steer {
                    principal: alice(),
                    text: "Wait".into(),
                });
                log.host_append(Event::Interrupt {
                    principal: alice(),
                    turn: None,
                });
            }
            Some(false)
        }

        fn stream<'a>(
            &'a self,
            ctx: &'a Context,
            tools: &'a [&'a ToolSpec],
        ) -> impl Stream<Item = Result<ModelChunk, ModelError>> + Send + 'a {
            self.model.stream(ctx, tools)
        }
    }

    #[tokio::test]
    async fn fitting_request_polls_once_after_sizing_but_keeps_the_next_control_page() {
        for stop in [false, true] {
            let log = FakeLog::default();
            let mut ctx = log.start_turn("t", "Update the record");
            let reads = Arc::new(AtomicUsize::new(0));
            let model = FakeModel::new(vec![
                vec![call("update", serde_json::json!({"key": "a"}))],
                vec![text("Updated")],
            ]);
            let tools = FakeTools::new(vec![write_tool("update")]).verdict("update", approval("a"));
            let effects = FakeEffects::default();
            let engine = Engine::new(
                PagedLog {
                    log: log.clone(),
                    reads_after_tool: reads.clone(),
                },
                Fits {
                    model: model.clone(),
                    stop: stop.then(|| log.clone()),
                },
                tools.clone(),
                effects.clone(),
                Lexicon::default(),
                Budget::default(),
            )
            .with_compactor(Threshold::for_model_budget(48 * 1024, FakeSummarizer));

            let exit = engine
                .run(&mut ctx, &CancellationToken::new())
                .await
                .unwrap();
            let id = call_id("t", 1, 0);
            assert_eq!(tools.run_ids(), ["t-1-0"]);
            assert!(log.shapes_after(3).starts_with(&strings(&[
                "auto_approved:t-1-0",
                "started:t-1-0",
                "finished:t-1-0:ok",
            ])));
            assert_eq!(effects.recorded(&id), Some(Some(output_for(&id))));
            assert_eq!(ctx, log.rehydrate());
            if stop {
                assert_eq!(exit, Exit::Interrupted);
                assert_eq!(model.calls(), 1);
            } else {
                assert_eq!(exit, Exit::Done);
                assert_eq!(
                    reads.load(Ordering::Relaxed),
                    2,
                    "one poll before sizing and one after"
                );
                assert_eq!(model.calls(), 2);
                assert!(
                    matches!(model.seen()[1].last(), Some(Message::Tool { call, output, .. })
                    if call == &id && output == &output_for(&id).output)
                );
            }
        }
    }
}
