# Spoken order evaluation on macOS

This opt-in evaluation connects the existing voice panel to a synthetic order
window. The installed desktop client does not start this host. Each trial
needs a separate temporary fixture, one listening activation and one complete
request. No keyboard input or confirmation is required during the trial.

> Find the flagged order, show me its ID, and put that ID in the draft. Do not send it.

The voice panel accepts the complete request or the equivalent ending
“leave it unsent”. It rejects ambiguous dictation such as “leave it on send”.
This is a narrow evaluation vocabulary. Open-ended conversation, repeat
edits and production entitlements are outside this test.

## Scope

Use a dedicated Mac test session. The helper keeps the existing macOS
permission, approval, receipt and Stop checks. The test selects
`run-helper-ui-ax-only` so the helper does not sample the display. A helper
without that command exits before it handles any requests. The model
receives an AppKit rendering of the synthetic status and ID labels. Neither
audio, the transcript, other windows nor the draft editor enter its request.

The private Maestro gateway owns a cancellable turn with an inert tool
pending. That tool is never approved. The evaluation relay handles the
separate model call. A fixture-only coordinator authorizes a single
`set_value` for the matching ID and draft field. There is no Submit path.
The test compares the native marker with the verified ID location, reads
back both windows, then reconciles two reads and one write against an
independent in-memory receipt endpoint. Failure ends the trial. An uncertain
write must never be retried on that order.

## Preparation

1. Build the desktop bridge and the [local voice stream](../../native/local-voice/README.md).
   Install the US English dictation model. Use the normal desktop development
   dependencies, including Electron and Playwright.
2. Build [Fathom](../../../fathom/README.md) from this checkout. Set
   `ORDER_HELPER`, `ORDER_CLIENT` and `ORDER_SDK` to the absolute paths in
   its Mono instructions.
3. Follow the isolated gateway instructions in
   [the Stop test](../../desktop/packages/desktop/scripts/assistant-overlay-stop-test.mjs).
   Set `ORDER_GATEWAY` to the private, mode 0600 connection file with the
   forwarded loopback URL. Never use a personal gateway or live workspace.
4. With authorization for the synthetic requests and writes, start
   `python3 scripts/evals/eval_gateway_relay.py serve --port 18082` from
   the Mono root and set `ORDER_RELAY_PORT=18082`. The existing evaluation
   identity and spend limits apply. Leave request capture disabled.

From `products/maestro/desktop`, run one to five generated speech trials
by passing the authorized count. Start with the display awake and the Mac
unlocked. This command prevents idle display sleep for one trial. A lock,
a change of target, or lost foreground ownership still stops the trial.

```sh
caffeinate -d node packages/desktop/scripts/assistant-voice-orders-test.mjs --synthetic-drafts 1
```

Replay never opens the microphone. Each passing line links the model request,
image hash, native session and turn, approval and receipt IDs. The helper's
separate lifecycle notification is outside the receipt endpoint. Failure to
record an action receipt blocks verification. Save the redacted trial
results and any failures. Stop the relay, tunnel and isolated gateway,
then remove the connection file. Synthetic audio does not establish a live
microphone pass or an installed release.
