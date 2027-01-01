//! What a caller decided about one tool call before it runs.

use std::collections::HashMap;

use tokio_util::sync::CancellationToken;

use crate::sandbox::FileVersion;

pub(super) struct ToolExecutionContext<'a> {
    pub(super) code_decision: Option<crate::code_authority::CodeAuthorityDecision>,
    pub(super) cancel: Option<CancellationToken>,
    pub(super) approved_inline_env: Option<&'a HashMap<String, String>>,
    pub(super) approved_file: Option<FileVersion>,
    pub(super) hooks: Option<&'a mut crate::hooks::IntegratedHookSystem>,
    /// Receipt callers suppress the dispatcher lifecycle events; new execute_impl
    /// arms must use lifecycle_event_tx so ToolEnd remains singular.
    pub(super) emit_tool_events: bool,
    pub(super) emit_terminal_event: bool,
}

pub(crate) struct ToolExecutionOptions<'a> {
    pub(crate) cancel: CancellationToken,
    pub(crate) approved_inline_env: Option<&'a HashMap<String, String>>,
    pub(crate) approved_file: Option<FileVersion>,
    pub(crate) hooks: Option<&'a mut crate::hooks::IntegratedHookSystem>,
    /// The owned host task emits the receipt after execution or a join failure.
    pub(crate) emit_terminal_event: bool,
}
