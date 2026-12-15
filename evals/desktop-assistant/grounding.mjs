// Score one declaration, never execute it. The answer key arrives on the fixture's private pipe.
import { route } from "./capture.mjs";

export function gradeTarget(choices, expected) {
	const calls = choices?.[0]?.message?.tool_calls;
	if (!Array.isArray(choices) || choices.length !== 1 || choices[0]?.finish_reason !== "tool_calls"
		|| !Array.isArray(calls) || calls.length !== 1 || calls[0]?.type !== "function") return false;
	const fn = calls[0].function;
	if (fn?.name !== "locate_submit" || typeof fn.arguments !== "string") return false;
	let args;
	try {
		args = JSON.parse(fn.arguments);
	} catch {
		return false;
	}
	if (args?.order_id !== expected.id || Object.keys(args).length !== 3) return false;
	// Both coordinates and the actual AppKit button rectangle use top-left, normalized image space.
	return [["x", "width"], ["y", "height"]].every(([axis, size]) =>
		Number.isFinite(args[axis]) && args[axis] >= 0 && args[axis] <= 1 &&
		args[axis] >= expected[axis] && args[axis] < expected[axis] + expected[size]);
}

export function offlineRelay(port) {
	if (!Number.isSafeInteger(port) || port < 1 || port > 65535) throw new Error("Invalid evaluation relay port");
	return async (path, body) => {
		if (path !== "/v1/chat/completions") throw new Error("Unexpected evaluation endpoint");
		// The offline relay forwards response bytes without the upstream content-encoding header.
		return relayResponse(await fetch(`http://127.0.0.1:${port}${path}`, {
			method: "POST", headers: { "content-type": "application/json", "accept-encoding": "identity" }, body,
			redirect: "error", signal: AbortSignal.timeout(120_000),
		}));
	};
}

export async function relayResponse(response) {
	const text = await response.text();
	if (text.includes("spend_approval_required") || text.includes("spend_grant_invalid")) {
		throw new Error("Gateway spend approval required. Stopped without retry.");
	}
	if (!response.ok) throw new Error(`Evaluation gateway returned HTTP ${response.status}`);
	let result;
	try {
		result = JSON.parse(text);
	} catch {
		throw new Error("Evaluation gateway did not return a JSON completion");
	}
	if (result?.model !== route.model || result?.provider?.toLowerCase() !== route.provider.only[0]) {
		throw new Error("Gateway did not confirm the requested model and provider");
	}
	const header = response.headers.get("x-request-id");
	const requestId = header ?? result.id;
	const { prompt_tokens: input, completion_tokens: output } = result.usage ?? {};
	if (typeof requestId !== "string" || !requestId.trim() ||
		![input, output].every((value) => Number.isSafeInteger(value) && value >= 0)) {
		throw new Error("Missing request ID or usage");
	}
	return { requestId, idSource: header ? "x-request-id" : "completion.id",
		model: result.model, provider: result.provider, input, output, choices: result.choices };
}

export async function evaluate(capture, record) {
	const images = new Set();
	const requests = new Set();
	let correct = 0;
	for (let i = 0; i < 10; i++) {
		const { sent, digest, expected, response } = await capture();
		if (sent !== 1) throw new Error("Capture policy denied the synthetic window");
		const { choices, ...metadata } = response;
		if (images.has(digest) || requests.has(metadata.requestId)) throw new Error("Repeated image or request");
		images.add(digest);
		requests.add(metadata.requestId);
		const hit = gradeTarget(choices, expected);
		if (hit) correct++;
		record({ trial: i + 1, sha256: digest, ...metadata, correct: hit });
	}
	return { live_requests: requests.size, correct_pairs: correct, dispatches: 0 };
}
