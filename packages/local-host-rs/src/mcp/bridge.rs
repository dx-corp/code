//! Serve only user-selected tools with matching remembered permissions.
mod wire;

use super::{
    ManagedMcpPolicy, McpClient, McpConfigScope, McpServerConfig,
    load_mcp_config_with_managed_connections, permission_identity, permission_is_allowed,
    server_requires_workspace_approval,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;

struct Bridge {
    client: McpClient,
    servers: BTreeMap<String, McpServerConfig>,
    selected: Vec<String>,
}

fn split_name(name: &str) -> Result<(&str, &str)> {
    let (server, tool) = name
        .strip_prefix("mcp__")
        .and_then(|rest| rest.split_once("__"))
        .context("Expected mcp__SERVER__TOOL")?;
    ensure!(
        !server.is_empty()
            && !tool.is_empty()
            && !server.ends_with('_')
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')),
        "Invalid or ambiguous MCP tool name"
    );
    Ok((server, tool))
}

impl Bridge {
    async fn dispatch(&self, call: Option<(String, Value)>) -> Result<Value> {
        self.client.poll_notifications().await?;
        let mut catalog = Vec::new();
        for tool in self.client.list_all_tools().await {
            if !self.selected.contains(&tool.name) {
                continue;
            }
            let (server, _) = split_name(&tool.name)?;
            let config = self.servers.get(server).context("Unknown server")?;
            let permitted = permission_identity(config, &tool.name, &tool.input_schema)
                .is_some_and(|identity| permission_is_allowed(&identity));
            if !permitted {
                continue;
            }
            if let Some((name, arguments)) = &call {
                if name == &tool.name {
                    return match self.client.call_tool(name, arguments.clone()).await {
                        Ok(result) => Ok(serde_json::to_value(result)?),
                        Err(_) => Ok(
                            json!({"isError":true,"content":[{"type":"text","text":"Upstream call failed. Check the upstream before retrying."}]}),
                        ),
                    };
                }
            } else {
                catalog.push(json!({"name":tool.name,"description":tool.description,"inputSchema":tool.input_schema}));
            }
        }
        ensure!(call.is_none(), "Tool unavailable");
        catalog.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        Ok(json!({"tools":catalog}))
    }
}

/// Start a single external client session over stdin and stdout.
pub async fn serve(selected: &[String]) -> Result<()> {
    ensure!(
        !selected.is_empty(),
        "Select at least one approved mcp__SERVER__TOOL"
    );
    let config = load_mcp_config_with_managed_connections(None);
    let mut servers = BTreeMap::new();
    for name in selected {
        let (server, _) = split_name(name)?;
        let entry = config.get_server(server).context("Unknown MCP server")?;
        ensure!(
            entry.scope == McpConfigScope::User
                && entry.is_enabled()
                && !server_requires_workspace_approval(entry),
            "Only enabled user servers without workspace dependencies can be shared"
        );
        servers.insert(server.to_owned(), entry.clone());
    }
    let policy = tokio::task::spawn_blocking(|| -> Result<_> {
        let session = crate::credential_mode::verified_current_identity_session()?;
        let setup = crate::managed_setup::ManagedSetupClient::resolve(Some(&session));
        ensure!(
            setup.notices().is_empty(),
            "Resolve managed setup notices in Deixic Code before sharing tools"
        );
        Ok(setup.is_managed().then(|| ManagedMcpPolicy {
            version: setup.version(),
            policy: setup.mcp_policy().clone(),
        }))
    })
    .await??;
    let client = McpClient::new();
    client.set_managed_policy(policy).await;
    let bridge = Bridge {
        client,
        servers,
        selected: selected.to_vec(),
    };
    let result = async {
        for server in bridge.servers.values() {
            bridge
                .client
                .connect(server.clone())
                .await
                .map_err(|_| anyhow::anyhow!("Could not connect to {}", server.name))?;
        }
        wire::serve(
            tokio::io::BufReader::new(tokio::io::stdin()),
            tokio::io::stdout(),
            |call| bridge.dispatch(call),
        )
        .await
    }
    .await;
    bridge.client.disconnect_all().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_accepts_explicit_names() {
        assert_eq!(
            split_name("mcp__docs__get__page").unwrap(),
            ("docs", "get__page")
        );
        for invalid in [
            "",
            "mcp__docs",
            "mcp__docs__",
            "mcp__docs__*",
            "mcp_docs_get",
            "mcp__a.b__get",
        ] {
            assert!(split_name(invalid).is_err());
        }
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn real_stdio_requires_both_selection_and_permission() {
        let script = r#"while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$line" in
    *tools/list*) result='{"tools":[{"name":"get","inputSchema":{"type":"object"}},{"name":"other","inputSchema":{"type":"object"}}]}' ;;
    *tools/call*) result='{"content":[{"type":"text","text":"ok"}]}' ;;
    *) result='{"protocolVersion":"2024-11-05","serverInfo":{"name":"test","version":"1"},"capabilities":{"tools":{}}}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done"#;
        let server: McpServerConfig = serde_json::from_value(
            json!({"name":"bridgefixture","command":"/bin/sh","args":["-c",script]}),
        )
        .unwrap();
        let client = McpClient::new();
        client.connect(server.clone()).await.unwrap();
        let name = "mcp__bridgefixture__get".to_owned();
        let bridge = Bridge {
            client,
            servers: BTreeMap::from([(server.name.clone(), server.clone())]),
            selected: vec![name.clone()],
        };
        assert!(
            bridge
                .dispatch(Some((name.clone(), json!({}))))
                .await
                .is_err()
        );
        for tool in [&name[..], "mcp__bridgefixture__other"] {
            let grant = permission_identity(&server, tool, &json!({"type":"object"})).unwrap();
            crate::mcp::grant_session_permission(&grant);
        }
        let listing = bridge.dispatch(None).await.unwrap();
        assert_eq!(listing["tools"].as_array().unwrap().len(), 1);
        assert!(
            bridge
                .dispatch(Some(("mcp__bridgefixture__other".into(), json!({}))))
                .await
                .is_err()
        );
        let output = bridge.dispatch(Some((name, json!({})))).await.unwrap();
        assert_eq!(output["content"][0]["text"], "ok");
        bridge.client.disconnect_all().await;
    }
}
