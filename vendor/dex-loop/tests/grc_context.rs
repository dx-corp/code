//! GRC admission is tested at the real engine/transcript boundary.
use crate::support;
use dex_loop::{
    Budget, CancellationToken, Exit, GRC_CONTEXT_BYTES, GRC_GRAPH_TOOL_NAME, Message, Outcome,
    Output,
};
use serde_json::json;
use support::{FakeLog, FakeModel, FakeTools, call, engine, read_tool, text};

#[tokio::test]
async fn grc_parallel_then_successive_reads_execute_once_and_replay_the_same_history() {
    let log = FakeLog::default();
    let model = FakeModel::new(vec![
        vec![
            call(GRC_GRAPH_TOOL_NAME, json!({"root_id":"first"})),
            call(GRC_GRAPH_TOOL_NAME, json!({"root_id":"parallel"})),
        ],
        vec![call(GRC_GRAPH_TOOL_NAME, json!({"root_id":"later"}))],
        vec![text("Coverage remains partial.")],
    ]);
    let tools = FakeTools::new(vec![read_tool(GRC_GRAPH_TOOL_NAME)]).inline_result(
        GRC_GRAPH_TOOL_NAME,
        "{\"coverage\":\"partial\",\"owner_revision\":1}",
    );
    let engine = engine(&log, &model, &tools, Budget::default());
    let mut ctx = log.start_turn("grc-turn", "Read obligations and controls");
    assert_eq!(
        engine
            .run(&mut ctx, &CancellationToken::new())
            .await
            .unwrap(),
        Exit::Done
    );
    assert_eq!(
        tools.runs().len(),
        1,
        "prefetch and parallel waves must respect the same reservation"
    );
    let results: Vec<_> = ctx
        .history()
        .iter()
        .filter_map(|e| match &e.message {
            Message::Tool {
                name,
                outcome,
                output,
                ..
            } if name.as_str() == GRC_GRAPH_TOOL_NAME => {
                let Output::Text(text) = output else {
                    panic!("the GRC fixture must produce inline text");
                };
                Some((outcome, text.len()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        results
            .iter()
            .filter(|(o, _)| **o == Outcome::Succeeded)
            .count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|(o, _)| **o == Outcome::Failed)
            .count(),
        2
    );
    assert!(results.iter().map(|(_, bytes)| bytes).sum::<usize>() < GRC_CONTEXT_BYTES);
    assert_eq!(
        ctx,
        log.rehydrate(),
        "reservation evidence is the durable transcript"
    );
}

type Step = Result<dex_loop::ModelChunk, dex_loop::ModelError>;

const SCRIPT_READ: &str = "tools.grc_graph({root_id: 'first'})";

async fn run_steps(steps: Vec<Vec<Step>>) -> (FakeTools, Vec<String>) {
    let log = FakeLog::default();
    let model = FakeModel::new(steps);
    let tools = FakeTools::new(vec![read_tool(GRC_GRAPH_TOOL_NAME)])
        .inline_result(GRC_GRAPH_TOOL_NAME, "{\"coverage\":\"partial\"}");
    let engine = engine(&log, &model, &tools, Budget::default());
    let mut ctx = log.start_turn("grc-script-turn", "Read obligations from a script");
    let _ = engine.run(&mut ctx, &CancellationToken::new()).await;
    let results = ctx
        .history()
        .iter()
        .filter_map(|entry| match &entry.message {
            Message::Tool {
                output: Output::Text(text),
                ..
            } => Some(text.clone()),
            _ => None,
        })
        .collect();
    (tools, results)
}

#[tokio::test]
async fn invalid_graph_arguments_leave_one_read_for_a_corrected_call() {
    let direct = |root: &str| call(GRC_GRAPH_TOOL_NAME, json!({"root_id": root}));
    let script = |root: &str| {
        call(
            "codemode",
            json!({
                "code": format!("text(JSON.stringify(await tools.grc_graph({{root_id: '{root}'}})));")
            }),
        )
    };
    for (bad, good) in [
        (direct(" "), direct("fixed")),
        (direct(" "), script("fixed")),
        (script(" "), direct("fixed")),
        (script(" "), script("fixed")),
    ] {
        let (tools, results) = run_steps(vec![
            vec![bad],
            vec![good],
            vec![direct("later")],
            vec![text("done")],
        ])
        .await;
        let runs = tools.runs();
        assert_eq!(runs.len(), 1, "{results:?}");
        assert_eq!(runs[0].args["root_id"], "fixed");
        assert!(
            results.iter().any(|text| text.contains("coverage")),
            "{results:?}"
        );
    }
}

/// A script may make the graph read: it is admitted like a direct call and
/// its result reaches the script.
#[tokio::test]
async fn a_script_s_single_graph_read_succeeds() {
    let (tools, results) = run_steps(vec![
        vec![call(
            "codemode",
            json!({"code": format!("text(JSON.stringify(await {SCRIPT_READ}));")}),
        )],
        vec![text("done")],
    ])
    .await;
    assert_eq!(tools.runs().len(), 1, "the script's read ran");
    assert!(results[0].contains("coverage"), "{results:?}");
}

/// #24866 review (security): a script's `tools.call` naming the graph read
/// ran it without the one-read admission a direct call gets, as often as the
/// script asked. The limit is one read per context however it is made: two
/// in one script, a script after a script, a direct call after a script, and
/// a script after a direct call each run the owner once.
#[tokio::test]
async fn scripts_cannot_exceed_the_one_graph_read_limit() {
    let script = |code: String| call("codemode", json!({"code": code}));
    let one = || script(format!("text(JSON.stringify(await {SCRIPT_READ}));"));
    let two = || {
        script(format!(
            "text(JSON.stringify(await Promise.allSettled([{SCRIPT_READ}, {SCRIPT_READ}])));"
        ))
    };
    let direct = || call(GRC_GRAPH_TOOL_NAME, json!({"root_id": "direct"}));
    let cases: [(&str, Vec<Vec<Step>>); 4] = [
        ("two in one script", vec![vec![two()], vec![text("done")]]),
        (
            "a script after a script",
            vec![vec![one()], vec![one()], vec![text("done")]],
        ),
        (
            "a direct call after a script",
            vec![vec![one()], vec![direct()], vec![text("done")]],
        ),
        (
            "a script after a direct call",
            vec![vec![direct()], vec![one()], vec![text("done")]],
        ),
    ];
    for (case, steps) in cases {
        let (tools, results) = run_steps(steps).await;
        assert_eq!(tools.runs().len(), 1, "{case}: {results:?}");
    }
    // The route the review found: the read named through `tools.call`.
    let named = "tools.call({name: 'grc.graph', arguments: {root_id: 'first'}})";
    let (tools, results) = run_steps(vec![
        vec![script(format!(
            "text(JSON.stringify(await Promise.allSettled([{named}, {named}])));"
        ))],
        vec![text("done")],
    ])
    .await;
    assert!(tools.runs().len() <= 1, "{results:?}");
}
