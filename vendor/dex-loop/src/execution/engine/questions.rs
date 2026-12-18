//! Questions are bound to calls by the engine. Only the policy can ask
//! about a write directly, with no model-authored copy or argument replay.
use crate::{
    ActionConfirmation, ActionSurface, CallId, Context, Event, ProposedCall, ToolSpec, Tools,
    action_request,
};

fn binding<T: Tools>(
    ctx: &Context,
    call: &ProposedCall,
    spec: Option<&ToolSpec>,
    question: &str,
    tools: &T,
) -> ActionConfirmation {
    let surface: Option<ActionSurface> = tools.action_surface(&call.tool);
    let request =
        spec.map(|spec| action_request::build(spec, surface.as_ref(), &call.args, question));
    ActionConfirmation {
        proposal_call_id: call.id.clone(),
        tool: call.tool.clone(),
        args_digest: call.args_digest.clone(),
        principal_id: call.principal.clone(),
        request,
        allow_label: tools.allow_rule_label(&call.tool),
        prior_confirms: ctx.confirm_decisions(&call.tool, &call.principal),
    }
}

pub(super) fn on_call<T: Tools>(
    ctx: &Context,
    call: &ProposedCall,
    spec: &ToolSpec,
    text: String,
    tools: &T,
) -> Event {
    Event::Question {
        call: call.id.clone(),
        text: text.clone(),
        choices: Vec::new(),
        confirmation: Some(binding(ctx, call, Some(spec), &text, tools)),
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
    let confirmation = proposal.map(|proposal| {
        let spec = tools
            .catalog()
            .iter()
            .find(|spec| spec.name == proposal.tool);
        binding(ctx, proposal, spec, &text, tools)
    });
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
        confirmation,
    }
}
