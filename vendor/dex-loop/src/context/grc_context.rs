//! Retained GRC context admission. Until compaction preserves exact revision and
//! permission pins, a summary cannot reopen this budget. Reservations come from
//! the actual transcript, including every call in a parallel proposed step.
use crate::{CallId, Context, Message, Outcome, Output, ProposedCall, ToolResult};
use std::collections::HashSet;

pub const GRC_GRAPH_TOOL_NAME: &str = "grc.graph";
pub const GRC_CONTEXT_BYTES: usize = 12_000;
pub const GRC_RESULT_BYTES: usize = 4_000;
pub(crate) const STOP: &str = "not executed: GRC context is partial; retained context cannot admit another graph read. Continue in a fresh bounded context with owner revision and permission checks.";

/// The arguments a graph read must meet before it can reserve owner access.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrcGraphArguments {
    pub root_id: String,
    #[serde(default = "default_depth")]
    pub depth: u32,
    #[serde(default = "default_nodes")]
    pub max_nodes: u32,
    #[serde(default = "default_edges")]
    pub max_edges: u32,
}
fn default_depth() -> u32 {
    1
}
fn default_nodes() -> u32 {
    50
}
fn default_edges() -> u32 {
    100
}

impl GrcGraphArguments {
    pub fn parse(value: &serde_json::Value) -> Result<Self, String> {
        // The parser's message names the field at fault and the fields accepted.
        let args = <Self as serde::Deserialize>::deserialize(value).map_err(|error| {
            format!("GRC read arguments are invalid: {error}. Historical selectors are unsupported")
        })?;
        let out_of_bounds = if args.root_id.trim().is_empty() || args.root_id.len() > 256 {
            Some("root_id must be 1 to 256 bytes")
        } else if args.depth > 2 {
            Some("depth must be at most 2")
        } else if !(1..=50).contains(&args.max_nodes) {
            Some("max_nodes must be 1 to 50")
        } else if !(1..=100).contains(&args.max_edges) {
            Some("max_edges must be 1 to 100")
        } else {
            None
        };
        if let Some(bound) = out_of_bounds {
            return Err(format!("GRC read exceeds its graph bounds: {bound}"));
        }
        Ok(args)
    }
}

/// Whether `call`, a graph read the model proposed directly, is the one read
/// this context retains. A read a script already started spends it too.
pub(crate) fn admission(ctx: &Context, call: &ProposedCall) -> Result<(), &'static str> {
    if ctx.grc_script_read().is_some() {
        return Err(STOP);
    }
    admission_messages(ctx.history().iter().map(|e| &e.message), Some(&call.id))
}

/// The same limit for a graph read a script makes: admitted only when no
/// valid direct read was proposed or retained, the context was never summarised,
/// and no other script read started. The same call may be admitted again, as
/// a resumed direct read is.
pub(crate) fn script_admission(ctx: &Context, call: &ProposedCall) -> Result<(), &'static str> {
    if ctx.grc_script_read().is_some_and(|read| read != &call.id) {
        return Err(STOP);
    }
    admission_messages(ctx.history().iter().map(|e| &e.message), None)
}

fn admission_messages<'a>(
    history: impl Iterator<Item = &'a Message>,
    direct: Option<&CallId>,
) -> Result<(), &'static str> {
    // An invalid proposal never reaches the owner. Its rejection still occupies
    // transcript bytes, and any successful or unpaired result counts as a read.
    let mut invalid = HashSet::new();
    let mut first = None;
    let mut retained = 0usize;
    for message in history {
        match message {
            Message::Summary { .. } => return Err(STOP),
            Message::Tool {
                call,
                name,
                outcome,
                ..
            } if name.as_str() == GRC_GRAPH_TOOL_NAME => {
                if first.is_none() && (*outcome != Outcome::Failed || !invalid.remove(call)) {
                    first = Some(call);
                }
                retained = retained.saturating_add(message.size());
            }
            Message::Assistant { calls, .. } => {
                for proposed in calls {
                    if proposed.tool.as_str() == GRC_GRAPH_TOOL_NAME && first.is_none() {
                        if GrcGraphArguments::parse(&proposed.args).is_ok() {
                            first = Some(&proposed.id);
                        } else {
                            invalid.insert(&proposed.id);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if first == direct && retained.saturating_add(GRC_RESULT_BYTES) <= GRC_CONTEXT_BYTES {
        Ok(())
    } else {
        Err(STOP)
    }
}

pub(crate) fn finish(ctx: &Context, call: &ProposedCall, result: ToolResult) -> ToolResult {
    if call.tool.as_str() != GRC_GRAPH_TOOL_NAME {
        return result;
    }
    let retained = ctx
        .history()
        .iter()
        .filter(
            |e| matches!(&e.message,Message::Tool{name,..} if name.as_str()==GRC_GRAPH_TOOL_NAME),
        )
        .fold(0usize, |sum, e| sum.saturating_add(e.message.size()));
    let remaining = GRC_CONTEXT_BYTES.saturating_sub(retained);
    let mut result = match &result.output {
        Output::Text(text) if text.len() <= GRC_RESULT_BYTES && text.len() <= remaining => result,
        _ => ToolResult::error(
            "GRC result unavailable: bounded inline context required; coverage is partial.",
        ),
    };
    if let Output::Text(text) = &mut result.output
        && text.len() > remaining
    {
        *text = String::new();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PrincipalId, ToolName};
    fn call(id: &str) -> ProposedCall {
        ProposedCall::new(
            CallId::new(id),
            ToolName::new(GRC_GRAPH_TOOL_NAME),
            serde_json::json!({"root_id": id}),
            PrincipalId::new("alice"),
        )
    }
    fn proposed(calls: Vec<ProposedCall>) -> Message {
        Message::Assistant {
            text: String::new(),
            calls,
            reasoning: None,
            served: None,
        }
    }
    #[test]
    fn parallel_calls_reserve_only_first_and_replay_keeps_same_reservation() {
        let a = call("a");
        let b = call("b");
        let history = [proposed(vec![a.clone(), b.clone()])];
        assert!(admission_messages(history.iter(), Some(&a.id)).is_ok());
        assert!(admission_messages(history.iter(), Some(&b.id)).is_err());
        assert!(admission_messages(history.iter(), Some(&a.id)).is_ok());
    }
    #[test]
    fn oversized_or_referenced_result_cannot_enter_transcript() {
        let ctx = Context::new(crate::ThreadId {
            org: "org".into(),
            workspace: "ws".into(),
            thread: "thread".into(),
        });
        let oversized = ToolResult {
            outcome: Outcome::Succeeded,
            output: Output::Text("x".repeat(GRC_CONTEXT_BYTES + 1)),
            receipt: None,
        };
        let bounded = finish(&ctx, &call("a"), oversized);
        assert_eq!(bounded.outcome, Outcome::Failed);
        assert!(matches!(bounded.output,Output::Text(text) if text.len()<GRC_RESULT_BYTES));
        let referenced = ToolResult {
            outcome: Outcome::Succeeded,
            output: Output::Ref(crate::OutputRef::new("blob")),
            receipt: None,
        };
        assert_eq!(
            finish(&ctx, &call("a"), referenced).outcome,
            Outcome::Failed
        );
    }
    #[test]
    fn rejected_arguments_still_count_toward_the_retained_byte_limit() {
        let mut invalid = call("bad");
        invalid.args = serde_json::json!({"depth": 3});
        let good = call("fixed");
        let history = [
            proposed(vec![invalid.clone()]),
            Message::Tool {
                call: invalid.id,
                name: invalid.tool,
                outcome: Outcome::Failed,
                output: Output::Text("x".repeat(GRC_CONTEXT_BYTES)),
            },
            proposed(vec![good.clone()]),
        ];
        assert!(admission_messages(history.iter(), Some(&good.id)).is_err());
    }

    #[test]
    fn actual_retained_result_and_compaction_do_not_reset_admission() {
        let b = call("b");
        let history = [
            Message::Tool {
                call: CallId::new("a"),
                name: ToolName::new(GRC_GRAPH_TOOL_NAME),
                outcome: Outcome::Succeeded,
                output: Output::Text("owner pins".into()),
            },
            proposed(vec![b.clone()]),
        ];
        assert!(admission_messages(history.iter(), Some(&b.id)).is_err());
        let compacted = [
            Message::Summary {
                text: "previous work".into(),
            },
            proposed(vec![b.clone()]),
        ];
        assert!(admission_messages(compacted.iter(), Some(&b.id)).is_err());
    }
}
