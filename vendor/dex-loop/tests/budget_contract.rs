use std::time::Duration;

use dex_loop::{Budget, BudgetAxis, Usage};

#[test]
fn each_axis_is_reported() {
    let budget = Budget {
        max_steps: 2,
        max_tokens: 100,
        max_cost_micros: 50,
        wall: Duration::from_secs(1),
    };
    let usage = |tokens, cost| Usage {
        input_tokens: tokens,
        output_tokens: 0,
        cost_micros: cost,
        ..Usage::default()
    };
    let short = Duration::from_millis(1);
    assert_eq!(budget.exhausted(1, usage(10, 1), short), None);
    // The answer-only call after `max_steps` is still allowed.
    assert_eq!(budget.exhausted(2, usage(10, 1), short), None);
    assert!(!budget.answer_only(1));
    assert!(budget.answer_only(2));
    assert_eq!(
        budget.exhausted(3, usage(10, 1), short),
        Some(BudgetAxis::Steps)
    );
    assert_eq!(
        budget.exhausted(1, usage(100, 1), short),
        Some(BudgetAxis::Tokens)
    );
    assert_eq!(
        budget.exhausted(1, usage(10, 50), short),
        Some(BudgetAxis::Cost)
    );
    assert_eq!(
        budget.exhausted(1, usage(10, 1), Duration::from_secs(1)),
        Some(BudgetAxis::Wall)
    );
}

/// A response with no price is never free, and its known part is not counted twice.
#[test]
fn an_unpriced_response_is_counted_at_an_assumed_price() {
    let reported = Usage {
        input_tokens: 100_000,
        output_tokens: 1_000,
        cost_micros: 75_000,
        ..Usage::default()
    }
    .assume_unpriced();
    assert_eq!(reported.cost_micros, 75_000);
    assert_eq!(reported.budgeted_cost_micros(), 5_150_000);
    for price in managed_inference_contract::PREPAID_MODEL_PRICING {
        assert!(
            price.input_micros_per_million_tokens <= 50_000_000,
            "{}",
            price.model
        );
        assert!(
            price.output_micros_per_million_tokens <= 150_000_000,
            "{}",
            price.model
        );
    }
}
