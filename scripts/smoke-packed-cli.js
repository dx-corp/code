#!/usr/bin/env node
// @ts-check

import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { getRuntimeWorkspaceNames } from "./runtime-workspaces.mjs";
import {
	assertInstallablePackageMetadata,
	getNpmCommand,
	readInstalledPackageJson,
	runInstalledCliSmoke,
	runInstalledNativeCliSmoke,
	runInstalledPackageAudit,
} from "./install-smoke-utils.js";
import { getPackageMetadata } from "./package-metadata.js";
import { loadRootPackage } from "./workspace-utils.js";

// Extra tarballs are this host's @evalops/deixic-code-<os>-<arch> platform
// package, installed beside the main package the way npm resolves its
// optionalDependencies, before either exists on the registry.
const [tarballArg, ...platformTarballArgs] = process.argv.slice(2);
if (!tarballArg) {
	console.error(
		"Usage: node scripts/smoke-packed-cli.js <path-to-tarball> [platform-package-tarball...]",
	);
	process.exit(1);
}

const tarballPath = resolve(process.cwd(), tarballArg);
const platformTarballPaths = platformTarballArgs.map((arg) => resolve(process.cwd(), arg));
const tarballSizeBytes = statSync(tarballPath).size;
const maxTarballSizeBytes = Number.parseInt(
	process.env.MAESTRO_MAX_PACK_SIZE_BYTES ?? `${100 * 1024 * 1024}`,
	10,
);

if (!Number.isFinite(maxTarballSizeBytes) || maxTarballSizeBytes <= 0) {
	console.error("MAESTRO_MAX_PACK_SIZE_BYTES must be a positive integer");
	process.exit(1);
}

for (const path of [tarballPath, ...platformTarballPaths]) {
	const sizeBytes = statSync(path).size;
	if (sizeBytes > maxTarballSizeBytes) {
		console.error(
			`Tarball ${path} is ${sizeBytes} bytes, exceeding limit ${maxTarballSizeBytes}.`,
		);
		process.exit(1);
	}
}

const rootPackage = loadRootPackage();
const { name, version, cliCommand } = getPackageMetadata();
const forbiddenWorkspaceNames = getRuntimeWorkspaceNames(rootPackage);
const npmCommand = getNpmCommand();

function assertInstalledMetadata(installRoot, label) {
	const installedPackage = readInstalledPackageJson(name, installRoot);
	assertInstallablePackageMetadata(installedPackage, {
		label,
		forbiddenWorkspaceNames,
	});
}

function runNpmInstallSmoke() {
	const tempDir = mkdtempSync(join(tmpdir(), "maestro-pack-smoke-npm-"));
	try {
		execFileSync(npmCommand, ["init", "-y"], {
			cwd: tempDir,
			stdio: "ignore",
		});
		execFileSync(npmCommand, ["install", tarballPath, ...platformTarballPaths], {
			cwd: tempDir,
			stdio: "inherit",
		});
		assertInstalledMetadata(tempDir, `${tarballPath} via npm`);
		runInstalledPackageAudit(tempDir, {
			label: tarballPath,
		});
		runInstalledCliSmoke(tempDir, {
			cliCommand,
			expectedVersion: version,
			label: "npm-installed packed CLI",
		});
		if (process.env.MAESTRO_REQUIRE_PACKAGED_TUI === "1") {
			runInstalledNativeCliSmoke(tempDir, { cliCommand });
		}

		console.log(
			`Smoke-tested ${cliCommand} from ${tarballPath} with npm (${tarballSizeBytes} bytes).`,
		);
	} finally {
		rmSync(tempDir, { recursive: true, force: true });
	}
}

runNpmInstallSmoke();
