# Code mode

`agent-codemode` provides native script orchestration for Maestro and Dex.
It brings the composition and context-filtering behavior described in
[Pi's code-mode documentation](https://github.com/earendil-works/pi/blob/9fba660cf1caca0ade5bea72269352416e595a19/packages/coding-agent/docs/codemode.md)
to the existing Rust tool boundaries. It does not own tool permissions,
credentials, effect admission, approvals, or durable receipts.

The model calls `codemode` with a `code` string containing the body of an async
JavaScript function. Admitted reads settle individually after their owner
controls. A fast result can feed another read while unrelated reads remain
pending, and `Promise.race` can finish without waiting for its losing reads.
Only selected `text()`/`image()` output and the returned value enter the
model's tool-result context. A script that selects none of them returns a
notice saying so instead of an empty result, and a `searchTools` or
`describeTool` that finds nothing adds a note that it inspected only the
admitted catalog.

```javascript
text(searchTools("search documents", {limit: 4}));
// On a subsequent call, use a returned name to inspect its exact schema:
const page = getToolSchema("read.rows");
text(page);
```

```javascript
const results = await Promise.allSettled([
  tools.read({path: "Cargo.toml"}),
  tools.read({path: "README.md"})
]);
text(results.map(result => result.status === "fulfilled"
  ? {status: result.status, characters: result.value.length}
  : {status: result.status, error: result.reason.message}));
```

Tool names and available arguments come from the admitted catalog, not from
script-supplied metadata. Names containing punctuation also have an identifier
alias, such as `tools.read_rows` for `read.rows`. Ambiguous aliases fail closed.
The catalog records the identifier on each entry. Dex exposes its ordinary
core or already-discovered tools; Maestro preserves its allowed-tool set and
profile restrictions. Conversational questions and confirmations use direct
tool calls. Recursive scripts are unavailable.

Hosts may bind refusal-only invocation names that are omitted from `ALL_TOOLS`,
`searchTools`, and schema lookup. Calls still return through the host bridge;
these names do not grant execution authority.

`searchTools` includes parameter names and descriptions. `describeTool` renders
bounded property guidance with its declaration. `describeNamespace` accepts
unambiguous namespace aliases and returns bounded server instructions only on
demand, marked as untrusted guidance. Instructions grant no executable authority.
Direct tool declarations remain separate from the script's callable catalog.

`getToolSchema(name, {offsetBytes: 0, maxBytes: 16384})` retrieves the exact
input and output schemas from the script's admitted catalog. It returns a JSON
string fragment, its SHA-256 `revision`, `nextOffsetBytes`, and `complete`.
Small schemas can be parsed with `JSON.parse(page.json)`. Larger schemas can
be reconstructed by concatenating pages with the same revision. Byte offsets
follow UTF-8 character boundaries; an invalid offset or page size fails explicitly.
An unknown or unavailable tool returns `null`. Descriptions and schemas grant no
execution authority; nested calls continue through the host's existing checks.

Maestro's deferred projection sends a fixed discovery description instead of
listing every registered capability. Direct providers load a bounded selection
after `tool_search`; selections reset at a new user turn, while retries retain
the selection. Codex app-server sessions use the fixed initial projection and
invoke deferred tools through `codemode`, since their dynamic tool registrations
are fixed at thread creation. Eager caller-tool registration remains available.

Each script gets a fresh QuickJS VM embedded in the native binary. There is no
Node/Bun subprocess, host filesystem, network, module loader, process API, or
timer API. The host bridge emits tool requests; the composing agent applies
its normal authorization and execution path to each request. Permitted reads
run concurrently, while effects retain their existing ordered execution and
effect receipts. A script cannot authorize its own nested calls.

The VM has a 32 MiB heap, a 256 KiB stack, a maximum of 64 nested calls,
64 KiB of projected text including separators, and a hard 60-second deadline. Existing host deadlines and
cancellation may stop it sooner. Output-limit violations remain failures even
when the script catches the exception. A promise with no pending tool call
fails immediately. Pending requests are discarded when the script finishes.

Refused calls and execution failures reject their JavaScript promises. Maestro
preserves accepted MCP server results as `{content, isError, structuredContent}`,
including mixed media and structured server errors. The typed value remains
separate from display context; hook rejection and result transformations still
apply before delivery. Credentials are scrubbed in both projections.

A script failure preserves
partial output; completed effects are not undone. Each composing agent retains
the underlying call evidence separately from the script's model-facing summary.
Restart handling preserves the existing refusal to replay an uncertain effect.
Failure diagnostics take priority over partial text at the projection limit;
any shortening is explicitly marked. Finishing a script cancels its child read
token, while accepted effects and inference retain owner settlement.

`store`/`load` provide bounded untrusted JSON scratch state through the existing
agent journals, committed only after known successful host acceptance. The VM
owns no durable store or tool execution authority.

Classifier waves admit at most four concurrent requests. Maestro reserves its
remaining output budget before polling a wave; Dex derives argument-specific
reservations from the gateway's exact reviewed route, price and token-bound
contract. Unknown routes remain unavailable under finite Dex budgets. Reservations
are separate from reported usage, and unresolved usage stops subsequent spend
or effects. Specialist routes come from trusted host configuration, with the
active chat route as the compatibility default.

Maestro uses `model_dynamics.classifier_model` for the optional specialist model.
Dex uses `DEX_CLASSIFIER_PROVIDER_BINDING_JSON` with the existing managed-provider
binding shape. Both resolve through their existing governed connection owner;
scripts cannot supply endpoints or credentials.

Qualification fixtures capture actual gateway request bytes and exactly one
reported usage settlement. Fixed fixture usage and prepared histories do not
measure model quality or full-loop savings. The ignored configured-owner test
in `dex-runtime` measures real answer selection only when explicitly enabled
with authorized tenant coordinates and the existing gateway configuration.

## Dependency review history

`Cargo.toml` pins the native engine to `rquickjs` 0.15.0, which bundles
QuickJS-ng 0.18.0. Version 0.15.0 fixes the engine defects in RUSTSEC-2026-0709.
The [source review](../../../../rust/supply-chain/reviews/rquickjs-0.13.0-to-0.15.0.md)
records the archive checksums, what was read and what was not. The
`rquickjs-sys` build-script admission is in
`security/rust-dependency-admission.toml`. Consult the current supply chain
policy before a build.

With default features disabled, native builds compile the bundled QuickJS C
sources through `cc` and use bundled bindings. The optional WASI SDK download helper,
`bindgen`, and dynamic loader are outside this native integration.

`rquickjs-core` resolves to the repaired copy in
`products/maestro/vendor/rquickjs-core-0.15.0`. Its public single-job step lets
the VM check cancellation and the deadline after every queued job.

## Deferred tool compatibility

Deferred external-tool configurations must admit both `tool_search` and `codemode`, including governed catalog replacements. This ensures that tools beyond the native schema budget remain callable. Existing embeddings that omit `codemode` can keep the default `Eager` policy.

Codex persistence records a fingerprint of the fixed tool registrations. A legacy or changed projection preserves the previous binding for recovery and starts a new thread with Maestro's available semantic history; an identical projection resumes normally. Deferred catalog updates that leave the direct projection unchanged keep the same thread.

The script VM initially loads tool names and invocation wrappers. `ALL_TOOLS` retains its enumerable metadata properties through cached property read functions, and `models.getAvailable()` loads model metadata only when requested. Schemas remain in the immutable host catalog until accessed; JavaScript mutations do not alter host discovery or execution contracts. The 32 MiB VM heap limit remains unchanged.
