use super::*;
use serde_json::json;
use tempfile::TempDir;

const LOOSER: [Permissions; 3] = [Permissions::Edits, Permissions::Routine, Permissions::Full];

/// A project folder beside an "outside" folder, with a git repository in it.
struct Project {
    _parent: TempDir,
    root: PathBuf,
    outside: PathBuf,
}

impl Project {
    fn new() -> Self {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("project");
        let outside = parent.path().join("outside");
        for folder in [&root.join("src"), &outside] {
            std::fs::create_dir_all(folder).unwrap();
        }
        for file in ["src/main.rs", "notes.txt", ".env"] {
            std::fs::write(root.join(file), "old").unwrap();
        }
        std::fs::write(outside.join("theirs.txt"), "old").unwrap();
        let project = Self {
            _parent: parent,
            root,
            outside,
        };
        project.git(&["init", "-q"]);
        project
    }

    fn git(&self, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(&self.root)
            .status()
            .unwrap();
        assert!(status.success());
    }

    async fn runs(&self, permissions: Permissions, tool: &str, args: Value) -> bool {
        runs_unasked(&self.root, permissions, tool, &args).await
    }

    async fn writes(&self, permissions: Permissions, path: &str) -> bool {
        self.runs(
            permissions,
            "write",
            json!({"file_path": path, "content": ""}),
        )
        .await
    }

    async fn command(&self, permissions: Permissions, command: &str) -> bool {
        self.runs(permissions, "bash", json!({"command": command}))
            .await
    }
}

#[test]
fn a_missing_or_unknown_choice_is_supervised() {
    for choice in [
        None,
        Some(""),
        Some("approval-required"),
        Some("Full-Access"),
        Some("yolo"),
    ] {
        assert_eq!(Permissions::from_choice(choice), Permissions::Supervised);
    }
    assert_eq!(
        Permissions::from_choice(Some("auto-accept-edits")),
        Permissions::Edits
    );
    assert_eq!(Permissions::from_choice(Some("auto")), Permissions::Routine);
    assert_eq!(
        Permissions::from_choice(Some("full-access")),
        Permissions::Full
    );
}

#[tokio::test]
async fn supervised_lets_nothing_past() {
    let project = Project::new();
    assert!(!project.writes(Permissions::Supervised, "notes.txt").await);
    for command in ["touch new.txt", "mkdir new", "git add notes.txt"] {
        assert!(
            !project.command(Permissions::Supervised, command).await,
            "{command}"
        );
    }
}

#[tokio::test]
async fn edits_inside_the_project_run_and_commands_still_ask() {
    let project = Project::new();
    let absolute = project.root.join("src/main.rs");
    for path in [
        "notes.txt",
        "src/main.rs",
        "new/deep/file.rs",
        absolute.to_str().unwrap(),
    ] {
        assert!(project.writes(Permissions::Edits, path).await, "{path}");
        assert!(project.writes(Permissions::Routine, path).await, "{path}");
    }
    assert!(
        project
            .runs(Permissions::Edits, "edit", json!({"path": "notes.txt"}))
            .await
    );
    for command in ["touch new.txt", "mkdir new", "git add notes.txt"] {
        assert!(
            !project.command(Permissions::Edits, command).await,
            "{command}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn no_edit_or_command_leaves_the_project_unasked() {
    use std::os::unix::fs::symlink;
    let project = Project::new();
    let (root, outside) = (&project.root, &project.outside);
    symlink(outside, root.join("way-out")).unwrap();
    symlink(outside.join("theirs.txt"), root.join("link.txt")).unwrap();
    symlink(outside.join("not-there"), root.join("dangling")).unwrap();
    symlink(root.join(".git"), root.join("plain-name")).unwrap();
    std::fs::hard_link(outside.join("theirs.txt"), root.join("shared.txt")).unwrap();
    let outside_file = outside.join("theirs.txt");
    for path in [
        "../outside/theirs.txt",
        "src/../../outside/theirs.txt",
        "src/../notes.txt",
        outside_file.to_str().unwrap(),
        "~/notes.txt",
        "way-out/new.txt",
        "way-out/new/deep.txt",
        "link.txt",
        "dangling",
        "dangling/new.txt",
        "shared.txt",
        "plain-name/config",
        "notes.txt/below",
        "",
        ".",
    ] {
        for permissions in [Permissions::Edits, Permissions::Routine] {
            assert!(!project.writes(permissions, path).await, "write {path}");
        }
        let command = format!("touch {path}");
        assert!(
            !project.command(Permissions::Routine, &command).await,
            "{command}"
        );
    }
}

#[tokio::test]
async fn secret_files_and_files_that_run_code_ask() {
    let project = Project::new();
    for path in [
        ".env",
        "src/.env.local",
        ".git/config",
        ".GIT/hooks/pre-commit",
        "vendor/.git/config",
        ".composer/hooks.toml",
        ".maestro/config.toml",
        ".husky/pre-commit",
        ".vscode/tasks.json",
        ".gitattributes",
        "id_rsa",
    ] {
        for permissions in [Permissions::Edits, Permissions::Routine] {
            assert!(!project.writes(permissions, path).await, "write {path}");
        }
        for command in [
            format!("touch {path}"),
            format!("cp notes.txt {path}"),
            format!("mv notes.txt {path}"),
            format!("cp {path} copy.txt"),
            format!("mv {path} copy.txt"),
            format!("git add {path}"),
        ] {
            assert!(
                !project.command(Permissions::Routine, &command).await,
                "{command}"
            );
        }
    }
}

#[tokio::test]
async fn a_project_that_holds_the_home_folder_always_asks() {
    let home = dirs::home_dir().unwrap();
    for workspace in [home.as_path(), Path::new("/")] {
        let args = json!({"file_path": "notes.txt"});
        assert!(!runs_unasked(workspace, Permissions::Routine, "write", &args).await);
    }
}

#[tokio::test]
async fn auto_runs_only_the_plain_file_commands() {
    let project = Project::new();
    std::fs::write(project.root.join("src/notes.txt"), "old").unwrap();
    for command in [
        "mkdir new",
        "mkdir -p new/deep other",
        "touch new.txt src/new.rs",
        "cp notes.txt copy.txt",
        "cp src/main.rs .//other.rs",
        "mv notes.txt moved.txt",
        "mv src/main.rs new.rs",
        "git add notes.txt src/main.rs",
        "git add deleted.txt",
    ] {
        assert!(
            project.command(Permissions::Routine, command).await,
            "{command}"
        );
    }
    for command in [
        // Replaces a file, or could.
        "cp notes.txt src/main.rs",
        "mv notes.txt src",
        "cp src/notes.txt notes.txt src",
        // Folders and more than one file onto a name.
        "cp src copy",
        "mv src moved",
        "cp notes.txt src/main.rs new",
        // Flags and forms not on the list.
        "cp -r src copy",
        "cp -f notes.txt copy.txt",
        "mkdir -m 777 new",
        "touch -r notes.txt new.txt",
        "touch",
        "cp notes.txt",
        "git add",
        "git add .",
        "git add -A",
        "git add src",
        "git add -f notes.txt",
        "git commit -m done",
        "git -C .. add notes.txt",
        "rm notes.txt",
        "ln notes.txt other",
        "/bin/touch new.txt",
        // Anything a shell would read as more than words.
        "touch a; rm notes.txt",
        "touch a && rm notes.txt",
        "touch a | sh",
        "touch a & rm notes.txt",
        "touch a\nrm notes.txt",
        "touch a > notes.txt",
        "touch $(id)",
        "touch `id`",
        "touch $HOME/a",
        "touch *",
        "touch {a,b}",
        "touch 'a b'",
        "touch a\\ b",
        "touch =ls",
        "PATH=. touch a",
        "env touch a",
        "touch\ta",
    ] {
        assert!(
            !project.command(Permissions::Routine, command).await,
            "{command}"
        );
    }
    for option in ["bypass_sandbox", "run_in_background", "something_new"] {
        let args = json!({"command": "touch new.txt", option: true});
        assert!(
            !project.runs(Permissions::Routine, "bash", args).await,
            "{option}"
        );
    }
}

#[tokio::test]
async fn copying_two_files_with_one_name_asks() {
    let project = Project::new();
    for folder in ["a", "b", "to"] {
        std::fs::create_dir(project.root.join(folder)).unwrap();
        std::fs::write(project.root.join(folder).join("same.txt"), "old").unwrap();
    }
    std::fs::remove_file(project.root.join("to/same.txt")).unwrap();
    assert!(
        project
            .command(Permissions::Routine, "cp a/same.txt to")
            .await
    );
    assert!(
        !project
            .command(Permissions::Routine, "cp a/same.txt b/same.txt to")
            .await
    );
}

#[tokio::test]
async fn git_add_asks_when_the_repository_could_run_code() {
    for (name, value) in [
        ("filter.tidy.clean", "sh tidy.sh"),
        ("filter.tidy.process", "sh tidy.sh"),
        ("core.fsmonitor", "./watch.sh"),
        ("core.worktree", "/"),
    ] {
        let project = Project::new();
        assert!(
            project
                .command(Permissions::Routine, "git add notes.txt")
                .await
        );
        project.git(&["config", name, value]);
        assert!(
            !project
                .command(Permissions::Routine, "git add notes.txt")
                .await,
            "{name}"
        );
    }

    // The same setting in a file the repository includes.
    let project = Project::new();
    std::fs::write(
        project.root.join("more"),
        "[filter \"tidy\"]\n\tclean = sh tidy.sh\n",
    )
    .unwrap();
    project.git(&["config", "include.path", "../more"]);
    assert!(
        !project
            .command(Permissions::Routine, "git add notes.txt")
            .await
    );

    // A hook that runs when staged files change, in the usual or a chosen folder.
    let project = Project::new();
    std::fs::create_dir_all(project.root.join(".git/hooks")).unwrap();
    std::fs::write(project.root.join(".git/hooks/post-index-change"), "").unwrap();
    assert!(
        !project
            .command(Permissions::Routine, "git add notes.txt")
            .await
    );
    let project = Project::new();
    project.git(&["config", "core.hooksPath", "hooks"]);
    assert!(
        project
            .command(Permissions::Routine, "git add notes.txt")
            .await
    );
    std::fs::create_dir(project.root.join("hooks")).unwrap();
    std::fs::write(project.root.join("hooks/post-index-change"), "").unwrap();
    assert!(
        !project
            .command(Permissions::Routine, "git add notes.txt")
            .await
    );

    // Not a repository, so nothing can be told.
    let project = Project::new();
    std::fs::remove_dir_all(project.root.join(".git")).unwrap();
    assert!(
        !project
            .command(Permissions::Routine, "git add notes.txt")
            .await
    );
}

#[tokio::test]
async fn full_access_covers_edits_and_commands_only() {
    let project = Project::new();
    assert!(
        project
            .command(Permissions::Full, "cargo build && ./run.sh")
            .await
    );
    assert!(
        project
            .writes(Permissions::Full, "/somewhere/else.txt")
            .await
    );
    for tool in [
        "spawn_subagent",
        "gh_pr",
        "webfetch",
        "mcp__mail__send",
        "computer",
    ] {
        for permissions in LOOSER {
            assert!(!project.runs(permissions, tool, json!({})).await, "{tool}");
        }
    }
}
