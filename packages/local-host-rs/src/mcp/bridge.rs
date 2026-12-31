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
use std::sync::Arc;
use std::time::Duration;

struct Bridge {
    client: McpClient,
    servers: BTreeMap<String, McpServerConfig>,
    selected: Vec<String>,
    authority: AuthorityResolver,
}

struct BridgeAuthority {
    policy: ManagedMcpPolicy,
    config: super::McpConfig,
}

type AuthorityResolver = Arc<dyn Fn() -> Result<BridgeAuthority> + Send + Sync>;

fn fresh_managed_policy(
    setup: &crate::managed_setup::ManagedSetupClient,
) -> Result<ManagedMcpPolicy> {
    ensure!(
        setup.origin() == crate::managed_setup::ManagedSetupOrigin::Fetched
            && !setup.served_from_cache()
            && setup.is_managed()
            && setup.notices().is_empty(),
        "Deixic managed setup is not freshly verified for this tenant"
    );
    Ok(ManagedMcpPolicy {
        version: setup.version(),
        policy: setup.mcp_policy().clone(),
    })
}

fn production_authority(session: crate::credential_mode::PlatformSession) -> AuthorityResolver {
    Arc::new(move || {
        #[cfg(target_os = "linux")]
        let (session, fetch) = {
            let (verified, tls) =
                crate::credential_mode::verified_identity_session_matches(&session)?;
            (
                verified,
                crate::managed_setup::prepare_managed_setup_fetch(tls),
            )
        };
        #[cfg(not(target_os = "linux"))]
        // Both HTTP clients load the system trust store. Overlap that local
        // work, but send no setup request until Identity verifies the session.
        let (session, fetch) = std::thread::scope(|scope| -> Result<_> {
            let transport = std::thread::Builder::new().spawn_scoped(scope, || {
                crate::managed_setup::prepare_managed_setup_fetch(Default::default())
            });
            let (verified, _) =
                crate::credential_mode::verified_identity_session_matches(&session)?;
            let fetch = match transport {
                Ok(worker) => worker
                    .join()
                    .map_err(|_| anyhow::anyhow!("Setup client preparation failed"))?,
                Err(_) => crate::managed_setup::prepare_managed_setup_fetch(Default::default()),
            };
            Ok((verified, fetch))
        })?;
        let setup = crate::managed_setup::ManagedSetupClient::resolve_with(
            Some(&session),
            None,
            0,
            Duration::ZERO,
            fetch,
        );
        Ok(BridgeAuthority {
            policy: fresh_managed_policy(&setup)?,
            config: load_mcp_config_with_managed_connections(None),
        })
    })
}

async fn resolve_authority(resolver: &AuthorityResolver) -> Result<BridgeAuthority> {
    let resolver = Arc::clone(resolver);
    tokio::task::spawn_blocking(move || resolver()).await?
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
    async fn refresh_authority(&self) -> Result<BTreeMap<String, McpServerConfig>> {
        let snapshot = resolve_authority(&self.authority).await?;
        self.client.set_managed_policy(Some(snapshot.policy)).await;
        let mut current = BTreeMap::new();
        for (name, connected) in &self.servers {
            let server = snapshot
                .config
                .get_server(name)
                .with_context(|| format!("MCP server `{name}` is no longer configured"))?;
            ensure!(
                server.scope == McpConfigScope::User,
                "MCP server `{name}` is no longer a user server"
            );
            ensure!(server.is_enabled(), "MCP server `{name}` is disabled");
            ensure!(
                !server_requires_workspace_approval(server),
                "MCP server `{name}` now requires workspace approval"
            );
            ensure!(
                server == connected,
                "MCP server `{name}` changed after the bridge connected"
            );
            self.client.enforce_managed_policy(server).await?;
            current.insert(name.clone(), server.clone());
        }
        Ok(current)
    }

    async fn dispatch(&self, call: Option<(String, Value)>) -> Result<Value> {
        // formal: begin mcp_bridge_revocation/McpBridgeRevocation.Dispatch
        let servers = self.refresh_authority().await?;
        self.client.poll_notifications().await?;
        let tools = self.client.list_all_tools().await;
        // Polling may reconnect and fetch metadata. For an actual call, take
        // a fresh decision after that work, before checking tool permission.
        let servers = if call.is_some() {
            self.refresh_authority().await?
        } else {
            servers
        };
        let mut catalog = Vec::new();
        for tool in tools {
            // Only a listing needs the other tools' fingerprints and grants.
            if call.as_ref().is_some_and(|(name, _)| name != &tool.name)
                || !self.selected.contains(&tool.name)
            {
                continue;
            }
            let (server, _) = split_name(&tool.name)?;
            let config = servers.get(server).context("Unknown server")?;
            let permitted = permission_identity(config, &tool.name, &tool.input_schema)
                .is_some_and(|identity| permission_is_allowed(&identity));
            if !permitted {
                continue;
            }
            if let Some((name, arguments)) = call {
                return match self.client.call_tool(&name, arguments).await {
                    Ok(result) => Ok(serde_json::to_value(result)?),
                    Err(_) => Ok(
                        json!({"isError":true,"content":[{"type":"text","text":"Upstream call failed. Check the upstream before retrying."}]}),
                    ),
                };
            }
            catalog.push(json!({"name":tool.name,"description":tool.description,"inputSchema":tool.input_schema}));
        }
        ensure!(call.is_none(), "Tool unavailable");
        catalog.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        Ok(json!({"tools":catalog}))
        // formal: end mcp_bridge_revocation/McpBridgeRevocation.Dispatch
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
    let session =
        tokio::task::spawn_blocking(crate::credential_mode::verified_current_identity_session)
            .await??;
    let client = McpClient::new();
    let bridge = Bridge {
        client,
        servers,
        selected: selected.to_vec(),
        authority: production_authority(session),
    };
    let result = async {
        bridge.refresh_authority().await?;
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

    fn authority_with_policy(
        server: &McpServerConfig,
        policy: crate::managed_setup::McpPolicy,
    ) -> AuthorityResolver {
        let server = server.clone();
        Arc::new(move || {
            Ok(BridgeAuthority {
                policy: ManagedMcpPolicy {
                    version: 1,
                    policy: policy.clone(),
                },
                config: crate::mcp::McpConfig {
                    servers: vec![server.clone()],
                    issues: Vec::new(),
                },
            })
        })
    }

    fn open_authority(server: &McpServerConfig) -> AuthorityResolver {
        authority_with_policy(
            server,
            crate::managed_setup::McpPolicy {
                mode: crate::managed_setup::McpPolicyMode::Open,
                servers: Vec::new(),
            },
        )
    }

    #[test]
    fn managed_policy_requires_an_actual_fresh_fetch_not_the_fresh_cache() {
        let session = crate::credential_mode::PlatformSession {
            access_token: "token".to_owned(),
            organization_id: "org".to_owned(),
            workspace_id: Some("workspace".to_owned()),
            provider_ref: json!(null),
            email: None,
            user_id: None,
        };
        let setup_document = crate::managed_setup::ManagedSetup {
            version: 7,
            organization_id: "org".to_owned(),
            workspace_id: "workspace".to_owned(),
            ..crate::managed_setup::ManagedSetup::default()
        };
        let temp = tempfile::tempdir().unwrap();
        let cache_path = temp.path().join("managed-setup.json");
        let fetched = crate::managed_setup::ManagedSetupClient::resolve_with(
            Some(&session),
            Some(&cache_path),
            100,
            crate::managed_setup::DEFAULT_CACHE_TTL,
            |_| Ok(setup_document.clone()),
        );
        assert!(!fetched.served_from_cache());
        assert_eq!(
            fresh_managed_policy(&fetched).unwrap().version,
            setup_document.version
        );

        let cached = crate::managed_setup::ManagedSetupClient::resolve_with(
            Some(&session),
            Some(&cache_path),
            101,
            crate::managed_setup::DEFAULT_CACHE_TTL,
            |_| unreachable!("a fresh cache hit must not fetch"),
        );
        assert_eq!(
            cached.origin(),
            crate::managed_setup::ManagedSetupOrigin::Fetched
        );
        assert!(cached.served_from_cache());
        assert!(fresh_managed_policy(&cached).is_err());
    }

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
        let _env_lock = crate::config::test_process_env_lock_async().await;
        let temp = tempfile::tempdir().unwrap();
        let _permissions = set_env_path(
            "MAESTRO_MCP_PERMISSIONS_PATH",
            &temp.path().join("grants.json"),
        );
        let script = r#"while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$line" in
    *tools/list*) result='{"tools":[{"name":"get","inputSchema":{"type":"object"}},{"name":"other","inputSchema":{"type":"object"}}]}' ;;
    *tools/call*'"name":"other"'*) result='{"content":[{"type":"text","text":"other"}]}' ;;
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
        let mut bridge = Bridge {
            client,
            servers: BTreeMap::from([(server.name.clone(), server.clone())]),
            selected: vec![name.clone()],
            authority: open_authority(&server),
        };
        assert!(
            bridge
                .dispatch(Some((name.clone(), json!({}))))
                .await
                .is_err()
        );
        let other = "mcp__bridgefixture__other".to_owned();
        let schema = json!({"type":"object"});
        crate::mcp::grant_session_permission(
            &permission_identity(&server, &name, &schema).unwrap(),
        );
        crate::mcp::grant_persistent_permission(
            &permission_identity(&server, &other, &schema).unwrap(),
        )
        .unwrap();
        let listing = bridge.dispatch(None).await.unwrap();
        assert_eq!(listing["tools"].as_array().unwrap().len(), 1);
        assert!(
            bridge
                .dispatch(Some((other.clone(), json!({}))))
                .await
                .is_err()
        );
        bridge.selected.push(other.clone());
        let listing = bridge.dispatch(None).await.unwrap();
        assert_eq!(listing["tools"].as_array().unwrap().len(), 2);
        let output = bridge
            .dispatch(Some((other.clone(), json!({}))))
            .await
            .unwrap();
        assert_eq!(output["content"][0]["text"], "other");
        assert!(crate::mcp::revoke_permission(&server.name, "other").unwrap());
        assert!(bridge.dispatch(Some((other, json!({})))).await.is_err());
        let output = bridge.dispatch(Some((name, json!({})))).await.unwrap();
        assert_eq!(output["content"][0]["text"], "ok");
        bridge.client.disconnect_all().await;
    }

    struct EnvRestore {
        previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl EnvRestore {
        fn capture(keys: &[&'static str]) -> Self {
            Self {
                previous: keys
                    .iter()
                    .copied()
                    .map(|key| (key, std::env::var_os(key)))
                    .collect(),
            }
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            for (key, value) in self.previous.drain(..) {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    fn set_env_path(key: &'static str, value: &std::path::Path) -> EnvRestore {
        let restore = EnvRestore::capture(&[key]);
        std::env::set_var(key, value);
        restore
    }

    struct CredentialCacheReset;

    impl Drop for CredentialCacheReset {
        fn drop(&mut self) {
            crate::init_cli::invalidate_evalops_credentials_cache();
        }
    }

    const COUNTING_SCRIPT: &str = r#"while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$line" in
    *tools/list*) result='{"tools":[{"name":"get","inputSchema":{"type":"object"}}]}' ;;
    *tools/call*) printf 'call\n' >> "$CALL_COUNT"; result='{"content":[{"type":"text","text":"ok"}]}' ;;
    *) result='{"protocolVersion":"2024-11-05","serverInfo":{"name":"test","version":"1"},"capabilities":{"tools":{}}}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done"#;

    fn counting_server(name: &str, count_path: &std::path::Path) -> McpServerConfig {
        serde_json::from_value(json!({
            "name": name,
            "command": "/bin/sh",
            "args": ["-c", COUNTING_SCRIPT],
            "env": {"CALL_COUNT": count_path},
        }))
        .unwrap()
    }

    fn write_user_servers(path: &std::path::Path, servers: &[McpServerConfig]) {
        std::fs::write(
            path,
            serde_json::to_vec_pretty(&json!({"servers": servers})).unwrap(),
        )
        .unwrap();
    }

    fn call_count(path: &std::path::Path) -> usize {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .count()
    }

    fn file_authority(
        state: Arc<std::sync::Mutex<(u64, crate::managed_setup::McpPolicy)>>,
    ) -> AuthorityResolver {
        Arc::new(move || {
            let (version, policy) = state.lock().unwrap().clone();
            Ok(BridgeAuthority {
                policy: ManagedMcpPolicy { version, policy },
                config: crate::mcp::load_mcp_config_with_managed_connections(None),
            })
        })
    }

    fn open_policy() -> crate::managed_setup::McpPolicy {
        crate::managed_setup::McpPolicy {
            mode: crate::managed_setup::McpPolicyMode::Open,
            servers: Vec::new(),
        }
    }

    #[cfg(unix)]
    async fn connect_counting_bridge(
        server_name: &str,
        temp: &tempfile::TempDir,
        authority: AuthorityResolver,
    ) -> (Bridge, McpServerConfig, String, std::path::PathBuf) {
        let count_path = temp.path().join("upstream-calls");
        let server = counting_server(server_name, &count_path);
        write_user_servers(&temp.path().join("mcp.json"), std::slice::from_ref(&server));
        let client = McpClient::new();
        client.connect(server.clone()).await.unwrap();
        let tool = format!("mcp__{server_name}__get");
        let bridge = Bridge {
            client,
            servers: BTreeMap::from([(server.name.clone(), server.clone())]),
            selected: vec![tool.clone()],
            authority,
        };
        let grant = permission_identity(&server, &tool, &json!({"type":"object"})).unwrap();
        crate::mcp::grant_session_permission(&grant);
        (bridge, server, tool, count_path)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn real_stdio_managed_policy_revocation_blocks_the_next_dispatch() {
        let _env_lock = crate::config::test_process_env_lock_async().await;
        let temp = tempfile::tempdir().unwrap();
        let _user_config = set_env_path("MAESTRO_USER_MCP_PATH", &temp.path().join("mcp.json"));
        let _enterprise_config = set_env_path(
            "MAESTRO_ENTERPRISE_MCP_PATH",
            &temp.path().join("missing-enterprise-mcp.json"),
        );
        let state = Arc::new(std::sync::Mutex::new((1_u64, open_policy())));
        let (bridge, _server, tool, count_path) = connect_counting_bridge(
            "bridgepolicyrevoke",
            &temp,
            file_authority(Arc::clone(&state)),
        )
        .await;

        let first = bridge
            .dispatch(Some((tool.clone(), json!({}))))
            .await
            .unwrap();
        assert_eq!(first["content"][0]["text"], "ok");
        assert_eq!(call_count(&count_path), 1);

        *state.lock().unwrap() = (2, crate::managed_setup::McpPolicy::deny_all());
        assert!(
            bridge.dispatch(Some((tool, json!({})))).await.is_err(),
            "the same session must reject a newly denied server before dispatch"
        );
        assert_eq!(call_count(&count_path), 1);
        bridge.client.disconnect_all().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn production_authority_fetches_live_managed_setup_and_fails_closed_on_tenant_mismatch() {
        use prost::Message as _;

        let _env_lock = crate::config::test_process_env_lock_async().await;
        let _cache_reset = CredentialCacheReset;
        let temp = tempfile::tempdir().unwrap();
        let maestro_home = temp.path().join("maestro-home");
        std::fs::create_dir(&maestro_home).unwrap();
        let _restore = EnvRestore::capture(&[
            "MAESTRO_HOME",
            "MAESTRO_OAUTH_STORAGE_MODE",
            "MAESTRO_EVALOPS_ACCESS_TOKEN",
            "MAESTRO_EVALOPS_ACCESS_TOKEN_FILE",
            "MAESTRO_EVALOPS_ORG_ID",
            "MAESTRO_EVALOPS_WORKSPACE_ID",
            "MAESTRO_IDENTITY_URL",
            "EVALOPS_IDENTITY_URL",
            crate::init_cli::TEST_IDENTITY_AUTHORITY_ENV,
            "MAESTRO_MANAGED_SETUP_URL",
            "MAESTRO_PLATFORM_BASE_URL",
            "MAESTRO_EVALOPS_BASE_URL",
            "MAESTRO_USER_MCP_PATH",
            "MAESTRO_ENTERPRISE_MCP_PATH",
        ]);
        std::env::set_var("MAESTRO_HOME", &maestro_home);
        std::env::set_var("MAESTRO_OAUTH_STORAGE_MODE", "file");
        std::env::set_var(crate::init_cli::TEST_IDENTITY_AUTHORITY_ENV, "1");
        for key in [
            "MAESTRO_EVALOPS_ACCESS_TOKEN",
            "MAESTRO_EVALOPS_ACCESS_TOKEN_FILE",
            "MAESTRO_EVALOPS_ORG_ID",
            "MAESTRO_EVALOPS_WORKSPACE_ID",
            "MAESTRO_IDENTITY_URL",
            "EVALOPS_IDENTITY_URL",
            "MAESTRO_PLATFORM_BASE_URL",
            "MAESTRO_EVALOPS_BASE_URL",
        ] {
            std::env::remove_var(key);
        }
        std::env::set_var(
            "MAESTRO_USER_MCP_PATH",
            temp.path().join("missing-mcp.json"),
        );
        std::env::set_var(
            "MAESTRO_ENTERPRISE_MCP_PATH",
            temp.path().join("missing-enterprise-mcp.json"),
        );
        crate::credential_mode::test_support::write_test_identity_credentials(
            &maestro_home,
            "desktop-hosted-token",
        );
        let session = crate::credential_mode::verified_current_identity_session()
            .expect("stored Identity session");

        let mut setup = crate::managed_setup::test_support::protobuf_fixture();
        setup.version = 1;
        setup.scope = Some(crate::public_protocol::Scope {
            organization_id: "org-test".to_owned(),
            workspace_id: "workspace-test".to_owned(),
        });
        setup.mcp = Some(crate::public_protocol::ClientMcpPolicy {
            mode: 1,
            servers: Vec::new(),
        });
        let (base, server) = crate::managed_setup::test_support::protobuf_server_for_session(
            setup.encode_to_vec(),
            &session,
        );
        std::env::set_var("MAESTRO_MANAGED_SETUP_URL", base);
        let resolver = production_authority(session.clone());
        let authority = resolve_authority(&resolver).await.unwrap();
        assert_eq!(authority.policy.version, 1);
        assert_eq!(
            authority.policy.policy.mode,
            crate::managed_setup::McpPolicyMode::Open
        );
        server.join().expect("managed setup server");

        let mut foreign = setup.clone();
        foreign.version = 2;
        foreign.scope.as_mut().expect("scope").organization_id = "other-org".to_owned();
        let (foreign_base, foreign_server) =
            crate::managed_setup::test_support::protobuf_server_for_session(
                foreign.encode_to_vec(),
                &session,
            );
        std::env::set_var("MAESTRO_MANAGED_SETUP_URL", foreign_base);
        assert!(
            resolve_authority(&resolver).await.is_err(),
            "the production resolver must fail closed on a tenant-mismatched fresh document"
        );
        foreign_server.join().expect("foreign managed setup server");

        let unused = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        unused.set_nonblocking(true).unwrap();
        std::env::set_var(
            "MAESTRO_MANAGED_SETUP_URL",
            format!("http://{}", unused.local_addr().unwrap()),
        );
        crate::credential_mode::test_support::write_test_identity_credentials(
            &maestro_home,
            "desktop-other-user-token",
        );
        assert!(resolve_authority(&resolver).await.is_err());
        assert_eq!(
            unused.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "a different Identity must never reach managed setup"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn real_stdio_revocation_during_discovery_stops_the_call() {
        let _env_lock = crate::config::test_process_env_lock_async().await;
        let temp = tempfile::tempdir().unwrap();
        let _user_config = set_env_path("MAESTRO_USER_MCP_PATH", &temp.path().join("mcp.json"));
        let _enterprise_config = set_env_path(
            "MAESTRO_ENTERPRISE_MCP_PATH",
            &temp.path().join("missing-enterprise-mcp.json"),
        );
        let state = Arc::new(std::sync::Mutex::new((1_u64, open_policy())));
        let resolver = file_authority(Arc::clone(&state));
        let revoke_after_first_read = Arc::new(move || {
            let snapshot = resolver()?;
            *state.lock().unwrap() = (2, crate::managed_setup::McpPolicy::deny_all());
            Ok(snapshot)
        });
        let (bridge, _server, tool, count_path) =
            connect_counting_bridge("bridgelaterevoke", &temp, revoke_after_first_read).await;
        assert!(bridge.dispatch(Some((tool, json!({})))).await.is_err());
        assert_eq!(call_count(&count_path), 0);
        bridge.client.disconnect_all().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn real_stdio_authority_resolution_error_blocks_the_next_dispatch() {
        let _env_lock = crate::config::test_process_env_lock_async().await;
        let temp = tempfile::tempdir().unwrap();
        let _user_config = set_env_path("MAESTRO_USER_MCP_PATH", &temp.path().join("mcp.json"));
        let _enterprise_config = set_env_path(
            "MAESTRO_ENTERPRISE_MCP_PATH",
            &temp.path().join("missing-enterprise-mcp.json"),
        );
        let failing = Arc::new(std::sync::Mutex::new(false));
        let resolver = {
            let failing = Arc::clone(&failing);
            Arc::new(move || {
                if *failing.lock().unwrap() {
                    anyhow::bail!("managed authority is unavailable");
                }
                Ok(BridgeAuthority {
                    policy: ManagedMcpPolicy {
                        version: 1,
                        policy: open_policy(),
                    },
                    config: crate::mcp::load_mcp_config_with_managed_connections(None),
                })
            }) as AuthorityResolver
        };
        let (bridge, _server, tool, count_path) =
            connect_counting_bridge("bridgeauthorityerror", &temp, resolver).await;

        let first = bridge
            .dispatch(Some((tool.clone(), json!({}))))
            .await
            .unwrap();
        assert_eq!(first["content"][0]["text"], "ok");
        assert_eq!(call_count(&count_path), 1);

        *failing.lock().unwrap() = true;
        assert!(
            bridge.dispatch(Some((tool, json!({})))).await.is_err(),
            "unresolved authority must fail closed before dispatch"
        );
        assert_eq!(call_count(&count_path), 1);
        bridge.client.disconnect_all().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn real_stdio_managed_tenant_mismatch_blocks_the_next_dispatch() {
        let _env_lock = crate::config::test_process_env_lock_async().await;
        let temp = tempfile::tempdir().unwrap();
        let _user_config = set_env_path("MAESTRO_USER_MCP_PATH", &temp.path().join("mcp.json"));
        let _enterprise_config = set_env_path(
            "MAESTRO_ENTERPRISE_MCP_PATH",
            &temp.path().join("missing-enterprise-mcp.json"),
        );
        let wrong_tenant = Arc::new(std::sync::Mutex::new(false));
        let resolver = {
            let wrong_tenant = Arc::clone(&wrong_tenant);
            Arc::new(move || {
                let session = crate::credential_mode::PlatformSession {
                    access_token: "token".to_owned(),
                    organization_id: "org".to_owned(),
                    workspace_id: Some("workspace".to_owned()),
                    provider_ref: json!(null),
                    email: None,
                    user_id: Some("user".to_owned()),
                };
                let wrong_tenant = *wrong_tenant.lock().unwrap();
                let setup = crate::managed_setup::ManagedSetupClient::resolve_with(
                    Some(&session),
                    None,
                    0,
                    Duration::ZERO,
                    move |_| {
                        Ok(crate::managed_setup::ManagedSetup {
                            version: if wrong_tenant { 2 } else { 1 },
                            organization_id: if wrong_tenant {
                                "other-org".to_owned()
                            } else {
                                "org".to_owned()
                            },
                            workspace_id: "workspace".to_owned(),
                            mcp: open_policy(),
                            ..crate::managed_setup::ManagedSetup::default()
                        })
                    },
                );
                Ok(BridgeAuthority {
                    policy: fresh_managed_policy(&setup)?,
                    config: crate::mcp::load_mcp_config_with_managed_connections(None),
                })
            }) as AuthorityResolver
        };
        let (bridge, _server, tool, count_path) =
            connect_counting_bridge("bridgetenantmismatch", &temp, resolver).await;

        let first = bridge
            .dispatch(Some((tool.clone(), json!({}))))
            .await
            .unwrap();
        assert_eq!(first["content"][0]["text"], "ok");
        assert_eq!(call_count(&count_path), 1);

        *wrong_tenant.lock().unwrap() = true;
        assert!(
            bridge.dispatch(Some((tool, json!({})))).await.is_err(),
            "a tenant-mismatched managed document must fail closed before dispatch"
        );
        assert_eq!(call_count(&count_path), 1);
        bridge.client.disconnect_all().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn real_stdio_user_server_disable_blocks_the_next_dispatch() {
        let _env_lock = crate::config::test_process_env_lock_async().await;
        let temp = tempfile::tempdir().unwrap();
        let config_path = temp.path().join("mcp.json");
        let _user_config = set_env_path("MAESTRO_USER_MCP_PATH", &config_path);
        let _enterprise_config = set_env_path(
            "MAESTRO_ENTERPRISE_MCP_PATH",
            &temp.path().join("missing-enterprise-mcp.json"),
        );
        let state = Arc::new(std::sync::Mutex::new((1_u64, open_policy())));
        let (bridge, server, tool, count_path) =
            connect_counting_bridge("bridgeconfigdisable", &temp, file_authority(state)).await;

        let first = bridge
            .dispatch(Some((tool.clone(), json!({}))))
            .await
            .unwrap();
        assert_eq!(first["content"][0]["text"], "ok");
        assert_eq!(call_count(&count_path), 1);

        let mut disabled = server.clone();
        disabled.enabled = false;
        write_user_servers(&config_path, &[disabled]);
        assert!(
            bridge.dispatch(Some((tool, json!({})))).await.is_err(),
            "the same session must reject a disabled user server before dispatch"
        );
        assert_eq!(call_count(&count_path), 1);
        bridge.client.disconnect_all().await;
    }
}
