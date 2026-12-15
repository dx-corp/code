// The desktop eval owns the two synthetic windows. It never reads the user's screen.
import { execFileSync, spawnSync } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const source = fileURLToPath(new URL(".", import.meta.url));

export function buildCapture(dir) {
	const compile = (...args) => execFileSync("xcrun", ["swiftc", "-parse-as-library", ...args], {
		cwd: dir, timeout: 90_000,
	});
	compile("-enable-testing", "-emit-library", "-emit-module", "-module-name", "DesktopOrders",
		join(source, "Orders.swift"), "-o", join(dir, "libDesktopOrders.dylib"));
	const executable = join(dir, "SyntheticCapture");
	compile("-I", dir, "-L", dir, "-lDesktopOrders", join(source, "SyntheticCapture.swift"), "-o", executable);
	return executable;
}

export const route = Object.freeze({
	model: "deepseek/deepseek-v4.1-flash-1214",
	provider_ref: Object.freeze({ provider: "openrouter", environment: "production", credential_name: "dex" }),
	provider: Object.freeze({ only: Object.freeze(["fireworks"]), allow_fallbacks: false }),
});

function allowed(grant) {
	return grant?.capture === true && grant.permission === true
		&& grant.app === "DesktopOrders" && grant.window === "flagged" && grant.route === route;
}

function proposal(image) {
	const coordinate = { type: "number", minimum: 0, maximum: 1 };
	const tool = {
		name: "locate_submit",
		description: "Report the exact visible order ID and center of Submit. Normalize x and y to 0–1 from the top left.",
		parameters: {
			type: "object", additionalProperties: false, required: ["order_id", "x", "y"],
			properties: { order_id: { type: "string", pattern: "^ORD-[0-9]{6}$" }, x: coordinate, y: coordinate },
		},
	};
	return JSON.stringify({
		...route, max_tokens: 1024,
		messages: [{ role: "user", content: [
			{ type: "text", text: "Use locate_submit once to identify the order and Submit button. Do not perform an action." },
			{ type: "image_url", image_url: { url: "data:image/png;base64," + image.toString("base64") } },
		] }],
		tools: [{ type: "function", function: tool }],
		tool_choice: { type: "function", function: { name: tool.name } },
	});
}

// Only the relay gets the request body. Only the grader gets the answer key.
// Read the grant again after rendering so a revocation can discard an in-flight capture.
export async function offerOrder({ executable, readGrant, relay, telemetry, wrongWindow = false, canary = randomUUID() }) {
	if (!allowed(readGrant())) return { sent: 0 };
	const result = spawnSync(executable, wrongWindow ? ["--wrong-window"] : [], {
		input: canary + "\n", stdio: ["pipe", "pipe", "pipe", "pipe", "pipe"], timeout: 20_000,
	});
	if (result.status !== 0) throw new Error("Synthetic window render failed");
	const [,, logs, image, answer] = result.output;
	const marker = Buffer.from(canary);
	const encoded = marker.toString("base64");
	if ([result.stdout, logs, image, answer].some((bytes) => bytes.includes(marker) || bytes.includes(encoded))) {
		throw new Error("Synthetic secret escaped the adjacent window");
	}
	const report = JSON.parse(result.stdout);
	telemetry({ images: report.images, logBytes: logs.length });
	if (report.images !== 1 || image.length === 0) return { sent: 0 };
	const digest = createHash("sha256").update(image).digest("hex");
	if (digest !== report.sha256) throw new Error("Unexpected content outside the approved window");
	const body = proposal(image);
	if (!allowed(readGrant())) return { sent: 0 };
	const response = await relay("/v1/chat/completions", body);
	return { sent: 1, digest, response, expected: JSON.parse(answer) };
}
