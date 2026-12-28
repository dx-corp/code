use std::time::Duration;

use prost::Message;

use super::wire;

pub(crate) fn protobuf_fixture() -> wire::ManagedSetup {
    wire::ManagedSetup {
        version: u64::MAX,
        issued_at: Some(prost_types::Timestamp {
            seconds: 1_800_000_000,
            nanos: 123,
        }),
        scope: Some(crate::public_protocol::Scope {
            organization_id: "org-a".into(),
            workspace_id: "workspace-a".into(),
        }),
        rules: vec![wire::ManagedRule {
            id: "rule".into(),
            title: "Review".into(),
            body_markdown: "Read the runbook.".into(),
            scope: 2,
        }],
        skills: vec![wire::ManagedSkillRef {
            id: "triage".into(),
            source: "catalog".into(),
            version: "3".into(),
            required: true,
        }],
        mcp: Some(wire::McpPolicy {
            mode: 2,
            servers: vec![wire::McpServerRef {
                name: "docs".into(),
                url_pattern: "https://docs.example.com/*".into(),
                transport: "http".into(),
            }],
        }),
        sandbox_policy_toml: "[network]\ndefault = \"deny\"\n".into(),
    }
}

pub(crate) fn protobuf_server(body: Vec<u8>) -> (String, std::thread::JoinHandle<()>) {
    protobuf_server_for(body, true)
}

pub(crate) fn protobuf_server_for(
    body: Vec<u8>,
    workspace_bound: bool,
) -> (String, std::thread::JoinHandle<()>) {
    protobuf_server_with_expectations(
        body,
        workspace_bound,
        "access-token",
        "org-a",
        "workspace-a",
    )
}

pub(crate) fn protobuf_server_for_session(
    body: Vec<u8>,
    session: &crate::credential_mode::PlatformSession,
) -> (String, std::thread::JoinHandle<()>) {
    protobuf_server_with_expectations(
        body,
        session.workspace_id.is_some(),
        &session.access_token,
        &session.organization_id,
        session.workspace_id.as_deref().unwrap_or_default(),
    )
}

fn protobuf_server_with_expectations(
    body: Vec<u8>,
    workspace_bound: bool,
    access_token: &str,
    organization_id: &str,
    workspace_id: &str,
) -> (String, std::thread::JoinHandle<()>) {
    let access_token = access_token.to_owned();
    let organization_id = organization_id.to_owned();
    let workspace_id = workspace_id.to_owned();
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
    let address = listener.local_addr().expect("address");
    let task = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("request");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        let mut request = Vec::new();
        let header_end = loop {
            let mut buffer = [0; 1024];
            let count = stream.read(&mut buffer).expect("read");
            assert!(count > 0);
            request.extend_from_slice(&buffer[..count]);
            if let Some(end) = request.windows(4).position(|part| part == b"\r\n\r\n") {
                break end + 4;
            }
        };
        let headers = String::from_utf8_lossy(&request[..header_end]).to_ascii_lowercase();
        assert!(headers.starts_with("post /deixicpublic.v1.deixicpublicservice/getclientsetup "));
        assert!(headers.contains("content-type: application/proto\r\n"));
        assert!(headers.contains("accept: application/proto\r\n"));
        assert!(headers.contains(&format!("authorization: bearer {access_token}\r\n")));
        assert!(headers.contains(&format!("x-organization-id: {organization_id}\r\n")));
        if workspace_bound {
            assert!(headers.contains(&format!("x-workspace-id: {workspace_id}\r\n")));
        } else {
            assert!(!headers.contains("x-workspace-id:"));
        }
        let length: usize = headers
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .expect("length")
            .parse()
            .expect("number");
        while request.len() < header_end + length {
            let mut buffer = [0; 1024];
            let count = stream.read(&mut buffer).expect("body");
            assert!(count > 0);
            request.extend_from_slice(&buffer[..count]);
        }
        // Decode the actual bytes crossing the HTTP boundary, not the request builder.
        let decoded =
            wire::GetManagedSetupRequest::decode(&request[header_end..]).expect("protobuf request");
        assert_eq!(
            decoded.scope.as_ref().unwrap().organization_id,
            organization_id
        );
        assert_eq!(
            decoded.scope.as_ref().unwrap().workspace_id,
            if workspace_bound {
                workspace_id.as_str()
            } else {
                ""
            }
        );
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/proto\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).expect("headers");
        stream.write_all(&body).expect("response");
    });
    (format!("http://{address}"), task)
}
