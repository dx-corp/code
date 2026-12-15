// Start scripts/evals/eval_gateway_relay.py serve --port 18082 as org_eval_offline.
// With approval for ten synthetic PNGs, run node run-grounding.mjs --live-orders 18082.
// Keep only the JSONL output. The existing relay owns authentication and spend enforcement.
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { buildCapture, offerOrder, route } from "./capture.mjs";
import { evaluate, offlineRelay } from "./grounding.mjs";

const [mode, port, ...extra] = process.argv.slice(2);
if (process.platform !== "darwin" || mode !== "--live-orders" || extra.length ||
	!/^\d{1,5}$/.test(port)) {
	throw new Error("Expected --live-orders and the local evaluation relay port on macOS");
}

const dir = mkdtempSync(join(tmpdir(), "order-grounding-"));
try {
	const executable = buildCapture(dir);
	const readGrant = () => ({ capture: true, permission: true, app: "DesktopOrders", window: "flagged", route });
	const relay = offlineRelay(Number(port));
	const write = (row) => console.log(JSON.stringify(row));
	const totals = await evaluate(() => offerOrder({ executable, readGrant, relay, telemetry: () => {} }), write);
	write(totals);
	if (totals.correct_pairs < 9) process.exitCode = 1;
} finally {
	rmSync(dir, { recursive: true, force: true });
}
