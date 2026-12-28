//! Import one explicitly named user server. Never start it during migration.
use super::{
    is_plain_env_reference, mutate_server_with_replace, reject_literal_secrets, validate_env_name,
    validate_http_url,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{fs, path::Path};

pub(super) fn run(home: &Path, destination: &Path, args: &[String]) -> Result<String> {
    let usage = "Usage: maestro mcp import <claude|cursor|codex> <server> [--apply]";
    ensure!(
        args.len() == 2 || (args.len() == 3 && args[2] == "--apply"),
        "{usage}"
    );
    let name = &args[1];
    ensure!(
        !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "Invalid server name"
    );
    let path = match args[0].as_str() {
        "claude" => home.join(".claude.json"),
        "cursor" => home.join(".cursor/mcp.json"),
        "codex" => home.join(".codex/config.toml"),
        _ => anyhow::bail!("{usage}"),
    };
    let source = fs::read_to_string(&path).context("Cannot read client configuration")?;
    let mut entry = read_entry(&source, args[0] == "codex", name)?;
    if destination.try_exists()? {
        let text = fs::read_to_string(destination)?;
        let root: Value =
            serde_json::from_str(&text).map_err(|_| anyhow::anyhow!("Invalid destination JSON"))?;
        ensure!(
            root["mcpServers"].get(name).is_none()
                && !root["servers"].as_array().is_some_and(|servers| servers
                    .iter()
                    .any(|server| server["name"] == name.as_str())),
            "Server already exists. No changes made."
        );
    }
    if args.len() == 2 {
        let transport = if entry["command"].is_string() {
            "stdio"
        } else {
            "HTTP"
        };
        return Ok(format!(
            "Would import {name} ({transport}) disabled. Review the source locally and pass --apply to import."
        ));
    }
    entry["enabled"] = json!(false);
    mutate_server_with_replace(destination, name, Some(entry), false)?;
    Ok(format!(
        "Imported {name} disabled. After review run maestro mcp enable {name}."
    ))
}

fn read_entry(source: &str, codex: bool, name: &str) -> Result<Value> {
    let root: Value = if codex {
        toml::from_str(source).map_err(|_| anyhow::anyhow!("Invalid Codex TOML"))?
    } else {
        serde_json::from_str(source).map_err(|_| anyhow::anyhow!("Invalid client JSON"))?
    };
    let mut entry = root[if codex { "mcp_servers" } else { "mcpServers" }]
        .get(name)
        .context("No matching server")?
        .clone();
    let obj = entry.as_object_mut().context("Invalid server")?;
    let stdio = obj.contains_key("command");
    ensure!(
        stdio != obj.contains_key("url"),
        "Expected exactly one transport"
    );
    if let Some(kind) = obj.remove("type") {
        ensure!(
            kind == if stdio { "stdio" } else { "http" },
            "Unsupported transport"
        );
    }
    if codex {
        if let Some(tools) = obj.remove("disabled_tools") {
            ensure!(
                !obj.contains_key("disabledTools"),
                "Conflicting disabled tools"
            );
            obj.insert("disabledTools".into(), tools);
        }
        if let Some(env) = obj.remove("bearer_token_env_var") {
            ensure!(
                !stdio && !obj.contains_key("headers"),
                "Conflicting authentication"
            );
            let variable = env.as_str().context("Invalid variable")?;
            validate_env_name(variable)?;
            obj.insert(
                "headers".into(),
                json!({"Authorization":format!("Bearer ${{{variable}}}")}),
            );
        }
    }
    for key in obj.keys() {
        let supported = match key.as_str() {
            "enabled" | "disabled" | "disabledTools" => true,
            "command" | "args" | "env" => stdio,
            "url" | "headers" => !stdio,
            _ => false,
        };
        ensure!(
            supported,
            "Unsupported server option. Import manually to preserve restrictions."
        );
    }
    if let Some(tools) = obj.get("disabledTools") {
        ensure!(
            tools
                .as_array()
                .is_some_and(|list| list.iter().all(Value::is_string)),
            "Invalid disabled tools"
        );
    }
    obj.remove("disabled");
    if stdio {
        ensure!(
            obj["command"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty()),
            "Invalid command"
        );
        if let Some(args) = obj.get("args") {
            let args: Vec<String> = serde_json::from_value(args.clone())
                .map_err(|_| anyhow::anyhow!("Invalid arguments"))?;
            reject_literal_secrets(&args)?;
        }
    } else {
        let url = obj["url"].as_str().context("Invalid URL")?;
        validate_http_url(url).map_err(|_| anyhow::anyhow!("Invalid or sensitive MCP URL"))?;
        ensure!(
            !url.contains(['?', '#']),
            "Import URLs without query strings or fragments"
        );
    }
    for key in ["headers", "env"] {
        if let Some(values) = obj.get(key) {
            for value in values.as_object().context("Expected a map")?.values() {
                let value = value.as_str().context("Expected a variable reference")?;
                let reference = if key == "headers" {
                    value.strip_prefix("Bearer ").unwrap_or(value)
                } else {
                    value
                };
                ensure!(
                    is_plain_env_reference(reference),
                    "Use environment references instead of literal values"
                );
            }
        }
    }
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn previews_and_imports_once_without_enabling_or_replacing() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let destination = home.join("mcp.json");
        let source =
            r#"{"mcpServers":{"docs":{"type":"stdio","command":"docs","args":["--local"]}}}"#;
        fs::write(home.join(".claude.json"), source).unwrap();
        fs::write(&destination, r#"{"other":true}"#).unwrap();
        let mut args = vec!["claude".into(), "docs".into()];
        run(home, &destination, &args).unwrap();
        assert_eq!(
            fs::read_to_string(&destination).unwrap(),
            r#"{"other":true}"#
        );
        args.push("--apply".into());
        run(home, &destination, &args).unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(&destination).unwrap()).unwrap();
        assert_eq!(saved["other"], true);
        assert_eq!(saved["mcpServers"]["docs"]["enabled"], false);
        assert_eq!(saved["mcpServers"]["docs"]["args"][0], "--local");
        assert!(run(home, &destination, &args).is_err());
        assert_eq!(
            fs::read_to_string(home.join(".claude.json")).unwrap(),
            source
        );
    }

    #[test]
    fn imports_cursor_http_and_refuses_array_collisions() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let dest = home.join("mcp.json");
        fs::create_dir(home.join(".cursor")).unwrap();
        fs::write(
            home.join(".cursor/mcp.json"),
            r#"{"mcpServers":{"docs":{"url":"https://example.org/mcp"}}}"#,
        )
        .unwrap();
        let args = ["cursor".into(), "docs".into(), "--apply".into()];
        fs::write(&dest, r#"{"servers":[{"name":"docs"}]}"#).unwrap();
        assert!(run(home, &dest, &args).is_err());
        fs::write(&dest, "{}").unwrap();
        run(home, &dest, &args).unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(dest).unwrap()).unwrap();
        assert_eq!(
            saved["mcpServers"]["docs"]["url"],
            "https://example.org/mcp"
        );
    }

    #[test]
    fn preserves_codex_exclusions_and_env_auth() {
        let entry=read_entry("[mcp_servers.docs]\nurl='https://example.org/mcp'\nbearer_token_env_var='MY_TOKEN'\ndisabled_tools=['write']",true,"docs").unwrap();
        assert_eq!(entry["disabledTools"], json!(["write"]));
        assert_eq!(entry["headers"]["Authorization"], "Bearer ${MY_TOKEN}");
    }

    #[test]
    fn refuses_unsupported_restrictions_and_literal_credentials() {
        for server in [
            json!({"command":"docs","enabled_tools":["read"]}),
            json!({"command":"docs","env":{"TOKEN":"private"}}),
            json!({"url":"https://example.org","headers":{"Authorization":"Bearer private"}}),
            json!({"command":"docs","args":["--token","private"]}),
        ] {
            let err = read_entry(
                &json!({"mcpServers":{"docs":server}}).to_string(),
                false,
                "docs",
            )
            .unwrap_err();
            assert!(!err.to_string().contains("private"));
        }
    }
}
