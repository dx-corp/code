//! `act`: a change is previewed, then submitted with the preview's digest.

use super::*;

// Dex makes changes itself: a tools.call naming a change runs it directly,
// under the change's own policy, with no preview required. `act` stays
// available for when Dex chooses to preview: a preview runs nothing and
// returns the plan and its digest, and a submit with that digest, after that
// preview, is the operation itself. A submit with another digest or before
// the preview, and an act on a read, are refused with what to do instead.
// `act` is declared after tools.call.
#[tokio::test]
async fn a_change_runs_directly_through_call_and_act_previews_stay_optional() {
    let args = json!({"key": "acme"});
    let direct = json!({"key": "acme-direct"});
    let digest = dex_loop::plan_digest(&ToolName::new("crm.update"), &args);
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![
            call(
                "act",
                json!({"op": "crm_update", "args": args, "phase": "preview"}),
            ),
            // Dex makes the change itself: this runs directly.
            call(
                "tools.call",
                json!({"name": "crm_update", "arguments": direct}),
            ),
            call(
                "act",
                json!({"op": "crm_lookup", "args": args, "phase": "preview"}),
            ),
            // The right digest before any preview of it: refused.
            call(
                "act",
                json!({"op": "crm_update", "args": args, "phase": "submit", "plan_digest": digest}),
            ),
        ],
        vec![
            call(
                "act",
                json!({"op": "crm_update", "args": args, "phase": "submit", "plan_digest": digest}),
            ),
            call(
                "act",
                json!({"op": "crm_update", "args": {"key": "other"}, "phase": "submit", "plan_digest": digest}),
            ),
        ],
        vec![text("updated")],
    ]);
    let tools = FakeTools::new(vec![write_tool("crm.update"), read_tool("crm.lookup")]).with_act();
    let engine = engine(&log, &model, &tools, budget());
    let mut ctx = log.start_turn("t1", "update acme");
    assert_eq!(
        engine.run(&mut ctx, &CancellationToken::new()).await,
        Ok(Exit::Done)
    );
    assert_eq!(tools.run_ids(), strings(&["t1-1-1", "t1-2-0"]));
    assert_eq!(tools.run_of(&CallId::new("t1-1-1")).args, direct);
    assert_eq!(tools.run_of(&CallId::new("t1-2-0")).args, args);
    let steps: Vec<Vec<ProposedCall>> = ctx
        .history()
        .iter()
        .filter_map(|entry| match &entry.message {
            dex_loop::Message::Assistant { calls, .. } if !calls.is_empty() => Some(calls.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(steps[0][0].tool, ToolName::new("act"));
    assert_eq!(steps[1][0].tool, ToolName::new("crm.update"));
    assert_eq!(steps[1][1].tool, ToolName::new("act"));
    let first = view(&model.seen()[1]).join("\n");
    assert!(first.contains("nothing has run"), "{first}");
    assert!(first.contains(&digest), "{first}");
    assert!(
        !first.contains("crm_update changes something; call act"),
        "{first}"
    );
    assert!(first.contains("crm_lookup is a read"), "{first}");
    assert!(
        first.contains("no preview in this conversation has this plan_digest"),
        "{first}"
    );
    let second = view(&model.seen()[2]).join("\n");
    assert!(
        second.contains("no preview in this conversation has this plan_digest"),
        "{second}"
    );
    assert_eq!(
        model.offered()[0],
        [
            "tools.search",
            "codemode",
            "tools.call",
            "act",
            "crm.update",
            "crm.lookup"
        ]
        .map(String::from)
    );
    assert_eq!(log.rehydrate(), ctx);
}

// A change Dex found through search (not one of its declared tools) runs
// directly through tools.call too, with `act` on: the preview is optional,
// never a gate, and the call is recorded as the change itself under its own
// policy. Nothing tells the model to preview it first.
#[tokio::test]
async fn a_change_found_through_search_runs_directly_with_act_on() {
    let args = json!({"key": "acme"});
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![call("tools.search", json!({"query": "crm"}))],
        vec![call(
            "tools.call",
            json!({"name": "crm_update", "arguments": args}),
        )],
        vec![text("updated")],
    ]);
    let found = dex_loop::ToolSpec {
        core: false,
        ..write_tool("crm.update")
    };
    let tools = FakeTools::new(vec![found])
        .with_act()
        .search_result("crm", &["crm.update"]);
    let engine = engine(&log, &model, &tools, budget());
    let mut ctx = log.start_turn("t1", "update acme");
    assert_eq!(
        engine.run(&mut ctx, &CancellationToken::new()).await,
        Ok(Exit::Done)
    );
    assert!(!model.offered()[0].contains(&"crm.update".to_owned()));
    assert_eq!(tools.run_ids(), strings(&["t1-2-0"]));
    assert_eq!(tools.run_of(&CallId::new("t1-2-0")).args, args);
    let steps: Vec<Vec<ProposedCall>> = ctx
        .history()
        .iter()
        .filter_map(|entry| match &entry.message {
            dex_loop::Message::Assistant { calls, .. } if !calls.is_empty() => Some(calls.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(steps[1][0].tool, ToolName::new("crm.update"));
    let found_hint = view(&model.seen()[1]).join("\n");
    assert!(!found_hint.contains("preview it with"), "{found_hint}");
    let after = view(&model.seen()[2]).join("\n");
    assert!(!after.contains("call act"), "{after}");
    assert!(!after.contains("not executed"), "{after}");
    assert_eq!(log.rehydrate(), ctx);
}

// A submit with no plan_digest is the change itself, as a direct call is:
// the preview is optional, never a gate. Production 2026-12-15: the synthetic
// gate's `act` submits without a digest were refused act_no_preview, and the
// turn spent two more steps to preview and run the same change.
#[tokio::test]
async fn an_act_submit_without_a_digest_runs_the_change_with_no_preview() {
    let args = json!({"key": "acme"});
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![call(
            "act",
            json!({"op": "crm_update", "args": args, "phase": "submit"}),
        )],
        vec![text("updated")],
    ]);
    let tools = FakeTools::new(vec![write_tool("crm.update")]).with_act();
    let engine = engine(&log, &model, &tools, budget());
    let mut ctx = log.start_turn("t1", "update acme");
    assert_eq!(
        engine.run(&mut ctx, &CancellationToken::new()).await,
        Ok(Exit::Done)
    );
    assert_eq!(tools.run_ids(), strings(&["t1-1-0"]));
    assert_eq!(tools.run_of(&CallId::new("t1-1-0")).args, args);
    let steps: Vec<Vec<ProposedCall>> = ctx
        .history()
        .iter()
        .filter_map(|entry| match &entry.message {
            dex_loop::Message::Assistant { calls, .. } if !calls.is_empty() => Some(calls.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(steps[0][0].tool, ToolName::new("crm.update"));
    let after = view(&model.seen()[1]).join("\n");
    assert!(!after.contains("not executed"), "{after}");
    assert_eq!(log.rehydrate(), ctx);
}

// Without the host opting in, nothing changes: no `act` is declared and a
// tools.call to a change runs as before.
#[tokio::test]
async fn without_act_the_declared_tools_and_tools_call_are_unchanged() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![call(
            "tools.call",
            json!({"name": "crm_update", "arguments": {"key": "acme"}}),
        )],
        vec![text("done")],
    ]);
    let tools = FakeTools::new(vec![write_tool("crm.update")]);
    let engine = engine(&log, &model, &tools, budget());
    let mut ctx = log.start_turn("t1", "update acme");
    assert_eq!(
        engine.run(&mut ctx, &CancellationToken::new()).await,
        Ok(Exit::Done)
    );
    assert_eq!(tools.run_ids(), strings(&["t1-1-0"]));
    assert!(!model.offered()[0].contains(&"act".to_owned()));
}

// An act operation is not declared, yet `act` reaches it from the first step
// with no search. A preview whose args do not fit returns the operation's
// description and input schema; a preview that fits returns only the plan.
// The submit runs as the operation. A change that is neither an act
// operation nor found stays unknown.
#[tokio::test]
async fn an_act_operation_is_reached_without_a_search_and_a_misfit_preview_describes_it() {
    let args = json!({"key": "acme"});
    let digest = dex_loop::plan_digest(&ToolName::new("crm.update"), &args);
    let preview = |args: serde_json::Value| {
        call(
            "act",
            json!({"op": "crm_update", "args": args, "phase": "preview"}),
        )
    };
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![
            preview(json!({"nope": 1})),
            call(
                "act",
                json!({"op": "crm_delete", "args": args, "phase": "preview"}),
            ),
        ],
        vec![preview(args.clone())],
        vec![call(
            "act",
            json!({"op": "crm_update", "args": args, "phase": "submit", "plan_digest": digest}),
        )],
        vec![preview(json!({"key": "other"}))],
        vec![text("updated")],
    ]);
    let update = dex_loop::ToolSpec {
        core: false,
        description: "Update one CRM record by key.".into(),
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["key"],
            "properties": {"key": {"type": "string"}},
        }),
        ..write_tool("crm.update")
    };
    let delete = dex_loop::ToolSpec {
        core: false,
        ..write_tool("crm.delete")
    };
    let tools = FakeTools::new(vec![update, delete])
        .with_act()
        .with_act_operations(&[("crm.update", "update a CRM record: {key}.")]);
    let engine = engine(&log, &model, &tools, budget());
    let mut ctx = log.start_turn("t1", "update acme");
    assert_eq!(
        engine.run(&mut ctx, &CancellationToken::new()).await,
        Ok(Exit::Done)
    );
    assert_eq!(
        model.offered()[0],
        ["tools.search", "codemode", "tools.call", "act"].map(String::from)
    );
    assert_eq!(tools.run_ids(), strings(&["t1-3-0"]));
    assert_eq!(tools.run_of(&CallId::new("t1-3-0")).args, args);
    let last = |step: usize| {
        view(&model.seen()[step])
            .last()
            .cloned()
            .unwrap_or_default()
    };
    let first = view(&model.seen()[1]).join("\n");
    assert!(
        first.contains("crm_update: Update one CRM record by key. Input schema:"),
        "{first}"
    );
    assert!(first.contains("additionalProperties"), "{first}");
    assert!(first.contains("unknown tool: crm_delete"), "{first}");
    for step in [2, 4] {
        let plan = last(step);
        assert!(plan.contains("nothing has run"), "{plan}");
        assert!(!plan.contains("Update one CRM record"), "{plan}");
    }
    assert_eq!(log.rehydrate(), ctx);
}

// Production, 7 days to 2026-12-10: no `act` submit ran; about half carried
// the preview's digest inside `args`, which the operation's own schema
// (`additionalProperties: false`) refused. That digest is the submit's: it
// is read from there, and the operation runs with its previewed args.
#[tokio::test]
async fn a_submit_with_its_digest_inside_args_runs_the_previewed_change() {
    let args = json!({"key": "acme"});
    let digest = dex_loop::plan_digest(&ToolName::new("crm.update"), &args);
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![call(
            "act",
            json!({"op": "crm_update", "args": args, "phase": "preview"}),
        )],
        vec![call(
            "act",
            json!({"op": "crm_update", "args": {"key": "acme", "plan_digest": digest}, "phase": "submit"}),
        )],
        vec![text("updated")],
    ]);
    let update = dex_loop::ToolSpec {
        core: false,
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["key"],
            "properties": {"key": {"type": "string"}},
        }),
        ..write_tool("crm.update")
    };
    let tools = FakeTools::new(vec![update])
        .with_act()
        .with_act_operations(&[("crm.update", "update a CRM record: {key}.")]);
    let engine = engine(&log, &model, &tools, budget());
    let mut ctx = log.start_turn("t1", "update acme");
    assert_eq!(
        engine.run(&mut ctx, &CancellationToken::new()).await,
        Ok(Exit::Done)
    );
    assert_eq!(tools.run_ids(), strings(&["t1-2-0"]));
    assert_eq!(tools.run_of(&CallId::new("t1-2-0")).args, args);
    assert_eq!(log.rehydrate(), ctx);
}
