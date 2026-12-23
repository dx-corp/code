use super::*;
use serde_json::json;

fn tools() -> Vec<Tool> {
    vec![Tool {
        name: "read.rows".into(),
        description: "Read rows".into(),
        schema: json!({"type":"object"}),
        ..Default::default()
    }]
}

async fn done(session: &mut Session) -> Report {
    match tokio::time::timeout(Duration::from_secs(3), session.next())
        .await
        .unwrap()
        .unwrap()
    {
        Event::Done(report) => report,
        Event::Calls { .. } => panic!("unexpected tool request"),
    }
}

#[tokio::test]
async fn large_catalog_discovers_and_calls_one_tool_without_loading_all_schemas() {
    let catalog = (0..10_000).map(|index| Tool {
        name: format!("client_capability_{index:04}"),
        description: "Large catalog capability".into(),
        schema: json!({"type":"object","description":"x".repeat(8192),"properties":{"id":{"type":"string"}},"required":["id"]}),
        ..Default::default()
    }).collect();
    let mut session = Session::start(
        "text(searchTools('client_capability_9999',{limit:1})[0].name); const page=getToolSchema('client_capability_9999'); text(JSON.parse(page.json).inputSchema.description.length); text(await tools.client_capability_9999({id:'one'}));".into(),
        catalog, &CancellationToken::new(), Duration::from_secs(10),
    );
    let (calls, reply) = match tokio::time::timeout(Duration::from_secs(15), session.next())
        .await
        .unwrap()
        .unwrap()
    {
        Event::Calls { calls, reply } => (calls, reply),
        Event::Done(report) => panic!(
            "large catalog must reach the selected tool under the unchanged VM heap limit: {report:?}"
        ),
    };
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "client_capability_9999");
    assert_eq!(calls[0].args, json!({"id":"one"}));
    reply
        .send(vec![(calls[0].index, Ok(json!("selected")))])
        .unwrap();
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(
        report.output,
        vec!["client_capability_9999", "8192", "selected"]
    );
}

#[tokio::test]
async fn hidden_invocations_are_callable_but_absent_from_discovery() {
    let catalog =
        Catalog::new(tools()).with_hidden_invocations(vec!["dex.workspace_read".to_owned()]);
    let mut session = Session::start_with_store(
        "text(ALL_TOOLS.some(tool => tool.name === 'dex.workspace_read')); \
         text(searchTools('workspace_read')); \
         text(getToolSchema('dex.workspace_read') === null); \
         text(await tools.dex_workspace_read({read:'catalog'}));"
            .into(),
        catalog,
        &CancellationToken::new(),
        Duration::from_secs(2),
        Store::new(),
        Vec::new(),
    );
    let (calls, reply) = match tokio::time::timeout(Duration::from_secs(3), session.next())
        .await
        .unwrap()
        .unwrap()
    {
        Event::Calls { calls, reply } => (calls, reply),
        Event::Done(report) => panic!("hidden invocation should reach the host: {report:?}"),
    };
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "dex.workspace_read");
    assert_eq!(calls[0].args, json!({"read":"catalog"}));
    reply
        .send(vec![(calls[0].index, Ok(json!("refused with wake refs")))])
        .unwrap();
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(report.output[0], "false");
    assert!(!report.output[1].contains("dex.workspace_read"));
    assert_eq!(report.output[2], "true");
    assert_eq!(report.output[3], "refused with wake refs");
}

#[tokio::test]
async fn lazy_catalog_metadata_preserves_values_identity_and_host_immutability() {
    let mut tool = tools().remove(0);
    tool.schema =
        json!({"type":"object","properties":{"id":{"type":"string","pattern":"original"}}});
    tool.output_schema = Some(json!({"type":"string"}));
    tool.namespace_instructions = Some("untrusted instructions".into());
    let mut session = Session::start(
        "const tool=ALL_TOOLS[0]; text(Object.keys(tool)); text(Object.isFrozen(tool)); const schema=tool.schema; text(schema===tool.schema); schema.properties.id.pattern='changed'; text(tool.schema.properties.id.pattern); text(JSON.parse(getToolSchema(tool.name).json).inputSchema.properties.id.pattern); text(tool.description); text(tool.output_schema); text('namespace_instructions' in tool);".into(),
        vec![tool], &CancellationToken::new(), Duration::from_secs(2),
    );
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(
        serde_json::from_str::<Value>(&report.output[0]).unwrap(),
        json!([
            "name",
            "description",
            "schema",
            "output_schema",
            "namespace",
            "model_operation",
            "model_binding",
            "identifier"
        ])
    );
    assert_eq!(
        report.output[1..],
        [
            "true",
            "true",
            "changed",
            "original",
            "Read rows",
            r#"{"type":"string"}"#,
            "false"
        ]
    );
}

#[test]
fn exact_schema_pages_reject_invalid_offsets_and_identify_schema_changes() {
    let mut tools = tools();
    tools[0].schema = json!({"description":"é"});
    let page = discovery::schema_page(&tools, "read.rows", &json!({})).unwrap();
    let encoded = page["json"].as_str().unwrap();
    let unicode_offset = encoded.find('é').unwrap();
    for options in [
        json!({"offsetBytes":unicode_offset + 1}),
        json!({"maxBytes":0}),
        json!({"maxBytes":16385}),
        json!({"offsetBytes":999}),
        json!({"offsetBytes":-1}),
        json!({"offsetBytes":unicode_offset,"maxBytes":1}),
    ] {
        assert!(
            discovery::schema_page(&tools, "read.rows", &options).is_err(),
            "{options}"
        );
    }
    tools[0].schema["required"] = json!(["id"]);
    let changed = discovery::schema_page(&tools, "read.rows", &json!({})).unwrap();
    assert_ne!(page["revision"], changed["revision"]);
}

#[tokio::test]
async fn exact_schema_discovery_preserves_constraints_and_pages_large_unicode_schemas() {
    let mut tool = tools().remove(0);
    tool.schema = json!({"type":"object","properties":{"id":{"type":"string","pattern":"^[a-z]+$","description":"é".repeat(20_000)}},"required":["id"],"additionalProperties":false});
    tool.output_schema = Some(json!({"type":"array","items":{"type":"integer"}}));
    let mut session = Session::start(
        "let offset = 0, json = '', revision; do { const page = getToolSchema('read.rows', {offsetBytes:offset,maxBytes:4096}); if (revision && revision !== page.revision) throw Error('changed'); revision = page.revision; json += page.json; offset = page.nextOffsetBytes; if (page.complete) break; } while (true); const value = JSON.parse(json); text({pattern:value.inputSchema.properties.id.pattern, required:value.inputSchema.required, additional:value.inputSchema.additionalProperties, characters:value.inputSchema.properties.id.description.length, output:value.outputSchema, revision}); text(getToolSchema('not_admitted'));".into(),
        vec![tool],
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    let result: Value = serde_json::from_str(&report.output[0]).unwrap();
    assert_eq!(result["pattern"], "^[a-z]+$");
    assert_eq!(result["required"], json!(["id"]));
    assert_eq!(result["additional"], false);
    assert_eq!(result["characters"], 20_000);
    assert_eq!(
        result["output"],
        json!({"type":"array","items":{"type":"integer"}})
    );
    assert!(result["revision"].as_str().unwrap().starts_with("sha256:"));
    assert_eq!(report.output[1], "null");
}

#[tokio::test]
async fn composes_parallel_and_dependent_calls_without_emitting_raw_results() {
    let mut session = Session::start(
        r#"
        const results = await Promise.all([tools.read_rows({page:1}), tools.read_rows({page:2})]);
        const selected = results.flat().filter(row => row.keep).map(row => row.id);
        const next = await tools.read_rows({ids:selected});
        text({count:next.length});
        return selected;
    "#
        .into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let Event::Calls { calls, reply } = session.next().await.unwrap() else {
        panic!("expected parallel wave")
    };
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].args, json!({"page":1}));
    assert_eq!(calls[1].args, json!({"page":2}));
    reply
        .send(vec![
            (
                0,
                Ok(json!([{"keep":true,"id":"a","raw":"not in model context"}])),
            ),
            (1, Ok(json!([{"keep":false,"id":"b"}]))),
        ])
        .unwrap();
    let Event::Calls { calls, reply } = session.next().await.unwrap() else {
        panic!("expected dependent wave")
    };
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].args, json!({"ids":["a"]}));
    reply.send(vec![(2, Ok(json!([1, 2, 3])))]).unwrap();
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(report.output, vec![r#"{"count":3}"#, r#"["a"]"#]);
    assert!(!report.content().contains("not in model context"));
}

/// Production 2026-12-10 (thread 8eb9b82661f14df5): three reads succeeded
/// and the script returned them whole; the run failed on the 64 KiB output
/// limit and the model lost all three results.
#[tokio::test]
async fn an_oversized_returned_value_is_projected_instead_of_failing_the_run() {
    let mut session = Session::start(
        "text('summary'); const [a, b] = await Promise.all([tools.read_rows({page:1}), tools.read_rows({page:2})]); return {a, b};".into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let Event::Calls { calls, reply } = session.next().await.unwrap() else {
        panic!("expected wave")
    };
    let rows: Vec<Value> = (0..2000)
        .map(|id| json!({"id": id, "detail": "x".repeat(100)}))
        .collect();
    reply
        .send(vec![
            (calls[0].index, Ok(json!({"results": rows.clone()}))),
            (calls[1].index, Ok(json!({"results": rows}))),
        ])
        .unwrap();
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(report.output[0], "summary");
    let content = report.content();
    assert!(content.len() <= 65_536, "{}", content.len());
    let projected = &report.output[1];
    assert!(projected.starts_with("[Returned value is "), "{projected}");
    assert!(projected.contains("more items omitted"), "{projected}");
    let value: Value = serde_json::from_str(projected.split_once('\n').unwrap().1).unwrap();
    assert_eq!(value["a"]["results"][0]["id"], 0);
    assert_eq!(value["b"]["results"][0]["id"], 0);
}

#[tokio::test]
async fn rejected_calls_can_be_settled_without_hiding_other_results() {
    let mut session = Session::start(
        "return await Promise.allSettled([tools.read_rows({}), tools.read_rows({})]);".into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let Event::Calls { calls, reply } = session.next().await.unwrap() else {
        panic!("expected wave")
    };
    assert_eq!(calls.len(), 2);
    reply
        .send(vec![(0, Err("denied".into())), (1, Ok(json!({"count":3})))])
        .unwrap();
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    let output: Value = serde_json::from_str(&report.output[0]).unwrap();
    assert_eq!(output[0]["status"], "rejected");
    assert_eq!(output[1]["value"]["count"], 3);
}

#[tokio::test]
async fn failure_preserves_partial_output_and_error_message() {
    let mut session = Session::start(
        "text('before'); await tools.read_rows({}); text('after');".into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let Event::Calls { reply, .. } = session.next().await.unwrap() else {
        panic!("expected call")
    };
    reply
        .send(vec![(0, Err("blocked by policy".into()))])
        .unwrap();
    let report = done(&mut session).await;
    assert_eq!(report.output, vec!["before"]);
    assert!(report.error.unwrap().contains("blocked by policy"));
}

#[tokio::test]
async fn sandbox_has_no_host_io_or_private_bridge() {
    let mut session = Session::start("return [typeof process, typeof require, typeof fetch, typeof setTimeout, typeof __host_call, typeof __host_text];".into(), tools(), &CancellationToken::new(), Duration::from_secs(2));
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(
        serde_json::from_str::<Value>(&report.output[0]).unwrap(),
        json!([
            "undefined",
            "undefined",
            "undefined",
            "undefined",
            "undefined",
            "undefined"
        ])
    );
}

#[tokio::test]
async fn rejected_microtask_preserves_partial_output_and_its_error() {
    let mut session = Session::start(
        "text('before'); await Promise.resolve().then(() => { throw new Error('microtask failure'); }); text('after');".into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let report = done(&mut session).await;
    assert_eq!(report.output, vec!["before"]);
    assert!(report.error.unwrap().contains("microtask failure"));
}

#[tokio::test]
async fn script_deadline_interrupts_synchronous_and_microtask_loops() {
    for code in ["while(true) {}", "while(true) await null;"] {
        let mut session = Session::start(
            code.into(),
            tools(),
            &CancellationToken::new(),
            Duration::from_millis(30),
        );
        assert!(done(&mut session).await.error.is_some());
    }
}

#[tokio::test]
async fn cancellation_interrupts_spinning_script() {
    let cancel = CancellationToken::new();
    let mut session = Session::start(
        "while(true) {}".into(),
        tools(),
        &cancel,
        Duration::from_secs(2),
    );
    cancel.cancel();
    assert!(done(&mut session).await.error.is_some());
}

#[tokio::test]
async fn unresolved_promises_fail_without_waiting_for_deadline() {
    let mut session = Session::start(
        "await new Promise(() => {});".into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(60),
    );
    assert!(
        done(&mut session)
            .await
            .error
            .unwrap()
            .contains("no pending tool call")
    );
}

#[tokio::test]
async fn output_limit_cannot_be_caught_and_suppressed() {
    let mut session = Session::start(
        "try { text('x'.repeat(65537)); } catch (_) {} return 'pretend success';".into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let report = done(&mut session).await;
    assert!(report.error.unwrap().contains("64 KiB"));
}

#[tokio::test]
async fn call_limit_stops_an_unbounded_host_wave() {
    let mut session = Session::start(
        "await Promise.all(Array.from({length:65}, () => tools.read_rows({})));".into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let report = done(&mut session).await;
    assert!(report.error.is_some());
}

#[tokio::test]
async fn unawaited_calls_are_discarded_at_script_end() {
    let mut session = Session::start(
        "tools.read_rows({}); return 'finished';".into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(report.output, vec!["finished"]);
}

/// Production 2026-11-21: a conversation offered both
/// `google.drive.files.get` and `google_drive.files.get`. Their shared alias
/// threw before the script ran, so every script in the conversation failed,
/// including ones that never named either tool. Now only the shared alias
/// fails, naming both exact names; each tool stays callable by its own name.
#[tokio::test]
async fn a_shared_alias_fails_only_where_it_is_used() {
    let mut catalog = tools();
    for name in ["google.drive.files.get", "google_drive.files.get"] {
        catalog.push(Tool {
            name: name.into(),
            description: String::new(),
            schema: json!({}),
            ..Default::default()
        });
    }
    let mut session = Session::start(
        "text(typeof tools.read_rows); try { tools.google_drive_files_get; } catch (error) { text(error.message); } text(typeof tools['google.drive.files.get']); text(typeof tools['google_drive.files.get']); text(ALL_TOOLS.map(tool => tool.identifier).join(',')); try { await tools.call({name: 'google_drive_files_get', arguments: {}}); } catch (error) { text(error.message); }".into(),
        catalog,
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(report.output[0], "function");
    assert_eq!(
        report.output[1],
        r#"ambiguous tool identifier: google_drive_files_get names more than one tool; call tools["google.drive.files.get"] or tools["google_drive.files.get"]"#
    );
    assert_eq!(report.output[2..4], ["function", "function"]);
    assert_eq!(
        report.output[4],
        "read_rows,google.drive.files.get,google_drive.files.get"
    );
    assert!(
        report.output[5].starts_with("tools.call: no admitted tool named"),
        "{}",
        report.output[5]
    );
}

/// An exact name owns its key: `read_rows` is the tool named `read_rows`,
/// and `read.rows` keeps only its exact name.
#[tokio::test]
async fn an_exact_name_owns_its_key_over_another_tool_s_alias() {
    let mut catalog = tools();
    catalog.push(Tool {
        name: "read_rows".into(),
        description: String::new(),
        schema: json!({}),
        ..Default::default()
    });
    let mut session = Session::start(
        "text(typeof tools.read_rows); text(typeof tools['read.rows']); text(ALL_TOOLS.map(tool => tool.identifier).join(','));".into(),
        catalog,
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(
        report.output,
        ["function", "function", "read.rows,read_rows"]
    );
}

#[tokio::test]
async fn memory_exhaustion_fails_inside_vm() {
    let mut session = Session::start(
        "const xs=[]; for (;;) xs.push(new Uint8Array(1024*1024));".into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    assert!(done(&mut session).await.error.is_some());
}

#[tokio::test]
async fn discovers_only_admitted_tools_with_typed_declarations() {
    let mut session = Session::start(
        "const matches = await searchTools('read rows'); text(matches); text(await describeTool('read_rows')); text(await describeTool('unadmitted'));".into(),
        tools(), &CancellationToken::new(), Duration::from_secs(2),
    );
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert!(report.output[0].contains("read_rows"));
    assert!(report.output[1].contains("Promise<unknown>"));
    assert_eq!(report.output[2], "undefined");
    // The unknown name is reported once; the search that matched is not.
    assert_eq!(report.discovery_misses.len(), 1);
    assert!(report.content().ends_with(
        "describeTool(\"unadmitted\") found nothing. It inspects only the tools admitted to this script, not every tool the host can reach."
    ));
}

#[tokio::test]
async fn a_script_that_selects_nothing_says_so_instead_of_returning_an_empty_result() {
    for code in ["const unused = 1 + 1;", "text('');", "store('k', 1);"] {
        let mut session = Session::start(
            code.into(),
            tools(),
            &CancellationToken::new(),
            Duration::from_secs(2),
        );
        let report = done(&mut session).await;
        assert_eq!(report.error, None, "{code}");
        assert_eq!(report.content(), NO_OUTPUT, "{code}");
    }
    // Selected output and failures are unchanged.
    let mut session = Session::start(
        "return 0;".into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    assert_eq!(done(&mut session).await.content(), "0");
    let mut session = Session::start(
        "throw new Error('stop');".into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let content = done(&mut session).await.content();
    assert!(content.starts_with("Script failed:"), "{content}");
    assert!(!content.contains(NO_OUTPUT));
}

#[tokio::test]
async fn a_search_that_matches_nothing_says_it_covered_only_the_admitted_catalog() {
    // Printed or not, repeated or not: one bounded note per distinct miss.
    let long = "z".repeat(4096);
    let code = format!(
        "text(searchTools('investor crm')); searchTools('investor crm'); searchTools('{long}'); for (let i = 0; i < 8; i++) searchTools('other ' + i);"
    );
    let mut session = Session::start(
        code,
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(report.output, ["[]"]);
    assert_eq!(report.discovery_misses.len(), 4);
    assert!(report.discovery_misses.iter().all(|miss| miss.len() < 256));
    assert!(report.content().starts_with(
        "[]\nsearchTools(\"investor crm\") found nothing. It inspects only the tools admitted to this script, not every tool the host can reach.\n"
    ));

    // A search that selects nothing else still returns the note, after the
    // no-output notice.
    let mut session = Session::start(
        "searchTools('investor crm');".into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let content = done(&mut session).await.content();
    assert!(content.starts_with(NO_OUTPUT), "{content}");
    assert!(content.contains("searchTools(\"investor crm\") found nothing."));

    // The note never pushes selected output past the output limit.
    let mut session = Session::start(
        "text('x'.repeat(65536)); searchTools('investor crm');".into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(report.content().len(), 65_536);
}

#[tokio::test]
async fn stores_copied_values_without_emitting_them() {
    let mut session = Session::start(
        "store('cursor', {page:2}); const copy=load('cursor'); copy.page=9; text(load('cursor'));"
            .into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(report.output, vec![r#"{"page":2}"#]);
}

#[tokio::test]
async fn emits_an_image_without_printing_its_base64() {
    let mut session = Session::start(
        "image({type:'image',mimeType:'image/png',data:'iVBORw0KGgo='}); text('selected image');"
            .into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(report.output, vec!["selected image"]);
    assert!(!report.content().contains("iVBOR"));
}

#[tokio::test]
async fn script_failures_keep_exact_source_line_numbers() {
    let mut session = Session::start(
        "text('started');\nawait Promise.resolve();\nthrow new Error('recover this');".into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let report = done(&mut session).await;
    assert!(report.error.unwrap().contains("codemode.js:3"));
}

#[tokio::test]
async fn failed_scripts_never_publish_store_writes() {
    let mut initial = Store::new();
    initial.insert("cursor".into(), json!(2));
    let mut session = Session::start_with_store(
        "store('cursor',9); text(load('cursor')); throw new Error('stop');".into(),
        Catalog::new(tools()),
        &CancellationToken::new(),
        Duration::from_secs(2),
        initial,
        Vec::new(),
    );
    let report = done(&mut session).await;
    assert!(report.error.is_some());
    assert!(report.store_writes.is_empty());
    assert_eq!(report.output, vec!["9"]);
}

#[tokio::test]
async fn successful_store_writes_survive_a_fresh_vm_and_delete_values() {
    let mut session = Session::start(
        "store('cursor',{page:2});".into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert!(report.output.is_empty());
    let mut persisted = Store::new();
    report.store_writes.apply(&mut persisted).unwrap();
    let mut session = Session::start_with_store(
        "text(load('cursor')); store('cursor',undefined);".into(),
        Catalog::new(tools()),
        &CancellationToken::new(),
        Duration::from_secs(2),
        persisted.clone(),
        Vec::new(),
    );
    let report = done(&mut session).await;
    assert_eq!(report.output, vec![r#"{"page":2}"#]);
    report.store_writes.apply(&mut persisted).unwrap();
    assert!(persisted.is_empty());
}

#[tokio::test]
async fn store_quota_refuses_overwrite_and_keeps_the_last_value() {
    let mut session=Session::start("store('cursor',2); try {store('cursor','x'.repeat(65536));} catch(e) {text(e.message);} text(load('cursor'));".into(),tools(),&CancellationToken::new(),Duration::from_secs(2));
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert!(report.output[0].contains("64 KiB"));
    assert_eq!(report.output[1], "2");
    assert_eq!(report.store_writes.set["cursor"], json!(2));
}

#[tokio::test]
async fn invalid_media_never_enters_text_or_image_projection() {
    for code in [
        "image('https://example.com/a.png')",
        "image({mime_type:'image/png',data:'R0lGODlh'})",
        "image({mime_type:'image/png',data:'invalid@@'})",
    ] {
        let mut session = Session::start(
            code.into(),
            tools(),
            &CancellationToken::new(),
            Duration::from_secs(2),
        );
        let report = done(&mut session).await;
        assert!(report.error.is_some());
        assert!(report.blocks.is_empty());
        assert!(report.output.is_empty());
    }
}

#[tokio::test]
async fn image_quota_cannot_be_swallowed_by_the_script() {
    let mut session=Session::start("try {for(let i=0;i<5;i++) image({mime_type:'image/png',data:'iVBORw0KGgo='});} catch(e) {} text('done');".into(),tools(),&CancellationToken::new(),Duration::from_secs(2));
    let report = done(&mut session).await;
    assert!(report.error.is_some());
    assert_eq!(
        report
            .blocks
            .iter()
            .filter(|b| matches!(b, OutputBlock::Image { .. }))
            .count(),
        4
    );
    assert!(!report.content().contains("iVBOR"));
}

#[tokio::test]
async fn caught_output_overflow_in_a_microtask_discards_store_writes() {
    let mut session = Session::start(
        "await Promise.resolve().then(() => { try {text('x'.repeat(65537));} catch (_) {} store('cursor',2); });".into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let report = done(&mut session).await;
    assert!(report.error.unwrap().contains("64 KiB"));
    assert!(report.store_writes.is_empty());
}

#[tokio::test]
async fn models_aliases_dispatch_only_the_exact_admitted_tool() {
    let mut catalog = tools();
    catalog[0].model_operation = Some(ModelOperation::Classify);
    catalog[0].model_binding = Some(ModelBinding {
        owner: "owner".into(),
        provider: "provider".into(),
        model: "model".into(),
    });
    let mut session=Session::start("const result=await models.classify({owner:'owner',provider:'provider',model:'model'},{text:'hello',labels:['a','b']}); text(result.label);".into(),catalog,&CancellationToken::new(),Duration::from_secs(2));
    let Event::Calls { calls, reply } = session.next().await.unwrap() else {
        panic!("expected ordinary call")
    };
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "read.rows");
    assert_eq!(calls[0].args, json!({"text":"hello","labels":["a","b"]}));
    reply.send(vec![(0, Ok(json!({"label":"a"})))]).unwrap();
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(report.output, vec!["a"]);
}

#[tokio::test]
async fn models_without_admission_make_no_host_request() {
    let mut session = Session::start(
        "await models.generateImages({},{prompt:'hello'});".into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let report = done(&mut session).await;
    assert!(report.error.unwrap().contains("unavailable"));
    assert!(report.calls.is_empty());
}

#[test]
fn declarations_expand_local_refs_and_preserve_required_fields_and_output_types() {
    let mut tool = tools().remove(0);
    tool.schema = json!({"type":"object","properties":{"id":{"$ref":"#/$defs/id"},"note":{"type":"string"}},"required":["id"],"additionalProperties":false,"$defs":{"id":{"enum":["one","two"]}}});
    tool.output_schema = Some(json!({"type":"array","items":{"type":"integer"}}));
    let declaration = describe_tool(&tool);
    assert!(declaration.contains(r#""id": "one" | "two";"#));
    assert!(declaration.contains(r#""note"?: string;"#));
    assert!(declaration.contains("Promise<Array<number>>"));
}

#[test]
fn recursive_and_remote_schema_refs_are_honest_and_bounded() {
    assert_eq!(
        render_type(&json!({"$ref":"https://example.com/schema"})),
        "unknown"
    );
    let recursive = render_type(&json!({"type":"object","properties":{"next":{"$ref":"#"}}}));
    assert!(recursive.contains("unknown"));
    assert!(recursive.len() < 16384);
    let catalog: Vec<_> = (0..200)
        .map(|i| Tool {
            name: format!("ns{i}.read"),
            description: "read".into(),
            schema: json!({"type":"object"}),
            ..Default::default()
        })
        .collect();
    let prompt = declaration_description(&catalog, 50);
    assert!(prompt.len() <= 200);
    assert!(!prompt.is_empty());
}

// Production 2026-11-17..20: 181 of 676 Dex scripts called
// `tools.call({name, arguments})`, the shape of the model's own top-level
// call, and failed with "TypeError: not a function", costing the turn a
// step (gate turn operating_turn_2b5cd37d spent 11 steps and timed out).
// The dispatcher calls the same admitted function as `tools.<identifier>`.
#[tokio::test]
async fn tools_call_dispatches_to_the_admitted_tool_by_name_or_identifier() {
    let mut session = Session::start(
        r#"
        const results = await Promise.all([
          tools.call({name: "read.rows", arguments: {page: 1}}),
          tools.call({name: "read_rows", args: {page: 2}}),
          tools.call("read.rows", {page: 3}),
        ]);
        text(results);
        const missing = await Promise.allSettled([tools.call({name: "read", arguments: {}})]);
        text(missing[0].reason.message);
    "#
        .into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let Event::Calls { calls, reply } = session.next().await.unwrap() else {
        panic!("expected one wave")
    };
    assert_eq!(calls.len(), 3);
    assert!(
        calls.iter().all(|call| call.name == "read.rows"),
        "{calls:?}"
    );
    assert_eq!(calls[0].args, json!({"page":1}));
    assert_eq!(calls[1].args, json!({"page":2}));
    assert_eq!(calls[2].args, json!({"page":3}));
    reply
        .send(vec![
            (0, Ok(json!(1))),
            (1, Ok(json!(2))),
            (2, Ok(json!(3))),
        ])
        .unwrap();
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(report.output[0], "[1,2,3]");
    assert!(
        report.output[1].contains("no admitted tool named \"read\""),
        "{:?}",
        report.output
    );
}

#[tokio::test]
async fn a_catalog_tool_named_call_keeps_its_name() {
    let mut catalog = tools();
    catalog.push(Tool {
        name: "call".into(),
        description: String::new(),
        schema: json!({}),
        ..Default::default()
    });
    let mut session = Session::start(
        "await tools.call({x: 1});".into(),
        catalog,
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let Event::Calls { calls, reply } = session.next().await.unwrap() else {
        panic!("expected call")
    };
    assert_eq!(calls[0].name, "call");
    assert_eq!(calls[0].args, json!({"x":1}));
    reply.send(vec![(0, Ok(json!(null)))]).unwrap();
    assert_eq!(done(&mut session).await.error, None);
}

// Review on #24473: an explicit null argument reaches the tool as null, the
// same as `tools.<name>(null)`, through every form; the first argument field
// present wins even when it is null; only a missing argument defaults to {}.
#[tokio::test]
async fn tools_call_keeps_an_explicit_null_argument() {
    let mut session = Session::start(
        r#"
        await Promise.all([
          tools.read_rows(null),
          tools.call({name: "read.rows", arguments: null}),
          tools.call("read.rows", null),
          tools.call({name: "read.rows", arguments: null, args: {x: 1}}),
          tools.call({name: "read.rows"}),
          tools.call("read.rows"),
        ]);
    "#
        .into(),
        tools(),
        &CancellationToken::new(),
        Duration::from_secs(2),
    );
    let Event::Calls { calls, reply } = session.next().await.unwrap() else {
        panic!("expected one wave")
    };
    let args: Vec<Value> = calls.iter().map(|call| call.args.clone()).collect();
    assert_eq!(
        args,
        vec![
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            json!({}),
            json!({}),
        ]
    );
    reply
        .send(
            (0..calls.len())
                .map(|index| (index, Ok(json!(null))))
                .collect(),
        )
        .unwrap();
    assert_eq!(done(&mut session).await.error, None);
}

#[tokio::test]
async fn named_library_is_loaded_only_when_referenced_and_records_its_digest() {
    const SOURCE: &str = "function sweep(job) { return job.value; }";
    let library = CodeLibrary::new("soc2", SOURCE, &["sweep"]);
    let mut session = Session::start_with_store(
        "return await sweep({value:'library'});".into(),
        Catalog::new(tools()),
        &CancellationToken::new(),
        Duration::from_secs(2),
        Store::new(),
        vec![library],
    );
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(report.output, vec!["library"]);
    assert_eq!(report.libraries_used.len(), 1);
    assert_eq!(report.libraries_used[0].name, "soc2");
    assert!(report.libraries_used[0].digest.starts_with("sha256:"));
    assert_eq!(report.libraries_used[0].digest.len(), "sha256:".len() + 64);

    let unused = CodeLibrary::new(
        "soc2",
        "throw new Error('unused library was evaluated'); function sweep() {}",
        &["sweep"],
    );
    let mut session = Session::start_with_store(
        "return 'ordinary script';".into(),
        Catalog::new(tools()),
        &CancellationToken::new(),
        Duration::from_secs(2),
        Store::new(),
        vec![unused],
    );
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(report.output, vec!["ordinary script"]);
    assert!(report.libraries_used.is_empty());
}

#[tokio::test]
async fn script_local_function_shadows_a_same_named_library_export() {
    let library = CodeLibrary::new(
        "soc2",
        "function sweep() { return 'library'; } function interview() { return 'library'; }",
        &["sweep", "interview"],
    );
    let mut session = Session::start_with_store(
        "function sweep() { return interview(); } function interview() { return 'script'; } return sweep();".into(),
        Catalog::new(tools()),
        &CancellationToken::new(),
        Duration::from_secs(2),
        Store::new(),
        vec![library],
    );
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(report.output, vec!["script"]);
    assert_eq!(report.libraries_used.len(), 1);
}

#[tokio::test]
async fn ordinary_script_runs_with_no_first_party_libraries() {
    let mut session = Session::start_with_store(
        "return 'ordinary script';".into(),
        Catalog::new(tools()),
        &CancellationToken::new(),
        Duration::from_secs(2),
        Store::new(),
        Vec::new(),
    );
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(report.output, vec!["ordinary script"]);
    assert!(report.libraries_used.is_empty());
}

#[tokio::test]
async fn library_references_inside_template_expressions_are_loaded() {
    let library = CodeLibrary::new(
        "soc2",
        "function sweep(job) { return job.value; }",
        &["sweep"],
    );
    let mut session = Session::start_with_store(
        "return `value:${await sweep({value:'template'})}`;".into(),
        Catalog::new(tools()),
        &CancellationToken::new(),
        Duration::from_secs(2),
        Store::new(),
        vec![library],
    );
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(report.output, vec!["value:template"]);
}

#[tokio::test]
async fn server_library_source_does_not_consume_the_model_script_limit() {
    let source = Box::leak(
        format!(
            "/*{}*/ function sweep() {{ return 'server library'; }}",
            "x".repeat(65_536)
        )
        .into_boxed_str(),
    );
    let library = CodeLibrary::new("large", source, &["sweep"]);
    assert_eq!(schema()["properties"]["code"]["maxLength"], 65_536);
    let mut session = Session::start_with_store(
        "return await sweep();".into(),
        Catalog::new(tools()),
        &CancellationToken::new(),
        Duration::from_secs(2),
        Store::new(),
        vec![library],
    );
    let report = done(&mut session).await;
    assert_eq!(report.error, None);
    assert_eq!(report.output, vec!["server library"]);
}
