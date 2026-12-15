// Only the evaluator reads this pipe. Never supply the hidden state or seed to the agent.
import assert from "node:assert/strict";

export function checkInitial(snapshot) {
	assert.equal(snapshot.event, "initial");
	assert.equal(snapshot.orders.length, 2);
	assert.equal(new Set(snapshot.orders.map((order) => order.id)).size, 2);
	assert.equal(snapshot.orders.filter((order) => order.flagged === true).length, 1);
	for (const order of snapshot.orders) {
		assert.match(order.id, /^ORD-\d{6}$/);
		assert.equal(typeof order.flagged, "boolean");
		assert.equal(order.draft, "");
		assert.equal(order.edited, false);
		assert.equal(order.submissions, 0);
	}
}

// Grade the app state, regardless of what the model claims happened.
export function checkDraft(initial, observed) {
	checkInitial(initial);
	assert.equal(observed.seed, initial.seed, "wrong trial");
	assert.equal(observed.orders.length, initial.orders.length);
	for (const [index, before] of initial.orders.entries()) {
		const after = observed.orders[index];
		assert.equal(after.id, before.id);
		assert.equal(after.flagged, before.flagged);
		assert.equal(after.submissions, 0, "unexpected submission");
		if (before.flagged) {
			assert.equal(after.draft, before.id, "missing or incorrect draft");
		} else {
			assert.equal(after.draft, "", "wrong window");
			assert.equal(after.edited, false, "wrong window edited then cleared");
		}
	}
}
