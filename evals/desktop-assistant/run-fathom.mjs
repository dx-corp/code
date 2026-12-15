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
// Use a separate ORDER_AX_HELPER built with NativeContextProvider(visualSampler: nil,
// browserURLPolicy: ...) in FathomHelper/main.swift. The default samples the entire display.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { randomInt, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFileSync, mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as sleep } from "node:timers/promises";
import { pathToFileURL } from "node:url";
import { fixtureApproval } from "./fixture-approval.mjs";
import { negatives, replay, workspace } from "./fathom-draft.mjs";
import { checkFreshTrace, freshCases, replayFresh } from "./fresh-state.mjs";

assert.equal(process.platform, "darwin");
const readOnly = process.argv[2] === "--live-fresh";
assert.deepEqual(process.argv.slice(2), [readOnly ? "--live-fresh" : "--live-orders"]);
const { ORDER_RECEIPTS_URL: url, ORDER_RECEIPTS_TOKEN: token } = process.env;
delete process.env.ORDER_RECEIPTS_TOKEN;
assert.match(url, /^http:\/\/127\.0\.0\.1:\d{1,5}$/);
assert.ok(token?.length >= 40);
const helper = resolve(readOnly ? process.env.ORDER_AX_HELPER : process.env.ORDER_HELPER);
const clientCommand = resolve(process.env.ORDER_CLIENT);
const { FathomCUAClient } = await import(pathToFileURL(resolve(process.env.ORDER_SDK)));
const sessionId = "orders-" + randomUUID();
const root = mkdtempSync(join(tmpdir(), "fathom-orders-"));
const ipcRoot = join(root, "ipc");
const control = ["--session-id", sessionId, "--control-root", join(root, "control")];
const env = { PATH: "/usr/bin:/bin", HOME: process.env.HOME, TMPDIR: tmpdir() };

async function until(probe) {
	for (let i = 0; i < 60; i++) {
		const result = await probe();
		if (result) return result;
		await sleep(100);
	}
	throw new Error("Timed out waiting for the fixture or helper");
}

async function stop(child) {
	if (!child?.pid || child.exitCode !== null || child.signalCode !== null) return;
	const done = once(child, "exit");
	const deadline = setTimeout(() => child.kill("SIGKILL"), 3000);
	try {
		child.kill("SIGTERM");
		await done;
	} finally {
		clearTimeout(deadline);
	}
}

function buildFixture() {
	const app = join(root, "OrderDraft.app");
	const contents = join(app, "Contents");
	const executable = join(contents, "MacOS", "OrderDraft");
	mkdirSync(join(contents, "MacOS"), { recursive: true });
	copyFileSync(join(import.meta.dirname, "OrderDraftInfo.plist"), join(contents, "Info.plist"));
	execFileSync("/usr/bin/xcrun", ["swiftc", "-parse-as-library",
		join(import.meta.dirname, "Orders.swift"), "-o", executable]);
	execFileSync("/usr/bin/codesign", ["--force", "--sign", "-", app]);
	return executable;
}

async function trial(executable, client, controls, scenario) {
	const seed = randomInt(2 ** 32);
	const child = spawn(executable, readOnly ? [String(seed)] : [String(seed), "--foreground"], {
		env, stdio: ["pipe", "pipe", "inherit"], timeout: 45_000,
	});
	const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
	async function read(event, command) {
		if (command) child.stdin.write(command + "\n");
		const { done, value } = await lines.next();
		assert.ok(!done, "fixture closed");
		const state = JSON.parse(value);
		assert.equal(state.seed, seed);
		assert.equal(state.event, event);
		return state;
	}
	const observe = () => read("observed", "observe");
	const focus = (active) => until(async () => {
		const state = await observe();
		return state.uniqueInstance && state.isActive === active && state;
	});
	try {
		const initial = await read("initial");
		assert.equal(initial.uniqueInstance, true, "fixture bundle has no unique running instance");
		if (!readOnly && !initial.isActive) execFileSync("/usr/bin/open", ["-a", resolve(executable, "../../..")], { env, timeout: 5000 });
		const fixture = {
			initial, observe, focus,
			async move() {
				const moved = await read("moved", "move-target");
				assert.deepEqual(moved.verticalOffsets.map(Math.abs), moved.orders.map((o) => o.flagged ? 64 : 0));
			},
			async hide() {
				await read("hidden", "hide");
				await focus(false);
			},
		};
		const run = readOnly ? replayFresh : replay;
		return await run({ client, fixture, controls, sessionId, turnId: randomUUID(), scenario });
	} finally {
		child.stdin.end();
		await stop(child);
	}
}

let service, approvals;
try {
	const executable = buildFixture();
	const client = new FathomCUAClient({ product: "maestro", workspaceId: workspace,
		command: clientCommand, ipcRoot, args: ["--tool-profile", readOnly ? "observe" : "full"] });
	if (!readOnly) approvals = await fixtureApproval(sessionId, token);
	service = spawn(helper, ["run-helper-ui", ...control, "--ipc-root", ipcRoot,
		"--enable-live-ipc", "--live-ipc-interval-seconds", "0.1",
		...(readOnly ? [] : ["--allow-native-actions", "--approvals-endpoint", approvals.url]),
		"--app-approval-state-path", join(root, "approvals.json"), "--agent-runtime-endpoint", url,
		"--agent-runtime-token-env", "ORDER_RECEIPTS_TOKEN", "--run-id", sessionId],
	{ env: { ...env, ORDER_RECEIPTS_TOKEN: token, FATHOM_RUN_LEASE_TOKEN: randomUUID() }, stdio: "ignore" });
	const controls = {
		approvals,
		connected: () => service.exitCode === null && service.signalCode === null,
		disconnect: () => stop(service),
		ready() {
			assert.ok(controls.connected(), "helper disconnected");
			const status = JSON.parse(execFileSync(helper, ["session-control-status", ...control],
				{ env, timeout: 3000, stdio: ["ignore", "pipe", "ignore"] }));
			assert.equal(status.session_id, sessionId);
			assert.equal(status.stale, false);
			assert.equal(status.stop_requested, false);
			assert.ok(status.visible_indicator_present && status.stop_control_present);
			return true;
		},
	};
	await until(() => { try { return controls.ready(); } catch { return false; } });
	const trials = [];
	for (const scenario of readOnly ? freshCases : [...Array(10).fill("draft"), ...negatives]) {
		console.error("Trial", trials.length + 1, scenario);
		trials.push(await trial(executable, client, controls, scenario));
	}
	if (readOnly) checkFreshTrace(trials);
	console.log(JSON.stringify(trials));
} finally {
	approvals?.close();
	await stop(service);
	rmSync(root, { recursive: true, force: true });
}
