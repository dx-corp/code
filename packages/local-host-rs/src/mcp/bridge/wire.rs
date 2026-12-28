//! One newline-delimited JSON-RPC session. Never write diagnostics to stdout.
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::future::Future;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_FRAME: u64 = 1024 * 1024;

pub(super) async fn serve<R, W, F, Fut>(mut input: R, mut output: W, mut dispatch: F) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
    F: FnMut(Option<(String, Value)>) -> Fut,
    Fut: Future<Output = Result<Value>>,
{
    let mut initialized = false;
    let mut line = Vec::new();
    loop {
        line.clear();
        if (&mut input)
            .take(MAX_FRAME + 1)
            .read_until(b'\n', &mut line)
            .await?
            == 0
        {
            return Ok(());
        }
        ensure!(line.len() as u64 <= MAX_FRAME, "MCP frame exceeds 1 MiB");
        let request = serde_json::from_slice::<Value>(&line);
        let response = match request {
            Err(_) => error(&Value::Null, -32700, "Parse error"),
            Ok(r) if r["jsonrpc"] != "2.0" || !r["method"].is_string() => {
                error(&Value::Null, -32600, "Invalid Request")
            }
            Ok(r) if r.get("id").is_none() => continue,
            Ok(r) => {
                let id = &r["id"];
                let params = &r["params"];
                let result = match r["method"].as_str().unwrap_or_default() {
                    "initialize" if !initialized && params["protocolVersion"].is_string() => {
                        initialized = true;
                        let version = params["protocolVersion"]
                            .as_str()
                            .filter(|v| {
                                matches!(
                                    *v,
                                    "2025-11-25" | "2025-06-18" | "2025-03-26" | "2024-11-05"
                                )
                            })
                            .unwrap_or("2025-06-18");
                        Ok(
                            json!({"protocolVersion":version,"capabilities":{"tools":{}},"serverInfo":{"name":"deixic-code","version":env!("CARGO_PKG_VERSION")}}),
                        )
                    }
                    "ping" => Ok(json!({})),
                    _ if !initialized => Err((-32600, "Initialize first")),
                    "tools/list" => dispatch(None)
                        .await
                        .map_err(|_| (-32603, "Catalog unavailable")),
                    "tools/call" => {
                        let args = params
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        match params["name"].as_str() {
                            Some(name) if args.is_object() => {
                                dispatch(Some((name.to_owned(), args)))
                                    .await
                                    .map_err(|_| (-32602, "Tool unavailable or not approved"))
                            }
                            _ => Err((-32602, "Invalid tool parameters")),
                        }
                    }
                    _ => Err((-32601, "Method not found")),
                };
                match result {
                    Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
                    Err((code, message)) => error(id, code, message),
                }
            }
        };
        let mut bytes = serde_json::to_vec(&response)?;
        bytes.push(b'\n');
        output.write_all(&bytes).await?;
        output.flush().await?;
    }
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn protocol_orders_calls_and_hides_private_errors() {
        let requests = [
            json!({"id":0,"method":"tools/list"}),
            json!({"id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}),
            json!({"method":"notifications/initialized"}),
            json!({"id":2,"method":"tools/list"}),
            json!({"id":3,"method":"tools/call","params":{"name":"denied"}}),
            json!({"id":"four","method":"tools/call","params":{"name":"allowed","arguments":{"value":41}}}),
            json!({"id":5,"method":"tools/call","params":{"name":"allowed","arguments":false}}),
            json!({"method":"tools/call","params":{"name":"allowed"}}),
        ];
        let mut input = Vec::new();
        for mut request in requests {
            request["jsonrpc"] = json!("2.0");
            serde_json::to_writer(&mut input, &request).unwrap();
            input.push(b'\n');
        }
        let mut output = Vec::new();
        let mut count = 0;
        serve(input.as_slice(), &mut output, |call| {
            count += 1;
            async move {
                match call {
                    None => Ok(json!({"tools":[]})),
                    Some((name, args)) if name == "allowed" => Ok(args),
                    _ => anyhow::bail!("private error"),
                }
            }
        })
        .await
        .unwrap();
        let text = String::from_utf8(output).unwrap();
        let replies: Vec<Value> = text
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(count, 3);
        assert_eq!(replies.len(), 6);
        assert_eq!(replies[0]["error"]["code"], -32600);
        assert_eq!(replies[1]["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(replies[2]["result"]["tools"], json!([]));
        assert!(!text.contains("private error"));
        assert_eq!(replies[3]["error"]["code"], -32602);
        assert_eq!(replies[4]["result"]["value"], 41);
        assert_eq!(replies[4]["id"], "four");
        assert_eq!(replies[5]["error"]["code"], -32602);
    }

    #[tokio::test]
    async fn oversized_request_never_dispatches() {
        let input = vec![b'x'; MAX_FRAME as usize + 1];
        let result = serve(input.as_slice(), Vec::new(), |_| async {
            panic!("unexpected dispatch")
        })
        .await;
        assert!(result.is_err());
    }
}
