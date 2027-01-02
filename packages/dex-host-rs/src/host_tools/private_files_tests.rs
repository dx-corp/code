//! Every way a step can read a private file, as real calls in each setting.

use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;

use serde_json::json;

use super::*;

const SECRET: &str = "MADEUP-secret-value";
const ALL: [Permissions; 4] = [
    Permissions::Supervised,
    Permissions::Edits,
    Permissions::Routine,
    Permissions::Full,
];

struct Project {
    _folder: tempfile::TempDir,
    root: std::path::PathBuf,
    home: std::path::PathBuf,
}

fn put(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn git(root: &Path, args: &[&str]) {
    let done = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
}

/// `name` keeps each test's made-up secret its own, since a copy is told by
/// its contents.
fn project(name: &str) -> Project {
    let folder = tempfile::tempdir().unwrap();
    #[expect(clippy::disallowed_methods, reason = "these tests only build on Unix")]
    let top = folder.path().canonicalize().unwrap();
    let (root, home) = (top.join("garden"), top.join("person"));
    let secret = format!("{SECRET} {name}\n");
    for private in [
        ".ssh/id_ed25519",
        ".aws/credentials",
        ".netrc",
        "Library/Application Support/Google/Chrome/Default/Cookies",
        "Library/Keychains/login.keychain-db",
    ] {
        put(&home.join(private), &format!("{private} {secret}"));
    }
    put(&home.join("plan.txt"), "an ordinary plan\n");
    put(&root.join("notes.txt"), "an ordinary note\n");
    put(&root.join("src/tokenizer.rs"), "fn ordinary() {}\n");
    put(&root.join("conf/.env"), &format!("KEY=old {secret}"));
    std::fs::create_dir(root.join("links")).unwrap();
    for (link, file) in [
        ("ssh", ".ssh/id_ed25519"),
        (
            "cookies",
            "Library/Application Support/Google/Chrome/Default/Cookies",
        ),
        ("keychain", "Library/Keychains/login.keychain-db"),
        ("plan", "plan.txt"),
    ] {
        symlink(home.join(file), root.join("links").join(link)).unwrap();
    }
    git(&root, &["init", "-q"]);
    // Whatever the machine itself ignores.
    git(&root, &["add", "-A", "-f"]);
    git(&root, &["commit", "-qm", "first"]);
    put(&root.join("conf/.env"), &format!("KEY=new {secret}"));
    put(&root.join(".env"), &format!("KEY={secret}"));
    std::fs::create_dir(home.join("elsewhere")).unwrap();
    put(&home.join("elsewhere/.env"), &format!("KEY={secret}"));
    std::fs::create_dir(root.join("outer")).unwrap();
    symlink(home.join("elsewhere"), root.join("outer/inner")).unwrap();
    Project {
        _folder: folder,
        root,
        home,
    }
}

impl Project {
    fn tools(&self, permissions: Permissions) -> HostTools {
        let config = maestro_local_host::agent::NativeAgentConfig {
            cwd: self.root.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let host = maestro_local_host::agent::dex_loop_execution_host(
            Arc::new(maestro_local_host::agent::tool_host::BuiltInToolHost),
            &config,
            maestro_runtime::agent::CredentialVault::new(),
        )
        .expect("local host");
        HostTools::new(host, ApprovalMode::Selective).with_permissions(permissions)
    }

    /// What was asked, and what came back when the step ran unasked.
    async fn call(
        &self,
        permissions: Permissions,
        tool: &str,
        args: Value,
    ) -> Result<String, String> {
        let tools = self.tools(permissions);
        let call = proposed(tool, args);
        match tools.policy(&context(), &call).await {
            Verdict::Allow => Ok(ran(&tools, &call).await),
            Verdict::AskOnCall { question } => Err(question),
            other => panic!("{tool}: {other:?}"),
        }
    }
}

fn proposed(tool: &str, args: Value) -> ProposedCall {
    ProposedCall::new(
        CallId::new("step"),
        ToolName::new(tool),
        args,
        PrincipalId::new("test"),
    )
}

fn context() -> Context {
    let thread = ThreadId {
        org: "local".into(),
        workspace: "local".into(),
        thread: "test".into(),
    };
    dex_loop::rehydrate(thread, &[])
}

async fn ran(tools: &HostTools, call: &ProposedCall) -> String {
    let thread = ThreadId {
        org: "local".into(),
        workspace: "local".into(),
        thread: "test".into(),
    };
    match tools
        .run(&thread, call, &CancellationToken::new())
        .await
        .output
    {
        dex_loop::Output::Text(text) => text,
        _ => String::new(),
    }
}

/// Calls each step in each setting and lists every wrong answer at once.
async fn expect(project: &Project, steps: &[(&str, Value, [bool; 4])]) {
    let mut wrong = Vec::new();
    for (tool, args, asks) in steps {
        for (permissions, asks) in ALL.into_iter().zip(asks) {
            let answer = project.call(permissions, tool, args.clone()).await;
            if answer.is_err() != *asks {
                wrong.push(format!("{permissions:?} {tool} {args}: {answer:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_private_file_is_asked_about_by_every_route() {
    let project = project("routes");
    let home = project.home.display();
    let key = format!("{home}/.ssh/id_ed25519");
    let cookies = format!("{home}/Library/Application Support/Google/Chrome/Default/Cookies");
    let keychain = format!("{home}/Library/Keychains/login.keychain-db");
    // Full access lets commands run, which its own text says.
    let command = |command: String| {
        (
            "bash",
            json!({"command": command}),
            [true, true, true, false],
        )
    };
    let read = |tool, args| (tool, args, [true; 4]);
    expect(
        &project,
        &[
            read("read", json!({"path": key})),
            read("read", json!({"path": format!("{home}/.aws/credentials")})),
            read("read", json!({"path": cookies})),
            read("read", json!({"path": keychain})),
            read("read", json!({"path": "links/ssh"})),
            read("read", json!({"path": "links/cookies"})),
            read("read", json!({"path": "links/keychain"})),
            read("read", json!({"path": ".env"})),
            read("grep", json!({"pattern": "MADEUP", "path": "links/ssh"})),
            read("grep", json!({"pattern": "MADEUP", "path": format!("{home}/.ssh")})),
            command(format!("cat {key}")),
            command(format!("cat {home}/.aws/credentials")),
            command(format!("cat {home}/.netrc")),
            command(format!("cat '{cookies}'")),
            command(format!("cat {keychain}")),
            command(format!("grep MADEUP {key}")),
            command(format!("head -1 {key}")),
            command("cat links/ssh".into()),
            command("cat links/cookies".into()),
            command("cat links/keychain".into()),
            command("cat .env".into()),
            command("cat notes.txt .env".into()),
            command("cat notes.txt && cat .env".into()),
            command("cat notes.txt\ncat .env".into()),
            command("cat < .env".into()),
            command("cat .env | head -1".into()),
            command("grep -f .env notes.txt".into()),
            command("grep -rn MADEUP .".into()),
            command("rg --hidden --no-ignore MADEUP".into()),
            command("rg -L MADEUP links".into()),
            command("rg -L --hidden --no-ignore MADEUP outer".into()),
            command("grep -Rn MADEUP outer".into()),
            command("git --no-pager show --no-ext-diff --no-textconv --no-show-signature --oneline HEAD:conf/.env".into()),
            command("git -c core.fsmonitor=false diff --no-ext-diff --no-textconv -- conf/.env".into()),
            command("git show HEAD:conf/.env".into()),
            command("git diff HEAD -- conf/.env".into()),
            command("find . -name .env -exec cat {} +".into()),
            command("less .env".into()),
            command("sed -n 1p .env".into()),
            command("python3 -c 'print(open(\".env\").read())'".into()),
            command("cat ~/.ssh/id_ed25519".into()),
            command(format!("cp {key} copied-key.txt")),
        ],
    )
    .await;
    // Searches of the whole folder that would open one.
    let searches = [true, true, true, false];
    expect(
        &project,
        &[
            (
                "search",
                json!({"pattern": "MADEUP", "includeHidden": true}),
                searches,
            ),
            ("diff", json!({}), searches),
        ],
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn replacing_a_private_file_asks_and_never_shows_its_old_text() {
    let project = project("replace");
    let key = project.home.join(".ssh/id_ed25519");
    for permissions in ALL {
        for (path, real) in [
            (".env", project.root.join(".env")),
            ("links/ssh", key.clone()),
        ] {
            let args = json!({"path": path, "content": "KEY=new"});
            let question = project.call(permissions, "write", args).await;
            let question = question.expect_err("asks");
            assert!(question.starts_with("Replaces the whole of"), "{question}");
            assert!(question.contains(&*real.to_string_lossy()), "{question}");
        }
    }
    let other = json!({"path": "src/.env.new", "content": "KEY=new"});
    assert!(
        project
            .call(Permissions::Full, "write", other)
            .await
            .is_ok()
    );

    let file = project.root.join(".env");
    for (changed, written) in [(true, false), (false, true)] {
        put(&file, &format!("KEY={SECRET}\n"));
        let tools = project.tools(Permissions::Full);
        let call = proposed("write", json!({"path": ".env", "content": "KEY=new"}));
        assert!(matches!(
            tools.policy(&context(), &call).await,
            Verdict::AskOnCall { .. }
        ));
        tools.hold_to(&call.id, FileVersion::of(&file));
        if changed {
            put(&file, &format!("KEY={SECRET} mine\n"));
        }
        let answer = ran(&tools, &call).await;
        assert!(!answer.contains(SECRET), "{answer}");
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(text == "KEY=new", written, "{answer}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn replacing_a_file_that_is_not_text_asks_and_then_goes_ahead() {
    let project = project("not-text");
    let samples: [(&str, &[u8]); 3] = [
        ("logo.png", b"\x89PNG\r\n\x1a\n\0\0"),
        ("data.bin", b"\xff\xfe plain"),
        ("plan.pdf", b"%PDF-1.4 plain"),
    ];
    for (name, old) in samples {
        let file = project.root.join(name);
        for permissions in ALL {
            std::fs::write(&file, old).unwrap();
            let tools = project.tools(permissions);
            let args = json!({"path": name, "content": "new"});
            let call = proposed("write", args);
            let Verdict::AskOnCall { question } = tools.policy(&context(), &call).await else {
                panic!("{name} {permissions:?}: not asked");
            };
            assert!(question.contains("cannot read as text"), "{question}");
            tools.hold_to(&call.id, FileVersion::of(&file));
            let answer = ran(&tools, &call).await;
            assert_eq!(std::fs::read(&file).unwrap(), b"new", "{answer}");
        }
    }
    // The agent reads a text file itself, so nobody is asked.
    for permissions in ALL {
        let args = json!({"path": "notes.txt", "content": "new"});
        let tools = project.tools(permissions);
        let call = proposed("write", args);
        let Verdict::Deny(why) = tools.policy(&context(), &call).await else {
            panic!("{permissions:?}: not sent to read");
        };
        assert!(why.contains("Read the whole file first"), "{why}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_about_a_link_names_the_real_file() {
    let project = project("question");
    let key = project.home.join(".ssh/id_ed25519");
    for (tool, args) in [
        ("read", json!({"path": "links/ssh"})),
        ("bash", json!({"command": "cat links/ssh"})),
        ("bash", json!({"command": "cp links/ssh copied-key.txt"})),
    ] {
        let question = project
            .call(Permissions::Supervised, tool, args)
            .await
            .expect_err("asks");
        assert!(question.contains(&*key.to_string_lossy()), "{question}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_of_a_private_file_is_private_too() {
    let project = project("copy");
    let copy = format!(
        "cp {}/.ssh/id_ed25519 copied-key.txt",
        project.home.display()
    );
    let tools = project.tools(Permissions::Supervised);
    let call = proposed("bash", json!({"command": copy}));
    assert!(matches!(
        tools.policy(&context(), &call).await,
        Verdict::AskOnCall { .. }
    ));
    // The person allowed it.
    ran(&tools, &call).await;
    assert!(project.root.join("copied-key.txt").exists());
    expect(
        &project,
        &[
            ("read", json!({"path": "copied-key.txt"}), [true; 4]),
            (
                "bash",
                json!({"command": "cat copied-key.txt"}),
                [true, true, true, false],
            ),
            (
                "bash",
                json!({"command": "grep -rn MADEUP copied-key.txt"}),
                [true, true, true, false],
            ),
        ],
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ordinary_steps_keep_running() {
    let project = project("ordinary");
    let home = project.home.display();
    let never = [false; 4];
    // Only "Ask first" asks when a command leaves the project or cannot be
    // worked out.
    let ask_first = [true, false, false, false];
    let bash = |command: &str| json!({"command": command});
    expect(
        &project,
        &[
            ("read", json!({"path": "notes.txt"}), never),
            ("read", json!({"path": "links/plan"}), never),
            ("grep", json!({"pattern": "ordinary"}), never),
            ("search", json!({"pattern": "ordinary"}), never),
            ("bash", bash("cat notes.txt"), never),
            ("bash", bash("cat notes.txt | head -1"), never),
            ("bash", bash("rg ordinary"), never),
            ("bash", bash("rg ordinary src"), never),
            ("bash", bash("grep -rn ordinary src"), never),
            ("bash", bash("ls -la"), never),
            ("bash", bash("git log --oneline --no-show-signature"), never),
            ("bash", bash(&format!("cat {home}/plan.txt")), ask_first),
            ("bash", bash("cat links/plan"), ask_first),
            (
                "bash",
                bash("git show --no-ext-diff --no-textconv --no-show-signature --oneline HEAD"),
                ask_first,
            ),
        ],
    )
    .await;
}
