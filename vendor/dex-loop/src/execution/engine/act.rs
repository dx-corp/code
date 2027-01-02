//! `act`: the one way the model changes something, in two calls. A preview
//! names the operation and its arguments, runs nothing, and returns the plan
//! with a `plan_digest`. A submit repeats the operation and arguments with
//! that digest, after a preview of them in the same thread, or carries no
//! digest and runs the operation as a direct call does; it is unwrapped
//! into the operation itself when proposed, as
//! a `tools.call` is, so policy, the operation's own governance class,
//! receipts and surfaces see the operation and never `act`.
//!
//! A host opts in with [`Tools::act`]. The preview is optional: a change
//! also runs directly, as its own declared tool or through `tools.call`,
//! under the same policy and receipts. `tools.call` reaches a
//! change a search found, a declared wrapper routes to, or one of the host's
//! [`Tools::act_operations`] (`Engine::reachable`). Those operations need
//! neither a search nor a preview: `act`'s description names them, and they
//! are not declared on their own.

use super::*;
use crate::{ActOperation, Outcome, Output};

/// The engine-owned change tool. Declared when the host opts in.
pub const ACT: &str = "act";

const PREVIEW: &str = "preview";
const SUBMIT: &str = "submit";

/// The digest a submit must carry: the operation and its exact arguments.
pub fn plan_digest(op: &ToolName, args: &serde_json::Value) -> String {
    crate::args_digest(&serde_json::json!({"op": op.as_str(), "args": args}))
}

/// `act`'s description: how to use it, then the operations it reaches
/// without a search. The outer args schema is generic, so include each
/// registered operation's schema here for the model's first proposal.
fn description(operations: &[ActOperation], catalog: &[ToolSpec]) -> String {
    let mut description = String::from(
        "Preview a change before making it, when showing the plan first helps; optional, since \
         a change can also run directly as its own tool or through call. Works for one \
         operation: one listed here, or one that search found. \
         First call with phase \"preview\", op (the operation's name) and args (its input): \
         nothing runs, and the result shows what will run, the checks it gets on submit, \
         and a plan_digest. Then call with phase \"submit\", the same op and args unchanged, \
         and that plan_digest. A submit without a plan_digest runs the operation as given, \
         with no preview. The change runs as that operation, with its own authorization, \
         review and receipt; nobody is asked to approve it. A submit carrying a plan_digest \
         runs only the plan previewed with it, so changed arguments need a new preview. A preview whose args do \
         not fit returns the operation's description and input schema; preview again with \
         args that fit. Reads do not go through act: a question that only reads (a list, a \
         count, an earlier result's rows) never needs act or a computer, and the rest of a \
         long earlier result is read by its ref. The one exception is counting or filtering an \
         earlier result too long to read, on the computer.",
    );
    if !operations.is_empty() {
        description.push_str("\n\nOperations, with no search first:");
        for operation in operations {
            description.push_str(&format!(
                "\n- {}: {}",
                model_tool_name(operation.tool.as_str()),
                operation.summary
            ));
            if let Some(target) = catalog.iter().find(|target| target.name == operation.tool) {
                description.push_str("\n  Input schema: ");
                description.push_str(&target.schema.to_string());
            }
        }
    }
    description
}

fn spec(operations: &[ActOperation], catalog: &[ToolSpec]) -> ToolSpec {
    ToolSpec {
        name: ToolName::new(ACT),
        // Shown only for a preview, which runs nothing: a submit is unwrapped
        // into its operation and shows that operation's own label. Production
        // 2026-12-13: a read-only question showed "Proposing a change".
        label: "Checking a plan".into(),
        description: description(operations, catalog),
        schema: serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["op", "args", "phase"],
            "properties": {
                "op": {"type": "string", "minLength": 1, "description": "The operation's name"},
                "args": {"type": "object", "description": "The operation's input, matching its schema"},
                "phase": {"type": "string", "enum": [PREVIEW, SUBMIT]},
                "plan_digest": {"type": "string", "description": "From the preview; binds the submit to that plan. Leave it out to submit without a preview"}
            }
        }),
        // The `act` call itself never changes anything: a preview only
        // reads specs, and a submit runs as the operation it names.
        read_only: true,
        core: true,
        governance: GovernanceClass::Plain,
        executor: ExecutorKind::InProcess,
    }
}

/// Whether this thread's history holds a successful `act` result containing
/// `needle`.
fn act_history_has(ctx: &Context, needle: &str) -> bool {
    ctx.history().iter().any(|entry| {
        matches!(
            &entry.message,
            crate::Message::Tool {
                name,
                outcome: Outcome::Succeeded,
                output: Output::Text(text),
                ..
            } if name.as_str() == ACT && text.contains(needle)
        )
    })
}

/// Whether this thread's history holds a successful preview of `digest`.
/// A digest is deterministic, so the preview, not the digest alone, is what
/// lets a submit run; a compaction that drops the preview asks for another.
fn previewed(ctx: &Context, digest: &str) -> bool {
    act_history_has(ctx, &format!("\"plan_digest\":\"{digest}\""))
}

/// `args` with a `plan_digest` the model put inside the operation's `args`
/// moved out to where `act` reads it, unless the operation itself takes one.
/// Production, 7 days to 2026-12-10: no `act` submit ran, and 13 of the 25
/// carried the preview's own digest inside `args`, which the operation's
/// schema then refused.
fn lifted_digest(args: &serde_json::Value, target: &ToolSpec) -> Option<serde_json::Value> {
    if target.schema.pointer("/properties/plan_digest").is_some() {
        return None;
    }
    let inner = args.get("args")?.get("plan_digest")?.clone();
    let mut lifted = args.clone();
    lifted["args"].as_object_mut()?.remove("plan_digest");
    if lifted.get("plan_digest").is_none() {
        lifted["plan_digest"] = inner;
    }
    Some(lifted)
}

fn governance_note(class: GovernanceClass) -> &'static str {
    match class {
        GovernanceClass::Plain => "runs on submit",
        GovernanceClass::Guardrails => "runs on submit after its guardrail checks",
        GovernanceClass::Guardian => "runs on submit after an independent review",
    }
}

/// Logs an `act` call whose arguments its own schema or its operation's
/// schema refused, as every other rejected call is logged, with the rules
/// that were broken. Production 2026-11-18: each failed `act` call seen
/// after the failure reason was logged was a first preview of `dex.make` or
/// `dex.compute` refused by the operation's schema, and nothing said which
/// rule.
fn rejected(spec: &ToolSpec, args: &serde_json::Value) {
    tracing::info!(
        event = "dex_tool_arguments_rejected",
        tool = %spec.name,
        act = true,
        rules = %broken_rules(spec, args),
        "tool call arguments rejected by the tool's schema"
    );
}

/// The model-facing refusal for invalid `act` arguments. Keep the correction
/// and the schema the validator used in the same response.
pub fn act_argument_refusal(spec: &ToolSpec, args: &serde_json::Value, reason: &str) -> String {
    let correction = change_arguments_refusal(spec, args)
        .map(|suggestion| format!("{reason}; {suggestion}"))
        .unwrap_or_else(|| reason.to_owned());
    format!(
        "{correction}; {}: {} Input schema: {}",
        model_tool_name(spec.name.as_str()),
        spec.description,
        spec.schema
    )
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
    /// `act`'s spec when the host declares it.
    pub(super) fn act_spec(&self) -> Option<ToolSpec> {
        self.tools
            .act()
            .then(|| spec(self.tools.act_operations(), self.tools.catalog()))
    }

    /// Whether `act` reaches `name` without a search.
    pub(super) fn act_operation(&self, name: &ToolName) -> bool {
        self.tools.act()
            && self
                .tools
                .act_operations()
                .iter()
                .any(|operation| &operation.tool == name)
    }

    /// The act operations in this turn's catalog, for a script to call by
    /// their own names as it calls a wrapper's routed tools.
    pub(super) fn act_operation_specs(&self) -> impl Iterator<Item = &ToolSpec> {
        self.tools
            .act_operations()
            .iter()
            .filter(|_| self.tools.act())
            .filter_map(|operation| self.tools.spec(&operation.tool))
    }

    /// The catalog change `op` names, by registry or model name.
    fn act_target(&self, op: &str) -> Option<&ToolSpec> {
        self.tools
            .catalog()
            .iter()
            .find(|spec| spec.name.as_str() == op || model_tool_name(spec.name.as_str()) == op)
    }

    // formal: begin dex_act_protocol/ActProtocol.Unwrap
    /// A submit whose digest matches, or that carries none and whose args
    /// fit, as the operation it names.
    pub(super) fn unwrap_act(
        &self,
        ctx: &Context,
        name: &ToolName,
        args: &serde_json::Value,
    ) -> Option<(ToolName, serde_json::Value)> {
        if name.as_str() != ACT || !self.tools.act() {
            return None;
        }
        if args.get("phase").and_then(serde_json::Value::as_str) != Some(SUBMIT) {
            return None;
        }
        let spec = self
            .act_target(args.get("op")?.as_str()?)
            .filter(|spec| !spec.read_only)?;
        let lifted = lifted_digest(args, spec);
        let args = lifted.as_ref().unwrap_or(args);
        let arguments = args.get("args").filter(|value| value.is_object())?;
        // A submit with no plan_digest runs as the operation, as a direct
        // call does: the preview is optional, never a gate. Its arguments
        // are checked against the operation's schema like any other call.
        // A digest binds the submit to its preview: it runs only that plan.
        // Production 2026-12-15: 5 of 8 act_no_preview refusals were
        // submits that carried no digest, which then had to be previewed.
        let Some(digest) = args.get("plan_digest") else {
            return validate_args(spec, arguments)
                .is_ok()
                .then(|| (spec.name.clone(), arguments.clone()));
        };
        let digest = digest.as_str()?;
        (digest == plan_digest(&spec.name, arguments) && previewed(ctx, digest))
            .then(|| (spec.name.clone(), arguments.clone()))
    }
    // formal: end dex_act_protocol/ActProtocol.Unwrap

    /// How a search result says to call what it found.
    pub(super) fn found_call_hint(&self) -> String {
        format!(
            "Call each with {} {{\"name\": <name>, \"arguments\": <input matching its input_schema>}}.",
            model_tool_name(TOOLS_CALL)
        )
    }

    /// A preview, or a submit that could not be unwrapped.
    pub(super) async fn act_call(
        &self,
        ctx: &mut Context,
        call: &ProposedCall,
    ) -> Result<(), Fenced> {
        let spec = spec(self.tools.act_operations(), self.tools.catalog());
        self.emit(ctx, vec![started(call, &spec)]).await?;
        let result = self.act_result(ctx, call);
        self.finish(ctx, call, result).await
    }

    // formal: begin dex_act_protocol/ActProtocol.ActResult
    fn act_result(&self, ctx: &Context, call: &ProposedCall) -> ToolResult {
        if let Err(reason) = validate_args(&spec(&[], &[]), &call.args) {
            rejected(&spec(&[], &[]), &call.args);
            return ToolResult::error(reason);
        }
        let op = call.args["op"].as_str().unwrap_or_default();
        let args = &call.args["args"];
        let Some(target) = self.act_target(op) else {
            return self.unknown_tool(&ToolName::new(op));
        };
        if target.read_only {
            return ToolResult::error(format!(
                "not executed: {} is a read; call it directly, not through {ACT}",
                model_tool_name(target.name.as_str())
            ));
        }
        let Some(target) = self.offered_spec(ctx, &target.name) else {
            return self.unknown_tool(&ToolName::new(op));
        };
        let lifted = lifted_digest(&call.args, &target);
        let args = lifted.as_ref().map_or(args, |lifted| &lifted["args"]);
        if let Err(reason) = validate_args(&target, args) {
            rejected(&target, args);
            // An operation reached only through `act` was never declared and
            // no search returned it, so a misfit carries what a search result
            // would: its description and input schema.
            return ToolResult::error(act_argument_refusal(&target, args, &reason));
        }
        let digest = plan_digest(&target.name, args);
        if call.args["phase"] == SUBMIT {
            return ToolResult::error(
                "not executed: no preview in this conversation has this plan_digest for this op and args; preview them and submit the returned plan unchanged, or submit without a plan_digest to run the operation as given",
            );
        }
        let name = model_tool_name(target.name.as_str());
        let plan = serde_json::json!({
            "preview": "nothing has run",
            "op": name,
            "label": target.label,
            "governance": format!("{:?}", target.governance),
            "on_submit": governance_note(target.governance),
            "plan_digest": digest,
            "submit": format!("call {ACT} with phase \"{SUBMIT}\", op \"{name}\", the same args unchanged, and this plan_digest"),
        });
        ToolResult::text(plan.to_string())
    }
    // formal: end dex_act_protocol/ActProtocol.ActResult
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_description_names_each_operation_by_model_name_in_order() {
        let operations = [
            ActOperation {
                tool: ToolName::new("dex.make"),
                summary: "make it.".into(),
            },
            ActOperation {
                tool: ToolName::new("slack.react"),
                summary: "react.".into(),
            },
        ];
        let text = description(&operations, &[]);
        let make = text.find("\n- dex_make: make it.").expect("make named");
        let react = text.find("\n- slack_react: react.").expect("react named");
        assert!(make < react, "{text}");
        assert!(!description(&[], &[]).contains("Operations"));
        // A preview runs nothing, so its label must not say a change is
        // being made; reads never belong in act.
        assert_eq!(spec(&[], &[]).label, "Checking a plan");
        assert!(description(&[], &[]).contains("never needs act or a computer"));
        // Only the description depends on the operations; the schema the
        // model fills does not.
        assert_eq!(spec(&operations, &[]).schema, spec(&[], &[]).schema);
    }

    #[test]
    fn listed_operations_include_the_catalog_input_schema_before_the_first_call() {
        let schema = serde_json::json!({
            "type": "object",
            "required": ["kind", "title", "content"],
            "properties": {
                "kind": {"type": "string", "enum": ["document", "table"]},
                "title": {"type": "string"},
                "content": {"type": "object"}
            }
        });
        let target = ToolSpec {
            name: ToolName::new("dex.make"),
            schema: schema.clone(),
            ..spec(&[], &[])
        };
        let operation = ActOperation {
            tool: ToolName::new("dex.make"),
            summary: "make a deliverable".into(),
        };

        let text = description(&[operation], &[target]);

        assert!(text.contains(&format!("Input schema: {schema}")), "{text}");
    }

    /// The rejection log names the schema rules that were broken and repeats
    /// nothing the model sent.
    #[test]
    fn broken_rules_are_schema_locations_and_never_the_arguments() {
        let make = ToolSpec {
            name: ToolName::new("dex.make"),
            schema: serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["kind", "title", "content"],
                "properties": {
                    "kind": {"type": "string", "enum": ["document", "presentation"]},
                    "title": {"type": "string"},
                    "content": {"type": "object"}
                }
            }),
            ..spec(&[], &[])
        };
        for (args, rules) in [
            (
                serde_json::json!({"kind": "secret-deck", "title": "t", "content": {}}),
                "/properties/kind/enum",
            ),
            (
                serde_json::json!({"kind": "document", "title": "t", "content": "secret text"}),
                "/properties/content/type",
            ),
            (
                serde_json::json!({"kind": "document", "title": "t", "content": {}, "secret_field": 1}),
                "/additionalProperties",
            ),
            (
                serde_json::json!({"kind": "document", "title": "t"}),
                "/required:content",
            ),
        ] {
            assert_eq!(broken_rules(&make, &args), rules, "{args}");
            assert!(validate_args(&make, &args).is_err(), "{args}");
        }
        let many = broken_rules(&make, &serde_json::json!({"kind": 7, "extra": "secret"}));
        assert!(
            !many.contains("secret") && !many.contains("extra"),
            "{many}"
        );
        assert!(many.contains("/required:title"), "{many}");
        assert_eq!(
            broken_rules(
                &make,
                &serde_json::json!({"kind": "document", "title": "t", "content": {}})
            ),
            ""
        );
        // A preview through `act` breaks `act`'s own rules the same way.
        assert_eq!(
            broken_rules(
                &spec(&[], &[]),
                &serde_json::json!({"op": "dex_make", "args": {}})
            ),
            "/required:phase"
        );
    }

    #[test]
    fn operation_refusal_names_enum_values_and_publishes_the_validated_schema() {
        let schema = serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["kind", "title"],
            "properties": {
                "kind": {"type": "string", "enum": ["document", "presentation"]},
                "title": {"type": "string"}
            }
        });
        let target = ToolSpec {
            name: ToolName::new("dex.make"),
            description: "make an artifact".into(),
            schema: schema.clone(),
            ..spec(&[], &[])
        };
        let args = serde_json::json!({"kind": "Presentation"});
        let reason = validate_args(&target, &args).expect_err("enum casing is exact");
        let refusal = act_argument_refusal(&target, &args, &reason);

        assert!(
            refusal.contains("kind: expected one of [\"document\",\"presentation\"]"),
            "{refusal}"
        );
        assert!(refusal.contains("document"), "{refusal}");
        assert!(refusal.contains("presentation"), "{refusal}");
        assert!(
            refusal.contains(&format!("Input schema: {schema}")),
            "{refusal}"
        );
        assert!(
            !refusal.contains("A valid call built from its schema"),
            "the example omits required `title`: {refusal}"
        );
    }

    /// A file write that names its text `body` has no unique field for it,
    /// so the refusal must not offer a runnable example that leaves the text
    /// out: previewing and submitting it would write an empty file. A
    /// misspelling with one candidate keeps its corrected example.
    #[test]
    fn a_change_refusal_never_offers_an_example_that_drops_a_sent_value() {
        let schema = serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["action", "path"],
            "properties": {
                "action": {"type": "string", "enum": ["read", "write"]},
                "path": {"type": "string"},
                "content": {"type": "string"}
            }
        });
        let target = ToolSpec {
            name: ToolName::new("dex.compute"),
            description: "run a file action".into(),
            schema: schema.clone(),
            ..spec(&[], &[])
        };
        let dropped = serde_json::json!({
            "action": "write", "path": "/workspace/notes.txt", "body": "Meeting notes"
        });
        let reason = validate_args(&target, &dropped).expect_err("body is not a field");
        let refusal = act_argument_refusal(&target, &dropped, &reason);
        assert!(refusal.contains("body"), "{refusal}");
        assert!(
            !refusal.contains("A valid call built from its schema"),
            "the example would drop the file's text: {refusal}"
        );

        let misspelled = serde_json::json!({
            "action": "write", "path": "/workspace/notes.txt", "contant": "Meeting notes"
        });
        let reason = validate_args(&target, &misspelled).expect_err("contant is not a field");
        let refusal = act_argument_refusal(&target, &misspelled, &reason);
        let (_, example) = refusal
            .split_once("A valid call built from its schema: ")
            .unwrap_or_else(|| panic!("a unique correction keeps its example: {refusal}"));
        assert!(
            example.contains(r#""content":"Meeting notes""#),
            "{refusal}"
        );
    }
}
