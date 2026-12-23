//! Dispatch restrictions for turns with no asking person.

use super::*;

pub(super) enum SystemPageReadDispatch {
    NotPageRead,
    Finished,
    Stop,
}

pub(super) struct SystemTurnDispatchContext<'a, 'e> {
    pub(super) calls: &'a [ProposedCall],
    pub(super) wave: &'a mut Vec<usize>,
    pub(super) cancel: &'e CancellationToken,
    pub(super) run_started: Instant,
    pub(super) prefetch: &'a mut Prefetch<'e>,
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
    pub(super) async fn refuse_system_page_read<'e>(
        &'e self,
        ctx: &mut Context,
        call: &ProposedCall,
        dispatch: &mut SystemTurnDispatchContext<'_, 'e>,
    ) -> Result<SystemPageReadDispatch, Fenced> {
        if !self.tools.is_system_turn_page_read(ctx, call) {
            return Ok(SystemPageReadDispatch::NotPageRead);
        }
        if self
            .flush(
                ctx,
                dispatch.calls,
                dispatch.wave,
                dispatch.cancel,
                dispatch.run_started,
                dispatch.prefetch,
            )
            .await?
        {
            return Ok(SystemPageReadDispatch::Stop);
        }
        let deadline = self.call_expires_at(dispatch.run_started);
        let result = match tokio::time::timeout_at(
            deadline,
            self.tools.run(ctx.thread(), call, dispatch.cancel),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => ToolResult::error("not run: tool call deadline expired"),
        };
        self.finish(ctx, call, result).await?;
        Ok(SystemPageReadDispatch::Finished)
    }
}
