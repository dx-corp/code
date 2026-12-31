use super::*;

// Exercise pruning at the exact retry boundary, local to a single request.
tokio::task_local! {
    pub(super) static AFTER_RETRY_LOOKUP: Box<dyn Fn() + Send + Sync>;
}

#[tokio::test]
async fn authenticated_retry_pruned_after_lookup_cannot_restart_the_turn() {
    async fn post(state: &AppState, body: &Value) -> String {
        let body = body.to_string();
        let request = format!(
            "POST /api/native/turns HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer api-key\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let (mut client, server) = crate::tests::tcp_stream_pair().await;
        client.write_all(request.as_bytes()).await.unwrap();
        crate::handle_connection(server, state.clone())
            .await
            .unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).await.unwrap();
        response
    }

    let session = crate::tests::test_session_record("session-1");
    let created = session.created_at.clone();
    let state =
        crate::tests::test_app_state_with_sessions(HashMap::from([(session.id.clone(), session)]));
    let auth = AuthContext {
        unrestricted: true,
        source: AuthSource::StaticGatewayKey,
        ..Default::default()
    };
    let binding = binding_for(&state, &auth, "session-1", &created)
        .await
        .unwrap();
    let turns = state.native_turns.clone();
    // Hold the lane so no model can run, including on an accidental resubmission.
    turns.entries.lock().unwrap().lanes.insert(binding.lane());
    let body = serde_json::json!({
        "sessionId":"session-1","sessionCreatedAt":created,"turnId":"original",
        "request":{"model":"openai/fixture","messages":[{"role":"user","content":"once"}]}
    });
    assert!(post(&state, &body).await.starts_with("HTTP/1.1 200 "));
    let original = turns.next(&binding.lane()).unwrap();
    original.publish(serde_json::json!({"type":"done"}));
    let mut changed = body.clone();
    changed["request"]["messages"][0]["content"] = Value::String("different".into());
    assert!(post(&state, &changed).await.starts_with("HTTP/1.1 409 "));
    assert!(post(&state, &body).await.starts_with("HTTP/1.1 200 "));

    let expire = {
        let original = original.clone();
        move || {
            original.data.lock().unwrap().finished_at =
                Some(Instant::now() - RETENTION - Duration::from_secs(1));
        }
    };
    // Crossing the age limit alone still allows accept to rejoin a retained ID.
    let retained = AFTER_RETRY_LOOKUP
        .scope(Box::new(expire.clone()), post(&state, &body))
        .await;
    assert!(retained.starts_with("HTTP/1.1 200 "));
    original.data.lock().unwrap().finished_at = Some(Instant::now());

    let prune = {
        let turns = turns.clone();
        let request: ChatRequest = serde_json::from_value(body["request"].clone()).unwrap();
        move || {
            expire();
            turns
                .accept(
                    original.binding.clone(),
                    "pruner".into(),
                    request.clone(),
                    auth.clone(),
                    false,
                    None,
                )
                .unwrap();
        }
    };
    let retry = AFTER_RETRY_LOOKUP
        .scope(Box::new(prune), post(&state, &body))
        .await;
    assert!(retry.starts_with("HTTP/1.1 409 "));
    assert!(retry.contains("Accepted turn observation expired"));
    assert!(post(&state, &body).await.starts_with("HTTP/1.1 409 "));
    assert!(turns.find(&binding, "original").is_none());
    assert_eq!(
        turns.entries.lock().unwrap().accepted.get("original"),
        Some(&binding)
    );
    assert_eq!(turns.next(&binding.lane()).unwrap().id, "pruner");
    assert!(turns.next(&binding.lane()).is_none());
}

#[tokio::test]
async fn unauthenticated_owner_and_reused_session_generation_fail_closed() {
    let session = crate::tests::test_session_record("session-1");
    let generation = session.created_at.clone();
    let state =
        crate::tests::test_app_state_with_sessions(HashMap::from([("session-1".into(), session)]));
    assert_eq!(
        binding_for(&state, &AuthContext::default(), "session-1", &generation)
            .await
            .unwrap_err()
            .status,
        401
    );
    let auth = AuthContext {
        unrestricted: true,
        source: AuthSource::StaticGatewayKey,
        ..Default::default()
    };
    assert!(
        binding_for(&state, &auth, "session-1", &generation)
            .await
            .is_ok()
    );
    assert_eq!(
        binding_for(&state, &auth, "session-1", "reused-generation")
            .await
            .unwrap_err()
            .status,
        404
    );
}

#[tokio::test]
async fn native_turn_checks_vision_once_and_keeps_checking_each_image() {
    use base64::Engine;
    let session = crate::tests::test_session_record("session-1");
    let created_at = session.created_at.clone();
    let mut state =
        crate::tests::test_app_state_with_sessions(HashMap::from([(session.id.clone(), session)]));
    let auth = AuthContext {
        unrestricted: true,
        source: AuthSource::StaticGatewayKey,
        ..Default::default()
    };
    let binding = binding_for(&state, &auth, "session-1", &created_at)
        .await
        .unwrap();
    // Occupy the lane so acceptance queues the request without running a model.
    state
        .native_turns
        .entries
        .lock()
        .unwrap()
        .lanes
        .insert(binding.lane());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    Arc::make_mut(&mut state.config).llm_gateway_models_url =
        Some(format!("http://{}/models", listener.local_addr().unwrap()));
    let calls = Arc::new(AtomicU64::new(0));
    let counter = calls.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_request_head(&mut stream, &mut Vec::new())
                .await
                .unwrap();
            let vision = counter.fetch_add(1, Ordering::SeqCst) < 2;
            let catalog = serde_json::json!({"models":[{
                "provider":"openai", "id":"fixture", "capabilities":{"supports_vision":vision}
            }]});
            stream
                .write_all(&json_response(200, &catalog))
                .await
                .unwrap();
        }
    });

    let images: Vec<_> = (0..6u8).map(|i| serde_json::json!({
        "fileName":format!("{i}.png"), "mimeType":"image/png", "content":BASE64_STANDARD.encode([i])
    })).collect();
    let body = serde_json::json!({
        "sessionId":"session-1", "sessionCreatedAt":created_at, "turnId":"photos",
        "request":{"model":"openai/fixture","messages":[{
            "role":"user","content":"inspect","attachments":images
        }]}
    })
    .to_string();
    let mut initial = format!(
        "POST /api/native/turns HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes();
    let head = crate::http::parse_request_head(&initial).unwrap();
    let (_client, mut stream) = crate::tests::tcp_stream_pair().await;
    let accepted = handle_endpoint(&mut stream, &mut initial, &head, &state, auth)
        .await
        .unwrap();
    assert_eq!(accepted["state"], "queued");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let turn = state.native_turns.find(&binding, "photos").unwrap();
    let mut request = execution_request(&state, &turn).await.unwrap();
    let files = &mut request.messages.last_mut().unwrap().attachments;
    assert_eq!(files.len(), 6);
    for (i, file) in files.iter().enumerate() {
        assert_eq!(file.content.as_deref(), images[i]["content"].as_str());
    }

    files[5].file_name = Some("bad.txt".into());
    let error = validate_attachments(&request, &state, "openai/fixture")
        .await
        .unwrap_err();
    assert!(error.message.contains("Image filename"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    // A later turn must see the catalog withdrawing vision support.
    request.messages.last_mut().unwrap().attachments.pop();
    let error = validate_attachments(&request, &state, "openai/fixture")
        .await
        .unwrap_err();
    assert!(error.message.contains("does not support image input"));
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    server.abort();
}

#[tokio::test]
async fn attachment_admission_rejects_omitted_or_unconsumed_bytes_and_native_truncation() {
    use base64::Engine;
    let state = crate::tests::test_app_state_with_sessions(HashMap::new());
    for attachment in [
        serde_json::json!({"fileName":"missing.txt","contentOmitted":true}),
        serde_json::json!({"fileName":"binary.pdf","content":BASE64_STANDARD.encode([0xff,0xfe])}),
        serde_json::json!({"fileName":"oversized.txt","content":BASE64_STANDARD.encode("x".repeat(100_001))}),
    ] {
        let request:ChatRequest=serde_json::from_value(serde_json::json!({"messages":[{"role":"user","content":"inspect","attachments":[attachment]}]})).unwrap();
        assert!(
            validate_attachments(&request, &state, "provider/model")
                .await
                .is_err()
        );
    }
    let extracted:ChatRequest=serde_json::from_value(serde_json::json!({"messages":[{"role":"user","content":"inspect","attachments":[{"fileName":"binary.pdf","content":BASE64_STANDARD.encode([0xff,0xfe]),"extractedText":"actual extracted text"}]}]})).unwrap();
    assert!(
        validate_attachments(&extracted, &state, "provider/model")
            .await
            .is_ok()
    );
}

#[test]
fn prompt_text_limit_is_independent_of_attachment_wire_budget() {
    let request: ChatRequest = serde_json::from_value(
        serde_json::json!({"messages":[{"role":"user","content":"x".repeat(64*1024+1)}]}),
    )
    .unwrap();
    assert_eq!(
        validate_request(&request, "session-1").unwrap_err().status,
        400
    );
}

#[test]
fn discuss_rejects_client_tools_before_turn_acceptance() {
    let request: ChatRequest = serde_json::from_value(serde_json::json!({
        "messages":[{"role":"user","content":"discuss"}],
        "interactionMode":"discuss",
        "tools":[{"name":"write_file","description":"write","parameters":{}}]
    }))
    .unwrap();
    assert!(validate_request(&request, "session-1").is_err());
}

#[tokio::test]
async fn acceptance_cannot_replay_a_prompt_on_a_restarted_gateway() {
    let previous = NativeTurnRuntime::default();
    let session = crate::tests::test_session_record("session-1");
    let created_at = session.created_at.clone();
    let state =
        crate::tests::test_app_state_with_sessions(HashMap::from([(session.id.clone(), session)]));
    let auth = AuthContext {
        unrestricted: true,
        source: AuthSource::StaticGatewayKey,
        ..Default::default()
    };
    let body = serde_json::json!({
        "gatewayEpoch":previous.gateway_epoch(), "sessionId":"session-1",
        "sessionCreatedAt":created_at, "turnId":"retry-after-restart",
        "request":{"messages":[{"role":"user","content":"execute once"}]}
    })
    .to_string();
    let mut initial = format!(
        "POST /api/native/turns HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    )
    .into_bytes();
    let head = crate::http::parse_request_head(&initial).unwrap();
    let (_client, mut stream) = crate::tests::tcp_stream_pair().await;
    let result = handle_endpoint(&mut stream, &mut initial, &head, &state, auth.clone()).await;
    assert_eq!(result.unwrap_err().status, 409);
    assert!(
        state
            .native_turns
            .entries
            .lock()
            .unwrap()
            .accepted
            .is_empty()
    );
    assert!(
        state.sessions.lock().await.sessions["session-1"]
            .messages
            .is_empty()
    );

    // Keep the execution lane occupied so acceptance can be tested without model calls.
    let binding = binding_for(&state, &auth, "session-1", &created_at)
        .await
        .unwrap();
    let request: ChatRequest = serde_json::from_value(serde_json::json!({
        "messages":[{"role":"user","content":"existing prompt"}]
    }))
    .unwrap();
    state
        .native_turns
        .accept(
            binding.clone(),
            "existing-turn".into(),
            request,
            auth.clone(),
            false,
            None,
        )
        .unwrap();
    state.native_turns.next(&binding.lane()).unwrap();
    let mut body: Value = serde_json::from_str(&body).unwrap();
    body["gatewayEpoch"] = Value::String(state.native_turns.gateway_epoch().into());
    let body = body.to_string();
    let mut initial = format!(
        "POST /api/native/turns HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    )
    .into_bytes();
    let head = crate::http::parse_request_head(&initial).unwrap();
    let accepted = handle_endpoint(&mut stream, &mut initial, &head, &state, auth)
        .await
        .unwrap();
    assert_eq!(accepted["turnId"], "retry-after-restart");
    assert_eq!(accepted["state"], "queued");
    assert!(
        state.sessions.lock().await.sessions["session-1"]
            .messages
            .is_empty()
    );
    assert!(validate_gateway_epoch(None, &state).is_ok());
}

#[tokio::test]
async fn bound_approval_cannot_rebind_to_another_session() {
    let first = crate::tests::test_session_record("session-1");
    let second = crate::tests::test_session_record("session-2");
    let created_at = first.created_at.clone();
    let state = crate::tests::test_app_state_with_sessions(HashMap::from([
        (first.id.clone(), first),
        (second.id.clone(), second),
    ]));
    let auth = AuthContext {
        unrestricted: true,
        source: AuthSource::StaticGatewayKey,
        ..Default::default()
    };
    let binding = binding_for(&state, &auth, "session-1", &created_at)
        .await
        .unwrap();
    let request: ChatRequest = serde_json::from_value(
        serde_json::json!({"messages":[{"role":"user","content":"implement"}]}),
    )
    .unwrap();
    state
        .native_turns
        .accept(
            binding,
            "turn-approval".into(),
            request,
            auth.clone(),
            false,
            None,
        )
        .unwrap();
    let mut input = NativeApprovalBinding {
        gateway_epoch: Some(state.native_turns.gateway_epoch().into()),
        session_id: "session-1".into(),
        session_created_at: created_at,
        turn_id: "turn-approval".into(),
        generation: 1,
    };
    assert!(bound_approval_turn(&state, &auth, &input).await.is_ok());
    input.session_id = "session-2".into();
    assert!(bound_approval_turn(&state, &auth, &input).await.is_err());
}

#[tokio::test]
async fn omitted_native_binding_cannot_dispatch_an_approval_after_stop() {
    let session = crate::tests::test_session_record("session-1");
    let created_at = session.created_at.clone();
    let state =
        crate::tests::test_app_state_with_sessions(HashMap::from([(session.id.clone(), session)]));
    let auth = AuthContext {
        unrestricted: true,
        source: AuthSource::StaticGatewayKey,
        ..Default::default()
    };
    let binding = binding_for(&state, &auth, "session-1", &created_at)
        .await
        .unwrap();
    let request: ChatRequest = serde_json::from_value(
        serde_json::json!({"messages":[{"role":"user","content":"implement"}]}),
    )
    .unwrap();
    let turn = state
        .native_turns
        .accept(
            binding.clone(),
            "turn-approval".into(),
            request,
            auth.clone(),
            false,
            None,
        )
        .unwrap()
        .turn;
    state.native_turns.next(&binding.lane()).unwrap();
    turn.publish(
        serde_json::json!({"type":"action_approval_required","request":{"id":"approval-1"}}),
    );
    let generation = turn.snapshot(&state.native_turns.epoch, 0, Vec::new())["generation"]
        .as_u64()
        .unwrap();
    let (sender, mut receiver) = mpsc::unbounded_channel();
    state
        .pending_tool_responses
        .lock()
        .await
        .insert("approval-1".into(), sender);
    state
        .pending_tool_response_sessions
        .lock()
        .await
        .insert("approval-1".into(), turn.pending_request_owner());
    let mut bound_payload = serde_json::json!({
        "kind":"approval", "decision":"approved", "nativeTurn":{
            "sessionId":"session-1", "sessionCreatedAt":created_at,
            "turnId":"turn-approval", "generation":generation
        }
    });
    bound_payload["nativeTurn"]["generation"] = Value::from(generation + 1);
    let wrong_body = bound_payload.to_string();
    let mut wrong_initial = format!("POST /api/pending-requests/approval-1/resume HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}", wrong_body.len(), wrong_body).into_bytes();
    let wrong_head = crate::http::parse_request_head(&wrong_initial).unwrap();
    let (_client, mut wrong_stream) = crate::tests::tcp_stream_pair().await;
    let wrong_response = crate::sessions::handle_pending_request_resume_endpoint(
        &mut wrong_stream,
        &mut wrong_initial,
        &wrong_head,
        &state,
        &auth,
    )
    .await;
    assert!(
        String::from_utf8(wrong_response)
            .unwrap()
            .starts_with("HTTP/1.1 409")
    );
    assert!(receiver.try_recv().is_err());
    bound_payload["nativeTurn"]["generation"] = Value::from(generation);
    let bound_body = bound_payload.to_string();
    let mut bound_initial = format!("POST /api/pending-requests/approval-1/resume HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}", bound_body.len(), bound_body).into_bytes();
    let bound_head = crate::http::parse_request_head(&bound_initial).unwrap();
    let (_client, mut bound_stream) = crate::tests::tcp_stream_pair().await;
    let response = crate::sessions::handle_pending_request_resume_endpoint(
        &mut bound_stream,
        &mut bound_initial,
        &bound_head,
        &state,
        &auth,
    )
    .await;
    assert!(
        String::from_utf8(response)
            .unwrap()
            .starts_with("HTTP/1.1 200")
    );
    let decision = receiver.try_recv().unwrap();
    assert_eq!(decision.0, "approval-1");
    assert!(decision.1);
    assert!(decision.2.is_none());
    let (sender, mut receiver) = mpsc::unbounded_channel();
    state
        .pending_tool_responses
        .lock()
        .await
        .insert("approval-1".into(), sender);
    state
        .pending_tool_response_sessions
        .lock()
        .await
        .insert("approval-1".into(), turn.pending_request_owner());
    turn.stop(generation).unwrap();
    let body = r#"{"kind":"approval","decision":"approved"}"#;
    let mut initial = format!("POST /api/pending-requests/approval-1/resume HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}", body.len(), body).into_bytes();
    let head = crate::http::parse_request_head(&initial).unwrap();
    let (_client, mut stream) = crate::tests::tcp_stream_pair().await;
    let response = crate::sessions::handle_pending_request_resume_endpoint(
        &mut stream,
        &mut initial,
        &head,
        &state,
        &auth,
    )
    .await;
    assert!(
        String::from_utf8(response)
            .unwrap()
            .starts_with("HTTP/1.1 409")
    );
    assert!(receiver.try_recv().is_err());
    assert!(
        state
            .pending_tool_responses
            .lock()
            .await
            .contains_key("approval-1")
    );
}

#[tokio::test]
async fn old_epoch_control_is_rejected_before_any_owner_mutation() {
    let state = crate::tests::test_app_state_with_sessions(HashMap::new());
    let auth = AuthContext {
        unrestricted: true,
        source: AuthSource::StaticGatewayKey,
        ..Default::default()
    };
    let body = serde_json::json!({"gatewayEpoch":"old-epoch","sessionId":"session","sessionCreatedAt":"created","turnId":"turn","generation":1,"operation":"stop"}).to_string();
    let mut initial = format!("POST /api/native/turns/turn/control HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}", body.len(), body).into_bytes();
    let head = crate::http::parse_request_head(&initial).unwrap();
    let (_client, mut stream) = crate::tests::tcp_stream_pair().await;
    let response = handle_endpoint(&mut stream, &mut initial, &head, &state, auth).await;
    assert_eq!(response.unwrap_err().status, 409);
    assert!(state.native_turns.entries.lock().unwrap().turns.is_empty());
}

#[tokio::test]
async fn stop_during_governed_http_observation_retains_terminal_saved_changes() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let _guard = crate::tests::ENV_LOCK.lock().await;
    let directory = tempfile::tempdir().unwrap();
    let mut session = crate::tests::test_session_record("session");
    session.created_at = "created".into();
    session.owner = Some("human".into());
    session.organization_id = Some("org".into());
    session.workspace_id = Some("workspace".into());
    session.messages = vec![serde_json::json!({"role":"user","content":"edit"})];
    let mut state =
        crate::tests::test_app_state_with_sessions(HashMap::from([("session".into(), session)]));
    let mut config = (*state.config).clone();
    config.session_store_path = directory.path().join("sessions.json");
    state.config = Arc::new(config);
    let auth = AuthContext {
        subject: Some("human".into()),
        organization_id: Some("org".into()),
        workspace_id: Some("workspace".into()),
        source: AuthSource::IdentityJwt,
        ..Default::default()
    };
    let binding = binding_for(&state, &auth, "session", "created")
        .await
        .unwrap();
    let request =
        serde_json::from_value(serde_json::json!({"messages":[{"role":"user","content":"edit"}]}))
            .unwrap();
    let accepted = state
        .native_turns
        .accept(binding.clone(), "turn".into(), request, auth, false, None)
        .unwrap();
    state.native_turns.next(&binding.lane()).unwrap();
    let generation = accepted.turn.data.lock().unwrap().generation;
    let admission: crate::governed_native::Admission = serde_json::from_value(serde_json::json!({"admissionId":"admission","organizationId":"org","workspaceId":"workspace","subject":"human","runnerSessionId":"runner","applicationId":"deixic","agentId":"maestro","actorId":"human","gatewayEpoch":state.native_turns.gateway_epoch(),"nativeSessionId":"session","nativeSessionCreatedAt":"created","nativeTurnId":"turn","requestSha256":"digest","state":"active","expiresAt":"2100-01-01T00:00:00Z"})).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let path = directory.path().join("descriptor");
    let expiry = chrono::Utc::now().timestamp() + 300;
    let descriptor = serde_json::json!({"version":1,"organizationId":"org","workspaceId":"workspace","runnerSessionId":"runner","gateway":{"token":"gateway-token","expiresAtEpochSeconds":expiry},"toolExecution":{"baseUrl":origin,"platformBaseUrl":origin,"token":"tool-token","expiresAtEpochSeconds":expiry},"refresh":null});
    std::fs::write(&path, descriptor.to_string()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
    }
    let old_descriptor = env::var_os("MAESTRO_NATIVE_CODE_DESCRIPTOR_FILE");
    let old_gateway = env::var_os("MAESTRO_EVALOPS_ACCESS_TOKEN_FILE");
    env::set_var("MAESTRO_NATIVE_CODE_DESCRIPTOR_FILE", &path);
    env::set_var(
        "MAESTRO_EVALOPS_ACCESS_TOKEN_FILE",
        directory.path().join("gateway"),
    );
    let client = crate::governed_native::Client::from_env().unwrap();
    let key =
        maestro_runtime_contracts::native_code::checkpoint_key("org", "workspace", "admission");
    let (observing_sender, observing) = tokio::sync::oneshot::channel();
    let (complete, completion) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let mut execution = Value::Null;
        let mut observing_sender = Some(observing_sender);
        let mut completion = Some(completion);
        for index in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0u8; 1024];
            let body = loop {
                let count = socket.read(&mut buffer).await.unwrap();
                assert_ne!(count, 0);
                bytes.extend_from_slice(&buffer[..count]);
                let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") else {
                    continue;
                };
                let header = std::str::from_utf8(&bytes[..end])
                    .unwrap()
                    .to_ascii_lowercase();
                let length: usize = header
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                if bytes.len() < end + 4 + length {
                    continue;
                }
                assert!(header.contains("authorization: bearer tool-token"));
                assert!(header.contains(if index == 0 {
                    "/executetool "
                } else {
                    "/gettoolexecution "
                }));
                break serde_json::from_slice::<Value>(&bytes[end + 4..end + 4 + length]).unwrap();
            };
            if index == 0 {
                execution = body;
                execution["id"] = serde_json::json!("execution");
                execution["state"] = serde_json::json!("TOOL_EXECUTION_STATE_RUNNING");
            } else {
                assert_eq!(body["id"], "execution");
                observing_sender.take().unwrap().send(()).unwrap();
                completion.take().unwrap().await.unwrap();
                execution["state"] = serde_json::json!("TOOL_EXECUTION_STATE_SUCCEEDED");
                execution["output"] = serde_json::json!({"safeOutput":{"nativeCheckpointKey":key,"nativeChanges":{"availability":"ready","files":[{"path":"saved.txt","kind":"created","availability":"patch","beforeContent":null,"afterContent":"saved after Stop"}]}}});
            }
            let response = serde_json::json!({"execution":execution}).to_string();
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).as_bytes()).await.unwrap();
        }
    });
    let task_state = state.clone();
    let owner = accepted.turn.clone();
    let task = tokio::spawn(async move {
        crate::dex_chat::drive_governed_tool_for_test(
            &task_state,
            &client,
            &admission,
            owner,
            "session:created:1",
            &serde_json::json!({"command":"write file"}),
        )
        .await
    });
    observing.await.unwrap();
    accepted.turn.stop(generation).unwrap();
    assert!(accepted.turn.cancel.is_cancelled());
    assert!(
        !task.is_finished(),
        "Stop discarded the in-flight receipt observer"
    );
    complete.send(()).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), task).await;
    match old_descriptor {
        Some(value) => env::set_var("MAESTRO_NATIVE_CODE_DESCRIPTOR_FILE", value),
        None => env::remove_var("MAESTRO_NATIVE_CODE_DESCRIPTOR_FILE"),
    }
    match old_gateway {
        Some(value) => env::set_var("MAESTRO_EVALOPS_ACCESS_TOKEN_FILE", value),
        None => env::remove_var("MAESTRO_EVALOPS_ACCESS_TOKEN_FILE"),
    }
    result.unwrap().unwrap().unwrap();
    server.await.unwrap();
    let (stored, valid) = load_session_store(&state.config.session_store_path).await;
    assert!(valid);
    let saved = crate::governed_changes::saved(&stored.sessions["session"], 0).unwrap();
    assert_eq!(saved["toolExecutionId"], "execution");
    assert_eq!(
        saved["changes"]["files"][0]["afterContent"],
        "saved after Stop"
    );
}

#[tokio::test]
#[ignore = "manual loopback latency measurement"]
async fn native_turn_delivery_latency() {
    use crate::chat_output::send_chat_event;
    use serde_json::json;

    async fn exchange(request: reqwest::RequestBuilder) -> Value {
        request
            .header("x-maestro-api-key", "api-key")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    for tools in [0u64, 48, 192] {
        for stop in [false, true] {
            let session = crate::tests::test_session_record("session-1");
            let created = session.created_at.clone();
            let state = crate::tests::test_app_state_with_sessions(HashMap::from([(
                session.id.clone(),
                session,
            )]));
            let auth = AuthContext {
                unrestricted: true,
                source: AuthSource::StaticGatewayKey,
                ..Default::default()
            };
            let binding = binding_for(&state, &auth, "session-1", &created)
                .await
                .unwrap();
            // Hold the execution lane so the sole writer is the synthetic actor below.
            state
                .native_turns
                .entries
                .lock()
                .unwrap()
                .lanes
                .insert(binding.lane());
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/api/native/turns", listener.local_addr().unwrap());
            let turns = state.native_turns.clone();
            let server = tokio::spawn(async move {
                loop {
                    let (socket, _) = listener.accept().await.unwrap();
                    crate::handle_connection(socket, state.clone())
                        .await
                        .unwrap();
                }
            });
            let client = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap();
            let read = |after| {
                client.get(format!(
                    "{url}/test?sessionId=session-1&sessionCreatedAt={created}&after={after}"
                ))
            };
            let submit = client.post(&url).json(&json!({
                "sessionId":"session-1","sessionCreatedAt":created,"turnId":"test",
                "request":{"model":"openai/fixture","messages":[{"role":"user","content":"inspect"}]}
            }));
            let start = Instant::now();
            assert_eq!(exchange(submit).await["state"], "queued");
            let mut writer = NativeTurnOutput(turns.next(&binding.lane()).unwrap());
            for i in 0..tools {
                let event = json!({
                    "type":"tool_execution_end", "toolCallId":format!("call-{i}"),
                    "result":{"content":"x".repeat(2048)}
                });
                send_chat_event(&mut writer, &event).await.unwrap();
            }
            send_chat_event(
                &mut writer,
                &json!({"type":"action_approval_required","request":{"id":"approval"}}),
            )
            .await
            .unwrap();
            let initial = exchange(read(0)).await;
            assert_eq!(initial["resetRequired"], tools == 192);
            let mut cursor = tools + 1;
            assert_eq!(initial["sequence"], cursor);
            let mut reads = vec![];
            for i in 1..=96 {
                let update = json!({
                    "type":"message_update", "message":{"role":"assistant","content":"m".repeat(32*i)}
                });
                send_chat_event(&mut writer, &update).await.unwrap();
                if i % 16 == 0 {
                    let sent = Instant::now();
                    let page = exchange(read(cursor)).await;
                    reads.push(sent.elapsed().as_micros());
                    assert_eq!(page["resetRequired"], false);
                    assert_eq!(page["pendingApprovals"][0]["request"]["id"], "approval");
                    assert_eq!(
                        page["projectionEvents"].as_array().unwrap().len() as u64,
                        tools + 2
                    );
                    assert_eq!(page["events"].as_array().unwrap().len(), 16);
                    assert_eq!(page["events"][0]["sequence"], cursor + 1);
                    cursor += 16;
                    assert_eq!(page["sequence"], cursor);
                }
            }
            let idle = Instant::now();
            let caught_up = exchange(read(cursor)).await;
            let finish = Instant::now();
            assert_eq!(caught_up["events"], json!([]));
            assert_eq!(caught_up["sequence"], cursor);
            if stop {
                let ack = exchange(client.post(format!("{url}/test/control")).json(&json!({
                    "sessionId":"session-1","sessionCreatedAt":created,"generation":initial["generation"],"operation":"stop"
                }))).await;
                assert_eq!(ack["state"], "stopping");
                assert!(writer.0.cancel.is_cancelled());
            }
            send_chat_event(&mut writer, &json!({"type":"done"}))
                .await
                .unwrap();
            let terminal = exchange(read(cursor)).await;
            let end = Instant::now();
            assert_eq!(
                terminal["state"],
                if stop { "cancelled" } else { "completed" }
            );
            assert_eq!(terminal["pendingApprovals"], json!([]));
            assert_eq!(
                terminal["events"],
                json!([{"sequence":cursor+1,"event":{"type":"done"}}])
            );
            reads.sort_unstable();
            eprintln!(
                "tools={tools} stop={stop} total_us={} read_us={} idle_us={} terminal_us={}",
                (end - start).as_micros(),
                (reads[2] + reads[3]) / 2,
                (finish - idle).as_micros(),
                (end - finish).as_micros()
            );
            server.abort();
        }
    }
}
