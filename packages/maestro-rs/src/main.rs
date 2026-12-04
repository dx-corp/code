use anyhow::Result;
use maestro::{Command, classify};
use maestro_runtime_gateway::{RuntimeGatewayConfig, serve, serve_listener};

mod hosted_companion;
mod live;
mod native_effect;

// Process hardening must run before `main` — and therefore before the Tokio
// runtime spawns worker threads — so the prctl/setrlimit calls and the
// environment sanitization stay race-free. See
// `maestro_tui::process_hardening` for details and the opt-out env var.
#[ctor::ctor(unsafe)]
fn pre_main_hardening() {
    maestro_tui::process_hardening::pre_main_hardening();
}

const HELP: &str = "Deixic Code\n\nUsage:\n  deixic-code [options] [prompt]\n  deixic-code exec <prompt>\n  deixic-code -w <name> [prompt]\n  deixic-code doctor [--json] [--live] [--verbose] [--timeout <ms>] [probe groups]\n  deixic-code setup [--json] [--live] [--model <provider/model>]\n  deixic-code --list-tools [--json]\n  deixic-code --headless\n  deixic-code drain\n  deixic-code serve [--port <port>] [--parent-pid <pid> | --liveness-fd <fd>]\n  deixic-code hosted-runner [options]\n\nCommon commands:\n  deixic-code setup       Check authentication and show the next setup step\n  deixic-code config      Inspect or change Deixic Code configuration\n  deixic-code experiments Review or change tool experiment participation\n  deixic-code models      List available models and providers\n  deixic-code sessions    List, export, or import saved sessions\n  deixic-code thread      Attach to a hosted Dex thread\n  deixic-code live        Start a local turn you can continue in Desktop\n  deixic-code scenario    Run or inspect scripted scenarios\n  deixic-code run         Inspect or replay a saved session\n\nAdvanced commands:\n  deixic-code diagnostics Project compiler JSONL, optionally against a prior observation\n  deixic-code codex       Manage Codex authentication and app-server access\n  deixic-code mcp         Configure MCP servers\n  deixic-code plugins     Inspect and manage plugins\n  deixic-code connections Manage API keys and delegated accounts\n  deixic-code init        Register a Deixic agent integration\n\nCompatibility:\n  maestro remains available as an alias; MAESTRO_* variables and .maestro paths are unchanged.\n\nOptions:\n  -w, --worktree <name>  Run the session in a new git worktree at ../<repo>-wt-<name>\n                         on a new branch; interactive worktrees and branches are kept\n                         exec removes only clean worktrees with no new commits\n\nThe product runtime is native Rust; no Node.js or Bun runtime is required.";
const VERSION: &str = concat!("deixic-code ", env!("CARGO_PKG_VERSION"));
const BUILD_INFO: &str = concat!(
    "deixic-code ",
    env!("CARGO_PKG_VERSION"),
    "\ncommit: ",
    env!("MAESTRO_BUILD_COMMIT"),
    "\ntree: ",
    env!("MAESTRO_BUILD_TREE"),
    "\ntarget: ",
    env!("MAESTRO_BUILD_TARGET"),
    "\nprofile: ",
    env!("MAESTRO_BUILD_PROFILE"),
);

fn sync_command_output(command: &Command) -> Option<&'static str> {
    match command {
        Command::Help => Some(maestro_tui::localization::cli_locale().translate(HELP)),
        Command::Version => Some(VERSION),
        Command::BuildInfo => Some(BUILD_INFO),
        _ => None,
    }
}

fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let raw_args = std::env::args_os().collect::<Vec<_>>();
    if raw_args.get(1).and_then(|value| value.to_str()) == Some("native-code-effect") {
        std::process::exit(native_effect::run(&raw_args)?);
    }
    let command = classify(raw_args.iter().skip(1).cloned()).map_err(anyhow::Error::msg)?;

    if let Some(output) = sync_command_output(&command) {
        println!("{output}");
        return Ok(());
    }

    let serve_config = if let Command::Serve {
        port,
        parent_pid,
        liveness_fd,
    } = &command
    {
        if let Some(port) = port {
            std::env::set_var("PORT", port.to_string());
        }
        if let Some(parent_pid) = parent_pid {
            std::env::set_var("MAESTRO_PARENT_PID", parent_pid.to_string());
        }
        if let Some(liveness_fd) = liveness_fd {
            std::env::set_var("MAESTRO_LIVENESS_FD", liveness_fd.to_string());
        }
        Some(RuntimeGatewayConfig::from_env())
    } else {
        None
    };
    let companion = if command == Command::Forward
        && hosted_companion::requested(
            &raw_args,
            std::env::var("MAESTRO_NATIVE_CODE_ENABLED").ok().as_deref(),
        ) {
        let companion = hosted_companion::Companion::prepare(&raw_args)?;
        companion.publish();
        Some(companion)
    } else {
        None
    };

    let inherited_listener = serve_config
        .as_ref()
        .map(hosted_companion::inherited_listener)
        .transpose()?
        .flatten();

    let server_owned = matches!(&command, Command::Serve { .. } | Command::Live);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        // Keep parity with the direct native entry point. The
        // interactive key-dispatch future exceeds Tokio's 2 MiB default
        // worker stack in debug builds.
        .thread_stack_size(8 * 1024 * 1024)
        .build()?;
    let result = runtime.block_on(async move {
        match command {
            Command::Serve { .. } => {
                let config = serve_config.expect("serve prepared before runtime startup");
                match inherited_listener {
                    Some(listener) => {
                        serve_listener(tokio::net::TcpListener::from_std(listener)?, config).await
                    }
                    None => serve(config).await,
                }
            }
            Command::Drain => maestro_runtime_gateway::drain().await,
            Command::Live => live::run(&raw_args[2..]).await,
            Command::Forward => match companion {
                Some(companion) => companion.run(maestro_tui::run_cli(raw_args)).await,
                None => maestro_tui::run_cli(raw_args).await,
            },
            Command::Help | Command::Version | Command::BuildInfo => {
                unreachable!("handled before runtime startup")
            }
        }
    });
    if server_owned {
        runtime.shutdown_timeout(std::time::Duration::from_secs(5));
    } else {
        drop(runtime);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::{HELP, VERSION, sync_command_output};
    use maestro::Command;

    #[test]
    fn help_and_version_are_handled_without_async_runtime() {
        assert_eq!(sync_command_output(&Command::Help), Some(HELP));
        assert_eq!(sync_command_output(&Command::Version), Some(VERSION));
    }
}
