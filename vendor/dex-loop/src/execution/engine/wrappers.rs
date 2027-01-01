//! Declared wrapper tools (`Tools::wrappers`): which wrapper a name is,
//! what it routes to, which catalog tools are reachable undeclared, and the
//! texts that name the tool the model finds tools with.

use super::*;

impl<L, M, T, E, S, C> Engine<L, M, T, E, S, C>
where
    L: Log,
    M: Model,
    T: Tools,
    E: Effects,
    S: Sanitizer,
    C: Compactor,
{
    /// The declared wrapper named `name`.
    pub(super) fn wrapper(&self, name: &ToolName) -> Option<&crate::ToolWrapper> {
        self.tools
            .wrappers()
            .iter()
            .find(|wrapper| &wrapper.spec.name == name)
    }

    /// A wrapper declared to the model for this turn. Dispatch resolution
    /// still uses the unfiltered wrapper so hidden routes receive a refusal.
    fn offered_wrapper(&self, ctx: &Context, name: &ToolName) -> Option<&crate::ToolWrapper> {
        self.tools
            .wrappers_for(ctx)
            .iter()
            .find(|wrapper| &wrapper.spec.name == name)
    }

    /// A tool the model was offered. Calls to anything else are unknown.
    pub(super) fn offered_spec(&self, ctx: &Context, name: &ToolName) -> Option<ToolSpec> {
        if !ctx.interaction_mode().tools_allowed() {
            return None;
        }
        if name.as_str() == agent_codemode::TOOL_NAME {
            return ctx
                .interaction_mode()
                .allows_effects()
                .then(|| codemode::spec(self.searcher()));
        }
        if name == &self.search.name {
            return Some(self.search.clone());
        }
        if name.as_str() == TOOLS_CALL {
            return Some(self.call_spec());
        }
        if let Some(act) = self.act_spec().filter(|act| &act.name == name) {
            return ctx.interaction_mode().allows_effects().then_some(act);
        }
        if let Some(wrapper) = self.offered_wrapper(ctx, name) {
            return Some(wrapper.spec.clone());
        }
        self.tools
            .spec_for(ctx, name)
            .filter(|spec| self.reachable(ctx, spec) && self.interaction_allows_spec(ctx, spec))
    }

    /// `args` of a proposed call to `name` as the engine runs them, with
    /// what it interpreted (`crate::arguments`). A call a wrapper routed
    /// (`offered` is the wrapper's schema) leaves out fields only another
    /// route takes; every call accepts obvious variants of its tool's
    /// declared fields and values. A read also takes the one correction of
    /// arguments with exactly one candidate per problem; a change never does,
    /// so a suggestion for it is refused with the suggestion instead. Calls
    /// the engine handles itself, unknown tools and arguments the layer
    /// refuses keep the model's arguments, so dispatch reports what to fix.
    pub(super) fn interpret_arguments(
        &self,
        name: &ToolName,
        args: serde_json::Value,
        offered: Option<&serde_json::Value>,
    ) -> (serde_json::Value, Vec<String>) {
        if [TOOLS_SEARCH, TOOLS_CALL, CODEMODE, ACT].contains(&name.as_str())
            || self.wrapper(name).is_some()
        {
            return (args, Vec::new());
        }
        let Some(spec) = self.tools.spec(name) else {
            return (args, Vec::new());
        };
        let Some(object) = args.as_object() else {
            return (args, Vec::new());
        };
        let result = match offered {
            Some(offered) => crate::arguments::route(&spec.schema, offered, object),
            None => crate::arguments::normalize(&spec.schema, object),
        };
        let normalized = match result {
            Ok(normalized) => normalized,
            Err(refused) => match refused.corrected() {
                Some(corrected) if spec.read_only => corrected,
                _ => return (args, Vec::new()),
            },
        };
        if normalized.interpreted.is_empty() {
            return (args, Vec::new());
        }
        let notes = normalized
            .interpreted
            .iter()
            .map(ToString::to_string)
            .collect();
        (serde_json::Value::Object(normalized.args), notes)
    }

    /// [`Self::routed_arguments`], then [`Self::stored_ref_named`]: a call's
    /// arguments as the engine runs them, direct or from a script.
    pub(super) fn routed(
        &self,
        ctx: &Context,
        principal: &crate::PrincipalId,
        proposed: &ToolName,
        tool: &ToolName,
        args: serde_json::Value,
    ) -> (serde_json::Value, Vec<String>) {
        let routed = self.routed_arguments(proposed, tool, args);
        self.stored_ref_named(ctx, tool, principal, routed)
    }

    /// `args` with a `ref` that names no stored result of this thread
    /// replaced by the one stored result it identifies
    /// (`Context::stored_output_named`), for a read whose schema takes a
    /// `ref`. The call says what it read in its interpretations.
    pub(super) fn stored_ref_named(
        &self,
        ctx: &Context,
        tool: &ToolName,
        principal: &crate::PrincipalId,
        (mut args, mut interpreted): (serde_json::Value, Vec<String>),
    ) -> (serde_json::Value, Vec<String>) {
        let reads_refs = self
            .tools
            .spec(tool)
            .is_some_and(|spec| spec.read_only && spec.schema.pointer("/properties/ref").is_some());
        let Some(sent) = args
            .get("ref")
            .and_then(serde_json::Value::as_str)
            .filter(|_| reads_refs)
        else {
            return (args, interpreted);
        };
        if let Some(named) = ctx.stored_output_named(sent, principal) {
            interpreted.push(format!(
                "ref {sent:?} read as {named:?}, the one stored result here it names"
            ));
            args["ref"] = serde_json::Value::String(named);
        }
        (args, interpreted)
    }

    /// `args` of a call the model proposed as `proposed`, now addressed to
    /// `tool`, as the layer interprets them: a call a wrapper routed drops
    /// the fields only another route takes. Direct calls and a script's
    /// calls both go through here, so a field a direct call may carry is
    /// never a refusal inside a script.
    pub(super) fn routed_arguments(
        &self,
        proposed: &ToolName,
        tool: &ToolName,
        args: serde_json::Value,
    ) -> (serde_json::Value, Vec<String>) {
        let offered = self
            .wrapper(proposed)
            .map(|wrapper| wrapper.spec.schema.clone());
        self.interpret_arguments(tool, args, offered.as_ref())
    }

    /// Whether a declared wrapper routes to `name`, which makes it callable.
    pub(super) fn routed_by_wrapper(&self, name: &ToolName) -> bool {
        self.tools
            .wrappers()
            .iter()
            .any(|wrapper| wrapper.routes.iter().any(|route| &route.tool == name))
    }

    /// Whether the model may call catalog tool `spec` this step: it is core,
    /// a search exposed it in this thread, a declared wrapper routes to it,
    /// `act` reaches it without a search, or the instructions name it.
    fn reachable(&self, ctx: &Context, spec: &ToolSpec) -> bool {
        spec.core
            || ctx.exposed_tools().contains(&spec.name)
            || self.routed_by_wrapper(&spec.name)
            || self.act_operation(&spec.name)
            || self.tools.named_in_instructions(&spec.name)
    }

    /// A call still named as `tools.call` or a wrapper after unwrapping: its
    /// arguments named no catalog tool, so it is refused with what to fix.
    pub(super) fn unrouted(&self, name: &ToolName) -> bool {
        name.as_str() == TOOLS_CALL || self.wrapper(name).is_some()
    }

    /// Whether a declared wrapper routes to `tools.search`, and so is
    /// declared in its place.
    pub(super) fn search_wrapped(&self) -> bool {
        self.searcher() != TOOLS_SEARCH
    }

    /// The name the model finds tools with: the wrapper routing to
    /// `tools.search`, or `tools.search` itself.
    pub(super) fn searcher(&self) -> &str {
        self.tools
            .wrappers()
            .iter()
            .find(|wrapper| {
                wrapper
                    .routes
                    .iter()
                    .any(|route| route.tool.as_str() == TOOLS_SEARCH)
            })
            .map_or(TOOLS_SEARCH, |wrapper| wrapper.spec.name.as_str())
    }

    /// `tools.call`, naming the tool the model finds tools with.
    pub(super) fn call_spec(&self) -> ToolSpec {
        call_spec(self.searcher())
    }

    pub(super) fn unknown_tool(&self, name: &ToolName) -> ToolResult {
        if let Some(reason) = self.tools.unavailable_reason(name) {
            return ToolResult::error(reason);
        }
        ToolResult::error(format!(
            "unknown tool: {name}; use {} to find tools",
            model_tool_name(self.searcher()),
        ))
    }
}

/// What the model is told `tools.call` does.
///
/// The description says what the engine refuses, so the model does not learn
/// it one refused step at a time (production, 7 days to 2026-11-18: 312
/// calls stayed named `tools.call`, every one refused before running). A
/// call that names a catalog tool is recorded as that tool, so the ones
/// still named `tools.call` are exactly the refusals: a name no catalog tool
/// has (a declared wrapper, or a script's `tools.<name>` form) or arguments
/// that are not an object. A change runs here like any other tool: `act`'s
/// preview is optional, never a gate.
pub(super) fn call_description(searcher: &str) -> String {
    let run = model_tool_name(CODEMODE);
    format!(
        "Call a tool that {search} found and that is not one of your declared tools; \
                 request a declared tool directly. name: the tool's name exactly as the search \
                 result lists it, with no tools. prefix (tools.<name> exists only inside a {run} \
                 script); arguments: an object matching that tool's input_schema from the search \
                 result, {{}} when it takes none. The call runs as that tool, reads and changes \
                 alike, with its own authorization and receipt. An argument that does not fit the \
                 schema is returned with the field and the reason; correct it and call again.",
        search = model_tool_name(searcher),
    )
}

#[cfg(test)]
mod call_description_tests {
    use super::*;

    /// The call of a found tool says, beside the call, each thing the engine
    /// refuses in it: a declared tool's name, the script-only `tools.<name>`
    /// form and missing arguments. It never sends a change to `act`.
    #[test]
    fn the_found_tool_call_names_what_it_refuses() {
        let plain = call_description("search");
        for rule in [
            "Call a tool that search found and that is not one of your declared tools",
            "request a declared tool directly",
            "with no tools. prefix (tools.<name> exists only inside a run script)",
            "{} when it takes none",
            "reads and changes alike",
        ] {
            assert!(plain.contains(rule), "lost {rule:?}: {plain}");
        }
        assert!(!plain.contains("preview it with"), "{plain}");
        let named = call_description(TOOLS_SEARCH);
        assert!(
            named.starts_with("Call a tool that tools_search found"),
            "{named}"
        );
        // Sent on every step: keep the whole description small.
        assert!(named.len() / 4 <= 190, "{} bytes", named.len());
    }
}
