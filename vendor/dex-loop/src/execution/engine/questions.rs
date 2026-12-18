//! Questions are bound to calls by the engine. Only the policy can ask
//! about a write directly, with no model-authored copy or argument replay.
use crate::{ActionConfirmation, CallId, Context, Event, ProposedCall, Tools};

fn binding<T: Tools>(ctx: &Context, call: &ProposedCall, tools: &T) -> ActionConfirmation {
    ActionConfirmation {
        proposal_call_id: call.id.clone(),
        tool: call.tool.clone(),
        args_digest: call.args_digest.clone(),
        principal_id: call.principal.clone(),
        allow_label: tools.allow_rule_label(&call.tool),
        prior_confirms: ctx.confirm_decisions(&call.tool, &call.principal),
    }
}

pub(super) fn on_call<T: Tools>(
    ctx: &Context,
    call: &ProposedCall,
    text: String,
    tools: &T,
) -> Event {
    Event::Question {
        call: call.id.clone(),
        text,
        choices: Vec::new(),
        confirmation: Some(binding(ctx, call, tools)),
        purpose: None,
    }
}

pub(super) fn from_ask<T: Tools>(
    ctx: &Context,
    call: &ProposedCall,
    question: &str,
    tools: &T,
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
            let spec = tools
                .catalog()
                .iter()
                .find(|spec| spec.name == proposal.tool)?;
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
        confirmation: proposal.map(|proposal| binding(ctx, proposal, tools)),
    }
}
