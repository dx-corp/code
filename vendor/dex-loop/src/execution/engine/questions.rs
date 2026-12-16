//! Questions are bound to calls by the engine. Only the policy can ask
//! about a write directly, with no model-authored copy or argument replay.
use crate::{ActionConfirmation, CallId, Context, Event, ProposedCall, ToolSpec};

fn binding(call: &ProposedCall) -> ActionConfirmation {
    ActionConfirmation {
        proposal_call_id: call.id.clone(),
        tool: call.tool.clone(),
        args_digest: call.args_digest.clone(),
        principal_id: call.principal.clone(),
    }
}

pub(super) fn on_call(call: &ProposedCall, text: String) -> Event {
    Event::Question {
        call: call.id.clone(),
        text,
        choices: Vec::new(),
        confirmation: Some(binding(call)),
        purpose: None,
    }
}

pub(super) fn from_ask(
    ctx: &Context,
    call: &ProposedCall,
    question: &str,
    catalog: &[ToolSpec],
) -> Event {
    // Context retains previews with any legacy confirmation field removed.
    let proposal = call
        .args
        .get("confirmation")
        .and_then(|value| value.get("proposal_call_id"))
        .and_then(serde_json::Value::as_str)
        .and_then(|id| ctx.action_preview(&CallId::new(id)));
    let text = proposal
        .and_then(|proposal| {
            let spec = catalog.iter().find(|spec| spec.name == proposal.tool)?;
            ctx.action_question_text(&proposal.id, &spec.label)
        })
        .unwrap_or_else(|| question.to_owned());
    Event::Question {
        call: call.id.clone(),
        text,
        choices: super::question_choices::from_args(&call.args),
        purpose: crate::SlackMessageDraft::from_form(&call.args).map(|draft| {
            crate::QuestionPurpose::SlackMessageDraft {
                principal: call.principal.clone(),
                draft,
            }
        }),
        confirmation: proposal.map(binding),
    }
}
