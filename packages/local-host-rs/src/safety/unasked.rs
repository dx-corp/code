//! Which steps a person's permission setting lets run without a card.
//!
//! This only ever answers "no need to ask". Outright refusals are decided
//! before it, and anything it cannot tell for certain still asks.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use maestro_runtime::agent::native_host::Permissions;
use serde_json::Value;

use super::private_files::{Reads, asks_to_replace, is_private_name, reads};
use super::{ActionFirewall, CommandRisk, FirewallContext, analyze_bash_command};

/// Names that can run code or change settings, wherever they are in a project.
const PROTECTED_NAMES: &[&str] = &[
    ".agents",
    ".claude",
    ".codex",
    ".composer",
    ".cursor",
    ".envrc",
    ".git",
    ".gitattributes",
    ".gitconfig",
    ".githooks",
    ".gitmodules",
    ".husky",
    ".idea",
    ".maestro",
    ".mcp.json",
    ".vscode",
];

/// Repository settings that can make `git add` run a program, use another
/// folder or fetch from a remote.
const UNSAFE_GIT_SETTINGS: &[&str] = &[
    "core.fsmonitor",
    "core.sshcommand",
    "core.worktree",
    "extensions.partialclone",
];

const GIT_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Whether `permissions` lets this step run without asking.
pub async fn runs_unasked(
    workspace: &Path,
    permissions: Permissions,
    tool: &str,
    args: &Value,
) -> bool {
    let tool = tool.to_ascii_lowercase();
    // The agent has not read what it would replace, so the person decides.
    if asks_to_replace(workspace, &tool, args).is_some() {
        return false;
    }
    match permissions {
        Permissions::Supervised => false,
        Permissions::Edits => {
            edits_project_file(workspace, &tool, args) || only_unclear(workspace, &tool, args)
        }
        Permissions::Routine => {
            edits_project_file(workspace, &tool, args)
                || only_unclear(workspace, &tool, args)
                || (tool == "bash" && is_plain_file_command(workspace, args).await)
        }
        Permissions::Full => {
            // An administrator's rule about shell network use still asks.
            let network_rule =
                std::env::var("MAESTRO_NO_EGRESS_SHELL").is_ok_and(|value| value == "1");
            match tool.as_str() {
                "write" | "edit" | "notebook_edit" => true,
                "bash" | "background_tasks" => !network_rule,
                "grep" | "search" | "parallel_ripgrep" | "diff" => {
                    allowed_by_name(workspace, &tool, args)
                        && reads(workspace, &tool, args) != Reads::Clear
                }
                _ => false,
            }
        }
    }
}

/// A read-only command or search held up only because its files cannot all be
/// worked out. "Ask first" asks about those; the other settings never did.
fn only_unclear(workspace: &Path, tool: &str, args: &Value) -> bool {
    let known = match tool {
        "bash" => args
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(|command| {
                let command = analyze_bash_command(command);
                !command.commands.is_empty()
                    && !command.has_background
                    && command.risk == CommandRisk::Safe
            }),
        "grep" | "search" | "parallel_ripgrep" | "diff" => true,
        _ => false,
    };
    known
        && allowed_by_name(workspace, tool, args)
        && matches!(reads(workspace, tool, args), Reads::Unclear(_))
}

/// Whether nothing but the files it would read stands in the way.
fn allowed_by_name(workspace: &Path, tool: &str, args: &Value) -> bool {
    ActionFirewall::new(workspace)
        .check_step(&FirewallContext {
            tool_name: tool,
            args,
            workflow_state: None,
            annotations: None,
        })
        .is_allowed()
}

fn edits_project_file(workspace: &Path, tool: &str, args: &Value) -> bool {
    // The same argument the tool itself reads.
    let path = match tool {
        "write" | "edit" => args.get("file_path").or_else(|| args.get("path")),
        "notebook_edit" => args.get("path"),
        _ => None,
    };
    path.and_then(Value::as_str)
        .is_some_and(|path| project_place(workspace, path).is_some())
}

/// Where `raw` really is, when that is an ordinary place inside the project.
/// Links are followed, including those in folders above a file that does not
/// exist yet. `None` means ask.
fn project_place(workspace: &Path, raw: &str) -> Option<PathBuf> {
    let root = dunce::canonicalize(workspace).ok()?;
    // A project that holds the home folder would make every file "inside".
    let home = dunce::canonicalize(dirs::home_dir()?).ok()?;
    if home.starts_with(&root) {
        return None;
    }
    let typed = Path::new(raw.trim());
    if typed.as_os_str().is_empty()
        || typed.to_string_lossy().starts_with('~')
        || typed.components().any(|part| part == Component::ParentDir)
    {
        return None;
    }
    let mut existing = root.join(typed);
    let mut missing = Vec::new();
    let mut real = loop {
        match std::fs::symlink_metadata(&existing) {
            // A link to nowhere cannot be resolved, so it asks.
            Ok(_) => break dunce::canonicalize(&existing).ok()?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing.push(existing.file_name()?.to_owned());
                existing.pop();
            }
            Err(_) => return None,
        }
    };
    real.extend(missing.iter().rev());

    let inside = real.strip_prefix(&root).ok()?;
    let named = if typed.is_absolute() {
        Path::new(typed.file_name()?)
    } else {
        typed
    };
    if inside.as_os_str().is_empty()
        || is_protected(inside)
        || is_protected(named)
        || has_other_names(&real)
    {
        return None;
    }
    Some(real)
}

fn is_protected(path: &Path) -> bool {
    let protected = path.components().any(|part| {
        // Some file systems ignore case and invisible characters in names.
        let name: String = part
            .as_os_str()
            .to_string_lossy()
            .chars()
            .filter(char::is_ascii)
            .collect::<String>()
            .to_ascii_lowercase();
        PROTECTED_NAMES.contains(&name.as_str())
    });
    protected || is_private_name(path)
}

/// Whether a file is also known by another name, which may be outside the
/// project (package managers link files from a shared store this way).
fn has_other_names(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).is_ok_and(|file| file.is_file() && file.nlink() > 1)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

/// `mkdir`, `touch`, `cp`, `mv` or `git add` in its plainest form.
async fn is_plain_file_command(workspace: &Path, args: &Value) -> bool {
    let Some(options) = args.as_object() else {
        return false;
    };
    let only_plain_options = options.iter().all(|(name, value)| match name.as_str() {
        "command" | "timeout" | "description" => true,
        _ => value.is_null() || value == &Value::Bool(false),
    });
    let Some(command) = options.get("command").and_then(Value::as_str) else {
        return false;
    };
    // Letters that mean nothing to a shell. Quotes, globs, `~`, `$`, `=`, pipes,
    // redirects and new lines are all left out, so they ask.
    let is_plain = |letter: char| letter.is_ascii_alphanumeric() || " _./,+@-".contains(letter);
    if !only_plain_options || !command.chars().all(is_plain) {
        return false;
    }
    let words: Vec<&str> = command.split(' ').filter(|word| !word.is_empty()).collect();
    let in_project =
        |path: &&str| !path.starts_with('-') && project_place(workspace, path).is_some();
    match words.as_slice() {
        ["mkdir", "-p", paths @ ..] | ["mkdir" | "touch", paths @ ..] => {
            !paths.is_empty() && paths.iter().all(in_project)
        }
        ["cp" | "mv", sources @ .., target] => {
            !sources.is_empty() && adds_only_new_files(workspace, sources, target)
        }
        ["git", "add", paths @ ..] => {
            !paths.is_empty()
                && paths.iter().all(in_project)
                && paths
                    .iter()
                    .all(|path| kind(&workspace.join(path)) != Kind::Other)
                && git_add_runs_nothing(workspace).await
        }
        _ => false,
    }
}

#[derive(PartialEq, Eq)]
enum Kind {
    Missing,
    File,
    /// A folder, a link, or something that could not be read.
    Other,
}

fn kind(path: &Path) -> Kind {
    match std::fs::symlink_metadata(path) {
        Ok(found) if found.is_file() => Kind::File,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Kind::Missing,
        _ => Kind::Other,
    }
}

/// Every source is one plain file in the project and nothing is replaced. A
/// folder asks, because it can hold secret or protected files.
fn adds_only_new_files(workspace: &Path, sources: &[&str], target: &str) -> bool {
    if target.starts_with('-') {
        return false;
    }
    let Some(place) = project_place(workspace, target) else {
        return false;
    };
    let into_folder = place.is_dir();
    if !into_folder && sources.len() > 1 {
        return false;
    }
    let mut new_names = HashSet::new();
    sources.iter().all(|source| {
        if source.starts_with('-')
            || project_place(workspace, source).is_none()
            || kind(&workspace.join(source)) != Kind::File
        {
            return false;
        }
        let new = if into_folder {
            let Some(name) = Path::new(source).file_name() else {
                return false;
            };
            place.join(name)
        } else {
            place.clone()
        };
        kind(&new) == Kind::Missing
            && project_place(workspace, &new.to_string_lossy()).is_some()
            && new_names.insert(new.to_string_lossy().to_lowercase())
    })
}

/// Whether the repository's own settings leave `git add` a plain file step.
async fn git_add_runs_nothing(workspace: &Path) -> bool {
    let list = ["config", "--list", "--show-scope", "--name-only", "-z"];
    let Some(settings) = git(workspace, &list).await else {
        return false;
    };
    let fields: Vec<&str> = settings.split_terminator('\0').collect();
    let (pairs, rest) = fields.as_chunks::<2>();
    let safe_settings = rest.is_empty()
        && pairs.iter().all(|[scope, name]| {
            let name = name.to_ascii_lowercase();
            matches!(*scope, "system" | "global")
                || !(name.starts_with("filter.")
                    || name.starts_with("hook.")
                    || name.ends_with(".promisor")
                    || UNSAFE_GIT_SETTINGS.contains(&name.as_str()))
        });
    if !safe_settings {
        return false;
    }
    // This hook runs whenever the list of staged files changes.
    let Some(hooks) = git(workspace, &["rev-parse", "--git-path", "hooks"]).await else {
        return false;
    };
    let hooks = workspace.join(OsStr::new(hooks.trim_end_matches('\n')));
    kind(&hooks.join("post-index-change")) == Kind::Missing
}

/// Reads repository facts. Neither command used here runs repository code.
async fn git(workspace: &Path, args: &[&str]) -> Option<String> {
    let run = tokio::process::Command::new("git")
        .args(args)
        .current_dir(workspace)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(GIT_CHECK_TIMEOUT, run)
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8(output.stdout).ok())
        .flatten()
}

#[cfg(test)]
#[path = "unasked_tests.rs"]
mod tests;
