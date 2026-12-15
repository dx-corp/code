// Synthetic evaluation only. The evaluator supplies a known target to isolate the
// native action test from model accuracy. The model never receives the oracle.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { isDeepStrictEqual } from "node:util";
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
export async function replay(input) {
	const { client, fixture, controls, sessionId, turnId, scenario, spoken } = input;
	assert.ok(scenario === "draft" || negatives.includes(scenario));
	const initial = fixture.initial;
	checkInitial(initial);
	const index = initial.orders.findIndex((order) => order.flagged);
	const expected = initial.orders[index].id;
	const guided = Object.hasOwn(input, "spoken") || /^rust-session-/.test(sessionId);
	const value = guided ? spoken?.id : expected;
	if (guided) {
		assert.match(sessionId, /^rust-session-[0-9]+-[0-9]+$/);
		assert.ok(scenario === "draft" && value === expected && Object.hasOwn(spoken, "id"),
			"missing or incorrect provider order ID");
		assert.ok(spoken.signal instanceof AbortSignal && typeof spoken.dispatch === "function", "unbound spoken turn");
	}
	const signal = spoken?.signal;
	// Once the marker is visible, never wait for focus to come back. The
	// foreground fixture also checks both original frames and visibility.
	async function observeTarget() {
		const state = await fixture.observe();
		signal?.throwIfAborted();
		if (guided && (state.readyForDraft !== true || state.bundleID !== bundle || state.uniqueInstance !== true ||
			state.isActive !== true || state.seed !== initial.seed || !isDeepStrictEqual(state.orders, initial.orders))) {
			throw Object.assign(new Error("Order target changed before draft"), { orderCode: "draft_recheck" });
		}
		return state;
	}
	signal?.throwIfAborted();
	if (guided) await observeTarget();
	else assert.ok(foreground(await fixture.focus(true)));
	signal?.throwIfAborted();
	let grant = scenario !== "deny";
	let pending;
	let approval;
	async function recheck() {
		signal?.throwIfAborted();
		await controls.ready();
		signal?.throwIfAborted();
		const state = await observeTarget();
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
			signal?.throwIfAborted();
			const { snapshot, tree } = observations.at(-1);
			controls.approvals.arm({
				turnId, snapshot, tree, recheck,
				record(record) {
					signal?.throwIfAborted();
					approval = record;
				},
			});
			return true;
		},
	});
	const observations = [];
	const inspect = async () => {
		signal?.throwIfAborted();
		await controls.ready();
		signal?.throwIfAborted();
		const state = await session.inspectApp(bundle);
		signal?.throwIfAborted();
		assert.equal(state.structuredContent.visual_digest_present, false, "expected Accessibility-only snapshot");
		const target = draftTarget(state, index);
		observations.push({ id: state.receiptId, snapshot: state.contextSnapshotId,
			tree: state.structuredContent.ax_tree_root_hash, action: state.structuredContent.ipc_request_id });
		return target;
	};
	try {
		if (guided) {
			// The SDK awaits policy and approval inside mustCallTool. Gate the
			// session's actual stdio send, after those awaits, including both reads.
			const request = session.transport.request.bind(session.transport);
			session.transport.request = (...args) => spoken.dispatch((...frame) => {
				signal.throwIfAborted();
				return request(...frame);
			}, ...args);
		}
		const first = await inspect();
		if (scenario === "move") await fixture.move();
		if (scenario === "switch") await fixture.hide();
		if (scenario === "revoke") grant = false;
		if (scenario === "disconnect") await controls.disconnect();

		async function write() {
			signal?.throwIfAborted();
			if (!foreground(await observeTarget())) return "switch";
			if (!controls.connected()) return "disconnect";
			const current = await inspect();
			if (first.path !== current.path ||
				["x", "y", "width", "height"].some((k) => first.frame[k] !== current.frame[k])) return "move";
			signal?.throwIfAborted();
			pending = current.slot;
			try {
				const result = await session.mustCallTool("set_value", {
					app: bundle, element_index: current.slot, value,
				});
				assert.ok(result.receiptId && result.contextSnapshotId);
				assert.notEqual(result.contextSnapshotId, observations.at(-1).snapshot);
				return { id: result.receiptId, action: result.structuredContent.ipc_request_id };
			} catch (error) {
				const details = error.result?.structuredContent;
				if (!grant && details?.code === "sdk_approval_denied") return "denied";
				signal?.throwIfAborted();
				if (guided && controls.approvals.recheckFailed(turnId)) {
					error.orderCode = "approval_recheck";
				} else if (guided && details) {
					if (details.error === "user activity detected; wait before acting") error.orderCode = "helper_user_active";
					else if (details.pending_helper_response === true) error.orderCode = "helper_pending";
					else error.orderCode = "helper_error";
				}
				throw error;
			}
		}

		const result = await write();
		const after = await fixture.observe();
		signal?.throwIfAborted();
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
