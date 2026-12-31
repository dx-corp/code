# dex-loop

`dex-loop` implements the shared Dex agent loop. Hosts append user and control
events to a thread's log, supply model and tool adapters, and render the
resulting event stream.

The crate performs no I/O and spawns no tasks. Hosts implement the ports for
storage, inference, and tool execution. Surface integrations and coding-specific
tools live outside this crate.

## Execution

The host appends a `UserMessage`, rebuilds the context with `rehydrate`, and
calls `Engine::run(&mut ctx, &cancel)`. The same context reconstruction path
handles an active thread and recovery after a crash.

The main dispatch sequence is:

```text
loop {
    read control events (steer, interrupt, approval decisions, answers)
    StepStarted -> stream the model -> text to the log as it arrives
    ModelStepCompleted { text, calls }        // persisted model response
    interrupted stream? one bounded answer-only continuation, when eligible
    no calls?  Final, return Done
    per call, in the model's order:
        policy (under the call's principal) -> deny? record refusal, continue
        NeedsApproval? record AutoApproved before dispatch
        NeedsConfirmation? return preview as a refusal result; dispatch nothing
        read-only: join the parallel wave     // results enter history in call order
        mutation:  Effects claim -> ToolStarted -> run -> record -> ToolFinished
}
```

Allowed reads can run concurrently; their results enter history in the model's
call order. Mutations use the effect ledger before dispatch and after execution.
See the [engine](src/execution/engine/mod.rs) and [context reconstruction
logic](src/context/rehydrate.rs).

New answer continuations are disabled by default. Hosts opt in with
`Engine::with_answer_continuation_writes(true)` only after the reader-first rollout
below. When enabled, a transport failure or truncated stream interrupting visible
answer text retains the prefix and permits one continuation within the turn's existing
budget. It offers no tools and rejects any tool calls proposed by that continuation.
The completed `Final` contains the prefix and suffix together. User steering or
cancellation takes precedence; another failure retains the cut-off notice. The
optional `ModelStepCompleted.interruption` field records the interruption, and the
next durable `StepStarted` consumes the allowance before inference, including across
crash recovery. Other failure classes keep the existing cut-off behavior.

#### Reader-first rollout and rollback

`dex-runtime` reads `DEX_RUNTIME_ANSWER_CONTINUATION_ENABLED` at construction:
`true` or `1` (case-insensitive, whitespace trimmed) enables new writes; missing,
false, or invalid values leave them disabled. Both production wiring paths default
to disabled. Already-marked continuations always recover with the answer-only and
single-continuation limits, even when new writing is disabled.

First deploy the new reader with writing disabled to **every runtime owner that
can acquire these threads**, including standby replicas and older deployment pools.
Verify no older owner remains eligible before enabling the flag. The optional
journal field provides decoding compatibility only: an older engine ignores it and
can resume a pending continuation as an ordinary tool-capable step. Lease generation
fencing alone does not enforce reader versions.

Before rolling back to a reader without this contract, disable new continuation
writes on all owners and let all pending marked turns finish, fail, be cancelled,
or be superseded under the upgraded reader. Verify none remain pending before any
legacy owner can acquire a thread. Disabling the flag alone does not make a legacy
rollback safe. Completed journal histories remain readable by older versions.

### Policy and confirmation

For a new call with a `NeedsApproval` verdict, the loop records `AutoApproved`
before dispatch. A denial blocks the call. If a required check stays unavailable
after a retry, the loop blocks the call for the turn. If a host returns
`NeedsConfirmation`, the loop returns the preview as a tool error and skips dispatch.

### Return states

`Engine::run` returns `Result<Exit, Fenced>`. A fenced write stops the engine;
the next lease holder rebuilds the context from durable events.

| Exit | Meaning |
| --- | --- |
| `Done` | The model answered without tool calls. |
| `Asked(call)` | Waiting for an `Answer` event for the call. |
| `AwaitingClientTool(call)` | Waiting for a `ClientToolResult` event for the call. |
| `Interrupted` | The turn was interrupted. |
| `Failed` | The engine appended an `Error` event. |
| `Parked(approval)` | Legacy compatibility variant; the current engine does not return it. |

After an answer or client-tool result, the host appends the event and calls
`run` again. Pending calls are reconstructed from the log.

Interrupts cancel the model stream and signal cancellation to running tools. The
engine waits for an in-flight mutation to return or reach its deadline, records
the result or an unknown outcome, and stops before the next effect. A tool that
honors cancellation may return a partial outcome.

## Host ports

The host supplies these interfaces, defined in [ports.rs](src/contracts/ports.rs) and
[compaction.rs](src/context/compaction.rs):

| Port | Job |
| --- | --- |
| `Log` | Append events (fenced by the thread lease), coalesce text into `TextDelta` rows, read control events after a cursor. |
| `Model` | Stream one response for the history and the offered tool schemas. |
| `Tools` | Catalog, `search`, `policy` (governance, grants, guardrails, guardian) and `run`. |
| `Effects` | Claim mutations before dispatch and record their results. Mutation dispatch is at most once per call ID within a thread; an unknown outcome is never replayed. |
| `Sanitizer` | Filter customer-visible text before writing deltas. `Lexicon` replaces tool names and internal names. |
| `Compactor` | Optionally compact older history. `Threshold` triggers summarization when history exceeds a configured size. |

The engine offers `tools.search` plus core tools on every step; tools that
search matches become available on the next step and are recorded as
`ToolsExposed`.

## Events

The [event definitions](src/contracts/event.rs) describe the persisted log vocabulary:

- Hosts write ingress events such as `UserMessage`, `Steer`, `Interrupt`,
  `ApprovalDecided`, `Answer`, `ClientToolResult`, `ToolProgress`, and
  `WorkUpdate`.
- The engine writes model steps, text deltas, usage, tool lifecycle events,
  approval receipts, questions, client-tool requests, compaction, and terminal
  events. While it writes and checks an answer it holds back, it also writes a
  fixed `WorkUpdate` line. `ToolFinished` records `succeeded`, `failed`, `running`, or `unknown`.
- What the model writes beside a step's tool calls is kept as an `Interim`
  message (step and text): a message of its own that stays in the thread after
  the answer. The engine writes it in the same append as the
  `ModelStepCompleted` that accepts the step, so a failed, cut-off or refused
  attempt leaves none, a step has at most one, and a restart never rewrites
  one. It holds whatever Dex wrote, results and numbers included, made
  customer-safe by the `Sanitizer` with internal identifiers taken out
  ([`interim`](src/execution/engine/progress.rs)). On a step whose text is held back
  (`FinalCheck::defers_publication`) it is the only place that text shows: no
  `TextDelta` carries it and `Final` does not include it. A held message that
  breaks the workspace's rules for progress text (a forbidden term, a citation
  domain, a writing rule) is withheld and counted in a log line without its
  text; the step still runs and is not sent back. On a turn that is not held,
  such a step is rejected and written again, as before. Reads that start
  while the model is still streaming can begin before the message is written.
  The step that offers no tools, a check that buffers the reply and a host that
  authors it write none.

## Shared host recovery contracts

Host dev-dependencies can enable the `testing` feature and implement
[`testing::RecoveryHost`](src/testing/mod.rs) using their real `Log` and
`Effects` adapters. Run each `RecoveryScenario` with a fresh thread. `restart`
reopens durable storage and acquires a new log generation; it must fence the old
handle. The suite covers lost leases, crashes on either side of the dispatch
boundary, exact recorded result replay, duplicate claims, and cancellation that
persists the partial outcome. `testing::tenant_isolation` uses matching
thread/call IDs in separate organization and workspace scopes over shared
storage.

The [filesystem host tests](../../packages/dex-host-rs/tests/recovery_contract.rs)
run these assertions against the public host's real storage adapters. The
model and mutation are deterministic probes. These tests prove port recovery
and persisted replay; they do not prove process-kill/fsync durability, live
provider reconciliation, or cross-process locking for the single-process
local effect ledger.

Run from the public repository root after reviewing the
[build guidance](../../docs/BUILD_TESTING.md):

```bash
cargo test --locked -p maestro-dex-host --test recovery_contract
```

## Checks

Review the [build guidance](../../docs/BUILD_TESTING.md) before running these checks.

From the public repository root:

```bash
cargo test --manifest-path vendor/dex-loop/Cargo.toml -p dex-loop
cargo clippy --manifest-path vendor/dex-loop/Cargo.toml -p dex-loop --all-targets -- -D warnings
```
