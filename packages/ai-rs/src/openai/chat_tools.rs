use super::{ContentBlock, OpenAiToolCall, StopReason, StreamEvent, mpsc};

/// Accumulator for building tool calls from streaming deltas
///
/// # Problem
///
/// In Chat Completions API, tool calls arrive as incremental deltas:
///
/// ```json
/// {"index": 0, "id": "call_123"}
/// {"index": 0, "function": {"name": "read"}}
/// {"index": 0, "function": {"arguments": "{\"pa"}}
/// {"index": 0, "function": {"arguments": "th\":"}}
/// {"index": 0, "function": {"arguments": "\"/tmp\""}}
/// {"index": 0, "function": {"arguments": "}"}}
/// ```
///
/// # Solution
///
/// This struct accumulates the fragments into complete tool calls.
/// Keep one accumulator per observed index without allocating gaps,
/// appending to the appropriate accumulator as deltas arrive.
///
/// Once the stream completes, validate the entire batch before publishing it.
#[derive(Default)]
struct ToolCallAccumulator {
    id: String,
    name: String,
    arguments: String,
}

impl ToolCallAccumulator {
    fn append(&mut self, delta: &OpenAiToolCall) -> bool {
        if delta
            .tool_type
            .as_deref()
            .is_some_and(|kind| kind != "function")
        {
            return false;
        }
        let function = delta.function.as_ref();
        for (field, part) in [
            (&mut self.id, delta.id.as_ref()),
            (&mut self.name, function.and_then(|f| f.name.as_ref())),
        ] {
            if let Some(value) = part.filter(|value| !value.is_empty()) {
                if !field.is_empty() && field != value {
                    return false;
                }
                field.clone_from(value);
            }
        }
        if let Some(args) = function.and_then(|f| f.arguments.as_deref()) {
            self.arguments.push_str(args);
        }
        true
    }
}

/// Caller owns the SSE lifecycle. Consuming the batch prevents a second emission.
#[derive(Default)]
pub(super) struct Batch(std::collections::BTreeMap<usize, ToolCallAccumulator>);

impl Batch {
    pub(super) fn append(&mut self, delta: &OpenAiToolCall) -> bool {
        self.0
            .entry(delta.index.unwrap_or(0))
            .or_default()
            .append(delta)
    }

    pub(super) fn emit(self, reason: StopReason, tx: &mpsc::UnboundedSender<StreamEvent>) -> bool {
        let calls = self.0;
        if calls.is_empty() {
            return reason != StopReason::ToolUse;
        }
        if reason != StopReason::ToolUse {
            return false;
        }
        let mut ids = std::collections::HashSet::new();
        let mut inputs = Vec::with_capacity(calls.len());
        for call in calls.values() {
            if call.id.trim().is_empty() || call.name.trim().is_empty() || !ids.insert(&call.id) {
                return false;
            }
            let Ok(input @ serde_json::Value::Object(_)) = serde_json::from_str(&call.arguments)
            else {
                return false;
            };
            inputs.push(input);
        }
        for (idx, (call, input)) in calls.into_values().zip(inputs).enumerate() {
            let index = idx + 1; // reserve 0 for text
            let _ = tx.send(StreamEvent::ContentBlockStart {
                index,
                block: ContentBlock::ToolUse {
                    id: call.id,
                    name: call.name,
                    input,
                    gemini_context: None,
                },
            });
            let _ = tx.send(StreamEvent::InputJsonDelta {
                index,
                partial_json: call.arguments,
            });
            let _ = tx.send(StreamEvent::ContentBlockStop {
                index,
                thinking_signature: None,
            });
        }
        true
    }
}
