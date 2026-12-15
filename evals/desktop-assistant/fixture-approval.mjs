// Local test coordinator. Only a validated, foreground synthetic draft can
// arm one request. This is not a product approval service or a user identity.
import assert from "node:assert/strict";
import { randomUUID, timingSafeEqual } from "node:crypto";
import { once } from "node:events";
import { createServer } from "node:http";
import { bundle, workspace } from "./fathom-draft.mjs";

export async function fixtureApproval(sessionId, token) {
	let pending;
	const consumed = new Set();
	const rejectedRechecks = new Set();
	const bearer = Buffer.from("Bearer " + token);
	const server = createServer(async (req, res) => {
		try {
			const candidate = Buffer.from(req.headers.authorization ?? "");
			assert.ok(candidate.length === bearer.length && timingSafeEqual(candidate, bearer));
			assert.equal(req.method, "POST");
			assert.equal(req.url, "/approvals.v1.ApprovalService/RequestApproval");
			assert.ok(Number(req.headers["content-length"]) <= 16384);
			let body = "";
			for await (const chunk of req) body += chunk;
			const r = JSON.parse(body);
			assert.equal(r.actionType, "desktopcontrol.set_value");
			assert.equal(r.surface, "maestro");
			assert.equal(r.workspaceId, workspace);
			assert.equal(r.riskLevel, "RISK_LEVEL_HIGH");
			assert.equal(Buffer.from(r.actionPayload, "base64").toString(), r.contextJson);
			const p = JSON.parse(r.contextJson);
			const expected = pending;
			assert.ok(expected && !consumed.has(expected.turnId));
			assert.equal(p.schema, "desktop-control-approval-request/v1");
			assert.equal(p.workspace_id, workspace);
			assert.equal(p.method, "set_value");
			assert.equal(p.method_profile_id, "set_value");
			assert.equal(p.target_bundle_id, bundle);
			assert.equal(p.desktop_session_id, sessionId);
			assert.equal(p.desktop_turn_id, expected.turnId);
			assert.equal(p.context_snapshot_id, expected.snapshot);
			assert.equal(p.ax_tree_root_hash, expected.tree);
			assert.match(p.request_hash, /^sha256:[a-f0-9]{64}$/);
			assert.ok(p.desktop_action_id && p.visible_indicator_present && p.stop_control_present);
			pending = undefined;
			consumed.add(expected.turnId);
			try {
				await expected.recheck();
			} catch (error) {
				rejectedRechecks.add(expected.turnId);
				throw error;
			}
			const id = "fixture-" + randomUUID();
			expected.record({ id, action: p.desktop_action_id, hash: p.request_hash });
			res.writeHead(200, { "content-type": "application/json" });
			res.end(JSON.stringify({ approvalRequest: { id, state: "resolved" } }));
		} catch {
			res.writeHead(403);
			res.end();
		}
	});
	server.listen(0, "127.0.0.1");
	await once(server, "listening");
	return {
		url: "http://127.0.0.1:" + server.address().port,
		recheckFailed: (turnId) => rejectedRechecks.has(turnId),
		arm(request) {
			assert.ok(!pending && request.snapshot && request.tree && request.turnId);
			assert.ok(!consumed.has(request.turnId) && consumed.size < 10);
			pending = request;
		},
		close() {
			pending = undefined;
			server.close();
			server.closeAllConnections();
		},
	};
}
