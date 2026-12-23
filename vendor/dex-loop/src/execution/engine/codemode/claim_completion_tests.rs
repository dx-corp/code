//! Drive the real VM and claim/dispatch boundary with explicit ordering.
use crate::test_support as support;

use super::*;
use crate::{
    CallId, Cursor, ExecutorKind, GovernanceClass, Lexicon, ToolName, ToolSpec, ToolWrapper,
    WrapperRoute,
};
use std::sync::Arc;
use support::*;
use tokio::sync::Notify;

fn owner_read_spec(name: &str, schema: serde_json::Value) -> ToolSpec {
    ToolSpec {
        name: ToolName::new(name),
        label: name.into(),
        description: String::new(),
        schema,
        read_only: true,
        core: true,
        governance: GovernanceClass::Plain,
        executor: ExecutorKind::InProcess,
    }
}

fn read_wrapper(include_page_reads: bool) -> ToolWrapper {
    let mut properties =
        serde_json::Map::from_iter([("ref".into(), serde_json::json!({"type":"string"}))]);
    let mut routes = vec![WrapperRoute {
        field: "ref".into(),
        value: None,
        tool: ToolName::new("dex.read"),
    }];
    if include_page_reads {
        properties.insert("read".into(), serde_json::json!({"type":"string"}));
        routes.push(WrapperRoute {
            field: "read".into(),
            value: None,
            tool: ToolName::new("dex.workspace_read"),
        });
    }
    ToolWrapper {
        spec: ToolSpec {
            name: ToolName::new("read"),
            label: "Reading".into(),
            description: if include_page_reads {
                "Read refs and workspace pages, including catalog".into()
            } else {
                "Read a returned ref".into()
            },
            schema: serde_json::json!({
                "type":"object", "properties":properties, "additionalProperties":false
            }),
            read_only: true,
            core: true,
            governance: GovernanceClass::Plain,
            executor: ExecutorKind::InProcess,
        },
        routes,
    }
}

fn search_wrapper() -> ToolWrapper {
    ToolWrapper {
        spec: ToolSpec {
            name: ToolName::new("search"),
            label: "Searching".into(),
            description: "Find tools by query".into(),
            schema: serde_json::json!({
                "type":"object",
                "properties":{"query":{"type":"string"}},
                "required":["query"],
                "additionalProperties":false
            }),
            read_only: true,
            core: true,
            governance: GovernanceClass::Plain,
            executor: ExecutorKind::InProcess,
        },
        routes: vec![WrapperRoute {
            field: "query".into(),
            value: None,
            tool: ToolName::new(crate::TOOLS_SEARCH),
        }],
    }
}

fn page_read_tools() -> FakeTools {
    FakeTools::new(vec![
        owner_read_spec(
            "dex.read",
            serde_json::json!({
                "type":"object", "properties":{"ref":{"type":"string"}},
                "required":["ref"], "additionalProperties":false
            }),
        ),
        owner_read_spec(
            "dex.workspace_read",
            serde_json::json!({
                "type":"object", "properties":{"read":{"type":"string"}},
                "required":["read"], "additionalProperties":false
            }),
        ),
    ])
    .wrappers(vec![read_wrapper(true), search_wrapper()])
    .system_wrappers(vec![read_wrapper(false), search_wrapper()])
    .blocked_system_reads(&["dex.workspace_read"])
    .inline_result("dex.read", "wake ref content")
    .inline_result("dex.workspace_read", "page content")
    .search_result("workspace page", &["dex.workspace_read"])
}

#[tokio::test]
async fn system_turn_hides_direct_and_nested_page_reads_but_keeps_wake_refs_and_people() {
    let log = FakeLog::default();
    let tools = page_read_tools();
    let model = FakeModel::new(vec![
        vec![
            call("search", serde_json::json!({"query":"workspace page"})),
            call("read", serde_json::json!({"ref":"wake:control-test"})),
            call("read", serde_json::json!({"read":"ListControlTests"})),
        ],
        vec![text("done")],
    ]);
    let engine = Engine::new(
        log.clone(),
        model.clone(),
        tools.clone(),
        FakeEffects::default(),
        Lexicon::default(),
        Budget::default(),
    );
    let mut ctx = log.start_turn_as(
        crate::PrincipalId::new("system:dex-proactive"),
        "t1",
        "self-started",
    );
    assert_eq!(
        engine.run(&mut ctx, &CancellationToken::new()).await,
        Ok(Exit::Done)
    );
    let offered = &model.offered()[0];
    assert!(offered.iter().any(|name| name == "read"));
    assert!(!offered.iter().any(|name| name == "dex.workspace_read"));
    assert!(
        model
            .offered()
            .iter()
            .all(|tools| !tools.iter().any(|name| name == "dex.workspace_read"))
    );
    let evidence = ctx.tool_evidence();
    assert!(evidence.iter().any(|entry| {
        entry.call.tool.as_str() == crate::TOOLS_SEARCH
            && matches!(&entry.result.output, Output::Text(text)
                if !text.contains("dex.workspace_read"))
    }));
    assert!(evidence.iter().any(|entry| {
        entry.call.tool.as_str() == "dex.read"
            && entry.result.outcome == Outcome::Succeeded
            && entry.result.output == Output::Text("wake ref content".into())
    }));
    assert!(evidence.iter().any(|entry| {
        entry.call.tool.as_str() == "dex.workspace_read"
            && entry.result.outcome == Outcome::Failed
            && matches!(&entry.result.output, Output::Text(text)
                if text.starts_with("system turn page read refused:")
                    && text.contains("wake:control-test:declared"))
    }));

    let log = FakeLog::default();
    let tools = page_read_tools();
    let model = FakeModel::new(vec![
        vec![call(
            "codemode",
            serde_json::json!({
                "code":"const matches = await tools.search({query:'workspace page'}); text(matches); \
                         const ref = await tools.read({ref:'wake:control-test'}); text(ref); \
                         try { await tools.dex_workspace_read({read:'ListControlTests'}); } \
                         catch (error) { text(error.message); }"
            }),
        )],
        vec![text("done")],
    ]);
    let engine = Engine::new(
        log.clone(),
        model.clone(),
        tools.clone(),
        FakeEffects::default(),
        Lexicon::default(),
        Budget::default(),
    );
    let mut ctx = log.start_turn_as(
        crate::PrincipalId::new("system:dex-proactive"),
        "t2",
        "nested self-started",
    );
    assert_eq!(
        engine.run(&mut ctx, &CancellationToken::new()).await,
        Ok(Exit::Done)
    );
    assert!(tools.runs().iter().any(|run| {
        run.call.as_str().ends_with(":codemode:2")
            && run.args.get("read").and_then(serde_json::Value::as_str) == Some("ListControlTests")
    }));
    assert!(ctx.tool_evidence().iter().any(|entry| {
        entry.call.tool.as_str() == crate::TOOLS_SEARCH
            && matches!(&entry.result.output, Output::Text(text)
                if !text.contains("dex.workspace_read"))
    }));
    assert!(ctx.tool_evidence().iter().any(|entry| {
        entry.call.tool.as_str() == "dex.workspace_read"
            && entry.result.outcome == Outcome::Failed
            && matches!(&entry.result.output, Output::Text(text)
                if text.starts_with("system turn page read refused:")
                    && text.contains("wake:control-test:declared"))
    }));

    let log = FakeLog::default();
    let tools = page_read_tools();
    let model = FakeModel::new(vec![
        vec![call("read", serde_json::json!({"read":"ListControlTests"}))],
        vec![text("done")],
    ]);
    let engine = Engine::new(
        log.clone(),
        model.clone(),
        tools.clone(),
        FakeEffects::default(),
        Lexicon::default(),
        Budget::default(),
    );
    let mut ctx = log.start_turn("t3", "person asked");
    assert_eq!(
        engine.run(&mut ctx, &CancellationToken::new()).await,
        Ok(Exit::Done)
    );
    assert!(
        model.offered()[0]
            .iter()
            .any(|name| name == "dex.workspace_read")
    );
    assert!(ctx.tool_evidence().iter().any(|entry| {
        entry.call.tool.as_str() == "dex.workspace_read"
            && entry.result.outcome == Outcome::Succeeded
            && entry.result.output == Output::Text("page content".into())
    }));
}

#[derive(Clone)]
struct GatedEffectClaim {
    effects: FakeEffects,
    entered: Arc<Notify>,
    release: Arc<Notify>,
}
impl Effects for GatedEffectClaim {
    async fn claim(&self, call: &ProposedCall) -> Result<Claim, Fenced> {
        let claim = self.effects.claim(call).await?;
        if call.tool.as_str() == "update" && matches!(claim, Claim::Granted) {
            self.entered.notify_one();
            self.release.notified().await;
        }
        Ok(claim)
    }
    async fn record(&self, call: &CallId, result: &ToolResult) -> Result<(), Fenced> {
        self.effects.record(call, result).await
    }
}

#[tokio::test]
async fn script_completion_during_effect_claim_never_dispatches_the_queued_effect() {
    let log = FakeLog::default();
    let tools = FakeTools::new(vec![strict_read_tool("lookup"), write_tool("update")]);
    let effects = GatedEffectClaim {
        effects: FakeEffects::default(),
        entered: Arc::new(Notify::new()),
        release: Arc::new(Notify::new()),
    };
    let engine = Engine::new(
        log.clone(),
        FakeModel::new(vec![]),
        tools.clone(),
        effects.clone(),
        Lexicon::default(),
        Budget::default(),
    );
    let mut ctx = log.start_turn("t1", "race during effect claim");
    let code = "text(await Promise.race([tools.lookup({key:'fast'}).then(()=>'fast'),tools.update({key:'effect'})]));";
    let parent = ProposedCall::new(
        CallId::new("t1-1-0"),
        ToolName::new("codemode"),
        serde_json::json!({"code":code}),
        alice(),
    );
    engine
        .emit(
            &mut ctx,
            vec![
                Event::StepStarted {
                    step: 1,
                    control_through: Cursor(1),
                },
                Event::ModelStepCompleted {
                    interruption: None,
                    step: 1,
                    text: String::new(),
                    calls: vec![parent.clone()],
                    reasoning: None,
                    served: None,
                    timing: None,
                },
            ],
        )
        .await
        .unwrap();
    let catalog = tools
        .catalog()
        .iter()
        .map(|entry| agent_codemode::Tool {
            name: entry.name.to_string(),
            description: entry.description.clone(),
            schema: entry.schema.clone(),
            output_schema: None,
            namespace: None,
            namespace_instructions: None,
            model_operation: None,
            model_binding: None,
        })
        .collect();
    let cancel = CancellationToken::new();
    let mut session =
        agent_codemode::Session::start(code.into(), catalog, &cancel, Duration::from_secs(60));
    let script_cancel = session.cancellation_token();
    let Some(agent_codemode::Event::Calls { calls, reply }) = session.next().await else {
        panic!("expected independent read and queued mutation")
    };
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].name, "lookup");
    assert_eq!(calls[1].name, "update");
    let proposals: Vec<_> = calls
        .iter()
        .map(|call| {
            ProposedCall::new(
                CallId::new(format!("t1-1-0:codemode:{}", call.index)),
                ToolName::new(&call.name),
                call.args.clone(),
                alice(),
            )
        })
        .collect();
    engine
        .emit(
            &mut ctx,
            vec![Event::CodeModeCallsProposed {
                parent: parent.id.clone(),
                calls: proposals.clone(),
                libraries_used: Vec::new(),
            }],
        )
        .await
        .unwrap();
    let read = tools.run(ctx.thread(), &proposals[0], &script_cancel).await;
    engine
        .finish(&mut ctx, &proposals[0], read.clone())
        .await
        .unwrap();
    let resolved = tools
        .resolve_codemode_result(&ctx, &proposals[0], &read, 256 * 1024)
        .await
        .unwrap();
    let Output::Text(value) = resolved.output else {
        panic!("resolved read must be text")
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    let entry = tools.spec(&ToolName::new("update")).unwrap();
    let report = {
        let mutation = engine.codemode_mutation(
            &mut ctx,
            &proposals[1],
            entry,
            &cancel,
            &script_cancel,
            deadline,
        );
        tokio::pin!(mutation);
        tokio::select! {
            () = effects.entered.notified() => {},
            result = &mut mutation => panic!("claim settled before release: {result:?}"),
        }
        // Only now can the independent read settle and the real VM complete.
        reply
            .send(vec![(
                calls[0].index,
                Ok(serde_json::from_str(&value).unwrap()),
            )])
            .unwrap();
        let Some(agent_codemode::Event::Done(report)) = session.next().await else {
            panic!("VM must finish while claim is held")
        };
        assert!(report.error.is_none(), "{report:?}");
        assert_eq!(report.content(), "fast");
        assert!(
            script_cancel.is_cancelled(),
            "real VM completion cancels the script before claim release"
        );
        effects.release.notify_one();
        let result = mutation.as_mut().await.unwrap();
        assert_eq!(result.outcome, Outcome::Failed);
        report
    };
    engine
        .finish(&mut ctx, &parent, ToolResult::text(report.content()))
        .await
        .unwrap();
    assert_eq!(
        tools.runs().len(),
        1,
        "the queued mutation cannot run after successful VM completion"
    );
    let queued = effects
        .effects
        .recorded(&CallId::new("t1-1-0:codemode:1"))
        .flatten()
        .unwrap();
    assert_eq!(
        queued.outcome,
        Outcome::Failed,
        "granted but undispatched claim settles as known not executed"
    );
    assert!(log.events().iter().any(|event| matches!(event, Event::ToolFinished { call, outcome: Outcome::Succeeded, output: Output::Text(text), .. } if call == &parent.id && text == "fast")));
    assert!(
        !log.events().iter().any(
            |event| matches!(event, Event::ToolStarted { call, .. } if call == &proposals[1].id)
        )
    );
    assert_eq!(log.rehydrate(), ctx);
}
