// Evaluation only. Use the existing Maestro pending request and Stop channels.
// No desktop helper, client credentials, or application input.
import assert from "node:assert/strict";
import { createHash, randomUUID } from "node:crypto";
import { bundle, workspace } from "./fathom-draft.mjs";

const digest = (fields) => "sha256:" + createHash("sha256").update(JSON.stringify(fields)).digest("hex");

function targetHash(target) {
	// Include the displayed value and identity, not just the position of the button.
	return digest([target.bundle, target.window, target.path, target.draft, target.snapshot, target.tree]);
}

function receipt(context, authorization, execution) {
	const { sessionId, turnId, requestId, requestHash, snapshot, tree } = context;
	const action = randomUUID();
	return {
		id: randomUUID(), workspaceId: workspace, runId: sessionId, targetId: sessionId,
		idempotencyKey: ["desktopcontrol", workspace, sessionId, turnId, action].join(":"),
		surfaceType: "SURFACE_MAESTRO",
		actionKind: "CHANNEL_ACTION_KIND_DESKTOP_CONTROL",
		targetKind: "CHANNEL_ACTION_TARGET_KIND_DESKTOP_SESSION",
		actor: { channelKind: "RUNTIME_CHANNEL_KIND_DESKTOP_HELPER" },
		approvalRequestId: requestId, requestHash,
		authorizationOutcome: "CHANNEL_ACTION_AUTHORIZATION_OUTCOME_" + authorization,
		executionOutcome: "CHANNEL_ACTION_EXECUTION_OUTCOME_" + execution,
		deliveryOutcome: "CHANNEL_ACTION_DELIVERY_OUTCOME_NOT_ATTEMPTED",
		payload: {
			method: "press_element", method_profile_id: "press_element",
			target_bundle_id: bundle, helper_id: "synthetic-helper", client_instance_id: "synthetic-client",
			redacted_request_hash: requestHash, policy_hash: digest(["synthetic-order", "confirm"]),
			ax: { context_snapshot_id: snapshot, ax_tree_root_hash: tree },
			session: {
				desktop_action_id: action, desktop_turn_id: turnId, desktop_session_id: sessionId,
				visible_indicator_present: true, stop_control_present: true,
			},
		},
	};
}

// The evaluator owns these callbacks. Neither screen data nor model output is
// a decision. The native turn remains the sole owner of execution.
export function openApproval({ turn, service, observe, save, timeout, stopped }) {
	const { sessionId, sessionCreatedAt, gatewayEpoch, generation, turnId, pendingApprovals } = turn;
	assert.equal(turn.state, "running");
	assert.equal(pendingApprovals.length, 1);
	assert.equal(pendingApprovals[0].type, "action_approval_required");
	const requestId = pendingApprovals[0].request.id;
	const binding = { sessionId, sessionCreatedAt, gatewayEpoch, generation };
	const target = observe();
	assert.ok(sessionCreatedAt && gatewayEpoch);
	assert.match(requestId, /^[a-zA-Z0-9:_-]{1,256}$/);
	for (const value of [sessionId, turnId, target.snapshot]) {
		assert.equal(typeof value, "string");
		assert.match(value, /^[a-zA-Z0-9_-]{1,120}$/);
	}
	assert.ok(Number.isSafeInteger(generation) && generation > 0);
	assert.equal(target.bundle, bundle);
	assert.equal(target.path, "order/submit");
	assert.ok(target.foreground && target.window);
	assert.equal(target.submissions, 0);
	assert.match(target.tree, /^sha256:[a-f0-9]{64}$/);
	assert.match(target.draft, /^ORD-\d{6}$/);
	const expected = targetHash(target);
	const requestHash = digest([workspace, binding, turnId, requestId, "press_element", expected]);
	const context = { sessionId, turnId, requestId, requestHash, snapshot: target.snapshot, tree: target.tree };
	let consumed = false;
	let checking = false;

	async function record(authorization, execution) {
		const attempt = receipt(context, authorization, execution);
		try {
			await save(attempt);
			return execution;
		} catch {
			// The tool may already have run. Leave this request consumed.
			return "UNCONFIRMED";
		}
	}

	async function decide(approved) {
		const aborted = () => stopped.aborted || timeout.aborted;
		if (consumed || (checking && !aborted())) return record("STALE", "DUPLICATE");
		let pending = true;
		if (approved && !aborted()) {
			checking = true; // Reserve this request before yielding. Stop can still interrupt the read.
			try {
				const live = await service.readNativeTurn(binding, turnId, 0);
				pending = live.turnId === turnId && live.state === "running" &&
					Object.entries(binding).every(([key, value]) => live[key] === value) &&
					live.pendingApprovals.some((e) => e.type === "action_approval_required" && e.request?.id === requestId);
			} catch {
				pending = false;
			}
			if (consumed) return record("STALE", "DUPLICATE");
		}
		consumed = true;
		stopped.removeEventListener("abort", cancel);
		timeout.removeEventListener("abort", cancel);
		if (!pending) return record("STALE", "STALE");
		try {
			const current = observe();
			const changed = !current.foreground || current.submissions !== 0 || targetHash(current) !== expected;
			if (timeout.aborted || stopped.aborted || changed) {
				await service.controlNativeTurn({ ...binding, turnId, operation: "stop" });
				if (timeout.aborted) return record("EXPIRED", "EXPIRED");
				return changed ? record("STALE", "STALE") : record("DENIED", "UNAUTHORIZED");
			}
			await service.resolveNativeTurnApproval(binding, turnId, requestId, approved ? "approved" : "denied");
			if (!approved) return record("DENIED", "UNAUTHORIZED");
			// A successful RPC means accepted, not necessarily executed.
			const after = observe();
			const verified = targetHash(after) === expected && after.submissions === 1;
			return record("ALLOWED", verified ? "SUCCEEDED" : "FAILED");
		} catch {
			return record("STALE", "FAILED");
		}
	}

	let cancellation;
	function cancel() {
		cancellation = decide(false);
	}
	if (stopped.aborted || timeout.aborted) cancel();
	else {
		stopped.addEventListener("abort", cancel, { once: true });
		timeout.addEventListener("abort", cancel, { once: true });
	}
	return { approve: () => decide(true), refuse: () => decide(false), get cancelled() { return cancellation; } };
}
