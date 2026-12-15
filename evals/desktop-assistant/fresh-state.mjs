// Evaluation only. A new snapshot ID is evidence of another read, not a visual change.
// Fathom's AX tree hash omits geometry. Check the resolved draft frame on every read.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { setTimeout as sleep } from "node:timers/promises";
import { bundle, draftTarget } from "./fathom-draft.mjs";
import { checkInitial } from "./grade.mjs";

export const freshCases = ["idle", "moved", "delayed"].flatMap((scene) => Array(10).fill(scene));

function frameKey({ x, y, width, height }) {
	return JSON.stringify([x, y, width, height]);
}

export async function waitForPoint({ index, inspect, locate, signal }) {
	const seen = new Set();
	async function read() {
		signal?.throwIfAborted();
		const state = await inspect();
		signal?.throwIfAborted();
		const target = draftTarget(state, index);
		const snapshot = state.contextSnapshotId;
		assert.ok(!seen.has(snapshot), "replayed observation");
		seen.add(snapshot);
		// The AX identifier pins the field. AppKit may reindex nodes while the scene is idle.
		return { snapshot, key: frameKey(target.frame), frame: target.frame };
	}

	const before = await read();
	for (let attempt = 0; attempt < 3; attempt++) {
		await sleep(100, undefined, { signal });
		const current = await read();
		if (current.key === before.key) continue;
		const point = await locate({ ...current.frame });
		const latest = await read();
		if (latest.key !== current.key) return null;
		const { x, y, width, height } = latest.frame;
		assert.ok(Number.isFinite(point.x) && point.x >= x && point.x < x + width);
		assert.ok(Number.isFinite(point.y) && point.y >= y && point.y < y + height);
		return { snapshot: latest.snapshot, x: point.x, y: point.y };
	}
	return null;
}

export async function replayFresh({ client, fixture, controls, sessionId, turnId, scenario }) {
	assert.ok(freshCases.includes(scenario));
	const { initial } = fixture;
	checkInitial(initial);
	const index = initial.orders.findIndex((o) => o.flagged);
	const observations = [];
	const requests = [];
	const session = await client.startSession({
		sessionId, turnId, allowedApps: [bundle], profile: "readonly",
		reason: "Observe a synthetic draft field changing position",
	});
	async function unchanged() {
		const state = await fixture.observe();
		assert.equal(state.bundleID, bundle);
		assert.equal(state.uniqueInstance, true);
		assert.equal(state.seed, initial.seed);
		assert.deepEqual(state.orders, initial.orders);
	}
	try {
		let original;
		async function inspect() {
			// Withhold the delayed frame until the watcher has seen an unchanged sample.
			if ((scenario === "moved" && observations.length === 1) ||
				(scenario === "delayed" && observations.length === 2)) await fixture.move();
			await controls.ready();
			await unchanged();
			const start = performance.now();
			const state = await session.inspectApp(bundle);
			const end = performance.now();
			const { visual_digest_present, ipc_request_id: action } = state.structuredContent;
			assert.equal(visual_digest_present, false, "use an AX-only helper");
			const { frame } = draftTarget(state, index);
			original ??= frame;
			observations.push({
				start, end, id: state.receiptId, action, snapshot: state.contextSnapshotId,
				frameHash: createHash("sha256").update(frameKey(frame)).digest("hex"),
				offset: frame.y - original.y,
			});
			return state;
		}
		// A local provider probe counts requests and returns a point. It never gets a seed or order.
		const locate = ({ x, y, width, height }) => {
			requests.push({ at: performance.now(), snapshot: observations.at(-1).snapshot });
			return { x: x + width / 2, y: y + height / 2 };
		};
		const point = await waitForPoint({ index, inspect, locate });
		await unchanged();
		return { sessionId, turnId, scenario, observations, requests, pointSnapshot: point?.snapshot };
	} finally {
		await session.stop();
	}
}

export function checkFreshTrace(trials) {
	assert.deepEqual(trials.map((t) => t.scenario), freshCases);
	const snapshots = new Set();
	let end = 0;
	for (const { scenario, observations, requests, pointSnapshot } of trials) {
		const idle = scenario === "idle";
		assert.equal(observations.length, scenario === "moved" ? 3 : 4);
		const first = observations[0];
		const last = observations.at(-1);
		for (const [i, read] of observations.entries()) {
			assert.ok(Number.isFinite(read.start) && Number.isFinite(read.end) && read.start >= end && read.end >= read.start);
			end = read.end;
			assert.ok(read.snapshot && !snapshots.has(read.snapshot));
			snapshots.add(read.snapshot);
			assert.match(read.frameHash, /^[a-f0-9]{64}$/);
			if (idle || i < observations.length - 2) {
				assert.equal(read.offset, 0);
				assert.equal(read.frameHash, first.frameHash);
			} else {
				assert.equal(Math.abs(read.offset), 64);
				assert.equal(read.frameHash, last.frameHash);
				assert.notEqual(read.frameHash, first.frameHash);
			}
		}
		assert.equal(requests.length, idle ? 0 : 1);
		assert.equal(pointSnapshot, idle ? undefined : last.snapshot);
		if (!idle) {
			const changed = observations.at(-2);
			assert.equal(requests[0].snapshot, changed.snapshot);
			assert.ok(Number.isFinite(requests[0].at) && requests[0].at >= changed.end && requests[0].at <= last.start);
		}
	}
	return { cases_passed: trials.length, idle_model_calls: 0, stale_target_actions: 0 };
}
