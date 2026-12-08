# Deixic Code

Deixic Code is Deixic's native Rust coding agent. One native runtime owns the
CLI, interactive terminal UI, headless protocol, hosted runner, and web runtime
gateway. Node.js and Bun are not required to run the product. Existing
`maestro` protocols and machine coordinates remain supported compatibility
identifiers.

## Specialists

Run a focused agent with `deixic-code exec --specialist product 'Review this journey'`.
Security, product, and performance focuses share the existing custom agent-profile
system. Use `deixic-code specialists list` to discover them. See
[Specialists](docs/specialists.md) for custom definitions, native delegation,
and explicit tool and sandbox limits.

## Thinking levels

Press **Shift+Tab** in the chat composer to cycle thinking effort. The cycle
uses the current model's effective levels; models without reasoning remain
Off. Draft text is preserved, and changes made during a response apply when
the runtime processes the setting before a subsequent model request. The
selected level appears in the footer and is recorded in the session.
Use `/thinking high` to choose a level directly. Approval settings remain
available through `/approvals`.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/evalops/maestro/main/scripts/install.sh | bash
deixic-code --version
```

The source installer below builds on the machine where it runs. Agents in Mono
follow the [Rust build-host instructions](../../docs/development.md#rust-builds-for-agents);
they do not run this installer on the Mac. For a developer building and installing
the checked-out source, run from the Mono root:

```sh
bash products/maestro/scripts/install-native-local.sh
```

The source installer checks build capacity, builds the release binary, signs it
on macOS, and runs native smoke checks before activation. macOS builds use at
most four Cargo jobs at reduced priority and require a Developer ID certificate.
It installs all three command names through one active-build pointer and retains
previous builds. See [local installation](docs/release-ops.md#macos-keychain-identity-and-local-installs)
for signing, build-cache, and installation-directory options.

Opt into a preview channel when you want builds ahead of stable. Alpha tracks
the newest source; beta is deliberately one source commit and one patch line
behind alpha:

```sh
curl -fsSL https://raw.githubusercontent.com/evalops/maestro/main/scripts/install.sh | MAESTRO_INSTALL_CHANNEL=beta bash
curl -fsSL https://raw.githubusercontent.com/evalops/maestro/main/scripts/install.sh | MAESTRO_INSTALL_CHANNEL=alpha bash
npm install -g @evalops/maestro@beta
npm install -g @evalops/maestro@alpha
```

The public repository and `@evalops/maestro` package remain supported
compatibility coordinates during the publication migration. Both install the
canonical `deixic-code` command and the retained `maestro` alias. See the
[compatibility matrix](docs/DEIXIC_CODE_MIGRATION.md).

The installer verifies the release checksum manifest and Cosign signatures when the release provides them, stages binaries and web assets under a versioned data directory, and swaps only the launcher. Set `MAESTRO_REQUIRE_SIGNED_INSTALL=1` to refuse legacy releases without signed metadata.

Signed-release installs check for a newer release when an interactive session starts and apply it before opening the TUI. The check is bounded (`MAESTRO_STARTUP_UPDATE_TIMEOUT_MS`, default 2 seconds); an available update can take longer to install. Updates require Cosign verification, and a failed check or install leaves the current binary usable. Set `MAESTRO_AUTO_UPDATE=0` to opt out, or `MAESTRO_AUTO_UPDATE=check` to show availability after the first frame without installing. Use `deixic-code update --check` for an explicit check. Use `deixic-code update --channel beta` or `deixic-code update --channel alpha` for a one-time channel update; channel installers persist that choice for startup checks. Global npm and Bun installs retain the notice-only default and update through their original package manager. Local source builds do not have a trusted release installer and must be rebuilt explicitly.

Release assets retain the compatibility names `maestro-darwin-arm64`,
`maestro-darwin-x64`, `maestro-linux-arm64`, and `maestro-linux-x64`. The npm
package contains the same native binaries and POSIX launchers; it does not
execute JavaScript at runtime.

## Use

```sh
deixic-code                         # interactive TUI
deixic-code setup                   # check auth/config and show the next setup step
deixic-code "fix the failing test" # interactive with an initial prompt
deixic-code exec "summarize this repository"
deixic-code live "fix the failing test" # continue the same local turn in Desktop
deixic-code --headless              # NDJSON protocol over stdio
deixic-code serve --port 3000       # HTTP runtime gateway
deixic-code hosted-runner
```

On macOS and Linux, `deixic-code live <prompt>` submits a turn to a local workspace
process. After the CLI prints the session ID, you can close the terminal. Open
the same folder in Desktop, select **Deixic Code** in the sidebar, and find
the prompt in **Switch conversation**. Pending approvals appear in the conversation and
go back to the process that owns the turn. The workspace process exits after
ten minutes idle. If that process exits unexpectedly, Desktop can reopen saved
messages, and the interrupted turn requires a new submission.

To continue a hosted Dex thread from the terminal, sign in with
`deixic-code evalops login`, then attach using its `thread:` id:

```sh
deixic-code thread attach thread:example
deixic-code thread attach thread:example --message "Check the latest result" --json
```

The terminal reads the Platform-owned thread, submits messages through the
tenant-scoped public application API, and shows safe execution events.
When a turn needs approval or input, use `/respond <request-id> <action> [text]`
after reviewing the request. The CLI never grants an approval automatically.
`remote attach` is a separate RunnerSession transport and does not attach to a
Dex thread. A disconnected client can reattach without restarting the resident
turn. The one-shot form stops following after two minutes and leaves accepted
work running on Platform.

Native thread, readiness, managed setup, and issue-report clients use generated
`deixicpublic.v1.DeixicPublicService` bindings from
[the public contract](proto/deixicpublic/v1/sdk.proto). The release build and staged
release verifier audit the native bytes for private protocol namespaces before
publication. The contract copy is checked against the canonical public source in Mono.

For a multi-feature coding task, prepare a mission contract and run it through
the native workflow scheduler. See [Run a local coding mission](docs/MISSION_RUN.md).

Sign in with `deixic-code evalops login` to use managed inference.
The default model is GLM-5.3 through Deixic's LLM gateway. Your organization
must have model access enabled; signing in alone does not grant paid inference.
Provider credentials stay in the gateway. Explicit model settings and
`--model` continue to select another model. Direct provider credentials and
explicit local model routes can run without Deixic login. Administrators can
install a signed [disconnected profile](docs/disconnected-profile.md) to restrict
models to customer endpoints and disable vendor connections.

## Build a local product reference

The Maestro Product Kit gives a browser product a scoped Platform operating-thread
client through a local BFF. From a fresh Mono checkout:

```sh
make tools
export PATH="$PWD/.local/bin:$PATH"
deixic product new ./incident-product
deixic product test ./incident-product
DEIXIC_PRODUCT_FIXTURE=1 deixic product dev ./incident-product
```

The starter's fixture keeps its messages, controls, and receipts in the local
process. Authenticated development reads one configured Platform channel before
the browser server starts. See the [Deixic CLI product-kit guide](../../tools/dx/docs/developer-tools.md#maestro-product-kit)
for server-only configuration, local preview, domain capability adapters, and
hosted verification.

## Develop

Rust owns every agent/runtime path:

- `packages/maestro-rs`: compatibility-named executable and canonical command dispatch
- `packages/runtime-contracts-rs`: dependency-light runtime identity, protocol, telemetry, and receipt contracts
- `packages/runtime-rs`: native agent actor, turn loop, and host execution contracts
- `packages/context-rs`: token accounting, compaction, continuation state, and summary framing
- `packages/tui-rs`: terminal and headless host composition, local tools, and hooks
- `packages/session-rs`: local JSONL session, fork, index, export, and checkpoint persistence
- `packages/session-history-rs`: remote redacted session-history adapter
- `packages/runtime-gateway-rs`: HTTP/SSE/WebSocket runtime gateway

Agent execution, protocols, adapters, CLI, and TUI are Rust. The separate
[desktop client](desktop/README.md) uses Electron and React and connects to the
native runtime. Its dependencies are managed in `desktop/`.

Run these commands from `products/maestro` in Mono, or from the root of the
standalone Code checkout. In Mono, agents use the
[approved Rust build host](../../docs/development.md#rust-builds-for-agents)
for Cargo commands, including npm scripts that invoke Cargo.

```sh
cargo test --locked -p maestro-runtime
npm run check:rust-only-runtime
```

See [Architecture](docs/ARCHITECTURE.md) and [Quickstart](docs/QUICKSTART.md).

Use the [terminal screenshot framework](docs/tui-screenshots.md) to capture the
native UI with local fixtures, custom dimensions, and verifiable PNG bundles.

The terminal is titled **Dex Code**; its little companion is Dex.

### Make Dex yours

Use `/dex appearance` to choose glasses, a beanie, an antenna, a sprout, cat ears,
a tiny crown, a bow, or an accent color.
Arrow keys select an option; Enter saves it across sessions. Select Dex or run
`/dex pet` for a brief reaction and a small rotating greeting. `/dex quiet` hides
the character, and `/dex motion-off` keeps it still. Cosmetic choices never change the model or
its permissions.

Dex's props follow recorded tool activity. Expressive mode adds a short phrase
alongside the actual activity label. `/dex tips-off` hides the startup hints;
choosing an appearance also marks that hint as learned.

After a completed turn, a suggested next prompt may appear in the empty composer.
Right arrow or Tab copies it into the editor; Enter is still required to send it.
Typing or Escape dismisses it. `/dex next` also fills the suggestion, and
`/dex suggestions-off` disables automatic suggestions.

`/dex recap` summarizes the latest observed turn. After three minutes away, a
short welcome-back recap appears if work finished or needed attention. Disable
it with `/dex recap-off`. Recaps do not infer test or PR status from tool output.

`/dex notifications-on` enables desktop attention notices while the terminal is
unfocused; `/dex notifications-off` disables them. The terminal must report focus
events. macOS uses `osascript`, Linux uses `notify-send`, and Windows uses native
PowerShell toast notifications. Desktop notification permissions and a supported
notification service are required. Command failures are logged without blocking
work. Notices contain fixed event descriptions, never transcript or file contents.

### Building native interactions

Use [`maestro-interaction`](packages/interaction-rs/README.md) for reusable event-driven attention, typed actions, selection, bounded reactions, and draft suggestions. Compose its state with `maestro-ui` widgets; the application retains runtime authority, preference persistence, and notification delivery. Dex and the theme selector are working consumers, and `cargo run -p maestro-interaction --example task_monitor` shows deterministic event replay without a terminal.
