//! One Fathom stdio client per admitted desktop turn. Keep it on the executor:
//! discovery and subsequent calls must share the helper's current snapshot.
use super::{McpConfig, McpConfigScope, McpServerConfig, McpTransport, Path, ToolExecutor};
use crate::mcp::{append_managed_mcp_connections, load_mcp_config};

const NAME: &str = "fathom-cua";

impl ToolExecutor {
    pub(crate) fn bind_fathom(&mut self, workspace: &str, session: &str, turn: &str) {
        self.fathom = server(workspace, session, turn, |key| std::env::var(key).ok());
    }

    pub(super) fn effective_mcp_config(&self) -> McpConfig {
        let mut config = load_mcp_config(Some(Path::new(&self.cwd)));
        if let Some(server) = &self.fathom {
            attach(&mut config, server);
        }
        // Preserve managed reservations even when there is no active binding.
        append_managed_mcp_connections(&mut config);
        config
    }
}

fn attach(config: &mut McpConfig, server: &McpServerConfig) {
    // Never inherit a project command or arguments under the native name.
    // Respect an explicit disable and the enterprise override.
    if config.servers.iter().any(|entry| {
        entry.name == NAME && (entry.scope == McpConfigScope::Enterprise || !entry.is_enabled())
    }) {
        return;
    }
    config.servers.retain(|entry| entry.name != NAME);
    config.servers.push(server.clone());
}

pub(super) fn server(
    workspace: &str,
    session: &str,
    turn: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Option<McpServerConfig> {
    if env("MAESTRO_FATHOM_CUA_ENABLED")?.as_str() != "1" {
        return None;
    }
    let command = env("MAESTRO_FATHOM_CUA_CLIENT_COMMAND")?;
    // The stdio transport expands environment references. Never reinterpret
    // the verified IDs or resolve a binary relative to the checkout.
    if !Path::new(&command).is_absolute()
        || command.contains("${")
        || [workspace, session, turn]
            .iter()
            .any(|id| id.trim().is_empty() || id.contains("${") || id.chars().any(char::is_control))
    {
        return None;
    }
    let profile = env("MAESTRO_FATHOM_CUA_TOOL_PROFILE").unwrap_or_else(|| "canonical".into());
    if !matches!(profile.as_str(), "canonical" | "observe") {
        return None;
    }
    let mut args = vec![
        format!("--workspace-id={workspace}"),
        format!("--session-id={session}"),
        format!("--turn-id={turn}"),
        format!("--tool-profile={profile}"),
    ];
    if env("MAESTRO_FATHOM_CUA_DISABLE_IPC").as_deref() == Some("1") {
        args.push("--disable-ipc".into());
    } else if !cfg!(target_os = "macos") {
        return None;
    }
    Some(McpServerConfig {
        name: NAME.into(),
        transport: McpTransport::Stdio,
        command: Some(command),
        args,
        env: Default::default(),
        cwd: None,
        url: None,
        headers: Default::default(),
        headers_helper: None,
        auth_preset: None,
        connection_ref: None,
        credential_ref: None,
        managed_generation: None,
        supports_parallel_tool_calls: Some(false),
        requires_project_approval: Some(true),
        disabled_tools: Vec::new(),
        timeout: None,
        enabled: true,
        disabled: false,
        scope: McpConfigScope::User,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(key: &str) -> Option<String> {
        match key {
            "MAESTRO_FATHOM_CUA_ENABLED" | "MAESTRO_FATHOM_CUA_DISABLE_IPC" => Some("1".into()),
            "MAESTRO_FATHOM_CUA_CLIENT_COMMAND" => {
                Some(std::env::current_exe().unwrap().display().to_string())
            }
            _ => None,
        }
    }

    #[test]
    fn binds_receipt_lineage_and_serializes_actions() {
        let config = server("ws", "session", "turn", fixture).unwrap();
        assert!(config.validate().is_ok());
        assert!(crate::mcp::server_requires_workspace_approval(&config));
        assert_eq!(config.supports_parallel_tool_calls, Some(false));
        assert_eq!(
            config.args,
            [
                "--workspace-id=ws",
                "--session-id=session",
                "--turn-id=turn",
                "--tool-profile=canonical",
                "--disable-ipc"
            ]
        );
        let next = server("ws", "session", "next", |key| match key {
            "MAESTRO_FATHOM_CUA_TOOL_PROFILE" => Some("observe".into()),
            _ => fixture(key),
        })
        .unwrap();
        assert_eq!(next.args[2], "--turn-id=next");
        assert_eq!(next.args[3], "--tool-profile=observe");
    }

    #[test]
    fn rejects_missing_opt_in_or_ambiguous_launch_inputs() {
        assert!(server("ws", "s", "t", |_| None).is_none());
        assert!(server("", "s", "t", fixture).is_none());
        assert!(server("ws", "${HOME}", "t", fixture).is_none());
        for (key, value) in [
            ("MAESTRO_FATHOM_CUA_ENABLED", "0"),
            ("MAESTRO_FATHOM_CUA_CLIENT_COMMAND", "./fathom-client"),
            ("MAESTRO_FATHOM_CUA_TOOL_PROFILE", "full"),
            ("MAESTRO_FATHOM_CUA_TOOL_PROFILE", "debug"),
        ] {
            assert!(
                server("ws", "s", "t", |name| if name == key {
                    Some(value.into())
                } else {
                    fixture(name)
                })
                .is_none()
            );
        }
    }

    #[test]
    fn project_cannot_redirect_the_client_and_disables_still_win() {
        let native = server("ws", "s", "t", fixture).unwrap();
        for (scope, disabled) in [
            (McpConfigScope::Project, false),
            (McpConfigScope::Enterprise, false),
            (McpConfigScope::User, true),
        ] {
            let mut config = McpConfig::default();
            let mut other = native.clone();
            other.scope = scope;
            other.disabled = disabled;
            other.command = Some("other".into());
            config.servers.push(other.clone());
            attach(&mut config, &native);
            assert_eq!(
                config.servers,
                [if scope == McpConfigScope::Project {
                    native.clone()
                } else {
                    other
                }]
            );
        }
    }
}
