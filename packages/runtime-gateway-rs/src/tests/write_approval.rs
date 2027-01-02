//! A person's edit made while a write card is open survives Approve.

use std::os::unix::fs::symlink;
use std::path::Path;

use tokio::net::TcpListener;

use super::*;

const PROPOSED: &str = "from the agent\n";

/// A model that gives `replies` in turn, each some tools and their input, and
/// then says "done".
pub(super) async fn model(listener: TcpListener, replies: Vec<Vec<(&'static str, Value)>>) {
    let mut replies = replies.into_iter();
    loop {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let body = loop {
            let mut part = [0; 8192];
            let read = stream.read(&mut part).await.unwrap();
            request.extend_from_slice(&part[..read]);
            let text = String::from_utf8_lossy(&request).into_owned();
            let Some((head, body)) = text.split_once("\r\n\r\n") else {
                continue;
            };
            let length = head
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .map_or(0, |(_, value)| value.trim().parse().unwrap());
            if body.len() >= length || read == 0 {
                break body.to_owned();
            }
        };
        assert!(
            !body.contains("old-secret"),
            "an old secret reached the model"
        );
        // A long conversation is summed up in between, in a request without tools.
        let reply = body
            .contains("\"tools\":")
            .then(|| replies.next())
            .flatten();
        let (delta, finish) = if let Some(calls) = reply {
            let calls: Vec<_> = calls
                .iter()
                .enumerate()
                .map(|(at, (name, input))| {
                    serde_json::json!({"index": at, "id": format!("call_{at}"), "type": "function",
                        "function": {"name": name, "arguments": input.to_string()}})
                })
                .collect();
            (
                serde_json::json!({"content": "I will start now.", "tool_calls": calls}),
                "tool_calls",
            )
        } else {
            (serde_json::json!({"content": "done"}), "stop")
        };
        let chunk = |delta: Value, finish: Value| {
            let choice = serde_json::json!({"index": 0, "delta": delta, "finish_reason": finish});
            let chunk = serde_json::json!({"id": "c", "object": "chat.completion.chunk",
                "created": 1, "model": "demo-model", "choices": [choice]});
            format!("data: {chunk}\n\n")
        };
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{}{}data: [DONE]\n\n",
            chunk(delta, Value::Null),
            chunk(serde_json::json!({}), finish.into())
        );
        stream.write_all(reply.as_bytes()).await.unwrap();
    }
}

pub(super) async fn request(
    state: &AppState,
    method: &str,
    path: &str,
    body: &Value,
) -> (u16, Value) {
    let body = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let (mut client, server) = tcp_stream_pair().await;
    client
        .write_all(
            format!(
                "{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer api-key\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    handle_connection(server, state.clone()).await.unwrap();
    let mut response = String::new();
    client.read_to_string(&mut response).await.unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    (
        head.split(' ').nth(1).unwrap().parse().unwrap(),
        serde_json::from_str(body).unwrap_or(Value::Null),
    )
}

struct Turn<'a> {
    state: &'a AppState,
    created: String,
}

impl Turn<'_> {
    async fn read(&self) -> Value {
        let path = format!(
            "/api/native/turns/turn-1?sessionId=session-1&sessionCreatedAt={}&after=0",
            self.created.replace(':', "%3A").replace('+', "%2B")
        );
        request(self.state, "GET", &path, &Value::Null).await.1
    }

    /// The turn once it has ended or shows a card other than `seen`.
    async fn settled(&self, seen: &str) -> Value {
        for _ in 0..600 {
            let turn = self.read().await;
            let card = turn["pendingApprovals"][0]["request"]["id"].as_str();
            if card.is_some_and(|id| id != seen)
                || matches!(turn["state"].as_str(), Some("completed" | "failed"))
            {
                return turn;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("the turn neither ended nor asked: {}", self.read().await);
    }

    async fn answer(&self, turn: &Value, id: &str, decision: &str) -> u16 {
        let body = serde_json::json!({"kind": "approval", "decision": decision, "nativeTurn": {
            "sessionId": "session-1", "sessionCreatedAt": self.created, "turnId": "turn-1",
            "gatewayEpoch": turn["gatewayEpoch"], "generation": turn["generation"]
        }});
        let path = format!("/api/pending-requests/{id}/resume");
        request(self.state, "POST", &path, &body).await.0
    }
}

/// What a path holds, as a person would look at it.
fn held(path: &Path) -> Option<(bool, Vec<u8>)> {
    let link = path.symlink_metadata().ok()?.is_symlink();
    Some((link, std::fs::read(path).unwrap_or_default()))
}

/// Opens a card for a write to `file`, changes the file, then approves.
async fn case(
    name: &str,
    file: &'static str,
    before: Option<&[u8]>,
    change: impl FnOnce(&Path),
    shows_text: bool,
) {
    let root = TestDir::new("write-approval");
    let project = root.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let target = project.join(file);
    if let Some(before) = before {
        std::fs::write(&target, before).unwrap();
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    env::set_var("OLLAMA_BASE_URL", format!("http://{address}/v1"));
    env::set_var("MAESTRO_HOME", root.path().join("home"));
    let server = tokio::spawn(model(
        listener,
        before
            .filter(|_| name != "secret")
            .map(|_| vec![("read", serde_json::json!({"path": file}))])
            .into_iter()
            .chain([vec![(
                "write",
                serde_json::json!({"path": file, "content": PROPOSED}),
            )]])
            .collect(),
    ));
    let session = test_session_record("session-1");
    let created = session.created_at.clone();
    let mut state = test_app_state_with_sessions(HashMap::from([(session.id.clone(), session)]));
    let mut config = (*state.config).clone();
    config.cwd = project.clone();
    config.session_store_path = root.path().join("sessions.json");
    state.config = Arc::new(config);
    let turn = Turn {
        state: &state,
        created,
    };
    let body = serde_json::json!({"sessionId": "session-1", "sessionCreatedAt": turn.created,
        "turnId": "turn-1", "request": {"sessionId": "session-1", "model": "ollama/demo-model",
        "messages": [{"role": "user", "content": "write it"}]}});
    let (status, accepted) = request(&state, "POST", "/api/native/turns", &body).await;
    assert_eq!(status, 200, "{name}: {accepted}");

    let first = turn.settled("").await;
    let card = first["pendingApprovals"][0]["request"].clone();
    let id = card["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{name}: no card: {first}"));
    assert!(card["currentFile"]["changedSinceAsked"].is_null(), "{name}");
    change(&target);
    let theirs = held(&target);
    assert_eq!(turn.answer(&first, id, "approved").await, 200, "{name}");

    let second = turn.settled(id).await;
    assert_eq!(held(&target), theirs, "{name}: the person's change is gone");
    let again = second["pendingApprovals"][0]["request"].clone();
    let next = again["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{name}: did not ask again: {second}"));
    assert_eq!(again["currentFile"]["changedSinceAsked"], true, "{name}");
    assert_eq!(
        again["currentFile"]["text"].is_string(),
        shows_text,
        "{name}"
    );
    assert_eq!(
        second["pendingApprovals"].as_array().unwrap().len(),
        1,
        "{name}"
    );

    // The first card's answer reaches nothing now.
    assert_ne!(turn.answer(&second, id, "approved").await, 200, "{name}");
    assert_eq!(held(&target), theirs, "{name}");

    assert_eq!(turn.answer(&second, next, "approved").await, 200, "{name}");
    let ended = turn.settled(next).await;
    assert_eq!(ended["state"], "completed", "{name}: {ended}");
    let cleared = ended["events"].as_array().unwrap().iter().any(|entry| {
        entry["event"]["type"] == "action_approval_resolved" && entry["event"]["requestId"] == next
    });
    assert!(cleared, "{name}: the answered card is still listed");
    assert_eq!(held(&target), Some((false, PROPOSED.into())), "{name}");
    server.abort();
}

#[tokio::test]
async fn an_approved_write_never_replaces_a_file_changed_since_the_card_was_shown() {
    let _guard = ENV_LOCK.lock().await;
    let snapshot = snapshot_env(&["OLLAMA_BASE_URL", "MAESTRO_HOME"]);
    let large = vec![b'a'; 200 * 1024];
    let mut larger = large.clone();
    larger.push(b'b');
    let edit = |target: &Path| std::fs::write(target, "a\nmine\n").unwrap();
    case("changed", "notes.txt", Some(b"a\n"), edit, true).await;
    case("created", "new.txt", None, edit, true).await;
    case(
        "large",
        "large.txt",
        Some(&large),
        |target| std::fs::write(target, &larger).unwrap(),
        false,
    )
    .await;
    case(
        "secret",
        ".env",
        Some(b"KEY=old-secret-1\n"),
        |target| std::fs::write(target, "KEY=old-secret-2\n").unwrap(),
        false,
    )
    .await;
    case(
        "deleted",
        "notes.txt",
        Some(b"a\n"),
        |target| std::fs::remove_file(target).unwrap(),
        false,
    )
    .await;
    // The same text behind a link is still another file.
    case(
        "linked",
        "notes.txt",
        Some(b"a\n"),
        |target| {
            let elsewhere = target.with_file_name("elsewhere.txt");
            std::fs::rename(target, &elsewhere).unwrap();
            symlink(&elsewhere, target).unwrap();
        },
        true,
    )
    .await;
    restore_env(snapshot);
}
