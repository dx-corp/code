// Opt-in Mac evaluation. Runs only against the temporary signed order fixture.
// No claims about success until the separate ledger check passes.
// Requires a dedicated test ledger supporting RecordChannelActionReceipt.
// Set ORDER_SDK to the Fathom CUA module, ORDER_CLIENT and ORDER_HELPER to
// their executables, ORDER_RECEIPTS_URL to the loopback ledger, and
// ORDER_RECEIPTS_TOKEN to a fresh test bearer. Never pass production credentials.
// With permission to draft ten generated IDs into temporary order windows, run
// node run-fathom.mjs --live-orders > trials.json
// Export every ChannelActionReceipt for that run as a JSON array, then run
// node check-receipts.mjs trials.json receipts.json
// For read-only changes run node run-fathom.mjs --live-fresh > changes.json.
// Then run node check-receipts.mjs --fresh changes.json receipts.json.
// Both modes require the Mono helper with the run-helper-ui-ax-only command.
// Older helpers reject the unknown command before processing any request.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { resolve } from "node:path";
import { negatives, replay } from "./fathom-draft.mjs";
import { checkFreshTrace, freshCases, replayFresh } from "./fresh-state.mjs";
import { openOrderRuntime } from "./order-session.mjs";

const readOnly = process.argv[2] === "--live-fresh";
assert.deepEqual(process.argv.slice(2), [readOnly ? "--live-fresh" : "--live-orders"]);
const { ORDER_RECEIPTS_URL: url, ORDER_RECEIPTS_TOKEN: token } = process.env;
delete process.env.ORDER_RECEIPTS_TOKEN;
const sessionId = "orders-" + randomUUID();
const { client, controls, nextFixture, close } = await openOrderRuntime({
	sessionId, url, token, sdk: resolve(process.env.ORDER_SDK), clientCommand: resolve(process.env.ORDER_CLIENT),
	helper: resolve(process.env.ORDER_HELPER),
}, readOnly);
try {
	const run = readOnly ? replayFresh : replay;
	const trials = [];
	for (const scenario of readOnly ? freshCases : [...Array(10).fill("draft"), ...negatives]) {
		console.error("Trial", trials.length + 1, scenario);
		const fixture = await nextFixture();
		trials.push(await run({ client, fixture, controls, sessionId, turnId: randomUUID(), scenario }));
	}
	if (readOnly) checkFreshTrace(trials);
	console.log(JSON.stringify(trials));
} finally {
	await close();
}
