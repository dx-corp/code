//! The sandbox proposes calls; the existing Dex ports retain all authority.
//! The wrapper itself uses the mutation ledger, so a resumed script never
//! replays effects, including when a crash loses its final projected output.

use futures_util::{StreamExt, stream::FuturesUnordered};
use serde_json::Value;
use std::{future::Future, pin::Pin, sync::mpsc::Sender};

struct PendingCompletion {
    index: usize,
    call: ProposedCall,
    result: Result<ToolResult, Fenced>,
    reply: Sender<agent_codemode::Reply>,
    reservation: (u64, u64),
    classifier: bool,
}
type PendingCalls<'a> =
    FuturesUnordered<Pin<Box<dyn Future<Output = PendingCompletion> + Send + 'a>>>;

use super::*;
use crate::{Output, ThreadId};

/// The whole script reference: every helper, scratch state, models, images
/// and schema paging. Dex declares `run_summary` on every step and keeps
/// this behind a describe lookup of the tool by name, as `dex.read` does.
pub const RUN_REFERENCE: &str = agent_codemode::DESCRIPTION;

/// What Dex tells the model about the script tool on every step. The shared
/// description spends most of its words on catalog inspection, and a model
/// reads that as what the tool is for (production 2026-11-18, turn
/// operating_turn_b8642fdf: 39 scripts that inspected the catalog and called
/// nothing). This one says what a script is for, when not to write one, and
/// where the rest is. `searcher` is the tool the model finds tools with.
pub(super) fn run_summary(searcher: &str) -> String {
    let searcher = model_tool_name(searcher);
    format!(
        "Run several tool calls you already know in one script: `await Promise.allSettled([tools.a(args), tools.b(args)])`, then `return` only the fields you need. Use it only when you can name at least two calls and their arguments now. Not for finding tools or deciding what to do: use {searcher} for that. A script that calls no tool does nothing useful, and after two in a row no tools are offered. Limits: 64 calls, 60 seconds, 64 KiB output. Changes inside a script are real and are not undone. For scratch state, models, images and exact schemas, look this tool up by name with {searcher} first."
    )
}

/// The script tool as a describe lookup by name returns it: the declared
/// tool with the whole reference in place of the summary.
pub fn run_reference() -> ToolSpec {
    ToolSpec {
        description: RUN_REFERENCE.into(),
        ..spec(TOOLS_SEARCH)
    }
}

/// What the script that stalls the turn is told after its own output.
/// Ends a succeeded script's output that sanitization grew past Dex's 64 KiB.
const SANITIZED_CUT: &str =
    "\n[Script output shortened to 64 KiB; return only the fields you need for the rest]";

pub const IDLE_SCRIPTS_NOTICE: &str = "This is the second script in a row that called no tool, so no tools are offered now. Answer from what is established; what could not be found or confirmed stays unconfirmed.";

pub(super) fn spec(searcher: &str) -> ToolSpec {
    ToolSpec {
        name: ToolName::new(agent_codemode::TOOL_NAME),
        label: "Composing tools".into(),
        description: run_summary(searcher),
        schema: agent_codemode::schema(),
        // Scripts can contain mutations. Never prefetch or rerun a wrapper.
        read_only: false,
        core: true,
        governance: GovernanceClass::Plain,
        executor: ExecutorKind::InProcess,
    }
}

/// What a script is told about finding tools: on the search wrapper's
/// script declaration, and leading the listing a script's search returns.
/// Found tools join the conversation's tools from the next step, so the
/// script that found them cannot call them.
const SCRIPT_SEARCH_NOTE: &str =
    "Tools this finds are callable from the conversation's next step, not inside this script.";

/// The search wrapper as a script sees it: the note first, since a bare
/// `query` still finds tools and the result names what the next step can
/// call, not what this script can.
fn script_search_declaration(description: &str, schema: Value) -> (String, Value) {
    (format!("{SCRIPT_SEARCH_NOTE}\n\n{description}"), schema)
}

/// What ends work on a script's completed call: the turn's cancellation, the
/// script's own token (the VM exited or the turn was cancelled) and its deadline.
#[derive(Clone, Copy)]
struct Stops<'a> {
    cancel: &'a CancellationToken,
    script: &'a CancellationToken,
    deadline: Instant,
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
    /// Whether `name` is the declared wrapper with a route to `tools.search`.
    fn routes_to_tool_search(&self, name: &ToolName) -> bool {
        self.wrapper(name).is_some_and(|wrapper| {
            wrapper
                .routes
                .iter()
                .any(|route| route.tool.as_str() == TOOLS_SEARCH)
        })
    }

    /// The retained-context limits a direct call passes before it runs
    /// (`grc_context`, `context_pocket`), for the same call made by a script:
    /// one graph read per context, counted across direct and scripted calls,
    /// and case reads within their byte allowance.
    fn script_context_admission(
        &self,
        ctx: &Context,
        call: &ProposedCall,
        graph_read_reserved: &mut bool,
    ) -> Result<(), &'static str> {
        if call.tool.as_str() == crate::GRC_GRAPH_TOOL_NAME {
            let admitted = crate::grc_context::script_admission(ctx, call);
            if *graph_read_reserved {
                return Err(admitted.err().unwrap_or(crate::grc_context::STOP));
            }
            admitted?;
            *graph_read_reserved = true;
        }
        if call.tool.as_str() == crate::CONTEXT_POCKET_TOOL_NAME {
            crate::context_pocket::admission(ctx, call)?;
        }
        Ok(())
    }

    // formal: begin dex_turn_state/TurnStateMachine.NoOp
    /// Why a fresh direct call does not run: the stall guard's refusal, or
    /// "already done" for a duplicate of a change this turn already made.
    /// A script (`run`) is not itself a change: each write it makes passes
    /// this check as its own nested call, and a repeated script runs again.
    pub(super) fn stalled_or_repeated(
        &self,
        ctx: &Context,
        call: &ProposedCall,
    ) -> Option<ToolResult> {
        if let Some(refusal) = ctx.stalled_call_refusal(call) {
            return Some(ToolResult::error(refusal));
        }
        if ctx.policy_blocked(call) {
            return Some(ToolResult::error(crate::context::POLICY_BLOCKED));
        }
        self.repeated_change(ctx, call)
    }

    /// "Already done" for a call the host marks a duplicate when repeated
    /// ([`Tools::repeat_is_duplicate`]) that already succeeded in this turn.
    /// `act` and scripts are never duplicates themselves.
    fn repeated_change(&self, ctx: &Context, call: &ProposedCall) -> Option<ToolResult> {
        (call.tool.as_str() != ACT
            && call.tool.as_str() != agent_codemode::TOOL_NAME
            && self.tools.repeat_is_duplicate(&call.tool)
            && ctx.repeats_succeeded_call(call))
        .then(|| ToolResult::text(crate::context::REPEATED_CHANGE))
    }
    // formal: end dex_turn_state/TurnStateMachine.NoOp

    /// A script's call of a declared wrapper (`tools.read`, `tools.search`),
    /// as the call its route names (`unwrap_tool_call`, exactly as for a
    /// direct call); any other call unchanged. `tools.call` is the VM's own
    /// helper, which dispatches to the admitted `tools.<name>` function, so
    /// a write keeps its own policy and nothing is redirected to `act`. The
    /// arguments are then interpreted as a direct call's are
    /// (`routed_arguments`), with what was interpreted.
    fn resolve_script_call(
        &self,
        ctx: &Context,
        principal: &crate::PrincipalId,
        name: &str,
        args: Value,
    ) -> (ToolName, Value, Vec<String>) {
        let proposed = ToolName::new(name);
        let (tool, args) = if self.wrapper(&proposed).is_none() {
            (proposed.clone(), args)
        } else {
            self.unwrap_tool_call(ctx, proposed.clone(), args)
        };
        let (args, interpreted) = self.routed(ctx, principal, &proposed, &tool, args);
        (tool, args, interpreted)
    }

    pub(super) async fn run_codemode(
        &self,
        ctx: &mut Context,
        parent: &ProposedCall,
        cancel: &CancellationToken,
        run_started: Instant,
    ) -> Result<ToolResult, Fenced> {
        let Some(code) = parent.args.get("code").and_then(Value::as_str) else {
            return Ok(ToolResult::error("invalid call: code must be a string"));
        };
        // Discovery follows normal tools.search exposure: a script may call
        // every tool the model may, the declared ones and the ones a search
        // exposed to this thread (declared tools no longer include found
        // tools; see `TOOLS_CALL`), so `tools.<name>` exists for each. Client
        // and User executors need an ordinary conversational call, not a VM
        // continuation; `tools.call` is the model's wrapper, not a script's.
        // The declared wrappers stay callable by their own names
        // (`tools.read`, `tools.search`): scripts reach for Dex's own tool
        // names (production, 7 days to 2026-11-21: 83 of 110 failed scripts
        // threw "not a function" on `tools.read`, `tools.call` or
        // `tools.search`). Each such call is resolved to the tool its route
        // names before it is proposed (`resolve_script_call`), so the log
        // records that tool. `tools.call` stays the VM's helper.
        let mut callable = self.offered(ctx);
        for route in self
            .tools
            .wrappers_for(ctx)
            .iter()
            .flat_map(|wrapper| &wrapper.routes)
        {
            if callable.iter().all(|entry| entry.name != route.tool)
                && let Some(entry) = self.tools.spec_for(ctx, &route.tool)
            {
                callable.push(entry);
            }
        }
        // So are `act`'s operations: `act` is the model's preview step,
        // and a script's nested call keeps the operation's own policy.
        for entry in self.act_operation_specs() {
            if callable.iter().all(|offered| offered.name != entry.name) {
                callable.push(entry.clone());
            }
        }
        for name in ctx.exposed_tools() {
            if callable.iter().any(|entry| &entry.name == name) {
                continue;
            }
            if let Some(entry) = self.tools.spec_for(ctx, name) {
                callable.push(entry);
            }
        }
        let catalog_tools = callable
            .into_iter()
            .filter(|entry| {
                !matches!(entry.executor, ExecutorKind::Client | ExecutorKind::User)
                    && entry.name.as_str() != agent_codemode::TOOL_NAME
                    && entry.name.as_str() != TOOLS_SEARCH
                    && entry.name.as_str() != TOOLS_CALL
                    && entry.name.as_str() != ACT
            })
            .map(|entry| {
                // The wrapper's bare-`query` route finds tools for the
                // conversation's next step, which a running script cannot
                // call: its script declaration leads with that.
                let (description, schema) = if self.routes_to_tool_search(&entry.name) {
                    script_search_declaration(&entry.description, entry.schema)
                } else {
                    (entry.description, entry.schema)
                };
                agent_codemode::Tool {
                    name: entry.name.to_string(),
                    description,
                    schema,
                    output_schema: self.tools.codemode_output_schema(&entry.name),
                    namespace: entry
                        .name
                        .as_str()
                        .rsplit_once('.')
                        .map(|(namespace, _)| namespace.to_owned()),
                    namespace_instructions: None,
                    model_operation: self.tools.codemode_model_operation(&entry.name),
                    model_binding: self.tools.codemode_model_binding(&entry.name),
                }
            })
            .collect();
        let hidden_invocations = self
            .tools
            .codemode_refusal_invocations(ctx)
            .into_iter()
            .map(|name| name.to_string())
            .collect();
        let catalog =
            agent_codemode::Catalog::new(catalog_tools).with_hidden_invocations(hidden_invocations);
        let deadline = self
            .call_expires_at(run_started)
            .min(Instant::now() + Duration::from_secs(60));
        let mut session = agent_codemode::Session::start_with_store(
            code.to_owned(),
            catalog,
            cancel,
            deadline.saturating_duration_since(Instant::now()),
            ctx.codemode_store(&parent.principal),
            self.tools.codemode_libraries().to_vec(),
        );
        let script_cancel = session.cancellation_token();
        let mut pending = PendingCalls::new();
        let mut reserved = (0u64, 0u64);
        let mut classifiers = 0usize;
        let mut uncertain = false;
        // Reads in one wave start together, before the context has seen any
        // of them start: the script's one graph read is reserved here.
        let mut graph_read_reserved = false;
        loop {
            let event = tokio::select! {
                completed = pending.next(), if !pending.is_empty() => {
                    if let Some(completed) = completed {
                        uncertain |= self.codemode_completed(ctx,completed,&mut reserved,&mut classifiers,Stops{cancel,script:&script_cancel,deadline}).await?;
                    }
                    continue;
                }
                event = session.next() => match event {Some(event)=>event,None=>break},
            };
            match event {
                agent_codemode::Event::Done(report) => {
                    // VM completion cancels losing reads. Accepted inference
                    // and serial effects still settle through their owners.
                    while let Some(completed) = pending.next().await {
                        uncertain |= self
                            .codemode_completed(
                                ctx,
                                completed,
                                &mut reserved,
                                &mut classifiers,
                                Stops {
                                    cancel,
                                    script: &script_cancel,
                                    deadline,
                                },
                            )
                            .await?;
                    }
                    if !report.libraries_used.is_empty() {
                        self.emit(
                            ctx,
                            vec![Event::CodeModeCallsProposed {
                                parent: parent.id.clone(),
                                calls: Vec::new(),
                                libraries_used: report.libraries_used.clone(),
                            }],
                        )
                        .await?;
                    }
                    // The model reads this back: names it must send again stay
                    // as they are (production 2026-12-15: reads named by their
                    // customer label failed read_unknown in every script).
                    let mut filter = self.sanitizer.tool_output_filter();
                    let mut content = filter.push(&report.content());
                    content.push_str(&filter.finish());
                    let outcome = if uncertain {
                        Outcome::Unknown
                    } else if report.error.is_some() {
                        Outcome::Failed
                    } else {
                        Outcome::Succeeded
                    };
                    // The shared VM says a discovery helper found nothing in
                    // the admitted catalog; only this host knows what widens
                    // it. Without the name a model searches the same catalog
                    // again (production 2026-11-18, turn
                    // operating_turn_b8642fdf: 39 scripts, no tool called).
                    if outcome == Outcome::Succeeded && !report.discovery_misses.is_empty() {
                        let widen = format!(
                            "\nTo find tools beyond the admitted ones, call {} directly, not from a script. A later script can call what it finds.",
                            model_tool_name(self.searcher())
                        );
                        if content.len() + widen.len() <= 64 * 1024 {
                            content.push_str(&widen);
                        }
                    }
                    // The script that stalls the turn keeps what it selected
                    // and is told why the next call offers no tools.
                    if outcome == Outcome::Succeeded
                        && report.calls.is_empty()
                        && ctx.next_idle_script_stalls()
                        && content.len() + 1 + IDLE_SCRIPTS_NOTICE.len() <= 64 * 1024
                    {
                        content.push('\n');
                        content.push_str(IDLE_SCRIPTS_NOTICE);
                    }
                    if outcome == Outcome::Unknown {
                        content = format!(
                            "Outcome unknown: a nested tool may have taken effect; completed effects are not undone. Reconcile it before retrying.\n{content}"
                        );
                    }
                    let images: Vec<_> = report
                        .blocks
                        .iter()
                        .filter(|block| matches!(block, crate::OutputBlock::Image { .. }))
                        .cloned()
                        .collect();
                    if outcome == Outcome::Succeeded && content.len() > 64 * 1024 {
                        // Sanitization can grow output the VM already bounded.
                        // The nested calls succeeded, so keep the head of the
                        // result with an explicit cut rather than fail the run.
                        let mut end = 64 * 1024 - SANITIZED_CUT.len();
                        while !content.is_char_boundary(end) {
                            end -= 1;
                        }
                        content.truncate(end);
                        content.push_str(SANITIZED_CUT);
                    } else if content.len() > 64 * 1024 {
                        // Host-added unknown evidence takes priority over a
                        // large partial projection; shortening remains explicit.
                        const NOTE: &str = "\n[Earlier partial script output shortened to preserve outcome evidence]\n";
                        let mut head = if uncertain { 200 } else { 0 };
                        while !content.is_char_boundary(head) {
                            head -= 1;
                        }
                        let mut tail = content.len() - (64 * 1024 - head - NOTE.len());
                        while !content.is_char_boundary(tail) {
                            tail += 1;
                        }
                        // Keep the unknown-outcome prefix and the VM's final
                        // error/effect diagnostics, shortening intervening data.
                        content = format!("{}{NOTE}{}", &content[..head], &content[tail..]);
                    }
                    let mut blocks = vec![crate::OutputBlock::Text {
                        text: content.clone(),
                    }];
                    blocks.extend(images);
                    if let Err(reason) = crate::validate_codemode_blocks(&blocks) {
                        return Ok(if uncertain {
                            ToolResult::unknown(reason)
                        } else {
                            ToolResult::error(reason)
                        });
                    }
                    let output = if blocks.len() == 1 {
                        Output::Text(content)
                    } else {
                        Output::Blocks(blocks)
                    };
                    if outcome == Outcome::Succeeded && !report.store_writes.is_empty() {
                        let mut writes = report.store_writes;
                        if let Err(reason) = sanitize_writes(
                            &mut writes,
                            &ctx.codemode_store(&parent.principal),
                            &self.sanitizer,
                        ) {
                            return Ok(ToolResult::error(reason));
                        }
                        if let Err(reason) = ctx.validate_codemode_store(&parent.principal, &writes)
                        {
                            return Ok(ToolResult::error(reason));
                        }
                        self.emit(
                            ctx,
                            vec![Event::CodeModeStorePrepared {
                                parent: parent.id.clone(),
                                principal: parent.principal.clone(),
                                writes,
                            }],
                        )
                        .await?;
                    }
                    return Ok(ToolResult {
                        outcome,
                        output,
                        receipt: None,
                    });
                }
                agent_codemode::Event::Calls { calls, reply } => {
                    let proposals: Vec<_> = calls
                        .iter()
                        .map(|request| {
                            let (tool, args, interpreted) = self.resolve_script_call(
                                ctx,
                                &parent.principal,
                                &request.name,
                                request.args.clone(),
                            );
                            ProposedCall::new(
                                CallId::new(format!(
                                    "{}:codemode:{}",
                                    parent.id.as_str(),
                                    request.index
                                )),
                                tool,
                                args,
                                parent.principal.clone(),
                            )
                            .interpreted(interpreted)
                        })
                        .collect();
                    self.emit(
                        ctx,
                        vec![Event::CodeModeCallsProposed {
                            parent: parent.id.clone(),
                            calls: proposals.clone(),
                            libraries_used: Vec::new(),
                        }],
                    )
                    .await?;

                    for (request, call) in calls.iter().zip(&proposals) {
                        if self.tools.is_system_turn_page_read(ctx, call) {
                            let result = match tokio::time::timeout_at(
                                deadline,
                                self.tools.run(ctx.thread(), call, cancel),
                            )
                            .await
                            {
                                Ok(result) => result,
                                Err(_) => ToolResult::error("not run: tool call deadline expired"),
                            };
                            self.finish(ctx, call, result.clone()).await?;
                            let _ = reply.send(vec![(
                                request.index,
                                self.codemode_response(ctx, call, result, cancel, deadline)
                                    .await,
                            )]);
                            continue;
                        }
                        let Some(entry) = self.offered_spec(ctx, &call.tool).filter(|entry| {
                            self.wrapper(&entry.name).is_none()
                                && entry.name.as_str() != agent_codemode::TOOL_NAME
                                && entry.name.as_str() != TOOLS_SEARCH
                                && entry.name.as_str() != ACT
                                && !matches!(
                                    entry.executor,
                                    ExecutorKind::Client | ExecutorKind::User
                                )
                        }) else {
                            // A script's bare-query search runs the same
                            // find a direct call does: its matches are
                            // exposed to the conversation's next step and
                            // the listing is this call's result.
                            if call.tool.as_str() == TOOLS_SEARCH {
                                let result = self
                                    .search_call(ctx, call, Some(SCRIPT_SEARCH_NOTE))
                                    .await?;
                                let _ = reply.send(vec![(
                                    request.index,
                                    self.codemode_response(ctx, call, result, cancel, deadline)
                                        .await,
                                )]);
                                continue;
                            }
                            let result = ToolResult::error(
                                "unavailable in codemode; call conversational tools directly",
                            );
                            self.finish(ctx, call, result.clone()).await?;
                            let _ = reply.send(vec![(
                                request.index,
                                self.codemode_response(ctx, call, result, cancel, deadline)
                                    .await,
                            )]);
                            continue;
                        };
                        // Reads before an effect complete first. This also lets
                        // owner policy consult evidence from the previous wave.
                        let operation = self.tools.codemode_model_operation(&call.tool);
                        let model_operation = operation.is_some();
                        let classifier = operation == Some(crate::ModelOperation::Classify);
                        if !entry.read_only || (model_operation && !classifier) {
                            while let Some(completed) = pending.next().await {
                                uncertain |= self
                                    .codemode_completed(
                                        ctx,
                                        completed,
                                        &mut reserved,
                                        &mut classifiers,
                                        Stops {
                                            cancel,
                                            script: &script_cancel,
                                            deadline,
                                        },
                                    )
                                    .await?;
                            }
                        }
                        // The owner caps inference at four; reserve all calls
                        // before polling this wave, and settle capacity before
                        // admitting a later group.
                        if classifier {
                            while classifiers >= 4 {
                                let Some(completed) = pending.next().await else {
                                    break;
                                };
                                uncertain |= self
                                    .codemode_completed(
                                        ctx,
                                        completed,
                                        &mut reserved,
                                        &mut classifiers,
                                        Stops {
                                            cancel,
                                            script: &script_cancel,
                                            deadline,
                                        },
                                    )
                                    .await?;
                            }
                        }
                        let refusal = if script_cancel.is_cancelled() || Instant::now() >= deadline
                        {
                            Some(ToolResult::error(NOT_RUN_INTERRUPTED))
                        } else if let Some(reason) =
                            self.codemode_reserved_budget_refusal(ctx, call, run_started, reserved)
                        {
                            Some(ToolResult::error(reason))
                        } else if ctx.model_usage_unresolved()
                            && (!entry.read_only || model_operation)
                        {
                            Some(ToolResult::error(
                                "not executed: admitted model usage is unresolved; reconcile it before further spend or effects",
                            ))
                        } else if let Err(reason) = validate_args(&entry, &call.args) {
                            // The same teaching refusal a direct call gets:
                            // the nearest fields and a valid call built from
                            // the tool's schema (production 2026-12-10: a
                            // script's bare schema error left the model guessing).
                            let reason = arguments_refusal(&entry, &call.args)
                                .map_or(reason.clone(), |refusal| format!("{reason}. {refusal}"));
                            Some(ToolResult::error(reason))
                        } else if let Err(reason) =
                            self.script_context_admission(ctx, call, &mut graph_read_reserved)
                        {
                            Some(ToolResult::error(reason))
                        } else if let Some(refusal) = ctx.stalled_call_refusal(call) {
                            Some(ToolResult::error(refusal))
                        } else if ctx.policy_blocked(call) {
                            Some(ToolResult::error(crate::context::POLICY_BLOCKED))
                        } else if let Some(done) = self.repeated_change(ctx, call) {
                            Some(done)
                        } else if (!entry.read_only || model_operation)
                            && ctx.has_uncertain_call(call)
                        {
                            Some(ToolResult::error(UNCERTAIN_REPEAT))
                        } else {
                            None
                        };
                        if let Some(result) = refusal {
                            self.finish(ctx, call, result.clone()).await?;
                            let _ = reply.send(vec![(
                                request.index,
                                self.codemode_response(ctx, call, result, cancel, deadline)
                                    .await,
                            )]);
                            continue;
                        }
                        let verdict = tokio::select! {
                            biased;
                            () = script_cancel.cancelled() => Verdict::Deny(NOT_RUN_INTERRUPTED.into()),
                            () = tokio::time::sleep_until(deadline) => Verdict::Deny(NOT_RUN_WALL.into()),
                            verdict = self.tools.policy(ctx, call) => verdict,
                        };
                        let refused = match verdict {
                            Verdict::Deny(reason) => {
                                Some(ToolResult::error(format!("denied: {reason}")))
                            }
                            // A script does not wait out a retry; the call is
                            // blocked for the turn as a direct call would be.
                            Verdict::Unavailable { .. } => {
                                Some(ToolResult::error(crate::context::POLICY_BLOCKED))
                            }
                            // Confirmation has to bind an ordinary proposal and
                            // answer. A script cannot manufacture that transition.
                            Verdict::AskOnCall { .. } | Verdict::NeedsConfirmation { .. } => {
                                Some(ToolResult::error(
                                    "needs confirmation: call this tool directly in conversation",
                                ))
                            }
                            Verdict::NeedsApproval { approval, summary } => {
                                self.auto_approve(ctx, call, approval, summary).await?;
                                None
                            }
                            Verdict::Confirmed { approval, summary } => {
                                self.record_grant(
                                    ctx,
                                    call,
                                    approval,
                                    summary,
                                    call.principal.clone(),
                                )
                                .await?;
                                None
                            }
                            Verdict::Allow => None,
                        };
                        if let Some(result) = refused {
                            self.finish(ctx, call, result.clone()).await?;
                            let _ = reply.send(vec![(
                                request.index,
                                self.codemode_response(ctx, call, result, cancel, deadline)
                                    .await,
                            )]);
                        } else if entry.read_only && (!model_operation || classifier) {
                            let reservation = if classifier {
                                (
                                    self.tools.model_cost_bound_for(call).unwrap_or(0),
                                    self.tools.model_token_bound_for(call).unwrap_or(0),
                                )
                            } else {
                                (0, 0)
                            };
                            if classifier {
                                match self.effects.claim(call).await? {
                                    Claim::Existing(result) => {
                                        let result = self.settle_claim(&call.id, result).await?;
                                        self.finish(ctx, call, result.clone()).await?;
                                        uncertain |= result.outcome == Outcome::Unknown;
                                        let response = self
                                            .codemode_response(ctx, call, result, cancel, deadline)
                                            .await;
                                        let _ = reply.send(vec![(request.index, response)]);
                                        continue;
                                    }
                                    Claim::Granted => {}
                                }
                            }
                            self.emit(ctx, vec![started(call, &entry)]).await?;
                            classifiers += usize::from(classifier);
                            reserved.0 = reserved.0.saturating_add(reservation.0);
                            reserved.1 = reserved.1.saturating_add(reservation.1);
                            let thread = ctx.thread().clone();
                            let call = call.clone();
                            let index = request.index;
                            let reply = reply.clone();
                            let read_cancel = script_cancel.clone();
                            pending.push(Box::pin(async move {
                                let result=if classifier {
                                    // Already-admitted spend is reconciled even
                                    // if a different promise finishes the VM.
                                    let result=self.run_classifier_owned(&thread,&call,&read_cancel,deadline).await;
                                    self.effects.record(&call.id,&result).await.map(|()| result)
                                } else {
                                    Ok(tokio::select! {
                                        biased;
                                        ()=read_cancel.cancelled()=>ToolResult::error(READ_INTERRUPTED),
                                        ()=tokio::time::sleep_until(deadline)=>ToolResult::error(DEADLINE_READ),
                                        result=self.tools.run(&thread,&call,&read_cancel)=>result,
                                    })
                                };
                                PendingCompletion {index,call,result,reply,reservation,classifier}
                            }));
                        } else {
                            let result = if script_cancel.is_cancelled() {
                                let result = ToolResult::error(NOT_RUN_INTERRUPTED);
                                self.finish(ctx, call, result.clone()).await?;
                                result
                            } else {
                                self.codemode_mutation(
                                    ctx,
                                    call,
                                    &entry,
                                    cancel,
                                    &script_cancel,
                                    deadline,
                                )
                                .await?
                            };
                            uncertain |= result.outcome == Outcome::Unknown;
                            let response = self
                                .codemode_response(ctx, call, result, cancel, deadline)
                                .await;
                            let _ = reply.send(vec![(request.index, response)]);
                        }
                    }
                }
            }
        }
        Ok(ToolResult::unknown(
            "script ended before its final result was recorded",
        ))
    }

    pub(super) fn codemode_budget_refusal(
        &self,
        ctx: &Context,
        call: &ProposedCall,
        started: Instant,
    ) -> Option<String> {
        self.codemode_reserved_budget_refusal(ctx, call, started, (0, 0))
    }

    fn codemode_reserved_budget_refusal(
        &self,
        ctx: &Context,
        call: &ProposedCall,
        started: Instant,
        reserved: (u64, u64),
    ) -> Option<String> {
        if let Some(axis) = self.exhausted_budget(ctx, started.elapsed()) {
            return Some(format!("not executed: {}", self.budget_message(ctx, axis)));
        }
        if self.tools.codemode_model_operation(&call.tool).is_some() {
            if self.turn_budget(ctx).max_cost_micros != u64::MAX
                && self.tools.model_cost_bound_for(call).is_none_or(|bound| {
                    bound
                        > self
                            .turn_budget(ctx)
                            .max_cost_micros
                            .saturating_sub(ctx.usage().budgeted_cost_micros())
                            .saturating_sub(reserved.0)
                })
            {
                return Some("not executed: this model operation has no owner reservation within the remaining turn cost budget".into());
            }
            if self.budget.max_tokens != u64::MAX
                && self.tools.model_token_bound_for(call).is_none_or(|bound| {
                    bound
                        > self
                            .budget
                            .max_tokens
                            .saturating_sub(ctx.usage().tokens())
                            .saturating_sub(reserved.1)
                })
            {
                return Some("not executed: this model operation has no owner reservation within the remaining turn token budget".into());
            }
        }
        None
    }

    async fn codemode_response(
        &self,
        ctx: &Context,
        call: &ProposedCall,
        result: ToolResult,
        cancel: &CancellationToken,
        deadline: Instant,
    ) -> Result<Value, String> {
        if result.outcome != Outcome::Succeeded {
            return response(result);
        }
        let max_bytes = self.tools.codemode_result_byte_limit(&call.tool);
        let resolved = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(READ_INTERRUPTED.into()),
            () = tokio::time::sleep_until(deadline) => return Err(DEADLINE_READ.into()),
            result = self.tools.resolve_codemode_result(ctx, call, &result, max_bytes) => result?,
        };
        response(resolved)
    }

    async fn codemode_completed(
        &self,
        ctx: &mut Context,
        completed: PendingCompletion,
        reserved: &mut (u64, u64),
        classifiers: &mut usize,
        stops: Stops<'_>,
    ) -> Result<bool, Fenced> {
        let Stops {
            cancel,
            script,
            deadline,
        } = stops;
        // A repeated read's unchanged content keeps its earlier reference,
        // recorded and handed to the script alike. The comparison reads
        // storage, so it stops at the script's deadline or when the script's
        // own token is cancelled (the VM exited, or the turn was cancelled);
        // the fresh result is then recorded as it came back.
        let fresh = completed.result?;
        let compared = tokio::select! {
            biased;
            () = script.cancelled() => None,
            () = tokio::time::sleep_until(deadline) => None,
            same = self.same_stored_result(ctx, &completed.call, fresh.clone()) => Some(same),
        };
        let result = compared.unwrap_or(fresh);
        *classifiers = classifiers.saturating_sub(usize::from(completed.classifier));
        let before_cost = ctx.usage().cost_micros;
        let before_tokens = ctx.usage().tokens();
        let mut uncertain = result.outcome == Outcome::Unknown;
        self.finish(ctx, &completed.call, result.clone()).await?;
        if completed.classifier
            && ((completed.reservation.0 > 0
                && ctx.usage().cost_micros.saturating_sub(before_cost) > completed.reservation.0)
                || (completed.reservation.1 > 0
                    && ctx.usage().tokens().saturating_sub(before_tokens)
                        > completed.reservation.1))
        {
            // Retain exact owner usage, but the reservation can no longer
            // authorize further spend. This is reconciled like unknown usage.
            self.emit(ctx,vec![Event::ModelUsageUnresolved {call:completed.call.id.clone(),reason:"classifier owner usage exceeded its admitted reservation; reconcile before further spend".into()}]).await?;
            uncertain = true;
        }
        reserved.0 = reserved.0.saturating_sub(completed.reservation.0);
        reserved.1 = reserved.1.saturating_sub(completed.reservation.1);
        let response = self
            .codemode_response(ctx, &completed.call, result, cancel, deadline)
            .await;
        let _ = completed.reply.send(vec![(completed.index, response)]);
        Ok(uncertain)
    }

    pub(super) async fn run_classifier_owned(
        &self,
        thread: &ThreadId,
        call: &ProposedCall,
        cancel: &CancellationToken,
        deadline: Instant,
    ) -> ToolResult {
        let owned_cancel = cancel.child_token();
        let run = self.tools.run(thread, call, &owned_cancel);
        tokio::pin!(run);
        tokio::select! {
            result=&mut run=>result,
            ()=async {tokio::select! {() = cancel.cancelled() => {}, () = tokio::time::sleep_until(deadline) => {}}}=> {
                owned_cancel.cancel();
                // The production owner caps its transport at 30 seconds. A generic
                // port that violates that contract still cannot hold the turn.
                tokio::time::timeout(Duration::from_secs(30),run).await.unwrap_or_else(|_|ToolResult::unknown("classifier owner did not settle within its cancellation grace; accepted usage and receipts remain unresolved"))
            }
        }
    }

    async fn codemode_mutation(
        &self,
        ctx: &mut Context,
        call: &ProposedCall,
        entry: &ToolSpec,
        cancel: &CancellationToken,
        script_cancel: &CancellationToken,
        deadline: Instant,
    ) -> Result<ToolResult, Fenced> {
        let result = match self.effects.claim(call).await? {
            Claim::Existing(result) => self.settle_claim(&call.id, result).await?,
            Claim::Granted => {
                let result = if script_cancel.is_cancelled()
                    || cancel.is_cancelled()
                    || Instant::now() >= deadline
                {
                    ToolResult::error(NOT_RUN_INTERRUPTED)
                } else {
                    self.emit(ctx, vec![started(call, entry)]).await?;
                    // Interrupt reaches the executor; a mutation settles even
                    // if the VM has stopped, preserving its claim and receipt.
                    match tokio::time::timeout_at(
                        deadline,
                        self.tools.run(ctx.thread(), call, cancel),
                    )
                    .await
                    {
                        Ok(result) => result,
                        Err(_) => ToolResult::unknown(DEADLINE_MUTATION),
                    }
                };
                self.effects.record(&call.id, &result).await?;
                result
            }
        };
        self.finish(ctx, call, result.clone()).await?;
        Ok(result)
    }
}

fn response(result: ToolResult) -> Result<Value, String> {
    let value = match result.output {
        Output::Text(text) => serde_json::from_str(&text).unwrap_or(Value::String(text)),
        Output::Ref(reference) => serde_json::json!({"output_ref": reference.as_str()}),
        Output::Blocks(blocks) => {
            serde_json::to_value(blocks).map_err(|error| error.to_string())?
        }
    };
    if result.outcome == Outcome::Succeeded {
        Ok(value)
    } else {
        Err(value.to_string())
    }
}

fn sanitize_text<S: Sanitizer>(text: &str, sanitizer: &S) -> String {
    let mut filter = sanitizer.tool_output_filter();
    let mut safe = filter.push(text);
    safe.push_str(&filter.finish());
    safe
}

fn sanitize_writes<S: Sanitizer>(
    writes: &mut agent_codemode::StoreWrites,
    current: &agent_codemode::Store,
    sanitizer: &S,
) -> Result<(), String> {
    // Unchanged keys survive the delta: a renamed key must not silently
    // overwrite one of them even when no other new key collides.
    let mut seen: std::collections::HashSet<_> = current
        .keys()
        .filter(|key| !writes.set.contains_key(*key) && !writes.delete.contains(*key))
        .cloned()
        .collect();
    let mut safe = std::collections::BTreeMap::new();
    for (key, mut value) in std::mem::take(&mut writes.set) {
        let key = sanitize_text(&key, sanitizer);
        if !seen.insert(key.clone()) {
            return Err("Script state keys collide after sanitization".into());
        }
        sanitize_value(&mut value, sanitizer)?;
        safe.insert(key, value);
    }
    let mut deleted = Vec::new();
    for key in &writes.delete {
        let key = sanitize_text(key, sanitizer);
        if !seen.insert(key.clone()) {
            return Err("Script state keys collide after sanitization".into());
        }
        deleted.push(key);
    }
    writes.set = safe;
    writes.delete = deleted;
    Ok(())
}

fn sanitize_value<S: Sanitizer>(value: &mut Value, sanitizer: &S) -> Result<(), String> {
    match value {
        Value::String(text) => *text = sanitize_text(text, sanitizer),
        Value::Array(values) => {
            for value in values {
                sanitize_value(value, sanitizer)?;
            }
        }
        Value::Object(values) => {
            let mut safe = serde_json::Map::new();
            for (key, mut value) in std::mem::take(values) {
                sanitize_value(&mut value, sanitizer)?;
                if safe.insert(sanitize_text(&key, sanitizer), value).is_some() {
                    return Err("Script state keys collide after sanitization".into());
                }
            }
            *values = safe;
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod claim_completion_tests;
