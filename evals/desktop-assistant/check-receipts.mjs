// Compare the entire run with an independently exported platform ledger.
// Missing reads, extra actions and a locally synthesized success all fail.
import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";
import { readFileSync } from "node:fs";
import { bundle, negatives, workspace } from "./fathom-draft.mjs";
import { checkFreshTrace } from "./fresh-state.mjs";

export function checkReceipts(trials, receipts, mode = "draft") {
	assert.ok(["draft", "fresh", "spoken"].includes(mode));
	const fresh = mode === "fresh";
	const session = trials[0].sessionId;
	const spoken = mode === "spoken";
	assert.match(session, spoken ? /^rust-session-[0-9]+-[0-9]+$/ : /^orders-[a-f0-9-]{36}$/);
	if (spoken) assert.deepEqual(trials.map((t) => t.scenario), ["draft"]);
	if (mode === "draft") assert.deepEqual(trials.map((t) => t.scenario), [...Array(10).fill("draft"), ...negatives]);
	assert.equal(new Set(trials.map((t) => t.turnId)).size, trials.length);
	const pending = new Map(receipts.map((r) => [r.id, r]));
	assert.equal(pending.size, receipts.length, "duplicate ledger ID");
	const actions = new Set();
	const approvals = new Set();
	function match(turn, { id, action, snapshot }, method, approval) {
		assert.ok(id && action && snapshot && !actions.has(action), "incomplete or repeated action");
		actions.add(action);
		const receipt = pending.get(id);
		assert.ok(receipt, "missing independent receipt");
		pending.delete(id);
		assert.equal(receipt.workspaceId, workspace);
		assert.equal(receipt.runId, session);
		assert.equal(receipt.targetId, session);
		assert.equal(receipt.idempotencyKey, ["desktopcontrol", workspace, session, turn, action].join(":"));
		assert.equal(receipt.actionKind, "CHANNEL_ACTION_KIND_DESKTOP_CONTROL");
		assert.equal(receipt.targetKind, "CHANNEL_ACTION_TARGET_KIND_DESKTOP_SESSION");
		assert.equal(receipt.surfaceType, "SURFACE_MAESTRO");
		assert.equal(receipt.actor.channelKind, "RUNTIME_CHANNEL_KIND_DESKTOP_HELPER");
		assert.equal(receipt.authorizationOutcome, "CHANNEL_ACTION_AUTHORIZATION_OUTCOME_ALLOWED");
		assert.equal(receipt.executionOutcome, "CHANNEL_ACTION_EXECUTION_OUTCOME_SUCCEEDED");
		const p = receipt.payload;
		assert.equal(p.method, method);
		if (method === "set_value") {
			assert.ok(approval?.id && !approvals.has(approval.id));
			approvals.add(approval.id);
			assert.equal(approval.id, receipt.approvalRequestId);
			assert.equal(approval.action, action);
			assert.equal(approval.hash, receipt.requestHash);
		}
		assert.equal(p.target_bundle_id, bundle);
		assert.equal(p.ax.context_snapshot_id, snapshot);
		if (fresh || spoken) assert.equal(p.ax.visual_digest_present, false);
		assert.equal(p.session.desktop_action_id, action);
		assert.equal(p.session.desktop_turn_id, turn);
		assert.equal(p.session.desktop_session_id, session);
		assert.equal(p.session.visible_indicator_present, true);
		assert.equal(p.session.stop_control_present, true);
		assert.match(receipt.requestHash, /^sha256:[a-f0-9]{64}$/);
		assert.equal(receipt.requestHash, p.redacted_request_hash);
		assert.doesNotMatch(JSON.stringify(receipt), /ORD-\d{6}/, "unredacted order");
	}
	for (const trial of trials) {
		const { turnId, scenario, observations, writeId, writeAction } = trial;
		assert.equal(trial.sessionId, session);
		assert.ok(turnId);
		if (!fresh) assert.equal(observations.length, ["switch", "disconnect"].includes(scenario) ? 1 : 2);
		for (const read of observations) match(turnId, read, "get_app_state");
		if (!fresh && scenario === "draft") {
			match(turnId, { id: writeId, action: writeAction, snapshot: observations.at(-1).snapshot }, "set_value", trial.approval);
		} else {
			assert.equal(trial.approval, undefined);
			assert.equal(writeId, undefined);
			assert.equal(writeAction, undefined);
		}
	}
	assert.equal(pending.size, 0, "unexpected receipt");
	if (fresh) return checkFreshTrace(trials);
	return { verified_writes: approvals.size, receipt_matches: approvals.size, negative_cases: trials.length - approvals.size, unexpected_mutations: 0 };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
	const args = process.argv.slice(2);
	const mode = args[0] === "--fresh" ? "fresh" : "draft";
	if (mode === "fresh") args.shift();
	assert.equal(args.length, 2);
	const [trials, receipts] = args.map((path) => JSON.parse(readFileSync(path, "utf8")));
	console.log(JSON.stringify(checkReceipts(trials, receipts, mode)));
}
