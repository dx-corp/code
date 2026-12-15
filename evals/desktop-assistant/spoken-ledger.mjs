// One isolated in-memory ledger per synthetic order. It sees only the helper's
// authenticated requests, never the SDK result, spoken text or the answer key.
import assert from "node:assert/strict";
import { createHash, randomBytes, randomUUID, timingSafeEqual } from "node:crypto";
import { once } from "node:events";
import { createServer } from "node:http";
import { bundle, workspace } from "./fathom-draft.mjs";

export async function spokenLedger(sessionId, turnId) {
	const token = randomBytes(32).toString("hex");
	const bearer = Buffer.from("Bearer " + token);
	const stored = new Map();
	let rejected = false;
	let lifecycle = 0;
	const server = createServer(async (req, res) => {
		try {
			const auth = Buffer.from(req.headers.authorization ?? "");
			assert.ok(auth.length === bearer.length && timingSafeEqual(auth, bearer));
			assert.equal(req.method, "POST");
			// The helper also reports session lifecycle events. This endpoint
			// handles action receipts only. Never count an event as a receipt.
			if (req.url === "/agentruntime.v1.AgentRuntimeService/RecordRunEvent") {
				lifecycle++;
				req.resume();
				res.writeHead(404);
				res.end();
				return;
			}
			assert.equal(req.url, "/agentruntime.v1.AgentRuntimeService/RecordChannelActionReceipt");
			assert.ok(Number(req.headers["content-length"]) <= 65536);
			let body = "";
			for await (const chunk of req) body += chunk;
			const { receipt } = JSON.parse(body);
			const { payload, idempotencyKey: key } = receipt;
			assert.equal(receipt.workspaceId, workspace);
			assert.equal(receipt.runId, sessionId);
			assert.equal(payload.session.desktop_turn_id, turnId);
			assert.equal(payload.target_bundle_id, bundle);
			assert.doesNotMatch(body, /ORD-[0-9]{6}/);
			const digest = createHash("sha256").update(JSON.stringify(receipt)).digest("hex");
			const previous = stored.get(key);
			if (previous) {
				assert.equal(previous.digest, digest);
			} else {
				assert.equal(payload.method, ["get_app_state", "get_app_state", "set_value"][stored.size]);
				assert.ok(stored.size < 3);
				stored.set(key, { digest, receipt: { ...receipt, id: randomUUID() } });
			}
			res.writeHead(200, { "content-type": "application/json" });
			res.end(JSON.stringify(previous ? { receipt: previous.receipt, idempotentReplay: true } : { receipt: stored.get(key).receipt }));
		} catch {
			rejected = true;
			res.writeHead(403);
			res.end();
		}
	});
	server.listen(0, "127.0.0.1");
	await once(server, "listening");
	return {
		token, url: "http://127.0.0.1:" + server.address().port,
		summary: () => ({ received: stored.size, rejected, lifecycle }),
		lifecycleCount: () => lifecycle,
		receipts() {
			assert.ok(!rejected, "Receipt rejected");
			return Array.from(stored.values(), (entry) => structuredClone(entry.receipt));
		},
		close() {
			server.close();
			server.closeAllConnections();
		},
	};
}
