// One evaluation grant permits one complete spoken request. Never interpret
// arbitrary dictation, a partial recognition or model output as authorization.
export function draftIntent(text) {
	const phrase = text.toLowerCase().replace(/[^a-z0-9]+/g, " ").trim();
	return /^find (?:a|the) flagged order show me its id and put that id in the draft (?:leave it unsent|do not send it)$/.test(phrase);
}

export function spokenDraft({ ownTurn, open, locate, point, write, verify }) {
	let used = false;
	return async (text, { signal }) => {
		if (used) return { status: "This test order is closed." };
		if (!draftIntent(text)) return { status: "Please repeat the full request and say “do not send it”." };
		signal.throwIfAborted();
		used = true;
		const proof = await ownTurn(signal, async ({ sessionId, turnId, dispatch }) => {
			signal.throwIfAborted();
			const order = await open(sessionId, turnId);
			try {
				signal.throwIfAborted();
				const { id, observation, requestId, digest } = await locate(order.fixture, signal, dispatch);
				signal.throwIfAborted();
				await dispatch(point, observation);
				signal.throwIfAborted();
				const trial = await write({ client: order.client, fixture: order.fixture, controls: order.controls,
					sessionId, turnId, scenario: "draft", spoken: { id, signal, dispatch } });
				signal.throwIfAborted();
				const receipts = order.receipts();
				verify([trial], receipts, "spoken");
				return { requestId, digest, lifecycleEventsExcluded: order.lifecycleCount(), sessionId, turnId, receipt: trial.writeId, approval: trial.approval.id,
					observations: trial.observations.map((o) => o.id) };
			} finally {
				await order.close();
			}
		});
		signal.throwIfAborted();
		return { status: "Draft verified. Nothing sent.", proof };
	};
}
