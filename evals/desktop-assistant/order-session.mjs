// Temporary AppKit target and isolated Helper session shared by the Mac evaluations.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { randomInt, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFileSync, mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { isAbsolute, join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as sleep } from "node:timers/promises";
import { pathToFileURL } from "node:url";
import { fixtureApproval } from "./fixture-approval.mjs";
import { workspace } from "./fathom-draft.mjs";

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

function buildFixture(root) {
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

async function fixturePipe(child, seed, executable, readOnly) {
	const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
	async function read(event, command) {
		if (command) child.stdin.write(command + "\n");
		const { done, value } = await lines.next();
		assert.ok(!done, "fixture closed");
		const state = JSON.parse(value);
		assert.equal(state.seed, seed);
		if (event === "located" && state.event === "unavailable") return state;
		assert.equal(state.event, event);
		return state;
	}
	const observe = () => read("observed", "observe");
	const focus = (active) => until(async () => {
		const state = await observe();
		return state.uniqueInstance && state.isActive === active && state;
	});
	const initial = await read("initial");
	assert.equal(initial.uniqueInstance, true, "fixture bundle has no unique running instance");
	if (!readOnly && !initial.isActive) execFileSync("/usr/bin/open", ["-a", resolve(executable, "../../..")], { env, timeout: 5000 });
	return {
		initial, observe, focus,
		locate: () => read("located", "locate"),
		async move() {
			const moved = await read("moved", "move-target");
			assert.deepEqual(moved.verticalOffsets.map(Math.abs), moved.orders.map((o) => o.flagged ? 64 : 0));
		},
		async hide() {
			await read("hidden", "hide");
			await focus(false);
		},
	};
}

// Batch replays keep one Helper and replace only the fixture between trials.
export async function openOrderRuntime({ sessionId, url, token, helper, clientCommand, sdk }, readOnly = false) {
	assert.equal(process.platform, "darwin");
	assert.match(sessionId, /^(?:orders-[a-f0-9-]{36}|rust-session-[0-9]+-[0-9]+)$/);
	assert.match(url, /^http:\/\/127\.0\.0\.1:\d{1,5}$/);
	assert.ok(token?.length >= 40);
	assert.ok([helper, clientCommand, sdk].every(isAbsolute));
	const { FathomCUAClient } = await import(pathToFileURL(sdk));
	const root = mkdtempSync(join(tmpdir(), "fathom-orders-"));
	const ipcRoot = join(root, "ipc");
	const control = ["--session-id", sessionId, "--control-root", join(root, "control")];

	let child, service, approvals;
	async function stopFixture() {
		child?.stdin.end();
		await stop(child);
		child = undefined;
	}
	async function close() {
		approvals?.close();
		try {
			await stopFixture();
		} finally {
			await stop(service);
			rmSync(root, { recursive: true, force: true });
		}
	}
	try {
		const executable = buildFixture(root);
		const client = new FathomCUAClient({ product: "maestro", workspaceId: workspace,
			command: clientCommand, ipcRoot, args: ["--tool-profile", readOnly ? "observe" : "full"] });
		if (!readOnly) approvals = await fixtureApproval(sessionId, token);
		service = spawn(helper, ["run-helper-ui-ax-only", ...control, "--ipc-root", ipcRoot,
			"--enable-live-ipc", "--live-ipc-interval-seconds", "0.1",
			...(readOnly ? [] : ["--allow-native-actions", "--approvals-endpoint", approvals.url]),
			"--app-approval-state-path", join(root, "approvals.json"), "--agent-runtime-endpoint", url,
			"--agent-runtime-token-env", "ORDER_RECEIPTS_TOKEN", "--run-id", sessionId],
		{ env: { ...env, ORDER_RECEIPTS_TOKEN: token, FATHOM_RUN_LEASE_TOKEN: randomUUID() }, stdio: "ignore" });
		await once(service, "spawn");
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
		async function nextFixture(timeout = 45_000) {
			await stopFixture();
			const seed = randomInt(2 ** 32);
			child = spawn(executable, readOnly ? [String(seed)] : [String(seed), "--foreground"], {
				env, stdio: ["pipe", "pipe", "inherit"], timeout,
			});
			await once(child, "spawn");
			return fixturePipe(child, seed, executable, readOnly);
		}
		return { client, controls, nextFixture, close };
	} catch (error) {
		await close();
		throw error;
	}
}

export async function openOrderSession(options) {
	assert.match(options.sessionId, /^rust-session-[0-9]+-[0-9]+$/);
	const { client, controls, nextFixture, close } = await openOrderRuntime(options);
	try {
		const fixture = await nextFixture(180_000);
		await fixture.focus(true);
		return { fixture, client, controls, close };
	} catch (error) {
		await close();
		throw error;
	}
}
