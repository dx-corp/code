//! Exercise the Chat Completions wire boundary with synthetic images and a loopback provider.
use super::*;
use serde_json::{Value, json};
use std::{io::Write, net::TcpListener, time::Duration};

const MODEL: &str = "deepseek-flash";
const IMAGE: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
const END: &str = "data: [DONE]\n\n";

fn chunk(calls: Value, finish: Option<&str>) -> String {
    let data = json!({
        "id":"chat-1", "object":"chat.completion.chunk","created":1,"model":MODEL,
        "choices":[{"index":0, "delta":{"tool_calls":calls}, "finish_reason":finish}]
    });
    format!("data: {data}\n\n")
}

fn action(index: usize, args: &str) -> Value {
    json!({"index":index,"id":format!("call-{index}"),"type":"function",
        "function":{"name":"point","arguments":args}})
}

// Capture the selected route on the wire. No credentials, desktop data or tools are involved.
fn fixture() -> (
    OpenAiClient,
    impl std::future::Future<Output = std::net::TcpStream>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let mut client = OpenAiClient::with_base_url("fixture", url)
        .unwrap()
        .with_route_provider("deepseek");
    client.client = reqwest::Client::builder().no_proxy().build().unwrap();
    let accept = async move {
        let listener = {
            listener.set_nonblocking(true).unwrap();
            tokio::net::TcpListener::from_std(listener).unwrap()
        };
        let (stream, _) = listener.accept().await.unwrap();
        tokio::task::spawn_blocking(move || {
            let mut stream = stream.into_std().unwrap();
            stream.set_nonblocking(false).unwrap();
            let request = read_complete_http_request(&mut stream);
            assert!(request.starts_with("POST /v1/chat/completions "));
            let body = captured_request_body(&request);
            assert_eq!(body["model"], MODEL);
            assert_eq!(body["stream"], true);
            assert_eq!(body["tools"][0]["function"]["name"], "point");
            assert_eq!(
                body["messages"][0]["content"][0]["image_url"]["url"],
                format!("data:image/png;base64,{IMAGE}")
            );
            stream
        })
        .await
        .unwrap()
    };
    (client, accept)
}

async fn open(client: &OpenAiClient) -> Result<CancellableStream> {
    let config = RequestConfig {
        model: MODEL.into(),
        tools: vec![Tool::new("point", "Mark a target").with_schema(json!({
            "type":"object", "properties":{"x":{"type":"integer"}}, "required":["x"]
        }))]
        .into(),
        ..Default::default()
    };
    let messages = [Message {
        role: Role::User,
        content: MessageContent::Blocks(vec![ContentBlock::Image {
            source: ImageSource::Base64 {
                media_type: "image/png".into(),
                data: IMAGE.into(),
                owner: None,
            },
        }]),
    }];
    client.stream_with_producer(&messages, &config).await
}

async fn replay(status: &str, body: &str) -> Vec<StreamEvent> {
    let (client, accept) = fixture();
    let respond = async {
        let mut stream = accept.await;
        write!(stream, "HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
    };
    let (response, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(open(&client), respond)
    })
    .await
    .unwrap();
    collect_stream_events(response.unwrap().into_receiver()).await
}

fn inputs(events: &[StreamEvent]) -> Vec<&Value> {
    events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::ContentBlockStart {
                block: ContentBlock::ToolUse { input, .. },
                ..
            } => Some(input),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn vision_tool_call_is_released_once_even_with_two_end_markers() {
    let body = chunk(json!([action(0, r#"{"x":23}"#)]), Some("tool_calls")) + END;
    let events = replay("200 OK", &body).await;
    assert_eq!(inputs(&events), [&json!({"x":23})]);
    assert!(matches!(
        events.last(),
        Some(StreamEvent::MessageStop {
            stop_reason: Some(StopReason::ToolUse)
        })
    ));
}

#[tokio::test]
async fn interleaved_arguments_stay_with_their_own_tool() {
    let body = chunk(json!([action(1, "{\"x\":"), action(0, "{\"x\":")]), None)
        + &chunk(
            json!([{"index":0,"function":{"arguments":"1}"}},{"index":1,"function":{"arguments":"2}"}}]),
            Some("tool_calls"),
        )
        + END;
    let events = replay("200 OK", &body).await;
    assert_eq!(inputs(&events), [&json!({"x":1}), &json!({"x":2})]);
}

#[tokio::test]
async fn malformed_or_truncated_batches_do_not_expose_even_the_valid_prefix() {
    let first = action(0, r#"{"x":1}"#);
    for body in [
        chunk(json!([first, action(1, "{")]), Some("tool_calls")) + END,
        chunk(json!([first, action(1, "null")]), Some("tool_calls")) + END,
        chunk(json!([first]), Some("length")) + END,
        chunk(json!([first]), Some("tool_calls")) + &chunk(json!([action(1, "{}")]), None) + END,
        chunk(json!([first]), None)
            + &chunk(json!([{"index":1,"function":{"arguments":123}}]), None)
            + &chunk(json!([]), Some("tool_calls"))
            + END,
        chunk(
            json!([first,{"index":1,"id":"call-0","function":{"name":"point","arguments":"{}"}}]),
            Some("tool_calls"),
        ) + END,
        chunk(json!([first]), Some("tool_calls")),
        chunk(json!([first]), None)
            + &chunk(json!([{"index":0,"id":"new"}]), Some("tool_calls"))
            + END,
    ] {
        let events = replay("200 OK", &body).await;
        assert!(inputs(&events).is_empty(), "{events:?}");
        assert!(matches!(
            events.last(),
            Some(StreamEvent::ProviderError { .. })
        ));
    }
}

#[tokio::test]
async fn http_errors_keep_their_class_and_never_offer_tools() {
    use ProviderStreamErrorKind::{ProviderDeclaredFailure, TransientProtocol};
    for (status, expected) in [
        ("401 Unauthorized", ProviderDeclaredFailure),
        ("429 Too Many Requests", TransientProtocol),
    ] {
        let events = replay(status, "{}").await;
        assert!(
            matches!(events.as_slice(), [StreamEvent::ProviderError { kind, .. }] if *kind == expected)
        );
    }
}

#[tokio::test]
async fn no_action_on_response_deadline() {
    let (client, accept) = fixture();
    let client = client.with_response_open_timeout_for_test(Duration::from_secs(2));
    let (result, _connection) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(open(&client), accept)
    })
    .await
    .unwrap();
    assert!(
        result
            .err()
            .unwrap()
            .to_string()
            .contains("headers timed out")
    );
}

#[tokio::test]
async fn cancel_after_finish_before_done_closes_the_producer_without_dispatch() {
    let (client, accept) = fixture();
    tokio::time::timeout(Duration::from_secs(5), async {
        let (result, _connection) = tokio::join!(open(&client), async {
            let mut stream = accept.await;
            let body = chunk(json!([action(0, r#"{"x":1}"#)]), Some("tool_calls"));
            let usage = json!({"id":"chat-1","object":"chat.completion.chunk","created":1,"model":MODEL,
                "choices":[],"usage":{"prompt_tokens":7,"completion_tokens":5}});
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n{body}data: {usage}\n\n"
            )
            .unwrap();
            stream
        });
        let mut response = result.unwrap();
        assert!(matches!(
            response.recv().await,
            Some(StreamEvent::MessageStart { .. })
        ));
        // A usage trailer proves that the producer has processed the finish marker.
        assert!(matches!(response.recv().await, Some(StreamEvent::Usage { .. })));
        response.cancel_and_wait().await.unwrap();
    })
    .await
    .unwrap();
}
