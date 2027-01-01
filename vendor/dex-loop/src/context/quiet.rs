//! How long the person has heard nothing from Dex in this turn.

use std::time::Duration;

use tokio::time::Instant;

use super::Context;

/// When the person last wrote, or last got a message between steps. A clock
/// reading of this process, not part of the fold: a context rebuilt from the
/// log starts counting again, and two folds of one log are still equal.
#[derive(Clone, Copy, Debug)]
pub(super) struct QuietSince(Instant);

impl QuietSince {
    pub(super) fn now() -> Self {
        Self(Instant::now())
    }
}

impl PartialEq for QuietSince {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Context {
    /// Time since the person last wrote, or last got a message between steps.
    /// It starts over when the turn resumes in another process.
    pub fn quiet_for(&self) -> Duration {
        self.quiet_since.0.elapsed()
    }
}
