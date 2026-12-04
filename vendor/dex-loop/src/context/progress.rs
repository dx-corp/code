//! The no-progress detector (docs/design/dex-turn-state-machine.md, Progress).
//!
//! The stall guard (`FailedCall`) counts one identical call in a row and
//! needs the identical output. It cannot see a write whose every success is a
//! fresh stored reference (production turn channel_turn_…d632bb1f:
//! `slack.react` ran nine times after its first success) or calls that
//! alternate. This detector keeps, for every call identity (principal, tool,
//! args) finished in the turn, its last result, and counts the model's calls
//! in a row that taught the turn nothing:
//!
//! - a call whose identity is new in the turn is progress (its first try);
//! - a call seen before is progress only when it now succeeds with a result
//!   the identity has not returned before in the turn; a repeated failure, a
//!   refusal or an earlier success again (A, B, A) is not;
//! - a script is progress when its own result is, or when a call it made is
//!   (a paginated read whose script returns the same acknowledgment every
//!   time still reads a new page each time). The script is counted once.
//!
//! `NO_PROGRESS_LIMIT` such calls in a row make the next model call
//! answer-only, before any budget. A change answered "already done"
//! ([`REPEATED_CHANGE`], a write this turn already made) is a refusal here:
//! it ran nothing and taught nothing.

use super::REPEATED_CHANGE;
use crate::event::{CallId, Outcome, Output, PrincipalId, ProposedCall, ToolName, args_digest};

/// Calls in a row without progress after which the next model call offers
/// no tools: the stall guard's count (`STALL_FAILURES`), so a transient
/// failure keeps the same retries it always had.
pub(crate) const NO_PROGRESS_LIMIT: u32 = 3;

/// Identities kept per turn. A turn has at most a few dozen calls; the
/// oldest identity is dropped first.
const MAX_IDENTITIES: usize = 128;

/// Distinct successful results kept per identity; the oldest is dropped.
const MAX_RESULTS: usize = 8;

/// Scripts in flight whose calls already made progress.
const MAX_SCRIPTS: usize = 16;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Progress {
    seen: Vec<Seen>,
    /// The model's finished calls in a row without progress.
    streak: u32,
    /// Scripts (by their call) a call of which made progress; settled when
    /// the script itself finishes.
    scripts: Vec<CallId>,
}

#[derive(Clone, Debug, PartialEq)]
struct Seen {
    principal: PrincipalId,
    tool: ToolName,
    args_digest: String,
    /// The digests of the identity's distinct successes in the turn, oldest
    /// first.
    succeeded: Vec<String>,
}

impl Seen {
    fn is(&self, call: &ProposedCall) -> bool {
        self.principal == call.principal
            && self.tool == call.tool
            && self.args_digest == call.args_digest
    }
}

fn output_digest(output: &Output) -> String {
    serde_json::to_value(output)
        .map(|value| args_digest(&value))
        .unwrap_or_default()
}

impl Progress {
    /// Folds one finished call the model made itself (not a script's).
    // formal: begin dex_turn_state/TurnStateMachine.Finish
    pub(crate) fn finished(&mut self, call: &ProposedCall, outcome: Outcome, output: &Output) {
        let own = self.judge(call, outcome, output);
        let before = self.scripts.len();
        self.scripts.retain(|script| script != &call.id);
        let progress = own || self.scripts.len() != before;
        self.streak = if progress {
            0
        } else {
            self.streak.saturating_add(1)
        };
    }

    /// Folds one finished call a script made (`script` is the script's own
    /// call). It moves no count by itself: the script is judged once, when
    /// it finishes, and this call's progress counts for it then.
    pub(crate) fn script_call_finished(
        &mut self,
        script: &CallId,
        call: &ProposedCall,
        outcome: Outcome,
        output: &Output,
    ) {
        if self.judge(call, outcome, output) && !self.scripts.contains(script) {
            if self.scripts.len() >= MAX_SCRIPTS {
                self.scripts.remove(0);
            }
            self.scripts.push(script.clone());
        }
    }

    /// Whether `call` taught the turn something; records its result.
    fn judge(&mut self, call: &ProposedCall, outcome: Outcome, output: &Output) -> bool {
        let refused = matches!(output, Output::Text(text) if text == REPEATED_CHANGE);
        let success = (outcome == Outcome::Succeeded && !refused).then(|| output_digest(output));
        match self.seen.iter_mut().find(|seen| seen.is(call)) {
            None => {
                if self.seen.len() >= MAX_IDENTITIES {
                    self.seen.remove(0);
                }
                self.seen.push(Seen {
                    principal: call.principal.clone(),
                    tool: call.tool.clone(),
                    args_digest: call.args_digest.clone(),
                    succeeded: success.into_iter().collect(),
                });
                !refused
            }
            Some(seen) => match success {
                Some(digest) if !seen.succeeded.contains(&digest) => {
                    if seen.succeeded.len() >= MAX_RESULTS {
                        seen.succeeded.remove(0);
                    }
                    seen.succeeded.push(digest);
                    true
                }
                _ => false,
            },
        }
    }
    // formal: end dex_turn_state/TurnStateMachine.Finish

    /// The model's last calls taught the turn nothing: the next model call is
    /// answer-only.
    pub(crate) fn stalled(&self) -> bool {
        self.streak >= NO_PROGRESS_LIMIT
    }

    pub(crate) fn streak(&self) -> u32 {
        self.streak
    }

    /// New input from the person is new information.
    pub(crate) fn new_input(&mut self) {
        self.streak = 0;
    }

    /// A new turn starts from nothing.
    pub(crate) fn new_turn(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::CallId;
    use serde_json::json;

    fn call(tool: &str, args: serde_json::Value) -> ProposedCall {
        ProposedCall::new(
            CallId::new("c"),
            ToolName::new(tool),
            args,
            PrincipalId::new("alice"),
        )
    }

    fn reference(id: &str) -> Output {
        Output::Ref(crate::event::OutputRef::new(id))
    }

    #[test]
    fn a_write_returning_fresh_references_stops_counting_as_progress() {
        let mut progress = Progress::default();
        let react = call("slack.react", json!({"emoji": "eyes"}));
        progress.finished(&react, Outcome::Failed, &Output::Text("denied".into()));
        progress.finished(&react, Outcome::Failed, &Output::Text("denied".into()));
        assert_eq!(progress.streak(), 1, "the first failure was new");
        progress.finished(&react, Outcome::Succeeded, &reference("out_1"));
        assert_eq!(progress.streak(), 0, "the retry that worked is progress");
        progress.finished(
            &react,
            Outcome::Succeeded,
            &Output::Text(REPEATED_CHANGE.into()),
        );
        assert_eq!(progress.streak(), 1, "\"already done\" is no progress");
        // A rerun with the same result is none either, whatever the ref.
        progress.finished(&react, Outcome::Succeeded, &reference("out_1"));
        progress.finished(&react, Outcome::Succeeded, &reference("out_1"));
        assert!(progress.stalled());
    }

    #[test]
    fn alternating_calls_that_return_nothing_new_stall() {
        let mut progress = Progress::default();
        let a = call("lookup", json!({"key": "a"}));
        let b = call("lookup", json!({"key": "b"}));
        for _ in 0..2 {
            progress.finished(&a, Outcome::Succeeded, &Output::Text("x".into()));
            progress.finished(&b, Outcome::Succeeded, &Output::Text("y".into()));
        }
        assert_eq!(progress.streak(), 2);
        progress.finished(&a, Outcome::Succeeded, &Output::Text("x".into()));
        assert!(progress.stalled());
    }

    #[test]
    fn a_read_whose_result_changes_keeps_making_progress() {
        let mut progress = Progress::default();
        let status = call("job.status", json!({"id": 7}));
        for state in ["queued", "running", "done"] {
            progress.finished(&status, Outcome::Succeeded, &Output::Text(state.into()));
        }
        assert_eq!(progress.streak(), 0);
    }

    #[test]
    fn a_read_flipping_between_two_results_stops_counting_as_progress() {
        // The model (TurnStateMachine.Finish) keeps every (call, result) it
        // saw: A, B, A, B teaches nothing after the first A and B.
        let mut progress = Progress::default();
        let status = call("job.status", json!({"id": 7}));
        for state in ["a", "b", "a", "b"] {
            progress.finished(&status, Outcome::Succeeded, &Output::Text(state.into()));
        }
        assert_eq!(progress.streak(), 2);
        progress.finished(&status, Outcome::Succeeded, &Output::Text("a".into()));
        assert!(progress.stalled());
    }

    fn script(id: &str) -> ProposedCall {
        ProposedCall::new(
            CallId::new(id),
            ToolName::new(agent_codemode::TOOL_NAME),
            json!({"code": "const c = store.get('cursor'); const page = await tools.read({cursor: c}); store.set('cursor', page.next); text('saved')"}),
            PrincipalId::new("alice"),
        )
    }

    #[test]
    fn a_paginating_script_with_the_same_acknowledgment_keeps_making_progress() {
        let mut progress = Progress::default();
        for page in 0..8 {
            let wrapper = script(&format!("t1-{page}-0"));
            let read = ProposedCall::new(
                CallId::new(format!("t1-{page}-0:codemode:0")),
                ToolName::new("read"),
                json!({"cursor": page}),
                PrincipalId::new("alice"),
            );
            progress.script_call_finished(
                &wrapper.id,
                &read,
                Outcome::Succeeded,
                &Output::Text(format!("page {page}")),
            );
            progress.finished(&wrapper, Outcome::Succeeded, &Output::Text("saved".into()));
            assert_eq!(progress.streak(), 0, "page {page} was read");
        }
    }

    #[test]
    fn a_script_repeating_the_same_reads_does_not_make_progress() {
        let mut progress = Progress::default();
        let read = |page: u32| {
            ProposedCall::new(
                CallId::new(format!("t1-{page}-0:codemode:0")),
                ToolName::new("read"),
                json!({"cursor": 0}),
                PrincipalId::new("alice"),
            )
        };
        for page in 0..=NO_PROGRESS_LIMIT {
            let wrapper = script(&format!("t1-{page}-0"));
            progress.script_call_finished(
                &wrapper.id,
                &read(page),
                Outcome::Succeeded,
                &Output::Text("page 0".into()),
            );
            progress.finished(&wrapper, Outcome::Succeeded, &Output::Text("saved".into()));
        }
        assert!(progress.stalled(), "{}", progress.streak());
    }

    #[test]
    fn new_input_resets_the_count() {
        let mut progress = Progress::default();
        let post = call("slack.post", json!({"text": "hi"}));
        progress.finished(&post, Outcome::Succeeded, &Output::Text("ok".into()));
        for _ in 0..NO_PROGRESS_LIMIT {
            progress.finished(&post, Outcome::Succeeded, &Output::Text("ok".into()));
        }
        assert!(progress.stalled());
        progress.new_input();
        assert!(!progress.stalled());
        progress.finished(&post, Outcome::Succeeded, &Output::Text("ok".into()));
        assert_eq!(progress.streak(), 1, "the identity is still known");
        progress.new_turn();
        progress.finished(&post, Outcome::Succeeded, &Output::Text("ok".into()));
        assert_eq!(progress.streak(), 0, "a new turn starts from nothing");
    }
}
