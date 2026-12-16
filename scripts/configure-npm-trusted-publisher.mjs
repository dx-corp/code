#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { getNpxCommand } from "./install-smoke-utils.js";
import { getPackageMetadata } from "./package-metadata.js";

const { name: packageName, canonicalPackageName, packageAliases } = getPackageMetadata();
const platforms = ["darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64"];

const config = {
	packageName,
	repository: "dx-corp/code",
	workflowFile: "release.yml",
	environment: "npm-release",
	npmPackage: "npm@11.15.0",
};

const args = process.argv.slice(2);
const allowedFlags = new Set([
	"--apply",
	"--dry-run",
	"--json",
	"--list",
	"--platform-packages",
]);

function readValueFlag(name) {
	const prefix = `${name}=`;
	const match = args.find((arg) => arg.startsWith(prefix));
	return match ? match.slice(prefix.length) : null;
}

const unknown = args.filter((arg) => {
	if (allowedFlags.has(arg)) {
		return false;
	}
	return !arg.startsWith("--otp=") && !arg.startsWith("--repository=");
});

if (unknown.length > 0) {
	console.error(`Unsupported option(s): ${unknown.join(", ")}`);
	console.error(
		"Usage: node scripts/configure-npm-trusted-publisher.mjs [--platform-packages] [--repository=<owner/repo>] [--list] [--apply] [--otp=<code>]",
	);
	process.exit(2);
}

const apply = args.includes("--apply");
const dryRun = args.includes("--dry-run");
const list = args.includes("--list");
const otp = readValueFlag("--otp") ?? process.env.NPM_OTP ?? null;
const repository = readValueFlag("--repository") ?? config.repository;
// --platform-packages configures the <name>-<os>-<arch> packages that carry
// the native binaries. npm trusts a workflow only for a package that exists,
// so with --apply a missing one first gets a placeholder version under the
// "bootstrap" dist-tag; every real version comes from the release workflow.
// The main package and its alias always; the platform packages on request.
const targets = [
	...[...new Set([canonicalPackageName, ...packageAliases])].map((name) => ({ name })),
	...(args.includes("--platform-packages")
		? platforms.map((platform) => ({ name: `${canonicalPackageName}-${platform}`, platform }))
		: []),
];

if (apply && dryRun) {
	console.error("Cannot combine --apply with --dry-run. Omit --apply to preview only.");
	process.exit(2);
}

const npxCommand = getNpxCommand();
const otpArgs = otp ? [`--otp=${otp}`] : [];

function run(npmArgs) {
	const shownArgs = npmArgs.filter((arg) => !arg.startsWith("--otp="));
	console.error(`Running: ${npxCommand} ${shownArgs.join(" ")}`);
	const result = spawnSync(npxCommand, npmArgs, { stdio: "inherit" });
	if (result.error) {
		console.error(result.error.message);
		process.exit(1);
	}
	if (result.status !== 0) process.exit(result.status ?? 1);
}

// A package holds one trust configuration. A renamed repository leaves the
// old one in place and unmatched, so --apply replaces whatever is there.
function existingTrustIds(name) {
	const result = spawnSync(
		npxCommand,
		["--yes", config.npmPackage, "trust", "list", name, "--json", ...otpArgs],
		{ encoding: "utf8", stdio: ["ignore", "pipe", "inherit"] },
	);
	if (result.status !== 0) return [];
	const ids = new Set();
	const visit = (value) => {
		if (Array.isArray(value)) value.forEach(visit);
		else if (value && typeof value === "object") {
			if (typeof value.id === "string") ids.add(value.id);
			Object.values(value).forEach(visit);
		}
	};
	try {
		visit(JSON.parse(result.stdout));
	} catch {
		return [];
	}
	return [...ids];
}

function exists(name) {
	return (
		spawnSync(npxCommand, ["--yes", config.npmPackage, "view", name, "name"], {
			stdio: "ignore",
		}).status === 0
	);
}

function publishPlaceholder({ name, platform }) {
	const [os, cpu] = platform.split("-");
	const directory = mkdtempSync(join(tmpdir(), "npm-platform-bootstrap-"));
	try {
		writeFileSync(
			join(directory, "package.json"),
			`${JSON.stringify(
				{
					name,
					version: "0.0.0-bootstrap.0",
					description: `Deixic Code native binary for ${os} ${cpu}`,
					os: [os],
					cpu: [cpu],
				},
				null,
				"\t",
			)}\n`,
		);
		run([
			"--yes",
			config.npmPackage,
			"publish",
			directory,
			"--access",
			"public",
			"--tag",
			"bootstrap",
			...otpArgs,
		]);
	} finally {
		rmSync(directory, { recursive: true, force: true });
	}
}

if (!apply && !list) {
	console.error("Dry run only. Add --apply --otp=<code> to write npm trust config.");
}

for (const target of targets) {
	if (list) {
		run(["--yes", config.npmPackage, "trust", "list", target.name, "--json", ...otpArgs]);
		continue;
	}
	if (apply && target.platform && !exists(target.name)) publishPlaceholder(target);
	if (apply) {
		for (const id of existingTrustIds(target.name)) {
			run(["--yes", config.npmPackage, "trust", "revoke", target.name, `--id=${id}`, ...otpArgs]);
		}
	}
	run([
		"--yes",
		config.npmPackage,
		"trust",
		"github",
		target.name,
		"--repo",
		repository,
		"--file",
		config.workflowFile,
		"--env",
		config.environment,
		"--allow-publish",
		"--allow-stage-publish",
		"--json",
		...(apply ? ["--yes"] : ["--dry-run"]),
		...otpArgs,
	]);
}
