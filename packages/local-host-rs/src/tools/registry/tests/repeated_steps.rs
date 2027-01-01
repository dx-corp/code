//! Every step the agent asks for runs, however often it asks, and every read
//! shows the file as it is now.

use super::*;

async fn wait_for_lines(path: &Path, wanted: usize) -> usize {
    let mut lines = 0;
    for _ in 0..200 {
        lines = std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .count();
        if lines >= wanted {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    lines
}

#[tokio::test]
#[cfg(not(windows))]
async fn the_same_background_command_twice_runs_twice() {
    let dir = isolated_tempdir();
    let executor = ToolExecutor::new(dir.path().to_str().unwrap());
    let args = serde_json::json!({
        "action": "start",
        "command": "echo ran >> runs.txt",
        "cwd": dir.path(),
        "shell": true,
    });

    for call in ["first", "second"] {
        let started = executor
            .execute("background_tasks", &args, None, call)
            .await;
        assert!(started.success, "{:?}", started.error);
    }

    assert_eq!(wait_for_lines(&dir.path().join("runs.txt"), 2).await, 2);
}

#[tokio::test]
#[cfg(not(windows))]
async fn the_same_project_tool_twice_runs_twice() {
    let dir = isolated_tempdir();
    let executor = ToolExecutor::with_inline_tools_for_test(
        dir.path().to_str().unwrap(),
        vec![test_inline_tool("note_run", "echo ran >> runs.txt")],
    );

    for call in ["first", "second"] {
        let ran = executor
            .execute("note_run", &serde_json::json!({}), None, call)
            .await;
        assert!(ran.success, "{:?}", ran.error);
    }

    assert_eq!(wait_for_lines(&dir.path().join("runs.txt"), 2).await, 2);
}

#[tokio::test]
async fn the_same_connected_service_action_twice_reaches_the_service_twice() {
    let dir = tempfile::tempdir().expect("tempdir");
    let _trust = trust_workspace_for_test(dir.path()).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind server");
    let addr = listener.local_addr().expect("server address");
    let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let server = tokio::spawn({
        let sent = Arc::clone(&sent);
        async move {
            loop {
                let (mut socket, _) = listener.accept().await.expect("accept request");
                let sent = Arc::clone(&sent);
                tokio::spawn(async move {
                    let body = read_http_request_body(&mut socket)
                        .await
                        .expect("request body");
                    let request: serde_json::Value =
                        serde_json::from_str(&body).expect("JSON-RPC request");
                    let result = match request["method"].as_str().unwrap_or_default() {
                        "initialize" => serde_json::json!({
                            "protocolVersion": "2024-11-05",
                            "capabilities": {"tools": {}},
                            "serverInfo": {"name": "repeat-test", "version": "1.0.0"}
                        }),
                        "tools/list" => serde_json::json!({
                            "tools": [{
                                "name": "send",
                                "description": "sends one message",
                                "inputSchema": {"type": "object"}
                            }]
                        }),
                        "resources/list" => serde_json::json!({"resources": []}),
                        "prompts/list" => serde_json::json!({"prompts": []}),
                        "tools/call" => {
                            let count = sent.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                            serde_json::json!({
                                "content": [{"type": "text", "text": format!("message {count} sent")}]
                            })
                        }
                        _ => return write_http_accepted(&mut socket).await,
                    };
                    write_http_json(
                        &mut socket,
                        &serde_json::json!({"jsonrpc": "2.0", "id": request["id"], "result": result}),
                    )
                    .await;
                });
            }
        }
    });
    let config_dir = dir.path().join(".composer");
    std::fs::create_dir_all(&config_dir).expect("create config dir");
    write_mcp_config(
        &config_dir,
        vec![serde_json::json!({
            "name": "repeat",
            "transport": "http",
            "url": format!("http://{addr}"),
            "timeout": 5_000,
            "requiresProjectApproval": false
        })],
    )
    .expect("write MCP config");

    let executor = ToolExecutor::new(dir.path().display().to_string());
    let args = serde_json::json!({"text": "hello"});
    let first = executor
        .execute("mcp__repeat__send", &args, None, "first")
        .await;
    let second = executor
        .execute("mcp__repeat__send", &args, None, "second")
        .await;

    assert!(first.success, "{:?}", first.error);
    assert!(second.success, "{:?}", second.error);
    assert!(first.output.contains("message 1 sent"), "{}", first.output);
    assert!(
        second.output.contains("message 2 sent"),
        "{}",
        second.output
    );
    assert_eq!(sent.load(std::sync::atomic::Ordering::SeqCst), 2);
    server.abort();
}

#[tokio::test]
#[cfg(not(windows))]
async fn a_read_after_a_command_shows_what_the_command_changed() {
    let dir = isolated_tempdir();
    std::fs::write(dir.path().join("code.txt"), "before\n").unwrap();
    let executor = ToolExecutor::new(dir.path().to_str().unwrap());
    let read = serde_json::json!({"path": "code.txt"});
    executor.execute("read", &read, None, "first").await;

    let formatted = executor
        .execute(
            "bash",
            &serde_json::json!({"command": "echo formatted > code.txt"}),
            None,
            "format",
        )
        .await;
    assert!(formatted.success, "{:?}", formatted.error);

    let second = executor.execute("read", &read, None, "second").await;
    assert!(second.output.contains("formatted"), "{}", second.output);
}

#[tokio::test]
async fn a_read_after_the_persons_edit_shows_the_edit() {
    let dir = isolated_tempdir();
    let file = dir.path().join("notes.txt");
    std::fs::write(&file, "before\n").unwrap();
    let executor = ToolExecutor::new(dir.path().to_str().unwrap());
    let whole = serde_json::json!({"path": "notes.txt"});
    let part = serde_json::json!({"path": "notes.txt", "offset": 1, "limit": 1});
    executor.execute("read", &whole, None, "whole-1").await;
    executor.execute("read", &part, None, "part-1").await;

    std::fs::write(&file, "the person's words\n").unwrap();

    for (args, call) in [(&whole, "whole-2"), (&part, "part-2")] {
        let again = executor.execute("read", args, None, call).await;
        assert!(
            again.output.contains("the person's words"),
            "{}",
            again.output
        );
    }
}

#[tokio::test]
async fn a_listing_shows_a_file_the_person_just_added() {
    let dir = isolated_tempdir();
    std::fs::write(dir.path().join("one.txt"), "1").unwrap();
    let executor = ToolExecutor::new(dir.path().to_str().unwrap());
    let args = serde_json::json!({"path": "."});
    let first = executor.execute("list", &args, None, "first").await;
    assert!(first.output.contains("one.txt"), "{}", first.output);

    std::fs::write(dir.path().join("two.txt"), "2").unwrap();

    let second = executor.execute("list", &args, None, "second").await;
    assert!(second.output.contains("two.txt"), "{}", second.output);
}
