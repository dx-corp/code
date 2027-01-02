//! Validation and publication of a turn’s terminal reply.

use super::{Engine, Exit, progress};
use crate::budget::BudgetAxis;
use crate::compaction::Compactor;
use crate::content_policy::{AuthoredContent, ContentPolicyScope, evaluate_content_policy};
use crate::context::Context;
use crate::event::{ErrorCode, Event, Usage};
use crate::ports::{Effects, Fenced, Log, Model, Tools};
use crate::review_spend::ReviewSpend;
use crate::sanitize::Sanitizer;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Appended to an answer whose model stream failed after text was shown.
pub const CUT_OFF_NOTICE: &str =
    "\n\n_This answer was cut off before it finished. Ask me to continue from here._";

/// What every surface says when Dex's own checks rejected each draft it may
/// repair (`ErrorCode::AnswerUnsupported`). The model answered; Dex would not
/// publish what it could not back, so this never blames the AI service.
pub const ANSWER_UNSUPPORTED_LINE: &str = "I didn't send an answer because I couldn't back it with exact text from your records or files. Name the records or file to use, or narrow the request, and I'll try again.";

pub(super) use crate::context::MAX_CONTENT_POLICY_REPAIRS;

/// The stable reason code a check puts before its repair guidance
/// (`document_draft.source_unmatched: ...`), for logs. Guidance without one
/// is `unclassified`; the guidance text itself is never logged.
pub fn rejection_code(feedback: &str) -> &str {
    feedback
        .split_once(": ")
        .map(|(code, _)| code)
        .filter(|code| {
            !code.is_empty()
                && code.len() <= 64
                && code
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.')
        })
        .unwrap_or("unclassified")
}

/// Validate a buffered candidate. With no repair left, the last draft is
/// salvaged (published with only what the check can verify) instead of
/// failing a turn whose model answered. `Err` is the repair guidance.
pub(super) fn prepare_candidate(
    check: &dyn FinalCheck,
    ctx: &Context,
    step: u32,
    draft: String,
) -> Result<String, String> {
    let last_draft =
        (ctx.content_policy_repairs() >= MAX_CONTENT_POLICY_REPAIRS).then(|| draft.clone());
    let feedback = match check.prepare_reply(ctx, draft) {
        Ok(rendered) => return Ok(rendered),
        Err(feedback) => feedback,
    };
    let salvaged = last_draft.and_then(|draft| check.salvage_reply(ctx, draft));
    tracing::info!(
        event = "dex_turn_draft_rejected",
        step,
        reason = rejection_code(&feedback),
        repairs_used = ctx.content_policy_repairs(),
        salvaged = salvaged.is_some(),
        "dex final check rejected a draft"
    );
    salvaged.ok_or(feedback)
}

/// One structured line per content-policy rejection: rule and code only.
pub(super) fn log_policy_rejection(
    ctx: &Context,
    step: u32,
    violation: &crate::content_policy::ContentPolicyViolation,
) {
    tracing::info!(
        event = "dex_turn_draft_rejected",
        step,
        reason = "content_policy",
        rule_id = %violation.rule_id,
        code = %violation.code,
        repairs_used = ctx.content_policy_repairs(),
        salvaged = false,
        "dex content policy rejected a draft"
    );
}

/// A failure Dex's own checks raised is never reported as the model's.
pub(super) fn failure_code(rejected_by_check: bool) -> ErrorCode {
    if rejected_by_check {
        ErrorCode::AnswerUnsupported
    } else {
        ErrorCode::ModelFailed
    }
}

/// A last deterministic stage over the reply, given what the person asked
/// this turn (`asked`: their message and any steer, in their words) and what
/// the turn's tools returned. It can validate a buffered candidate and
/// write the reply to record. A model call it makes to decide reports its
/// spend through [`FinalCheck::reflect_metered`].
pub trait FinalCheck: Send + Sync {
    /// Whether the host writes the reply and the engine discards model prose.
    fn authors_reply(&self) -> bool {
        false
    }

    /// Buffer an unpublished candidate so the host can validate and render it.
    /// Tool calls may still run while evidence is being gathered.
    fn buffers_reply(&self) -> bool {
        false
    }

    /// Hold normally filtered prose until reflection can review it.
    fn defers_publication(&self) -> bool {
        false
    }

    /// Render the original candidate before prose policy and publication. The
    /// raw candidate is never logged as reply text. The renderer applies
    /// customer-safe wording to its authored prose, preserving verified data.
    /// An error is bounded repair guidance, never customer-visible draft text.
    fn prepare_reply(&self, _ctx: &Context, reply: String) -> Result<String, String> {
        Ok(reply)
    }

    /// The reply to publish once [`prepare_reply`](Self::prepare_reply) has
    /// rejected the turn's last repairable draft: only what the check can
    /// still verify, saying plainly what it could not. `None` ends the turn
    /// with `ErrorCode::AnswerUnsupported`.
    fn salvage_reply(&self, _ctx: &Context, _reply: String) -> Option<String> {
        None
    }

    /// The reply to publish when [`reflect`](Self::reflect) still disagrees
    /// with a deferred reply and no rewrite is left: the draft with what
    /// the record says beside each statement the check disputed, and a plain
    /// mark on what it could not confirm. The engine publishes it through
    /// [`check`](Self::check), so its claims are verified like any reply's.
    /// `None`, or only whitespace, ends the turn with
    /// `ErrorCode::AnswerUnsupported`. The default is
    /// [`salvage_reply`](Self::salvage_reply).
    fn salvage_reflected<'a>(
        &'a self,
        ctx: &'a Context,
        reply: String,
        _reflection: &'a Reflection,
    ) -> futures_util::future::BoxFuture<'a, Option<String>> {
        Box::pin(async move { self.salvage_reply(ctx, reply) })
    }

    /// Where the finished reply's claims disagree with this turn's records,
    /// stated as facts for Dex to revise its own reply (reflection).
    /// `None` when every claim it checks matches. It never edits the reply:
    /// the engine abandons the draft and Dex writes again with these facts.
    fn reflect<'a>(
        &'a self,
        _thread: &'a crate::ThreadId,
        _reply: &'a str,
        _outputs: &'a [crate::TurnOutput],
        _held: &'a [crate::ToolName],
    ) -> futures_util::future::BoxFuture<'a, Option<String>> {
        Box::pin(async { None })
    }

    /// [`reflect`](Self::reflect) with the spend of any model call the
    /// check made to decide. The engine counts that spend in the turn's
    /// budget before it allows a rewrite. A check that runs no model keeps
    /// this default. `failed` holds the turn's calls that did not succeed:
    /// they support a statement that a call was denied or failed, never a
    /// fact about the workspace.
    fn reflect_metered<'a>(
        &'a self,
        thread: &'a crate::ThreadId,
        _asked: &'a str,
        reply: &'a str,
        outputs: &'a [crate::TurnOutput],
        _failed: &'a [crate::TurnFailure],
        held: &'a [crate::ToolName],
    ) -> futures_util::future::BoxFuture<'a, Reflection> {
        Box::pin(async move {
            Reflection {
                facts: self.reflect(thread, reply, outputs, held).await,
                ..Reflection::default()
            }
        })
    }

    fn check<'a>(
        &'a self,
        thread: &'a crate::ThreadId,
        asked: &'a str,
        reply: String,
        outputs: &'a [crate::TurnOutput],
        held: &'a [crate::ToolName],
    ) -> futures_util::future::BoxFuture<'a, FinalReply>;
}

/// What [`FinalCheck::reflect_metered`] makes of a reply: the facts to
/// revise it with, if any, and the model spend the check used to decide.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reflection {
    pub facts: Option<String>,
    pub usage: Usage,
    /// Which kinds of claim disagreed, each with how many statements: stable
    /// codes for logs (`failure_list.unread`, `answer_review`), never reply
    /// or record text.
    pub reasons: std::collections::BTreeMap<&'static str, u32>,
    /// The reply's statements, verbatim, that the records contradicted, for
    /// [`FinalCheck::salvage_reflected`] to keep and answer.
    pub disputed: Vec<String>,
    /// What the record says about a disputed statement, by that statement:
    /// shown to the person right beside it.
    pub record_says: std::collections::BTreeMap<String, String>,
    /// The one question that closes an answer with disputed statements.
    pub closing: Option<&'static str>,
    /// The reply's statements, verbatim, that nothing read confirms, for
    /// [`FinalCheck::salvage_reflected`] to keep and mark.
    pub unsure: Vec<String>,
    /// Statements `facts` names that delivery itself marks or corrects, so
    /// the salvage leaves them alone. The rewrite may still change them.
    pub flagged: Vec<String>,
    /// A substantive disagreement can use the remaining repair allowance
    /// if the check cannot keep any of the reply.
    pub retry_if_unsalvageable: bool,
    /// A closing line for the published reply: the check could not be paid for.
    pub unchecked: Option<&'static str>,
}

impl Reflection {
    /// `reasons` as one log value (`answer_review=1 failure_list.unread=3`),
    /// else the code that leads `facts`.
    pub fn reason_codes(&self) -> String {
        if self.reasons.is_empty() {
            return self
                .facts
                .as_deref()
                .map_or("none", rejection_code)
                .to_owned();
        }
        self.reasons
            .iter()
            .map(|(code, count)| format!("{code}={count}"))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// The draft a rewrite starts from, with every statement the check named.
fn rejected(reply: &str, reflection: &Reflection) -> crate::RejectedDraft {
    crate::RejectedDraft {
        text: reply.to_owned(),
        disputed: [
            &reflection.disputed,
            &reflection.unsure,
            &reflection.flagged,
        ]
        .into_iter()
        .flatten()
        .cloned()
        .collect(),
    }
}

fn breaks_writing_rules(ctx: &Context, text: &str) -> bool {
    ctx.voice()
        .and_then(|voice| voice.policy.as_ref())
        .is_some_and(|policy| {
            !evaluate_content_policy(
                policy,
                &AuthoredContent::from_text(text),
                ContentPolicyScope::Response,
            )
            .violations
            .is_empty()
        })
}

/// Prefer verified text to another rewrite after the primary has tried once.
const REWRITES_BEFORE_SALVAGE: u32 = 1;

/// What a [`FinalCheck`] makes of a reply: the text the turn's `Final`
/// records, and the claims of that text the turn's tool results verified.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FinalReply {
    pub text: String,
    pub claims: Vec<crate::AnswerClaim>,
    /// What a surface shows with the text, from this turn's own results.
    pub rich: Option<crate::RichBlocks>,
}

impl From<String> for FinalReply {
    fn from(text: String) -> Self {
        Self {
            text,
            claims: Vec::new(),
            rich: None,
        }
    }
}

impl<L, M, T, E, S, C> Engine<L, M, T, E, S, C>
where
    L: Log,
    M: Model,
    T: Tools,
    E: Effects,
    S: Sanitizer,
    C: Compactor,
{
    pub(super) fn host_authors_reply(&self) -> bool {
        self.final_check
            .as_ref()
            .is_some_and(|check| check.authors_reply())
    }

    pub(super) async fn emit(&self, ctx: &mut Context, events: Vec<Event>) -> Result<(), Fenced> {
        if events.is_empty() {
            return Ok(());
        }
        // formal: begin dex_message_redirect/MessageRedirect.Publish
        // A person's message can join the running turn of a shared or a
        // private thread. An answer written before one arrived must not be
        // published as if it covered it: the log refuses the `Final` when a
        // steer landed after the last one this engine read, and the turn is
        // picked up again with that message in its input.
        let steerable = matches!(
            ctx.thread().context_profile(),
            crate::ThreadContextProfile::SharedWorkspace
                | crate::ThreadContextProfile::Workspace
                | crate::ThreadContextProfile::IncidentFix
        );
        let cursors = if steerable
            && events
                .iter()
                .any(|event| matches!(event, Event::Final { .. }))
        {
            if ctx.has_queued_steers() {
                return Err(Fenced::new("guidance arrived before publication"));
            }
            self.log
                .append_shared_reply(&events, ctx.control_cursor())
                .await?
        } else {
            self.log.append(&events).await?
        };
        // formal: end dex_message_redirect/MessageRedirect.Publish
        if cursors.len() != events.len() {
            return Err(Fenced::new(format!(
                "log returned {} cursors for {} events",
                cursors.len(),
                events.len()
            )));
        }
        self.observe_batch(ctx, cursors, &events);
        Ok(())
    }

    /// Review a deferred reply even when no further rewrite is possible.
    /// Return the event that replaces this attempt's publication, if any.
    /// When the records still disagree and no rewrite is left, `reply`
    /// becomes the salvaged reply rather than being discarded.
    pub(super) async fn review_candidate(
        &self,
        ctx: &mut Context,
        reply: &mut String,
        pending_usage: &mut Vec<Event>,
        cancel: &CancellationToken,
        started: Instant,
    ) -> Result<Option<Event>, Fenced> {
        let Some(check) = self.final_check.as_deref() else {
            return Ok(None);
        };
        if ctx.has_queued_steers() || ctx.interrupt_requested() {
            return Ok(None);
        }
        let step = ctx.step();
        let mut usage = ctx.usage();
        for event in pending_usage.iter() {
            if let Event::Usage(reported) = event {
                usage += *reported;
            }
        }
        let deferred = check.defers_publication();
        // Held text was never shown, so it may still change before its check.
        // The rewrite passed the writing rules; the two together must as well.
        if deferred
            && let Some(kept) = ctx.keep_undisputed(reply)
            && !breaks_writing_rules(ctx, &kept)
        {
            tracing::info!(
                event = "dex_turn_rewrite_restored",
                step,
                "a rewrite dropped lines nobody disputed"
            );
            *reply = kept;
        }
        let unsupported = || Event::Error {
            class: Some(crate::ErrorClass::Rejected),
            code: ErrorCode::AnswerUnsupported,
            message: ANSWER_UNSUPPORTED_LINE.to_owned(),
        };
        // A last answer-only call may still be checked, but there must be
        // time, tokens and cost left for the review itself. A capped turn asks
        // anyway: the gateway sends no check that does not fit, the answer
        // goes out, and it says that it was not checked.
        if self.budget.exhausted(0, usage, started.elapsed()).is_some() {
            return Ok(deferred.then(unsupported));
        }
        let try_salvage =
            ctx.content_policy_repairs() >= REWRITES_BEFORE_SALVAGE || step > self.budget.max_steps;
        if try_salvage && !deferred {
            return Ok(None);
        }
        if deferred && !reply.trim().is_empty() {
            let note = progress::work_update(progress::CHECKING_ANSWER);
            self.emit(ctx, vec![note]).await?;
        }
        let remaining_wall = self.budget.wall.saturating_sub(started.elapsed());
        let reviews = ReviewSpend::new(
            ctx.max_cost_micros()
                .map(|cap| cap.saturating_sub(usage.budgeted_cost_micros())),
        );
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => Ok(Reflection::default()),
            result = tokio::time::timeout(
                remaining_wall,
                reviews.scope(self.reflection(ctx, reply.as_str())),
            ) => result,
        };
        // The review's own model spend joins the step's usage, so the turn's
        // budget counts it whatever happens next.
        if let Ok(reflection) = &result
            && reflection.usage != Usage::default()
        {
            usage += reflection.usage;
            pending_usage.push(Event::Usage(reflection.usage));
        }
        self.read_control(ctx).await?;
        if cancel.is_cancelled() || ctx.interrupt_requested() {
            return Ok(None);
        }
        let reflection = match result {
            Ok(reflection) => reflection,
            Err(_) => {
                return Ok(Some(Event::Error {
                    class: Some(crate::ErrorClass::BudgetExhausted),
                    code: ErrorCode::BudgetExhausted,
                    message: self.budget_message(ctx, BudgetAxis::Wall),
                }));
            }
        };
        let unchecked = |reply: &mut String| {
            if let Some(line) = reflection.unchecked {
                reply.truncate(reply.trim_end().len());
                reply.push_str("\n\n");
                reply.push_str(line);
            }
        };
        let Some(feedback) = reflection.facts.clone() else {
            unchecked(reply);
            return Ok(None);
        };
        if ctx.has_queued_steers() {
            return Ok(None);
        }
        let can_repair = ctx.content_policy_repairs() < MAX_CONTENT_POLICY_REPAIRS
            && self
                .turn_budget(ctx)
                .exhausted(step, usage, started.elapsed())
                .is_none();
        if !try_salvage && can_repair {
            return Ok(Some(Event::ContentPolicyRepairRequested {
                step,
                feedback,
                draft: Some(rejected(reply, &reflection)),
            }));
        }
        if !deferred {
            return Ok(None);
        }
        // Never discard an answer the model wrote: publish what the check
        // can still stand behind, and say plainly what it could not.
        let salvaged = check
            .salvage_reflected(ctx, reply.clone(), &reflection)
            .await
            .filter(|text| !text.trim().is_empty());
        let policy_violation = salvaged.as_deref().and_then(|text| {
            ctx.voice()
                .and_then(|voice| voice.policy.as_ref())
                .and_then(|policy| {
                    evaluate_content_policy(
                        policy,
                        &AuthoredContent::from_text(text),
                        ContentPolicyScope::Response,
                    )
                    .violations
                    .into_iter()
                    .next()
                })
        });
        tracing::info!(
            event = "dex_turn_reflection_salvage",
            step,
            reason = %reflection.reason_codes(),
            disputed = reflection.disputed.len(),
            salvaged = salvaged.is_some() && policy_violation.is_none(),
            "checked for verified text after the records disagreed"
        );
        if let Some(violation) = policy_violation {
            log_policy_rejection(ctx, step, &violation);
            let feedback = format!(
                "{} at {} ({}): {}",
                violation.rule_id, violation.field_path, violation.code, violation.message
            );
            return Ok(Some(if can_repair {
                Event::ContentPolicyRepairRequested {
                    step,
                    feedback,
                    draft: None,
                }
            } else {
                unsupported()
            }));
        }
        Ok(match salvaged {
            Some(salvaged) => {
                *reply = salvaged;
                unchecked(reply);
                None
            }
            None if can_repair && reflection.retry_if_unsalvageable => {
                Some(Event::ContentPolicyRepairRequested {
                    step,
                    feedback,
                    draft: Some(rejected(reply, &reflection)),
                })
            }
            None => Some(unsupported()),
        })
    }

    async fn reflection(&self, ctx: &Context, reply: &str) -> Reflection {
        if reply.trim().is_empty() {
            return Reflection::default();
        }
        let Some(check) = self.final_check.as_ref() else {
            return Reflection::default();
        };
        if check.authors_reply() {
            return Reflection::default();
        }
        let asked = ctx.asked_this_turn();
        let reflection = check
            .reflect_metered(
                ctx.thread(),
                &asked,
                reply,
                ctx.turn_outputs(),
                ctx.turn_failures(),
                ctx.authorized_tools(),
            )
            .await;
        if reflection.facts.is_none() {
            return reflection;
        }
        tracing::info!(
            event = "dex_turn_reflection",
            step = ctx.step(),
            reason = %reflection.reason_codes(),
            disputed = reflection.disputed.len(),
            repairs_used = ctx.content_policy_repairs(),
            "a reply's claims disagreed with the turn's records"
        );
        reflection
    }

    /// A deployment may take over an interrupted legacy stream. Its visible
    /// prefix cannot satisfy a buffered or deferred check's contract, so the
    /// turn fails with this event instead of publishing it.
    pub(super) fn unverifiable_interrupted_draft(&self) -> Option<Event> {
        self.final_check
            .as_deref()
            .is_some_and(|check| check.buffers_reply() || check.defers_publication())
            .then(|| Event::Error {
                class: Some(crate::ErrorClass::Rejected),
                code: ErrorCode::ModelFailed,
                message: "The interrupted draft could not be verified. Retry the request to start a fresh draft.".into(),
            })
    }

    /// [`checked_final`](Self::checked_final), unless a Stop arrived while
    /// the check was reading records: an interrupt still wins over
    /// publishing the answer, so `None` means the turn is interrupted.
    pub(super) async fn publishable_final(
        &self,
        ctx: &mut Context,
        reply: String,
        cancel: &CancellationToken,
    ) -> Result<Option<(Event, Exit)>, Fenced> {
        let checked = self.checked_final(ctx, reply).await;
        self.read_control(ctx).await?;
        if ctx.interrupt_requested() || cancel.is_cancelled() {
            return Ok(None);
        }
        Ok(Some(checked))
    }

    pub(super) async fn checked_final(&self, ctx: &Context, reply: String) -> (Event, Exit) {
        let FinalReply { text, claims, rich } = match &self.final_check {
            Some(check) => {
                let asked = ctx.asked_this_turn();
                check
                    .check(
                        ctx.thread(),
                        &asked,
                        reply,
                        ctx.turn_outputs(),
                        ctx.authorized_tools(),
                    )
                    .await
            }
            None => reply.into(),
        };
        if self.host_authors_reply()
            && let Some(policy) = ctx.voice().and_then(|voice| voice.policy.as_ref())
            && !evaluate_content_policy(
                policy,
                &AuthoredContent::from_text(&text),
                ContentPolicyScope::Response,
            )
            .violations
            .is_empty()
        {
            return (
                Event::Error {
                    class: Some(crate::ErrorClass::Rejected),
                    code: ErrorCode::AnswerUnsupported,
                    message: "The reply could not be shown under this workspace’s writing rules."
                        .into(),
                },
                Exit::Failed,
            );
        }
        self.grade_voice(ctx, &text);
        (Event::Final { text, claims, rich }, Exit::Done)
    }

    /// A reply that says Dex did something this turn's receipts do not show
    /// is logged: that is a fact about the turn, not a matter of wording.
    /// The text is recorded as written.
    fn grade_voice(&self, ctx: &Context, text: &str) {
        let unreceipted =
            crate::voice_check::unmatched_completion_claim_count(text, ctx.turn_outputs());
        if unreceipted == 0 {
            return;
        }
        let thread = ctx.thread();
        tracing::warn!(
            event = "dex_final_unreceipted_claim",
            organization_id = %thread.org,
            workspace_id = %thread.workspace,
            thread_id = %thread.thread,
            unreceipted,
            "the turn's final reply claims work its receipts do not show"
        );
    }
}
