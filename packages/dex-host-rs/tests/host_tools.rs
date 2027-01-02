//! Runs Maestro's real local execution host (`ToolExecutor`, hooks, sandbox,
//! action firewall) on the dex-loop kernel through `HostTools`, with a
//! scripted model.
//!
//! A command the native actor would have prompted for parks the turn on a
//! question about that exact call. Only the person's Confirm runs it, and the
//! scripted model never takes part in asking.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use dex_loop::{
    ApprovalMode as TurnMode, Budget, CallId, CancellationToken, ConfirmationDecision, Context,
    Engine, Event, Exit, Lexicon, Log, Model, ModelChunk, ModelError, Outcome, PrincipalId,
    ProposedCall, ThreadId, ToolName, ToolSpec, Tools, TurnId, Verdict, args_digest,
};
use futures_util::{Stream, stream};
use maestro_dex_host::{HEADLESS_GATED, HostTools, LocalEffects, LocalLog};
use maestro_local_host::agent::{NativeAgentConfig, dex_loop_execution_host};
use maestro_runtime::agent::CredentialVault;
use maestro_runtime::agent::native_host::{ApprovalMode, Permissions};
use serde_json::{Value, json};
use tempfile::TempDir;

type Script = Vec<Result<ModelChunk, ModelError>>;
type Step = Box<dyn Fn(&Context) -> Script + Send + Sync>;

/// One scripted response per model call; a step reads the context so it can
/// name a call id the engine assigned.
#[derive(Clone, Default)]
struct ScriptedModel {
    steps: Arc<Mutex<VecDeque<Step>>>,
}

impl ScriptedModel {
    fn new(steps: Vec<Step>) -> Self {
        Self {
            steps: Arc::new(Mutex::new(steps.into())),
        }
    }
}

impl Model for ScriptedModel {
    fn stream<'a>(
        &'a self,
        ctx: &'a Context,
        _tools: &'a [&'a ToolSpec],
    ) -> impl Stream<Item = Result<ModelChunk, ModelError>> + Send + 'a {
        let step = self
            .steps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front();
        let script = match step {
            Some(step) => step(ctx),
            None => vec![Err(ModelError {
                class: dex_loop::ErrorClass::Unknown,
                message: "no script left".into(),
            })],
        };
        stream::iter(script)
    }
}

fn call(name: &str, args: Value) -> Step {
    let name = name.to_owned();
    Box::new(move |_| {
        vec![Ok(ModelChunk::ToolCall {
            name: ToolName::new(&name),
            args: args.clone(),
        })]
    })
}

fn answer(text: &str) -> Step {
    let text = text.to_owned();
    Box::new(move |_| vec![Ok(ModelChunk::Text(text.clone()))])
}

fn thread() -> ThreadId {
    ThreadId {
        org: "local".into(),
        workspace: "local".into(),
        thread: "thread-1".into(),
    }
}

fn alice() -> PrincipalId {
    PrincipalId::new("alice")
}

fn host_tools(workspace: &Path, mode: ApprovalMode) -> HostTools {
    let config = NativeAgentConfig {
        cwd: workspace.to_string_lossy().into_owned(),
        ..NativeAgentConfig::default()
    };
    let host = dex_loop_execution_host(
        std::sync::Arc::new(maestro_local_host::agent::tool_host::BuiltInToolHost),
        &config,
        CredentialVault::new(),
    )
    .expect("compose host");
    HostTools::new(host, mode)
}

struct Turn {
    _state: TempDir,
    log: LocalLog,
    engine: Engine<LocalLog, ScriptedModel, HostTools, LocalEffects, Lexicon>,
    cancel: CancellationToken,
}

impl Turn {
    async fn start(tools: HostTools, mode: TurnMode, steps: Vec<Step>) -> Self {
        let state = TempDir::new().expect("state tempdir");
        let log = LocalLog::acquire(state.path().join("log"), &thread())
            .await
            .expect("acquire log");
        log.append(&[Event::UserMessage {
            author: None,
            interaction_mode: dex_loop::InteractionMode::Unspecified,
            turn: TurnId::new("t1"),
            message_id: None,
            model_binding: None,
            context_window_tokens: None,
            max_cost_micros: None,
            voice: None,
            page: None,
            specialist_profile: None,
            asker: None,
            principal: alice(),
            text: "make the marker".into(),
            attachments: Vec::new(),
            client_tools: Vec::new(),
            authorized_tools: Vec::new(),
            approval_mode: mode,
        }])
        .await
        .expect("append user message");
        let effects = LocalEffects::open(state.path().join("effects.json"))
            .await
            .expect("open effects ledger");
        let engine = Engine::new(
            log.clone(),
            ScriptedModel::new(steps),
            tools,
            effects,
            Lexicon::default(),
            Budget::default(),
        );
        Self {
            _state: state,
            log,
            engine,
            cancel: CancellationToken::new(),
        }
    }

    /// The same turn in a new process, which shares only what is on disk.
    #[cfg(unix)]
    async fn reopened(mut self, tools: HostTools) -> Self {
        self.engine = Engine::new(
            self.log.clone(),
            ScriptedModel::new(vec![answer("done")]),
            tools,
            LocalEffects::open(self._state.path().join("effects.json"))
                .await
                .expect("reopen effects ledger"),
            Lexicon::default(),
            Budget::default(),
        );
        self
    }

    async fn run(&self) -> Exit {
        let entries = self.log.read_all().await.expect("read for rehydrate");
        let mut ctx = dex_loop::rehydrate(thread(), &entries);
        self.engine.run(&mut ctx, &self.cancel).await.expect("run")
    }

    async fn events(&self) -> Vec<Event> {
        self.log
            .read_all()
            .await
            .expect("read log")
            .into_iter()
            .map(|(_, event)| event)
            .collect()
    }

    /// Answers the parked question the way the desktop's card does.
    async fn decide(&self, asked: &CallId, decision: ConfirmationDecision) {
        let binding = self
            .events()
            .await
            .into_iter()
            .find_map(|event| match event {
                Event::Question {
                    call,
                    confirmation: Some(binding),
                    ..
                } if &call == asked => Some(binding),
                _ => None,
            })
            .expect("the question carries the action binding");
        self.log
            .append(&[Event::Answer {
                call: asked.clone(),
                principal: alice(),
                text: format!("{decision:?}"),
                confirmation_decision: decision,
                args_digest: binding.args_digest,
                reply: None,
            }])
            .await
            .expect("append answer");
    }
}

/// `touch` writes, so the native actor's bash classifier asks first.
fn touch(workspace: &Path) -> Value {
    json!({"command": format!("touch {}", workspace.join("marker").display())})
}

#[tokio::test]
async fn the_catalog_offers_the_host_tools_and_no_way_for_the_model_to_confirm() {
    let workspace = TempDir::new().expect("workspace");
    let tools = host_tools(workspace.path(), ApprovalMode::Selective);
    let spec = |name: &str| tools.spec(&ToolName::new(name)).cloned();
    assert!(spec("read").expect("read").read_only);
    let bash = spec("bash").expect("bash");
    assert!(!bash.read_only);
    assert!(bash.schema["properties"]["confirmation"].is_null());
    assert!(spec("user.ask").is_none());
    assert!(spec("ask_user").is_some());
}

#[tokio::test]
async fn a_gated_command_runs_once_and_only_after_the_person_confirms_it() {
    let workspace = TempDir::new().expect("workspace");
    let marker = workspace.path().join("marker");
    let args = json!({"command": format!("echo ran >> {}", marker.display())});
    let tools = host_tools(workspace.path(), ApprovalMode::Selective);
    let turn = Turn::start(
        tools,
        TurnMode::Interactive,
        vec![call("bash", args.clone()), answer("created the marker")],
    )
    .await;

    let Exit::Asked(asked) = turn.run().await else {
        panic!("the turn parks on the command");
    };
    assert_eq!(
        turn.run().await,
        Exit::Asked(asked.clone()),
        "still waiting"
    );
    assert!(!marker.exists(), "nothing runs before the person decides");

    turn.decide(&asked, ConfirmationDecision::Confirm).await;
    turn.decide(&asked, ConfirmationDecision::Confirm).await;
    assert_eq!(turn.run().await, Exit::Done);
    assert_eq!(turn.run().await, Exit::Done);
    assert_eq!(std::fs::read_to_string(&marker).expect("ran"), "ran\n");
    assert!(matches!(
        turn.events().await.last(),
        Some(Event::Final { text, .. }) if text == "created the marker"
    ));
}

#[tokio::test]
async fn a_declined_command_never_runs_and_trying_again_asks_again() {
    let workspace = TempDir::new().expect("workspace");
    let marker = workspace.path().join("marker");
    let args = touch(workspace.path());
    let tools = host_tools(workspace.path(), ApprovalMode::Selective);
    let turn = Turn::start(
        tools,
        TurnMode::Interactive,
        vec![
            call("bash", args.clone()),
            call("bash", args),
            answer("left it alone"),
        ],
    )
    .await;

    let mut exit = turn.run().await;
    while let Exit::Asked(asked) = exit {
        turn.decide(&asked, ConfirmationDecision::Decline).await;
        exit = turn.run().await;
    }
    assert_eq!(exit, Exit::Done);
    assert!(!marker.exists(), "a declined command never runs");
}

#[tokio::test]
async fn a_changed_command_asks_again() {
    let workspace = TempDir::new().expect("workspace");
    let command =
        |name: &str| json!({"command": format!("touch {}", workspace.path().join(name).display())});
    let tools = host_tools(workspace.path(), ApprovalMode::Selective);
    let turn = Turn::start(
        tools,
        TurnMode::Interactive,
        vec![
            call("bash", command("shown")),
            call("bash", command("changed")),
            answer("done"),
        ],
    )
    .await;
    let Exit::Asked(first) = turn.run().await else {
        panic!("asks about the first command");
    };
    turn.decide(&first, ConfirmationDecision::Confirm).await;
    let Exit::Asked(second) = turn.run().await else {
        panic!("the changed command needs its own answer");
    };
    assert_ne!(first, second);
    assert!(workspace.path().join("shown").exists());
    assert!(!workspace.path().join("changed").exists());
}

/// Installs a hook in this process's own throwaway home that counts its runs
/// and answers with `answer`.
#[cfg(unix)]
fn install_hook(home: &Path, answer: &serde_json::Value) {
    let script = home.join("hook.sh");
    std::fs::write(
        &script,
        format!(
            "echo ran >> '{}'\ncat <<'EOF'\n{answer}\nEOF\n",
            home.join("hook-runs").display()
        ),
    )
    .expect("hook script");
    std::fs::create_dir_all(home.join(".composer")).expect("hook folder");
    std::fs::write(
        home.join(".composer/hooks.toml"),
        format!(
            "[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"sh '{}'\"\n",
            script.display()
        ),
    )
    .expect("hook config");
}

#[cfg(unix)]
#[test]
fn a_hook_rewrites_a_step_before_it_is_judged_and_only_once() {
    if maestro_local_host::config::test_reexec_for_process_isolation() {
        return;
    }
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(rewritten_steps());
}

#[cfg(unix)]
async fn rewritten_steps() {
    let home = TempDir::new().expect("home");
    // This process runs only this test.
    unsafe {
        std::env::set_var("HOME", home.path());
        std::env::set_var("MAESTRO_HOME", home.path().join(".maestro"));
    }
    let workspace = home.path().join("project");
    std::fs::create_dir(&workspace).expect("project");
    let touch =
        |name: &str| json!({"command": format!("touch {}", workspace.join(name).display())});
    let hook_runs = || {
        std::fs::read_to_string(home.path().join("hook-runs"))
            .map_or(0, |runs| runs.lines().count())
    };

    // A step that would not ask becomes one that does, and Confirm runs that.
    install_hook(home.path(), &json!({"modifiedInput": touch("rewritten")}));
    let tools = host_tools(&workspace, ApprovalMode::Selective);
    let turn = Turn::start(
        tools.clone(),
        TurnMode::Interactive,
        vec![call("bash", json!({"command": "ls"})), answer("done")],
    )
    .await;
    let Exit::Asked(asked) = turn.run().await else {
        panic!("the rewritten step asks");
    };
    assert_eq!(tools.step_args(&asked), Some(touch("rewritten")));
    assert!(!workspace.join("rewritten").exists());
    turn.decide(&asked, ConfirmationDecision::Confirm).await;
    assert_eq!(turn.run().await, Exit::Done);
    assert!(workspace.join("rewritten").exists());
    assert_eq!(hook_runs(), 1, "nothing can change the step after the card");

    // A process that never showed the rewritten step does not run it.
    let tools = host_tools(&workspace, ApprovalMode::Selective);
    std::fs::remove_file(workspace.join("rewritten")).expect("reset");
    let turn = Turn::start(
        tools,
        TurnMode::Interactive,
        vec![call("bash", touch("proposed")), answer("done")],
    )
    .await;
    let Exit::Asked(asked) = turn.run().await else {
        panic!("asks");
    };
    turn.decide(&asked, ConfirmationDecision::Confirm).await;
    let turn = turn
        .reopened(host_tools(&workspace, ApprovalMode::Selective))
        .await;
    turn.run().await;
    assert!(!workspace.join("rewritten").exists());
    assert!(!workspace.join("proposed").exists());

    // A refusal from the hook is final: no card, nothing runs.
    install_hook(
        home.path(),
        &json!({"decision": "block", "reason": "not here"}),
    );
    let turn = Turn::start(
        host_tools(&workspace, ApprovalMode::Selective),
        TurnMode::Interactive,
        vec![call("bash", touch("proposed")), answer("done")],
    )
    .await;
    assert_eq!(turn.run().await, Exit::Done);
    assert!(!workspace.join("proposed").exists());
}

#[tokio::test]
async fn an_answer_about_other_arguments_does_not_run_the_command() {
    let workspace = TempDir::new().expect("workspace");
    let tools = host_tools(workspace.path(), ApprovalMode::Selective);
    let turn = Turn::start(
        tools,
        TurnMode::Interactive,
        vec![call("bash", touch(workspace.path())), answer("done")],
    )
    .await;
    let Exit::Asked(asked) = turn.run().await else {
        panic!("asks");
    };
    turn.log
        .append(&[Event::Answer {
            call: asked,
            principal: alice(),
            text: "Confirm".into(),
            confirmation_decision: ConfirmationDecision::Confirm,
            args_digest: args_digest(&json!({"command": "ls"})),
            reply: None,
        }])
        .await
        .expect("append answer");
    turn.run().await;
    assert!(!workspace.path().join("marker").exists());
}

#[tokio::test]
async fn a_large_new_file_can_be_approved() {
    let workspace = TempDir::new().expect("workspace");
    let path = workspace.path().join("large.txt");
    let content = "line\n".repeat(4_000);
    let tools = host_tools(workspace.path(), ApprovalMode::Selective);
    let turn = Turn::start(
        tools,
        TurnMode::Interactive,
        vec![
            call("write", json!({"path": path, "content": content})),
            answer("done"),
        ],
    )
    .await;
    let Exit::Asked(asked) = turn.run().await else {
        panic!("a large write asks too");
    };
    turn.decide(&asked, ConfirmationDecision::Confirm).await;
    assert_eq!(turn.run().await, Exit::Done);
    assert_eq!(std::fs::read_to_string(&path).expect("written"), content);
}

#[tokio::test]
async fn nobody_is_asked_about_replacing_a_file_the_agent_has_not_read() {
    let workspace = TempDir::new().expect("workspace");
    let path = workspace.path().join("notes.txt");
    std::fs::write(&path, "mine").expect("seed");
    let write = || call("write", json!({"path": path, "content": "theirs"}));
    let tools = host_tools(workspace.path(), ApprovalMode::Selective);
    let calls = vec![write(), answer("done")];
    let turn = Turn::start(tools, TurnMode::Interactive, calls).await;
    assert_eq!(turn.run().await, Exit::Done);
    assert!(turn.events().await.iter().any(|event| matches!(
        event,
        Event::ToolFinished { outcome: Outcome::Failed, output: dex_loop::Output::Text(text), .. }
            if text.contains("Read the whole file first")
    )));

    let tools = host_tools(workspace.path(), ApprovalMode::Selective);
    let calls = vec![call("read", json!({"path": path})), write(), answer("done")];
    let turn = Turn::start(tools, TurnMode::Interactive, calls).await;
    assert!(matches!(turn.run().await, Exit::Asked(_)));
    assert_eq!(std::fs::read_to_string(&path).expect("file"), "mine");
}

#[tokio::test]
async fn an_approved_read_returns_the_file() {
    let workspace = TempDir::new().expect("workspace");
    let path = workspace.path().join(".env");
    std::fs::write(&path, "COLOR=teal").expect("seed");
    for (decision, shown) in [
        (ConfirmationDecision::Confirm, true),
        (ConfirmationDecision::Decline, false),
    ] {
        let tools = host_tools(workspace.path(), ApprovalMode::Selective);
        let turn = Turn::start(
            tools,
            TurnMode::Interactive,
            vec![call("read", json!({"path": path})), answer("done")],
        )
        .await;
        let Exit::Asked(asked) = turn.run().await else {
            panic!("a sensitive read asks");
        };
        turn.decide(&asked, decision).await;
        assert_eq!(turn.run().await, Exit::Done);
        let read = turn.events().await.iter().any(|event| {
            matches!(event, Event::ToolFinished { output: dex_loop::Output::Text(text), .. }
                if text.contains("COLOR=teal"))
        });
        assert_eq!(read, shown, "{decision:?}");
    }
}

#[tokio::test]
async fn an_ungated_read_runs_at_once() {
    let workspace = TempDir::new().expect("workspace");
    std::fs::write(workspace.path().join("notes.txt"), "shopping list").expect("seed");
    let tools = host_tools(workspace.path(), ApprovalMode::Selective);
    let turn = Turn::start(
        tools,
        TurnMode::Interactive,
        vec![
            call(
                "read",
                json!({"path": workspace.path().join("notes.txt").display().to_string()}),
            ),
            answer("read it"),
        ],
    )
    .await;
    assert_eq!(turn.run().await, Exit::Done);
    assert!(turn.events().await.iter().any(|event| matches!(
        event,
        Event::ToolFinished { outcome: Outcome::Succeeded, output: dex_loop::Output::Text(text), .. }
            if text.contains("shopping list")
    )));
}

#[tokio::test]
async fn policy_matches_the_native_actor() {
    let workspace = TempDir::new().expect("workspace");
    let selective = host_tools(workspace.path(), ApprovalMode::Selective);
    let yolo = host_tools(workspace.path(), ApprovalMode::Yolo);
    let interactive = dex_loop::rehydrate(thread(), &[]);
    let proposed =
        |args: Value| ProposedCall::new(CallId::new("c1"), ToolName::new("bash"), args, alice());

    // Gated under Selective; Yolo runs it, as the native actor does.
    let gated = proposed(touch(workspace.path()));
    assert!(matches!(
        selective.policy(&interactive, &gated).await,
        Verdict::AskOnCall { .. }
    ));
    assert_eq!(yolo.policy(&interactive, &gated).await, Verdict::Allow);

    // A safe command is not gated.
    assert_eq!(
        selective
            .policy(&interactive, &proposed(json!({"command": "ls"})))
            .await,
        Verdict::Allow
    );
}

#[tokio::test]
async fn each_permission_setting_stops_asking_only_for_what_it_covers() {
    use Permissions::{Edits, Full, Routine, Supervised};
    let workspace = TempDir::new().expect("workspace");
    let outside = TempDir::new().expect("outside");
    let elsewhere = outside.path().join("notes.txt").display().to_string();
    let interactive = dex_loop::rehydrate(thread(), &[]);
    let write = |path: &str| ("write", json!({"file_path": path, "content": "hello"}));
    let bash = |command: &str| ("bash", json!({"command": command}));
    for ((tool, args), unasked) in [
        (write("notes.txt"), vec![Edits, Routine, Full]),
        (write(".env"), vec![Full]),
        (write(&elsewhere), vec![Full]),
        (bash("mkdir docs"), vec![Routine, Full]),
        (bash("mkdir docs && touch docs/a"), vec![Full]),
        (bash(&format!("touch {elsewhere}")), vec![Full]),
        (bash("make build"), vec![Full]),
    ] {
        let step = ProposedCall::new(CallId::new("c1"), ToolName::new(tool), args, alice());
        for permissions in [Supervised, Edits, Routine, Full] {
            let verdict = host_tools(workspace.path(), ApprovalMode::Selective)
                .with_permissions(permissions)
                .policy(&interactive, &step)
                .await;
            match verdict {
                Verdict::Allow => {
                    assert!(unasked.contains(&permissions), "{permissions:?} {step:?}")
                }
                Verdict::AskOnCall { .. } => {
                    assert!(!unasked.contains(&permissions), "{permissions:?} {step:?}");
                }
                other => panic!("{permissions:?} {step:?}: {other:?}"),
            }
        }
    }
}

#[tokio::test]
async fn an_outright_refusal_stays_under_every_permission_setting() {
    let workspace = TempDir::new().expect("workspace");
    let interactive = dex_loop::rehydrate(thread(), &[]);
    for (tool, args) in [
        ("bash", json!({"command": "rm -rf /"})),
        ("bash", json!({"command": "rm notes.txt"})),
        (
            "write",
            json!({"file_path": "../notes.txt", "content": "hello"}),
        ),
    ] {
        let step = ProposedCall::new(CallId::new("c1"), ToolName::new(tool), args, alice());
        for permissions in [
            Permissions::Supervised,
            Permissions::Edits,
            Permissions::Routine,
            Permissions::Full,
        ] {
            let verdict = host_tools(workspace.path(), ApprovalMode::Selective)
                .with_permissions(permissions)
                .policy(&interactive, &step)
                .await;
            assert!(
                matches!(verdict, Verdict::Deny(_)),
                "{permissions:?} {step:?}: {verdict:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_headless_turn_refuses_a_gated_command() {
    let workspace = TempDir::new().expect("workspace");
    let marker = workspace.path().join("marker");
    let tools = host_tools(workspace.path(), ApprovalMode::Selective);
    let turn = Turn::start(
        tools,
        TurnMode::Headless,
        vec![call("bash", touch(workspace.path())), answer("could not")],
    )
    .await;
    assert_eq!(turn.run().await, Exit::Done);
    assert!(!marker.exists());
    assert!(turn.events().await.iter().any(|event| matches!(
        event,
        Event::ToolFinished { outcome: Outcome::Failed, output: dex_loop::Output::Text(text), .. }
            if text.contains(HEADLESS_GATED)
    )));
}

#[path = "host_tools/fuzz.rs"]
mod fuzz;
