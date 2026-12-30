//! Evidence about structured fields, never their values. Object keys can
//! themselves contain tenant content, so only this vocabulary may leave Dex.
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::CallId;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelFlow {
    pub results: Vec<(CallId, FlowFields)>,
    pub partial: bool,
    pub includes_summary: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowFields {
    names: Vec<String>,
    pub partial: bool,
}

// Keep unknown keys (including user-defined column names) out of the log.
// Names denote presence, never the number of rows or the contents of a field.
fn known(key: &str) -> bool {
    matches!(
        key,
        "id" | "name"
            | "email"
            | "email_address"
            | "emailAddress"
            | "phone"
            | "owner"
            | "owner_id"
            | "ownerId"
            | "user_id"
            | "userId"
            | "person_id"
            | "personId"
            | "account_id"
            | "accountId"
            | "device_id"
            | "deviceId"
            | "serial_number"
            | "serialNumber"
            | "object_id"
            | "objectId"
            | "workspace_id"
            | "workspaceId"
            | "organization_id"
            | "organizationId"
            | "title"
            | "body"
            | "text"
            | "description"
            | "message"
            | "url"
            | "content"
            | "query"
            | "read"
            | "params"
            | "ref"
            | "range"
            | "offset"
            | "limit"
            | "filter"
            | "scope"
            | "fields"
            | "rows"
            | "items"
            | "data"
            | "result"
            | "results"
            | "records"
            | "count"
            | "report"
            | "posture"
            | "checks"
            | "endpoint_protection"
            | "endpoint_protection_products"
            | "status"
            | "state"
            | "type"
            | "value"
            | "source"
            | "evidence"
            | "severity"
            | "detail"
            | "created_at"
            | "createdAt"
            | "updated_at"
            | "updatedAt"
            | "observed_at"
            | "version"
    )
}

impl FlowFields {
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.names
            .iter()
            .map(String::as_str)
            .filter(|key| known(key))
    }

    pub fn inspect(value: &Value) -> Self {
        let mut fields = Self::default();
        let mut budget = 512;
        fields.visit(value, 0, &mut budget);
        fields
    }

    fn visit(&mut self, value: &Value, depth: usize, budget: &mut usize) {
        if depth >= 12 {
            self.partial = true;
            return;
        }
        match value {
            Value::Object(map) => {
                for (key, child) in map {
                    if *budget == 0 {
                        self.partial = true;
                        break;
                    }
                    *budget -= 1;
                    if !known(key) || self.names.len() >= 24 {
                        self.partial = true;
                    } else if !self.names.contains(key) {
                        self.names.push(key.clone());
                    }
                    self.visit(child, depth + 1, budget);
                }
            }
            Value::Array(items) => {
                for child in items {
                    if *budget == 0 {
                        self.partial = true;
                        break;
                    }
                    *budget -= 1;
                    self.visit(child, depth + 1, budget);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keys_and_values_are_untrusted_and_work_is_bounded() {
        let fields = FlowFields::inspect(
            &json!({"rows":[{"email":"secret"}, {"email": "secret", "private@example.org": 1}]}),
        );
        assert_eq!(fields.names, ["rows", "email"]);
        assert!(fields.partial);
        let encoded = serde_json::to_string(&fields).unwrap();
        assert!(!encoded.contains("secret") && !encoded.contains("private"));
        assert!(FlowFields::inspect(&json!(vec![0; 513])).partial);
    }
}
