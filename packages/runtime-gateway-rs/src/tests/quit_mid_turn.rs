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

/// The app also stops an engine nobody used for a while.
#[tokio::test(flavor = "multi_thread")]
async fn a_background_command_outlives_an_engine_with_no_turn_open() {
    let _guard = ENV_LOCK.lock().await;
    let snapshot = snapshot_env(&["OLLAMA_BASE_URL", "MAESTRO_HOME"]);
    let ready = async |state: &AppState, project: &Path| {
        appears(&project.join("server.txt")).await;
        while state.native_turns.working() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    let after = async |_: &AppState, project: &Path| {
        assert!(grows(&project.join("server.txt")).await);
        maestro_local_host::tools::cleanup_background_processes();
    };
    quit_when(vec![server()], ready, after).await;
    restore_env(snapshot);
}
