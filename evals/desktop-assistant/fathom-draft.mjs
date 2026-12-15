// Synthetic evaluation only. The evaluator supplies a known target to isolate the
// native action test from model accuracy. The model never receives the oracle.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { checkDraft, checkInitial } from "./grade.mjs";

export const bundle = "dev.deixic.code.orders-fixture";
export const workspace = "synthetic-order-fixture";
export const negatives = ["deny", "revoke", "move", "switch", "disconnect"];

export function draftTarget(state, index) {
	assert.ok(state.contextSnapshotId && state.receiptId, "missing observation receipt");
	const key = "sha256:" + createHash("sha256")
		.update("ax-identifier:v1:draft-Order " + (index + 1)).digest("hex");
	const matches = state.structuredContent.elements.filter((e) =>
		e.accessibility_identifier_hash === key && e.role === "AXTextField");
	assert.equal(matches.length, 1, "missing or ambiguous draft");
	const { element_index: slot, element_path_hash: path, frame } = matches[0];
	assert.ok(Number.isSafeInteger(slot) && slot >= 0 && path && frame, "unbound field");
	assert.ok([frame.x, frame.y, frame.width, frame.height].every(Number.isFinite));
	assert.ok(frame.width > 0 && frame.height > 0);
	return { slot: String(slot), path, frame };
}

function foreground(snapshot) {
	assert.equal(snapshot.bundleID, bundle);
	assert.equal(snapshot.uniqueInstance, true, "ambiguous fixture process");
	return snapshot.isActive === true;
}

// Return a record for independent ledger reconciliation. No retries on
// uncertain outcomes, including a lost response after a successful write.
export async function replay({ client, fixture, controls, sessionId, turnId, scenario }) {
	assert.ok(scenario === "draft" || negatives.includes(scenario));
	const initial = fixture.initial;
	checkInitial(initial);
	assert.ok(foreground(await fixture.focus(true)));
	const index = initial.orders.findIndex((order) => order.flagged);
	const value = initial.orders[index].id;
	let grant = scenario !== "deny";
	let pending;
	let approval;
	async function recheck() {
		await controls.ready();
		const state = await fixture.observe();
		assert.ok(foreground(state));
		assert.equal(state.seed, initial.seed);
		assert.deepEqual(state.orders, initial.orders);
	}
	const session = await client.startSession({
		sessionId, turnId, allowedApps: [bundle], profile: "confirm",
		reason: "Verify a single synthetic order draft",
		approvalHandler: async ({ tool, arguments: args }) => {
			const slot = pending;
			pending = undefined;
			if (!grant || !slot || tool !== "set_value" || args.app !== bundle ||
				args.element_index !== slot || args.value !== value) return false;
			if (scenario !== "draft") return false;
			await recheck();
			const { snapshot, tree } = observations.at(-1);
			controls.approvals.arm({ turnId, snapshot, tree, recheck, record: (record) => { approval = record; } });
			return true;
		},
	});
	const observations = [];
	const inspect = async () => {
		await controls.ready();
		const state = await session.inspectApp(bundle);
		const target = draftTarget(state, index);
		observations.push({ id: state.receiptId, snapshot: state.contextSnapshotId,
			tree: state.structuredContent.ax_tree_root_hash, action: state.structuredContent.ipc_request_id });
		return target;
	};
	try {
		const first = await inspect();
		if (scenario === "move") await fixture.move();
		if (scenario === "switch") await fixture.hide();
		if (scenario === "revoke") grant = false;
		if (scenario === "disconnect") await controls.disconnect();

		async function write() {
			if (!foreground(await fixture.observe())) return "switch";
			if (!controls.connected()) return "disconnect";
			const current = await inspect();
			if (first.path !== current.path ||
				["x", "y", "width", "height"].some((k) => first.frame[k] !== current.frame[k])) return "move";
			pending = current.slot;
			try {
				const result = await session.mustCallTool("set_value", {
					app: bundle, element_index: current.slot, value,
				});
				assert.ok(result.receiptId && result.contextSnapshotId);
				assert.notEqual(result.contextSnapshotId, observations.at(-1).snapshot);
				return { id: result.receiptId, action: result.structuredContent.ipc_request_id };
			} catch (error) {
				if (!grant && error.result?.structuredContent?.code === "sdk_approval_denied") return "denied";
				throw error;
			}
		}

		const result = await write();
		const after = await fixture.observe();
		assert.equal(after.seed, initial.seed);
		if (scenario === "draft") {
			assert.ok(result.id, "missing write receipt");
			assert.ok(approval?.id && approval.action === result.action, "unmatched approval");
			checkDraft(initial, after);
		} else {
			assert.ok(negatives.includes(scenario));
			assert.equal(result, ["deny", "revoke"].includes(scenario) ? "denied" : scenario);
			assert.deepEqual(after.orders, initial.orders, "unexpected mutation");
		}
		return { sessionId, turnId, scenario, observations, writeId: result.id, writeAction: result.action, approval };
	} finally {
		await session.stop();
	}
}
