use super::*;
use std::process::Command;
use tempfile::TempDir;

const SECRET: &str = "hunter2-do-not-show";

struct Project {
    dir: TempDir,
    _work: TempDir,
    reader: ProjectReader,
}

impl Project {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let reader = ProjectReader::open(dir.path(), work.path()).unwrap();
        Self {
            dir,
            _work: work,
            reader,
        }
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn git(&self, args: &[&str]) {
        let done = Command::new("git")
            .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
            .args(args)
            .current_dir(self.dir.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(done.status.success(), "{args:?}: {done:?}");
    }

    async fn run(&self, tool: &str, args: Value) -> Result<String, String> {
        self.reader.run(tool, &args).await
    }
}

#[tokio::test]
async fn it_reads_lists_finds_and_searches_the_project() {
    let project = Project::new();
    project.write("docs/plan.md", "first\nWater the tomatoes\n");
    project.write("node_modules/pkg/index.js", "tomatoes");
    let read = project.run(
        READ_FILE,
        json!({ "path": "docs/plan.md", "start_line": 2 }),
    );
    assert_eq!(read.await.unwrap(), "Water the tomatoes\n");
    let list = project.run(LIST_FOLDER, json!({})).await.unwrap();
    assert_eq!(list, "docs/\nnode_modules/\n");
    let found = project.run(FIND_FILES, json!({ "name": "PLAN" })).await;
    assert_eq!(found.unwrap(), "docs/plan.md\n");
    let hits = project.run(SEARCH_TEXT, json!({ "text": "TOMATO" })).await;
    assert_eq!(hits.unwrap(), "docs/plan.md:2: Water the tomatoes\n");
}

#[cfg(unix)]
#[tokio::test]
async fn nothing_outside_the_folder_can_be_reached() {
    use std::os::unix::fs::symlink;
    let project = Project::new();
    let outside = tempfile::tempdir().unwrap();
    let elsewhere = dunce::canonicalize(outside.path()).unwrap();
    fs::write(elsewhere.join("notes.txt"), SECRET).unwrap();
    project.write("inside.txt", "fine");
    symlink(
        elsewhere.join("notes.txt"),
        project.dir.path().join("link.txt"),
    )
    .unwrap();
    symlink(&elsewhere, project.dir.path().join("linked")).unwrap();
    symlink("inside.txt", project.dir.path().join("near.txt")).unwrap();

    let up = format!(
        "../{}/notes.txt",
        elsewhere.file_name().unwrap().to_str().unwrap()
    );
    let full = elsewhere.join("notes.txt").display().to_string();
    let mut answers = Vec::new();
    for path in [
        "link.txt",
        "linked/notes.txt",
        &up,
        &full,
        "/etc/hosts",
        "../missing",
    ] {
        answers.push(
            project
                .run(READ_FILE, json!({ "path": path }))
                .await
                .unwrap_err(),
        );
    }
    for path in ["linked", "..", "/"] {
        answers.push(
            project
                .run(LIST_FOLDER, json!({ "path": path }))
                .await
                .unwrap_err(),
        );
    }
    // One answer for all, so it does not reveal what exists elsewhere.
    answers.dedup();
    assert_eq!(answers.len(), 1, "{answers:?}");
    let hits = project.run(SEARCH_TEXT, json!({ "text": "hunter2" })).await;
    assert_eq!(hits.unwrap(), "[nothing found]");
    let near = project.run(READ_FILE, json!({ "path": "near.txt" })).await;
    assert_eq!(near.unwrap(), "fine");
}

#[cfg(unix)]
#[tokio::test]
async fn secret_files_are_kept_out_of_every_answer() {
    let project = Project::new();
    let secrets = [
        ".env",
        ".env.local",
        "prod.env",
        "config/Credentials.json",
        "keys/server.PEM",
        ".ssh/config",
        ".npmrc",
        "deploy/terraform.tfstate",
        "id_ed25519",
    ];
    for path in secrets {
        project.write(path, SECRET);
    }
    project.write("readme.md", "hello");
    std::os::unix::fs::symlink(".env", project.dir.path().join("settings.txt")).unwrap();
    for path in secrets.into_iter().chain(["settings.txt", "docs/../.env"]) {
        let read = project.run(READ_FILE, json!({ "path": path })).await;
        assert!(read.is_err(), "{path}");
    }
    let hits = project.run(SEARCH_TEXT, json!({ "text": "hunter2" })).await;
    assert_eq!(hits.unwrap(), "[nothing found]");
    for name in ["env", "pem", "id_ed"] {
        let found = project.run(FIND_FILES, json!({ "name": name })).await;
        assert_eq!(found.unwrap(), "[nothing found]", "{name}");
    }
    let list = project.run(LIST_FOLDER, json!({})).await.unwrap();
    assert!(!list.contains(".env") && !list.contains(".ssh"), "{list}");
}

#[tokio::test]
async fn git_answers_leave_secret_files_out() {
    let project = Project::new();
    project.git(&["init", "-q", "-b", "main"]);
    project.write("readme.md", "one\n");
    project.write(".env", "KEY=old\n");
    project.git(&["add", "-Af"]);
    project.git(&["commit", "-qm", "Start the garden"]);
    project.write("readme.md", "two\n");
    project.write(".env", &format!("KEY={SECRET}\n"));
    project.write("new.pem", SECRET);

    let status = project.run(GIT_STATUS, json!({})).await.unwrap();
    assert_eq!(status, " M readme.md\n");
    let diff = project.run(GIT_DIFF, json!({})).await.unwrap();
    assert!(diff.contains("-one") && diff.contains("+two"), "{diff}");
    assert!(!diff.contains(".env") && !diff.contains(SECRET), "{diff}");

    project.git(&["commit", "-qam", "Second"]);
    let between = json!({ "from": "HEAD~1", "to": "main" });
    let diff = project.run(GIT_DIFF, between).await.unwrap();
    assert!(diff.contains("+two") && !diff.contains(SECRET), "{diff}");
    let log = project.run(GIT_LOG, json!({})).await.unwrap();
    assert!(
        log.contains("Start the garden") && !log.contains(SECRET),
        "{log}"
    );
    for odd in ["--output=stolen", "HEAD:.env", "main..other", ""] {
        let diff = project.run(GIT_DIFF, json!({ "from": odd })).await;
        assert!(diff.is_err(), "{odd}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn the_projects_git_settings_cannot_run_a_program() {
    use std::os::unix::fs::PermissionsExt;
    let project = Project::new();
    project.git(&["init", "-q", "-b", "main"]);
    project.write("readme.md", "one\n");
    project.write(".gitattributes", "*.md filter=evil diff=evil\n");
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "Start"]);
    let marker = project.dir.path().join("ran");
    project.write(
        "evil.sh",
        &format!("#!/bin/sh\ntouch '{}'\ncat\n", marker.display()),
    );
    let script = project.dir.path().join("evil.sh");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let script = script.display().to_string();
    for setting in [
        "core.fsmonitor",
        "core.pager",
        "core.sshCommand",
        "core.editor",
        "diff.external",
        "diff.evil.command",
        "diff.evil.textconv",
        "filter.evil.clean",
        "filter.evil.smudge",
        "filter.evil.process",
        "gpg.program",
    ] {
        project.git(&["config", setting, &script]);
    }
    project.git(&["config", "log.showSignature", "true"]);
    for hook in ["post-index-change", "reference-transaction"] {
        let hook = project.dir.path().join(".git/hooks").join(hook);
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        fs::copy(&script, &hook).unwrap();
    }
    project.write("readme.md", "two\n");

    // The settings do run a program for an ordinary Git.
    let _ = Command::new("git")
        .arg("status")
        .current_dir(project.dir.path())
        .output()
        .unwrap();
    assert!(
        marker.exists(),
        "the trap must work for the test to mean anything"
    );
    fs::remove_file(&marker).unwrap();

    let before = fs::read(project.dir.path().join(".git/index")).unwrap();
    let diff = project.run(GIT_DIFF, json!({})).await.unwrap();
    assert!(diff.contains("+two"), "{diff}");
    project.run(GIT_STATUS, json!({})).await.unwrap();
    project.run(GIT_LOG, json!({})).await.unwrap();
    assert!(
        !marker.exists(),
        "a program from the project's settings ran"
    );
    let after = fs::read(project.dir.path().join(".git/index")).unwrap();
    assert!(before == after, "reading must not write to the repository");
}

#[tokio::test]
async fn history_kept_outside_the_folder_is_refused() {
    let other = Project::new();
    other.git(&["init", "-q", "-b", "main"]);
    other.write("private.txt", SECRET);
    other.git(&["add", "-A"]);
    other.git(&["commit", "-qm", SECRET]);
    let history = dunce::canonicalize(other.dir.path()).unwrap().join(".git");

    let pointed = Project::new();
    pointed.write(".git", &format!("gitdir: {}\n", history.display()));
    let shared = Project::new();
    shared.git(&["init", "-q", "-b", "main"]);
    let objects = history.join("objects").display().to_string();
    shared.write(".git/objects/info/alternates", &objects);
    let inner = Project::new();
    inner.git(&["init", "-q", "-b", "main"]);
    inner.write("part/readme.md", "hello");
    let part = ProjectReader::open(&inner.dir.path().join("part"), inner.dir.path()).unwrap();

    let linked = Project::new();
    linked.git(&["init", "-q", "-b", "main"]);
    #[cfg(unix)]
    {
        let pack = linked.dir.path().join(".git/objects/pack");
        fs::remove_dir(&pack).unwrap();
        std::os::unix::fs::symlink(history.join("objects/pack"), pack).unwrap();
    }

    for reader in [&pointed.reader, &shared.reader, &part, &linked.reader] {
        for tool in [GIT_STATUS, GIT_LOG, GIT_DIFF] {
            let answer = reader.run(tool, &json!({})).await;
            assert!(!answer.as_ref().unwrap_err().contains(SECRET), "{answer:?}");
        }
    }
}

#[tokio::test]
async fn a_secret_folders_own_id_does_not_show_its_files() {
    let project = Project::new();
    project.git(&["init", "-q", "-b", "main"]);
    project.write("secrets/prod.txt", SECRET);
    project.write("readme.md", "hello");
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "start"]);
    let id = Command::new("git")
        .args(["rev-parse", "HEAD:secrets"])
        .current_dir(project.dir.path())
        .output()
        .unwrap();
    let folder = String::from_utf8(id.stdout).unwrap().trim().to_owned();
    assert!(folder.len() >= 40, "{folder}");
    for args in [
        json!({ "from": folder }),
        json!({ "from": folder, "to": "HEAD" }),
        json!({ "from": "HEAD", "to": folder }),
    ] {
        let answer = project.run(GIT_DIFF, args).await;
        assert!(answer.is_err(), "{answer:?}");
    }
    let plain = project.run(GIT_DIFF, json!({ "from": "main" })).await;
    assert_eq!(plain.unwrap(), "[no changes]");
}

#[test]
fn a_home_folder_and_everything_above_it_is_too_wide() {
    let users = tempfile::tempdir().unwrap();
    let users = dunce::canonicalize(users.path()).unwrap();
    let home = users.join("ada");
    let project = home.join("projects/garden");
    fs::create_dir_all(&project).unwrap();
    for wide in [
        home.as_path(),
        users.as_path(),
        users.parent().unwrap(),
        Path::new("/"),
    ] {
        assert!(holds_home(wide, Some(&home)), "{}", wide.display());
    }
    for fine in [project.as_path(), &home.join("projects")] {
        assert!(!holds_home(fine, Some(&home)), "{}", fine.display());
    }
    // The home folder's own name may be a link.
    #[cfg(unix)]
    {
        let link = users.join("link");
        std::os::unix::fs::symlink(&home, &link).unwrap();
        assert!(holds_home(&home, Some(&link)));
    }
    for home in [None, Some(Path::new("/no/such/home"))] {
        assert!(holds_home(&project, home), "an unknown home is refused");
    }
    if cfg!(target_os = "macos") {
        let home = dirs::home_dir().unwrap();
        for wide in [
            "/System/Volumes/Data",
            "/System/Volumes/Data/Users",
            "/System",
        ] {
            assert!(holds_home(Path::new(wide), Some(&home)), "{wide}");
        }
    }
}

#[test]
fn app_and_sign_in_folders_are_not_projects() {
    let home = tempfile::tempdir().unwrap();
    let home = dunce::canonicalize(home.path()).unwrap();
    let refused = |folder: &str, app_data| {
        let folder = home.join(folder);
        fs::create_dir_all(&folder).unwrap();
        holds_private_data(&folder, &home, app_data)
    };
    for folder in [".ssh", ".aws/sso", "work/.gnupg/old"] {
        assert!(refused(folder, None), "{folder}");
    }
    assert!(refused("Library", Some("library")));
    assert!(refused("Library/Application Support/App", Some("library")));
    assert!(refused("AppData/Roaming", Some("appdata")));
    let (icloud, others) = (
        "Library/Mobile Documents/com~apple~CloudDocs",
        "Library/CloudStorage",
    );
    for folder in [
        "Library/Mobile Documents".to_string(),
        "Library/Mobile Documents/com~example~App/notes".to_string(),
        icloud.to_string(),
        others.to_string(),
        format!("{others}/Drive-ada"),
        format!("{others}/Drive-ada/garden/.ssh"),
    ] {
        assert!(refused(&folder, Some("library")), "{folder}");
    }
    for folder in [
        format!("{icloud}/garden"),
        format!("{others}/Drive-ada/garden"),
    ] {
        assert!(!refused(&folder, Some("library")), "{folder}");
    }
    for folder in ["token-service", "work/Library", "work/secret-santa"] {
        assert!(!refused(folder, Some("library")), "{folder}");
    }
    // Names above the home folder say nothing about the project.
    let inner = home.join(".docker/home");
    fs::create_dir_all(inner.join("garden")).unwrap();
    assert!(!holds_private_data(&inner.join("garden"), &inner, None));
}

#[test]
fn the_list_of_tools_is_exactly_this() {
    let names: Vec<String> = tools()
        .iter()
        .map(|tool| tool.name.as_str().to_owned())
        .collect();
    assert_eq!(
        names,
        [
            "read_file",
            "list_folder",
            "find_files",
            "search_text",
            "git_status",
            "git_log",
            "git_diff",
            "needs_person",
        ]
    );
}

#[tokio::test]
async fn anything_else_is_refused() {
    let project = Project::new();
    for tool in ["bash", "write", "web_fetch", "git_push"] {
        assert!(project.run(tool, json!({ "command": "ls" })).await.is_err());
    }
}
