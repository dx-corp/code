use super::*;

#[test]
fn transient_statuses_do_not_hide_terminal_oauth_errors() {
    for status in [429, 500, 502, 503, 504] {
        let status = StatusCode::from_u16(status).unwrap();
        assert_eq!(device_poll_outcome(status, "").unwrap(), DevicePoll::Retry);
        for error in [
            "access_denied",
            "expired_token",
            "invalid_grant",
            "invalid_scope",
        ] {
            assert!(device_poll_outcome(status, &format!(r#"{{"error":"{error}"}}"#)).is_err());
        }
    }
    assert_eq!(
        device_poll_outcome(
            StatusCode::SERVICE_UNAVAILABLE,
            r#"{"error":"temporarily_unavailable"}"#
        )
        .unwrap(),
        DevicePoll::Retry
    );
}

#[test]
fn transient_backoff_preserves_longer_server_intervals() {
    assert_eq!(device_poll_backoff(5), 10);
    assert_eq!(device_poll_backoff(40), 60);
    assert_eq!(device_poll_backoff(90), 90);
    assert_eq!(device_poll_backoff(u64::MAX), u64::MAX);
}

#[tokio::test]
async fn a_device_sign_in_survives_disconnect_and_unavailability_with_the_same_code() {
    let (identity, seen, task) = spawn_device_identity(
        (200, device_start_body(1)),
        vec![
            (0, String::new()),
            (503, r#"{"error":"temporarily_unavailable"}"#.into()),
            (200, device_token_body()),
        ],
        true,
    )
    .await;
    let credentials = device_login(
        &test_http_client(),
        &identity,
        "deixic-code-cli",
        "llm_gateway:invoke sessions:read",
        PLAIN_REMOTE,
    )
    .await
    .expect("transient failures preserve the pending authorization");
    task.abort();
    assert_eq!(credentials.refresh, "refresh-1");
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen.iter()
            .filter(|form| form.contains_key("scope"))
            .count(),
        1
    );
    let polls: Vec<_> = seen
        .iter()
        .filter(|form| form.contains_key("device_code"))
        .collect();
    assert_eq!(polls.len(), 3);
    assert!(
        polls
            .iter()
            .all(|form| { form.get("device_code").map(String::as_str) == Some("device-secret") })
    );
    assert!(
        polls
            .iter()
            .all(|form| { form.get("client_id").map(String::as_str) == Some("deixic-code-cli") })
    );
}

#[tokio::test]
async fn a_pending_reply_cut_off_mid_body_polls_the_same_code_again() {
    let (identity, seen, task) = spawn_device_identity(
        (200, device_start_body(1)),
        vec![
            (1400, r#"{"error":"authorization_pe"#.into()),
            (200, device_token_body()),
        ],
        true,
    )
    .await;
    let credentials = device_login(
        &test_http_client(),
        &identity,
        "deixic-code-cli",
        "llm_gateway:invoke sessions:read",
        PLAIN_REMOTE,
    )
    .await
    .expect("a truncated pending reply is retried");
    task.abort();
    assert_eq!(credentials.refresh, "refresh-1");
    let seen = seen.lock().unwrap();
    let polls: Vec<_> = seen
        .iter()
        .filter(|form| form.contains_key("device_code"))
        .collect();
    assert_eq!(polls.len(), 2);
    assert!(
        polls
            .iter()
            .all(|form| { form.get("device_code").map(String::as_str) == Some("device-secret") })
    );
}

#[tokio::test]
async fn repeated_unavailability_expires_without_starting_another_authorization() {
    let mut start: Value = serde_json::from_str(&device_start_body(1)).unwrap();
    start["expires_in"] = Value::from(2);
    let (identity, seen, task) = spawn_device_identity(
        (200, start.to_string()),
        vec![(503, r#"{"error":"temporarily_unavailable"}"#.into())],
        true,
    )
    .await;
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        device_login(
            &test_http_client(),
            &identity,
            "deixic-code-cli",
            "s",
            PLAIN_REMOTE,
        ),
    )
    .await;
    task.abort();
    let error = result.expect("expiry bounds the retry loop").unwrap_err();
    assert!(error.to_string().contains("expired"));
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen.iter()
            .filter(|form| form.contains_key("scope"))
            .count(),
        1
    );
    assert!(
        seen.iter()
            .filter(|form| form.contains_key("device_code"))
            .count()
            <= 1
    );
}
