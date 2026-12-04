//! Shared wire types for a bounded PostHog pageview read and its failure receipt.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{Date, Month};

const FAILURE_PREFIX: &str = "PostHog pageview query failed: ";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadFailure {
    pub project_id: u64,
    pub reason: ReadFailureReason,
    pub execution_key: String,
    pub gate_decision_id: String,
    pub gate_receipt_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadFailureReason {
    Refused,
    ProviderFailed,
    InvalidAggregate,
}

impl ReadFailure {
    pub fn answer_text(&self) -> String {
        format!(
            "{FAILURE_PREFIX}{}",
            serde_json::to_string(self).expect("PostHog failure serialization")
        )
    }

    pub fn matches_answer(text: &str, plan: &PageviewRead) -> bool {
        let Some(failure) = text
            .strip_prefix(FAILURE_PREFIX)
            .and_then(|json| serde_json::from_str::<Self>(json).ok())
        else {
            return false;
        };
        let valid_receipt = match failure.gate_receipt_id {
            Some(id) => !id.trim().is_empty(),
            None => failure.reason == ReadFailureReason::Refused,
        };
        failure.project_id == plan.project_id
            && !failure.execution_key.trim().is_empty()
            && !failure.gate_decision_id.trim().is_empty()
            && valid_receipt
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageviewRead {
    pub project_id: u64,
    pub first_day: String,
    pub end_day: String,
}

impl PageviewRead {
    pub fn query(&self) -> Option<String> {
        let first = date(&self.first_day)?;
        let end = date(&self.end_day)?;
        if self.project_id == 0
            || self.project_id > i64::MAX as u64
            || !(1..=31).contains(&(end - first).whole_days())
        {
            return None;
        }
        Some(format!(
            "SELECT formatDateTime(timestamp, '%Y-%m-%d', 'UTC') AS day, count() AS pageviews \
             FROM events WHERE event = '$pageview' \
             AND timestamp >= toDateTime('{} 00:00:00', 'UTC') \
             AND timestamp < toDateTime('{} 00:00:00', 'UTC') GROUP BY day ORDER BY day",
            self.first_day, self.end_day
        ))
    }

    pub fn provider_arguments(&self) -> Option<Value> {
        Some(json!({
            "context": "Approved aggregate daily pageviews in the selected PostHog project.",
            "llm_model": "unknown",
            "query": self.query()?,
            "truncate": true,
        }))
    }

    pub fn contains_day(&self, day: &str) -> bool {
        date(day).is_some() && day >= self.first_day.as_str() && day < self.end_day.as_str()
    }
}

fn date(value: &str) -> Option<Date> {
    let bytes = value.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| [4, 7].contains(&index) || byte.is_ascii_digit())
    {
        return None;
    }
    Date::from_calendar_date(
        value[..4].parse().ok()?,
        Month::try_from(value[5..7].parse::<u8>().ok()?).ok()?,
        value[8..].parse().ok()?,
    )
    .ok()
}
