use crate::{ActionConfirmation, Event, ProposedCall, QuestionPurpose, args_digest};
use posthog_read_contract::PageviewRead;

pub(super) fn posthog_pageviews_question(call: &ProposedCall) -> Option<Event> {
    let plan: PageviewRead = serde_json::from_value(call.args.clone()).ok()?;
    let query = plan.query()?;
    Some(Event::Question {
        call: call.id.clone(),
        choices: Vec::new(),
        text: format!(
            "Approve one read-only pageview query for PostHog project {}?\n\n{}",
            plan.project_id, query
        ),
        confirmation: Some(ActionConfirmation {
            proposal_call_id: call.id.clone(),
            tool: call.tool.clone(),
            args_digest: args_digest(&call.args),
            principal_id: call.principal.clone(),
            request: None,
            allow_label: None,
            prior_confirms: 0,
        }),
        purpose: Some(QuestionPurpose::PosthogPageviews(plan)),
    })
}
