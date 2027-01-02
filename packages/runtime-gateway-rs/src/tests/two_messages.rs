//! What the agent saw in one message still counts in the next one.

use std::time::Duration;

use tokio::net::TcpListener;

use super::write_approval::{model, request};
use super::*;

/// Sends message `number` in Full access, where nothing asks, and waits for its end.
async fn message(
    state: &AppState,
    created: &str,
    number: usize,
    replies: Vec<Vec<(&'static str, Value)>>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    env::set_var("OLLAMA_BASE_URL", format!("http://{address}/v1"));
    let model = tokio::spawn(model(listener, replies));
    let turn = format!("turn-{number}");
    let body = serde_json::json!({"sessionId": "session-1", "sessionCreatedAt": created,
        "turnId": turn, "request": {"sessionId": "session-1", "model": "ollama/demo-model",
        "permissionMode": "full-access", "messages": [{"role": "user", "content": "go"}]}});
    let (status, accepted) = request(state, "POST", "/api/native/turns", &body).await;
    assert_eq!(status, 200, "{accepted}");
    let path = format!(
        "/api/native/turns/{turn}?sessionId=session-1&sessionCreatedAt={}&after=0",
        created.replace(':', "%3A").replace('+', "%2B")
    );
    for _ in 0..600 {
        let now = request(state, "GET", &path, &Value::Null).await.1;
        if now["state"] == "completed" {
            model.abort();
            return;
        }
        assert_ne!(now["state"], "failed", "{now}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("message {number} did not end");
}

#[tokio::test]
async fn an_edit_between_two_messages_is_not_written_over() {
    let _guard = ENV_LOCK.lock().await;
    let snapshot = snapshot_env(&["OLLAMA_BASE_URL", "MAESTRO_HOME"]);
    let root = TestDir::new("two-messages");
    let project = root.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let file = project.join("notes.txt");
    std::fs::write(&file, "one\n").unwrap();
    env::set_var("MAESTRO_HOME", root.path().join("home"));
    let session = test_session_record("session-1");
    let created = session.created_at.clone();
    let mut state = test_app_state_with_sessions(HashMap::from([(session.id.clone(), session)]));
    let mut config = (*state.config).clone();
    config.cwd = project.clone();
    config.session_store_path = root.path().join("sessions.json");
    state.config = Arc::new(config);
    let read = || ("read", serde_json::json!({"path": "notes.txt"}));
    let write = || {
        (
            "write",
            serde_json::json!({"path": "notes.txt", "content": "two\nmine\n"}),
        )
    };

    message(&state, &created, 1, vec![vec![read()]]).await;
    std::fs::write(&file, "one\nmine\n").unwrap();
    message(&state, &created, 2, vec![vec![write()]]).await;
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\nmine\n");

    // Written before the agent had seen what the read beside it shows.
    message(&state, &created, 3, vec![vec![read(), write()]]).await;
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\nmine\n");

    // Once the agent has read the change, it can write.
    std::fs::write(&file, "one\nmine again\n").unwrap();
    message(&state, &created, 4, vec![vec![read()], vec![write()]]).await;
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "two\nmine\n");

    // A file the agent makes it knows at once, so one reply can write it twice.
    let make = |text: &str| {
        (
            "write",
            serde_json::json!({"path": "new.txt", "content": text}),
        )
    };
    let twice = vec![vec![make("first\n"), make("second\n")]];
    message(&state, &created, 5, twice).await;
    let made = std::fs::read_to_string(project.join("new.txt")).unwrap();
    assert_eq!(made, "second\n");
    restore_env(snapshot);
}
