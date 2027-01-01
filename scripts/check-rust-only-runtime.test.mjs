import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const SCRIPT = fileURLToPath(new URL("./check-rust-only-runtime.mjs", import.meta.url));

function check(path, source) {
	const root = mkdtempSync(join(tmpdir(), "rust-only-"));
	try {
		mkdirSync(dirname(join(root, path)), { recursive: true });
		writeFileSync(join(root, path), source);
		return spawnSync(process.execPath, [SCRIPT, root], { encoding: "utf8" });
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
}

test("TypeScript is allowed in switchyard", () => {
	for (const path of ["switchyard/vite.config.ts", "switchyard/apps/web/src/main.tsx"]) {
		const result = check(path, "export const value = 1;\n");
		assert.equal(result.status, 0, result.stderr);
	}
});

test("TypeScript anywhere else in Maestro is refused", () => {
	for (const path of ["main.ts", "packages/app/main.tsx", "switchyard-next/main.ts", "packages/switchyard/main.ts"]) {
		const result = check(path, "export const value = 1;\n");
		assert.equal(result.status, 1, path);
		assert.match(result.stderr, /TypeScript source is not allowed/);
	}
});

test("switchyard may not build its own agent", () => {
	// Split, so the check does not refuse this file.
	const source = ["const agent = new", "Agent();\n"].join(" ");
	for (const path of ["switchyard/src/agent.ts", "switchyard/src/agent.mjs"]) {
		const result = check(path, source);
		assert.equal(result.status, 1, path);
		assert.match(result.stderr, /Agent construction/);
	}
});
