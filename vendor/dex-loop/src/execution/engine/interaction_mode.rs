use super::{
    ACT, CODEMODE, Compactor, Context, Effects, Engine, ExecutorKind, Log, Model, Sanitizer,
    TOOLS_SEARCH, ToolName, ToolSpec, Tools,
};
use crate::InteractionMode;

impl<L, M, T, E, S, C> Engine<L, M, T, E, S, C>
where
    L: Log,
    M: Model,
    T: Tools,
    E: Effects,
    S: Sanitizer,
    C: Compactor,
{
    /// Plan permits replayable reads with a runtime executor. Client and user
    /// calls may be declared read-only but still dispatch work outside the loop.
    pub(super) fn interaction_allows_spec(&self, ctx: &Context, spec: &ToolSpec) -> bool {
        ctx.interaction_mode().allows_effects()
            || (self.replayable_read(spec)
                && matches!(
                    spec.executor,
                    ExecutorKind::InProcess | ExecutorKind::ToolExecutor
                )
                && !ctx.client_tools().iter().any(|tool| tool.name == spec.name))
    }

    /// Validate the resolved catalog name or the engine-owned discovery call.
    pub(super) fn plan_allows_target(&self, ctx: &Context, name: &ToolName) -> bool {
        ctx.interaction_mode() != InteractionMode::Plan
            || name.as_str() == TOOLS_SEARCH
            || (!matches!(name.as_str(), ACT | CODEMODE)
                && !self.unrouted(name)
                && self
                    .tools
                    .spec(name)
                    .is_some_and(|spec| self.interaction_allows_spec(ctx, spec)))
    }
}
