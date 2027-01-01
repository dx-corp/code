//! What the checks beside a turn's own model steps spend: the safety review
//! before each change, and the check of the final answer.
//!
//! The engine opens one [`ReviewSpend`] around the work that can ask for a
//! review and adds what it counted to the turn. The host's model client, which
//! is several ports away, reaches it through the running task. A review that no
//! turn is running for counts nothing here.
use std::sync::Arc;

use tokio::sync::watch;

use crate::event::Usage;

tokio::task_local! {
    static RUNNING: ReviewSpend;
}

#[derive(Clone, Copy, Debug, Default)]
struct State {
    /// What reviews may still spend; `None` for a turn with no cap.
    left: Option<u64>,
    spent: Usage,
}

#[derive(Clone, Debug)]
pub struct ReviewSpend(Arc<watch::Sender<State>>);

impl ReviewSpend {
    /// `left` is what a capped turn can give its reviews.
    pub fn new(left: Option<u64>) -> Self {
        Self(Arc::new(watch::Sender::new(State {
            left,
            spent: Usage::default(),
        })))
    }

    /// Runs `work` with its reviews counted here.
    pub async fn scope<F: Future>(&self, work: F) -> F::Output {
        RUNNING.scope(self.clone(), work).await
    }

    pub fn spent(&self) -> Usage {
        self.0.borrow().spent
    }

    /// What a review sent now may cost; `None` with no cap.
    pub fn left() -> Option<u64> {
        RUNNING
            .try_with(|running| running.0.borrow().left)
            .ok()
            .flatten()
    }

    /// Sets aside `worst` for a review about to be sent. One that never reports
    /// back, because it timed out or was dropped, counts as having spent it.
    pub fn hold(worst: u64) -> ReviewHold {
        let running = RUNNING.try_with(Clone::clone).ok();
        let mut allowed = None;
        if let Some(running) = &running {
            running.0.send_modify(|state| {
                allowed = state.left;
                state.left = state.left.map(|left| left.saturating_sub(worst));
            });
        }
        ReviewHold {
            held: allowed.map_or(0, |left| left.min(worst)),
            running,
            allowed,
        }
    }
}

/// One review's share, until its cost is known.
#[derive(Debug)]
#[must_use]
pub struct ReviewHold {
    running: Option<ReviewSpend>,
    allowed: Option<u64>,
    held: u64,
}

impl ReviewHold {
    /// The most this review may cost; `None` with no cap.
    pub fn allowed(&self) -> Option<u64> {
        self.allowed
    }

    /// Counts what the review cost: nothing when it was not sent.
    pub fn settle(mut self, usage: Usage) {
        if let Some(running) = self.running.take() {
            running.0.send_modify(|state| {
                state.left = state.left.map(|left| {
                    left.saturating_add(self.held)
                        .saturating_sub(usage.budgeted_cost_micros())
                });
                state.spent += usage;
            });
        }
    }
}

impl Drop for ReviewHold {
    fn drop(&mut self) {
        if let Some(running) = self.running.take()
            && self.allowed.is_some()
        {
            running.0.send_modify(|state| {
                state.spent += Usage {
                    assumed_cost_micros: self.held,
                    ..Usage::default()
                };
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cost(cost_micros: u64) -> Usage {
        Usage {
            input_tokens: 10,
            output_tokens: 1,
            cost_micros,
            ..Usage::default()
        }
    }

    #[tokio::test]
    async fn each_review_is_allowed_what_the_ones_before_it_left() {
        let reviews = ReviewSpend::new(Some(100));
        reviews
            .scope(async {
                let first = ReviewSpend::hold(30);
                assert_eq!(first.allowed(), Some(100));
                // Beside the first, before its cost is known.
                let second = ReviewSpend::hold(30);
                assert_eq!(second.allowed(), Some(70));
                first.settle(cost(10));
                second.settle(Usage::default());
                assert_eq!(ReviewSpend::left(), Some(90));
                drop(ReviewSpend::hold(30));
                assert_eq!(ReviewSpend::left(), Some(60));
                drop(ReviewSpend::hold(500));
                assert_eq!(ReviewSpend::left(), Some(0));
            })
            .await;
        assert_eq!(reviews.spent().cost_micros, 10);
        assert_eq!(reviews.spent().assumed_cost_micros, 90);
    }

    #[tokio::test]
    async fn a_turn_with_no_cap_counts_only_what_was_reported() {
        let reviews = ReviewSpend::new(None);
        reviews
            .scope(async {
                let review = ReviewSpend::hold(30);
                assert_eq!(review.allowed(), None);
                review.settle(cost(10));
                drop(ReviewSpend::hold(30));
            })
            .await;
        assert_eq!(reviews.spent(), cost(10));
        assert_eq!(ReviewSpend::left(), None, "nothing runs outside a turn");
        ReviewSpend::hold(30).settle(cost(10));
        assert_eq!(reviews.spent(), cost(10));
    }
}
