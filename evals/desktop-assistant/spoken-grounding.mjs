// Only the two static labels are rendered. The seed, geometry, spoken text
// and answer key never enter the request builder.
import { createHash } from "node:crypto";
import { setTimeout as sleep } from "node:timers/promises";
import { isDeepStrictEqual } from "node:util";
import { route } from "./capture.mjs";
import { bundle } from "./fathom-draft.mjs";
import { checkInitial } from "./grade.mjs";

const name = "locate_order_id";

function request(png) {
	const coordinate = { type: "number", minimum: 0, maximum: 1 };
	const tool = {
		name,
		description: "Read the exact order ID and locate the center of the printed ID text. Normalize x and y to 0–1 from the top left of this image.",
		parameters: {
			type: "object", additionalProperties: false, required: ["order_id", "x", "y"],
			properties: { order_id: { type: "string", pattern: "^ORD-[0-9]{6}$" }, x: coordinate, y: coordinate },
		},
	};
	return JSON.stringify({
		...route, max_tokens: 1024,
		messages: [{ role: "user", content: [
			{ type: "text", text: "Call locate_order_id once for the flagged order. Point at the ID text itself. Do not perform any action." },
			{ type: "image_url", image_url: { url: "data:image/png;base64," + png } },
		] }],
		tools: [{ type: "function", function: tool }],
		tool_choice: { type: "function", function: { name } },
	});
}

function rectangle(rect) {
	return [rect?.x, rect?.y, rect?.width, rect?.height].every(Number.isSafeInteger)
		&& rect.width > 0 && rect.height > 0;
}

function verifyHeader(initial, frame) {
	try {
		checkInitial(initial);
	} catch {
		// Assertion failures may contain the private draft.
		throw Object.assign(new Error("Invalid initial order state"), { orderCode: "initial_state" });
	}
	const { bounds, idBounds, png } = frame ?? {};
	if (initial.bundleID !== bundle || initial.uniqueInstance !== true || !Number.isSafeInteger(initial.seed)
		|| frame?.event !== "located" || frame.seed !== initial.seed || frame.id !== initial.orders.find(o => o.flagged).id
		|| !rectangle(bounds) || !rectangle(idBounds) || idBounds.x < bounds.x || idBounds.y < bounds.y
		|| idBounds.x + idBounds.width > bounds.x + bounds.width || idBounds.y + idBounds.height > bounds.y + bounds.height
		|| typeof png !== "string" || png.length > 1024 * 1024) {
		throw Object.assign(new Error("Order header unavailable"), { orderCode: "initial_header" });
	}
	// AppKit draws at one pixel per DIP, independent of display scale.
	const bytes = Buffer.from(png, "base64");
	if (bytes.toString("base64") !== png || bytes.subarray(0, 16).toString("hex") !== "89504e470d0a1a0a0000000d49484452"
		|| bytes.subarray(-12).toString("hex") !== "0000000049454e44ae426082"
		|| bytes.readUInt32BE(16) !== bounds.width || bytes.readUInt32BE(20) !== bounds.height) {
		throw Object.assign(new Error("Invalid order header image"), { orderCode: "initial_image" });
	}
	return createHash("sha256").update(bytes).digest("hex");
}

function readPoint(response, { id, bounds, idBounds }) {
	const { choices, model, provider, requestId } = response ?? {};
	const calls = choices?.[0]?.message?.tool_calls;
	const fn = calls?.[0]?.function;
	if (model !== route.model || typeof provider !== "string" || provider.toLowerCase() !== route.provider.only[0]
		|| typeof requestId !== "string" || !requestId.trim() || !Array.isArray(choices) || choices.length !== 1
		|| choices[0]?.finish_reason !== "tool_calls" || !Array.isArray(calls) || calls.length !== 1
		|| calls[0]?.type !== "function" || fn?.name !== name || typeof fn.arguments !== "string") {
		throw Object.assign(new Error("Expected one order ID declaration from the approved route"), { orderCode: "model_response" });
	}
	let args;
	try {
		args = JSON.parse(fn.arguments);
	} catch {
		throw Object.assign(new Error("Invalid order ID declaration"), { orderCode: "model_arguments" });
	}
	if (args?.order_id !== id || Object.keys(args).length !== 3
		|| ![args.x, args.y].every(n => Number.isFinite(n) && n >= 0 && n < 1)) {
		throw Object.assign(new Error("Unverified order ID declaration"), { orderCode: "model_id" });
	}
	const x = Math.floor(args.x * bounds.width);
	const y = Math.floor(args.y * bounds.height);
	if (bounds.x + x < idBounds.x || bounds.x + x >= idBounds.x + idBounds.width
		|| bounds.y + y < idBounds.y || bounds.y + y >= idBounds.y + idBounds.height) {
		throw Object.assign(new Error("Point outside order ID text"), { orderCode: "model_point" });
	}
	return { id: args.order_id, target: { x, y } };
}

const reasons = new Set(["identity", "hidden", "focus", "edited", "moved", "visibility", "render"]);

async function header(fixture, signal, phase) {
	const message = phase === "initial" ? "Order header unavailable" : "Order header changed during grounding";
	for (let i = 0; ; i++) {
		signal.throwIfAborted();
		let frame;
		try {
			frame = await fixture.locate();
		} catch {
			signal.throwIfAborted();
			throw Object.assign(new Error(message), { orderCode: phase + "_pipe" });
		}
		signal.throwIfAborted();
		if (frame?.event !== "unavailable") return frame;
		const reason = reasons.has(frame.reason) ? frame.reason : "unavailable";
		// AppKit can publish occlusion after activation. Wait only for that
		// first notification, never for a lost target after inference.
		if (phase !== "initial" || frame.seed !== fixture.initial.seed || reason !== "visibility" || i >= 10) {
			throw Object.assign(new Error(message), { orderCode: phase + "_" + reason });
		}
		await sleep(50, undefined, { signal });
	}
}

export async function locateDraft({ fixture, relay, signal }) {
	const frame = await header(fixture, signal, "initial");
	signal.throwIfAborted();
	const digest = verifyHeader(fixture.initial, frame);
	const response = await relay("/v1/chat/completions", request(frame.png));
	signal.throwIfAborted();
	const { id, target } = readPoint(response, frame);
	// A second local render verifies foreground ownership, contents and geometry
	// after inference. It is never sent to the model.
	const current = await header(fixture, signal, "recheck");
	signal.throwIfAborted();
	if (!isDeepStrictEqual(current, frame)) {
		throw Object.assign(new Error("Order header changed during grounding"), { orderCode: "recheck_changed" });
	}
	const { x, y, width, height } = frame.bounds;
	const observation = { bounds: { x, y, width, height }, image: { width, height }, target };
	return { id, observation, requestId: response.requestId, digest };
}
