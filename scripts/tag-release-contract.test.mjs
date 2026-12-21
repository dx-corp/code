import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { test } from "node:test";

const workflow = readFileSync(new URL("../.github/workflows/tag-release.yml", import.meta.url), "utf8");
const hasInternalMirror = existsSync(
	new URL("../.github/workflows/public-release-mirror.yml", import.meta.url),
);

test("tag-release does not cancel in-progress runs", () => {
	assert.doesNotMatch(workflow, /cancel-in-progress: true/);
});

test("tag-release dispatches a public release after tagging", () => {
	assert.match(workflow, /dispatch-public-release:/);
});

test("internal tag-release dispatches public-release-mirror after creating a tag", () => {
	// Public owns .github/workflows/**, so public-release-mirror.yml is absent
	// there and this dispatch job is not part of the public tag-release.yml.
	if (!hasInternalMirror) {
		return;
	}
	const internalWorkflow = readFileSync(
		new URL("../../../.github/workflows/maestro-tag-release.yml", import.meta.url),
		"utf8",
	);
	assert.match(internalWorkflow, /dispatch-public-release-mirror:/);
	assert.match(internalWorkflow, /github\.repository == 'dx-corp\/mono'/);
	assert.match(internalWorkflow, /needs\.tag-current-version\.outputs\.tag_exists != 'true'/);
	assert.match(internalWorkflow, /dispatch maestro-public-release-mirror\.yml/);
	assert.doesNotMatch(internalWorkflow, /dispatch maestro-release\.yml/);
	assert.match(internalWorkflow, /"dispatch_native":"true"/);
	const mirrorWorkflow = readFileSync(
		new URL("../../../.github/workflows/maestro-public-release-mirror.yml", import.meta.url),
		"utf8",
	);
	assert.match(mirrorWorkflow, /dispatch-native-release:\s+needs: mirror-release/);
	assert.match(mirrorWorkflow, /needs\.mirror-release\.result == 'success'/);
	assert.match(mirrorWorkflow, /maestro-release\.yml\/dispatches/);
	assert.match(internalWorkflow, /curl --config - --fail-with-body/);
	assert.doesNotMatch(internalWorkflow, /publish_npm|npm_dry_run/);
	assert.match(internalWorkflow, /resolve-maestro-version-commit\.py/);
	assert.match(internalWorkflow, /tag-target-sha: \$\{\{ steps\.tag-target\.outputs\.commit \}\}/);
	const apexCheck = internalWorkflow.indexOf("python3 evals/dex-customer-readiness/test_measure.py");
	const mirrorCheck = internalWorkflow.indexOf("python3 scripts/release/test-maestro-sync-public-release-mirror.py");
	const tagCreation = internalWorkflow.indexOf('create-tag-if-missing: "true"');
	assert.ok(apexCheck > 0 && tagCreation > apexCheck, "Apex source contracts must pass before the immutable tag is created");
	assert.ok(mirrorCheck > 0 && tagCreation > mirrorCheck, "public mirror source staging must pass before the immutable tag is created");
});
