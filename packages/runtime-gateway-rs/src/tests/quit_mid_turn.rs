//! Quitting the app in the middle of a turn starts nothing more.

use std::path::Path;
use std::time::{Duration, Instant};

use tokio::net::TcpListener;

use super::write_approval::{model, request};
use super::*;
use crate::{OwnershipWatch, lifecycle};

/// Adds a line to `file` five times a second, for longer than the test runs.
fn ticking(file: &str) -> String {
    format!("for i in $(seq 100); do echo $i >> {file}; sleep 0.2; done")
}

async fn appears(file: &Path) {
    for _ in 0..600 {
        if file.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{} was never made", file.display());
}

/// Asks for `calls` in Full access and quits once `ready` holds.
async fn quit_when(
    calls: Vec<(&'static str, Value)>,
    ready: impl AsyncFnOnce(&AppState, &Path),
    after: impl AsyncFnOnce(&AppState, &Path),
) {
    let root = TestDir::new("quit-mid-turn");
    let project = root.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    env::set_var("OLLAMA_BASE_URL", format!("http://{address}/v1"));
    env::set_var("MAESTRO_HOME", root.path().join("home"));
    let model = tokio::spawn(model(listener, vec![calls]));
    let session = test_session_record("session-1");
    let created = session.created_at.clone();
    let mut state = test_app_state_with_sessions(HashMap::from([(session.id.clone(), session)]));
    let mut config = (*state.config).clone();
    config.cwd = project.clone();
    config.session_store_path = root.path().join("sessions.json");
    state.config = Arc::new(config);
    let (quit, asked) = tokio::sync::oneshot::channel::<()>();
    let app = Some(OwnershipWatch::ParentPid(std::process::id()));
    let engine = tokio::spawn(lifecycle::serve_connections(
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
        state.clone(),
        lifecycle::finish_time(app, false),
        async {
            asked.await.unwrap();
            "test-app-quit".to_string()
        },
    ));
    let body = serde_json::json!({"sessionId": "session-1", "sessionCreatedAt": created,
        "turnId": "turn-1", "request": {"sessionId": "session-1", "model": "ollama/demo-model",
        "permissionMode": "full-access", "messages": [{"role": "user", "content": "go"}]}});
    let (status, accepted) = request(&state, "POST", "/api/native/turns", &body).await;
    assert_eq!(status, 200, "{accepted}");
    ready(&state, &project).await;

    let began = Instant::now();
    quit.send(()).unwrap();
    engine.await.unwrap().unwrap();
    assert!(began.elapsed() < Duration::from_secs(4));
    after(&state, &project).await;
    model.abort();
}

/// Whether a file grows over the next second.
async fn grows(file: &Path) -> bool {
    let size = || std::fs::metadata(file).unwrap().len();
    let before = size();
    tokio::time::sleep(Duration::from_secs(1)).await;
    size() > before
}

fn server() -> (&'static str, Value) {
    let args = serde_json::json!({"command": ticking("server.txt"), "run_in_background": true});
    ("bash", args)
}

#[tokio::test(flavor = "multi_thread")]
async fn quitting_ends_what_runs_and_starts_nothing_more() {
    let _guard = ENV_LOCK.lock().await;
    let snapshot = snapshot_env(&["OLLAMA_BASE_URL", "MAESTRO_HOME"]);
    let calls = vec![
        server(),
        ("bash", serde_json::json!({"command": ticking("first.txt")})),
        ("bash", serde_json::json!({"command": "date > second.txt"})),
        (
            "write",
            serde_json::json!({"path": "third.txt", "content": "x"}),
        ),
    ];
    let ready = async |_: &AppState, project: &Path| {
        appears(&project.join("server.txt")).await;
        appears(&project.join("first.txt")).await;
    };
    let after = async |state: &AppState, project: &Path| {
        for file in ["server.txt", "first.txt"] {
            assert!(!grows(&project.join(file)).await, "{file} kept growing");
        }
        for file in ["second.txt", "third.txt"] {
            assert!(!project.join(file).exists(), "{file} was made");
        }
        // What it had said and done is still in the conversation.
        let sessions = state.sessions.lock().await;
        let saved = sessions.sessions["session-1"].messages.last().unwrap();
        assert_eq!(saved["content"], "I will start now.");
        let steps: Vec<_> = saved["tools"].as_array().unwrap().iter().collect();
        assert_eq!(steps[0]["status"], "completed");
        assert!(steps[1..].iter().all(|step| step["status"] == "error"));
        let file = std::fs::read_to_string(&state.config.session_store_path).unwrap();
        assert!(file.contains("I will start now."), "it is on disk too");
    };
    quit_when(calls, ready, after).await;
    restore_env(snapshot);
}

/// Waits until no turn is open.
async fn answered(state: &AppState) {
    while state.lifecycle().active() != 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn background(state: &AppState, method: &str, action: &str, body: Value) -> Value {
    let path = format!("/api/background?action={action}");
    let (status, answer) = request(state, method, &path, &body).await;
    assert_eq!(status, 200, "{answer}");
    answer
}

/// The app keeps an engine with a background command, so a stop is a quit.
#[tokio::test(flavor = "multi_thread")]
async fn quitting_also_ends_a_background_command_on_its_own() {
    let _guard = ENV_LOCK.lock().await;
    let snapshot = snapshot_env(&["OLLAMA_BASE_URL", "MAESTRO_HOME"]);
    // Ends tidily when asked, and a second one that will not.
    let tidy = "trap 'echo bye > tidy.txt; exit' TERM; echo > up1.txt; while :; do sleep 0.1; done";
    let stubborn = format!("trap '' TERM; {}", ticking("server.txt"));
    let start = |command: &str| {
        let args = serde_json::json!({"command": command, "run_in_background": true});
        ("bash", args)
    };
    let ready = async |state: &AppState, project: &Path| {
        appears(&project.join("server.txt")).await;
        appears(&project.join("up1.txt")).await;
        answered(state).await;
    };
    let after = async |_: &AppState, project: &Path| {
        assert!(project.join("tidy.txt").exists(), "it was not asked first");
        assert!(!grows(&project.join("server.txt")).await);
    };
    quit_when(vec![start(tidy), start(&stubborn)], ready, after).await;
    restore_env(snapshot);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_sees_and_stops_one_background_command() {
    let _guard = ENV_LOCK.lock().await;
    let snapshot = snapshot_env(&["OLLAMA_BASE_URL", "MAESTRO_HOME"]);
    let secret = format!("API_TOKEN=made-up-0123456789abcdef; {}", ticking("one.txt"));
    let calls = vec![
        (
            "bash",
            serde_json::json!({"command": secret, "run_in_background": true}),
        ),
        (
            "background_tasks",
            serde_json::json!({"action": "start", "command": ticking("two.txt"), "shell": true}),
        ),
    ];
    let ready = async |state: &AppState, project: &Path| {
        appears(&project.join("one.txt")).await;
        appears(&project.join("two.txt")).await;
        answered(state).await;
        let list = async || {
            let answer = background(state, "GET", "commands", Value::Null).await;
            answer["commands"].as_array().unwrap().clone()
        };
        let shown = list().await;
        assert_eq!(shown.len(), 2, "{shown:?}");
        let text = shown[0]["command"].as_str().unwrap();
        assert!(text.contains("one.txt") && !text.contains("0123456789abcdef"));
        for (at, file, other) in [(1, "two.txt", Some("one.txt")), (0, "one.txt", None)] {
            let id = serde_json::json!({"id": shown[at]["id"]});
            let stopped = background(state, "POST", "stop", id.clone()).await;
            assert_eq!(stopped["stopped"], true);
            assert!(!grows(&project.join(file)).await, "{file} kept growing");
            if let Some(other) = other {
                assert!(grows(&project.join(other)).await, "{other} was ended too");
            }
            let again = background(state, "POST", "stop", id).await;
            assert_eq!(again["stopped"], false);
        }
        assert!(list().await.is_empty());
    };
    quit_when(calls, ready, async |_: &AppState, _: &Path| {}).await;
    restore_env(snapshot);
}
