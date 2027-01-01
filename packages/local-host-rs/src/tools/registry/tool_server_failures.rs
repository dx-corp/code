//! Which of a person's tool servers did not connect, in terms that are safe to
//! show: never the server's own error, which can hold an address or a key.

use std::path::Path;

use maestro_runtime::agent::ToolServerFailure;

use super::{McpLifecycleState, ToolExecutor, mcp_lifecycle_state};

impl ToolExecutor {
    /// The outcome of the last connection attempts. Starts none of its own.
    #[must_use]
    pub fn failed_tool_servers(&self) -> Vec<(String, ToolServerFailure)> {
        let errors = self
            .mcp_last_errors
            .read()
            .map(|errors| errors.clone())
            .unwrap_or_default();
        let config = self.effective_mcp_config();
        let mut failed: Vec<_> = config
            .servers
            .iter()
            .filter_map(|server| {
                let error = errors.get(&server.name)?;
                let state = mcp_lifecycle_state(server, false, Some(error), Path::new(&self.cwd));
                Some((server.name.clone(), failure(state, error)?))
            })
            .chain(
                config
                    .issues
                    .iter()
                    .filter_map(|issue| Some((issue.server.clone()?, ToolServerFailure::NotSetUp))),
            )
            .collect();
        failed.sort_by(|left, right| left.0.cmp(&right.0));
        failed
    }
}

fn failure(state: McpLifecycleState, error: &str) -> Option<ToolServerFailure> {
    let error = error.to_ascii_lowercase();
    match state {
        McpLifecycleState::Disabled | McpLifecycleState::Ready => None,
        McpLifecycleState::NeedsAuth => Some(ToolServerFailure::SignIn),
        McpLifecycleState::BlockedByPolicy => Some(ToolServerFailure::NotAllowed),
        McpLifecycleState::NeedsWorkspaceTrust => Some(ToolServerFailure::NotTrusted),
        McpLifecycleState::ConfigError => Some(ToolServerFailure::NotSetUp),
        McpLifecycleState::Connecting | McpLifecycleState::Failed => {
            Some(if error.contains("failed to spawn") {
                ToolServerFailure::DidNotStart
            } else if error.contains("timed out") {
                ToolServerFailure::TimedOut
            } else {
                ToolServerFailure::NoConnection
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_that_does_not_start_is_named_without_its_command_or_keys() {
        if crate::config::test_reexec_for_process_isolation() {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let settings = home.path().join("mcp.json");
        std::fs::write(
            &settings,
            r#"{"mcpServers": {
                "docs": {"command": "/no/such/program", "args": ["--key=hidden"]},
                "off": {"command": "/no/such/program", "enabled": false}
            }}"#,
        )
        .unwrap();
        unsafe {
            std::env::set_var("HOME", home.path());
            std::env::set_var("MAESTRO_HOME", home.path());
            std::env::set_var("MAESTRO_USER_MCP_PATH", &settings);
        }
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let executor = ToolExecutor::new(home.path().to_string_lossy().into_owned());
        assert_eq!(executor.failed_tool_servers(), []);
        assert!(
            runtime
                .block_on(executor.mcp_tool_definitions())
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            executor.failed_tool_servers(),
            [("docs".to_owned(), ToolServerFailure::DidNotStart)]
        );
    }

    #[test]
    fn every_failure_has_a_reason() {
        for (state, error, expected) in [
            (
                McpLifecycleState::NeedsAuth,
                "401",
                Some(ToolServerFailure::SignIn),
            ),
            (
                McpLifecycleState::BlockedByPolicy,
                "",
                Some(ToolServerFailure::NotAllowed),
            ),
            (
                McpLifecycleState::NeedsWorkspaceTrust,
                "",
                Some(ToolServerFailure::NotTrusted),
            ),
            (
                McpLifecycleState::ConfigError,
                "",
                Some(ToolServerFailure::NotSetUp),
            ),
            (
                McpLifecycleState::Failed,
                "MCP operation timed out",
                Some(ToolServerFailure::TimedOut),
            ),
            (
                McpLifecycleState::Failed,
                "https://host/?key=hidden refused",
                Some(ToolServerFailure::NoConnection),
            ),
            (McpLifecycleState::Disabled, "", None),
        ] {
            assert_eq!(failure(state, error), expected, "{state:?}");
        }
    }
}
