//! Arguments checked against a tool's schema before a call runs: the
//! compiled validator, the corrections a schema rejection names, the argument
//! layer's refusal added to them, and the interpretations a failed call
//! reports.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use sha2::{Digest, Sha256};

use super::*;
use crate::Output;

/// Compiled argument schemas, keyed by the schema document. Arguments and
/// caller authority are checked on every call and are not stored. A full
/// cache returns a fresh validator without evicting an older schema.
const COMPILED_ARGUMENT_SCHEMAS: usize = 4096;

pub(super) fn argument_schema_cache()
-> &'static Mutex<HashMap<[u8; 32], Arc<jsonschema::Validator>>> {
    static CACHE: OnceLock<Mutex<HashMap<[u8; 32], Arc<jsonschema::Validator>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn compiled_validator(
    schema: &serde_json::Value,
) -> Result<Arc<jsonschema::Validator>, String> {
    let bytes =
        serde_json::to_vec(schema).map_err(|error| format!("invalid tool schema: {error}"))?;
    let key: [u8; 32] = Sha256::digest(bytes).into();
    {
        let cache = argument_schema_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(validator) = cache.get(&key) {
            return Ok(Arc::clone(validator));
        }
    }
    let compiled = Arc::new(
        jsonschema::validator_for(schema)
            .map_err(|error| format!("invalid tool schema: {error}"))?,
    );
    let mut cache = argument_schema_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(validator) = cache.get(&key) {
        return Ok(Arc::clone(validator));
    }
    if cache.len() < COMPILED_ARGUMENT_SCHEMAS {
        cache.insert(key, Arc::clone(&compiled));
    }
    Ok(compiled)
}

/// Validate boolean and object JSON schemas; malformed schemas fail closed.
pub fn validate_args(spec: &ToolSpec, args: &serde_json::Value) -> Result<(), String> {
    let validator = compiled_validator(&spec.schema)?;
    let corrections: Vec<String> = validator
        .iter_errors(args)
        .take(MAX_ARGUMENT_CORRECTIONS)
        .map(|error| argument_correction(&error, &spec.schema))
        .collect();
    if corrections.is_empty() {
        if spec.name.as_str() == crate::GRC_GRAPH_TOOL_NAME {
            crate::GrcGraphArguments::parse(args)?;
        }
        return Ok(());
    }
    Err(format!("invalid arguments: {}", corrections.join("; ")))
}

/// How much of one schema location a log line repeats.
const MAX_RULE_CHARS: usize = 96;

/// The rules of the tool's schema that `args` broke, for the rejection log:
/// each as its location in the schema (`/properties/kind/enum`,
/// `/additionalProperties`), and for a missing field the field the schema
/// requires (`/required:action`). Every part comes from the tool's own
/// schema; nothing the model sent is repeated, so the line stays free of
/// arguments.
pub(super) fn broken_rules(spec: &ToolSpec, args: &serde_json::Value) -> String {
    let Ok(validator) = compiled_validator(&spec.schema) else {
        return "schema_invalid".into();
    };
    validator
        .iter_errors(args)
        .take(MAX_ARGUMENT_CORRECTIONS)
        .map(|error| {
            let mut rule: String = error
                .schema_path()
                .as_str()
                .chars()
                .take(MAX_RULE_CHARS)
                .collect();
            if let jsonschema::error::ValidationErrorKind::Required { property } = error.kind()
                && let Some(name) = property.as_str()
            {
                rule.push(':');
                rule.extend(name.chars().take(MAX_RULE_CHARS));
            }
            rule
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// The argument layer's refusal of `args` (`crate::arguments`): the nearest
/// fields or values and a valid call built from the tool's schema, added to
/// a schema rejection so the model can correct the call in one step.
pub(super) fn arguments_refusal(spec: &ToolSpec, args: &serde_json::Value) -> Option<String> {
    refusal_with_example(spec, args, false)
}

/// [`arguments_refusal`] for a change the model may preview and submit as
/// offered. The example is offered only when it keeps every value sent, each
/// problem corrected by its one candidate; an example that left out a field
/// with no unique match (a file's `body` for `content`) or guessed a value
/// would run a different change, such as writing an empty file.
pub(super) fn change_arguments_refusal(
    spec: &ToolSpec,
    args: &serde_json::Value,
) -> Option<String> {
    refusal_with_example(spec, args, true)
}

fn refusal_with_example(
    spec: &ToolSpec,
    args: &serde_json::Value,
    exact_only: bool,
) -> Option<String> {
    let args = args.as_object()?;
    let refused = crate::arguments::normalize(&spec.schema, args).err()?;
    let example = serde_json::Value::Object(refused.example.clone());
    let valid_example = if exact_only && refused.corrected().is_none() {
        String::new()
    } else if compiled_validator(&spec.schema).is_ok_and(|validator| validator.is_valid(&example)) {
        format!(" A valid call built from its schema: {example}")
    } else {
        String::new()
    };
    Some(format!("{refused}{valid_example}"))
}

/// A failed call's message names what the engine interpreted in its
/// arguments, so the model corrects from what actually ran. A successful
/// output carries them from the tool host (`interpreted` in its result).
pub(super) fn with_interpreted(call: &ProposedCall, mut result: ToolResult) -> ToolResult {
    if call.interpreted.is_empty() || result.outcome != Outcome::Failed {
        return result;
    }
    if let Output::Text(text) = &mut result.output {
        text.push_str(&format!(
            " (This call ran as interpreted: {}.)",
            call.interpreted.join("; ")
        ));
    }
    result
}

/// Corrections returned for one call; the model fixes these and sees any others next.
const MAX_ARGUMENT_CORRECTIONS: usize = 5;
/// How much of a sent value a correction repeats.
const MAX_SENT_VALUE_CHARS: usize = 200;

fn json_type_name(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// What the model must change: the field by its path, then for a wrong type the
/// expected type and what it sent. Never coerces: the model sends the value again.
fn argument_correction(
    error: &jsonschema::ValidationError<'_>,
    schema: &serde_json::Value,
) -> String {
    use jsonschema::error::ValidationErrorKind;

    let property = match error.kind() {
        ValidationErrorKind::Required { property } => property.as_str(),
        _ => None,
    };
    let field = argument_field(error, property);
    if let jsonschema::error::ValidationErrorKind::Type { kind } = error.kind() {
        let sent = error.instance().to_string();
        let sent = if sent.chars().count() > MAX_SENT_VALUE_CHARS {
            format!(
                "{}...",
                sent.chars().take(MAX_SENT_VALUE_CHARS).collect::<String>()
            )
        } else {
            sent
        };
        let expected = match kind {
            jsonschema::error::TypeKind::Single(kind) => kind.to_string(),
            jsonschema::error::TypeKind::Multiple(kinds) => kinds
                .iter()
                .map(|kind| kind.to_string())
                .collect::<Vec<_>>()
                .join(" or "),
        };
        let expected = error_schema(schema, error)
            .and_then(schema_shape)
            .unwrap_or(expected);
        return format!(
            "{field}: expected {expected}, got {} {sent}",
            json_type_name(error.instance()),
        );
    }
    match error.kind() {
        ValidationErrorKind::Required { .. } => {
            let expected = error_schema(schema, error)
                .and_then(schema_shape)
                .unwrap_or_else(|| "a value allowed by the schema".into());
            format!("{field}: missing required field; expected {expected}")
        }
        ValidationErrorKind::Enum { options } => {
            format!("{field}: expected one of {options}")
        }
        ValidationErrorKind::Constant { expected_value } => {
            format!("{field}: expected exactly {expected_value}")
        }
        ValidationErrorKind::Format { format } => {
            format!("{field}: expected a string in {format} format")
        }
        ValidationErrorKind::Pattern { pattern } => {
            format!("{field}: expected a string matching pattern `{pattern}`")
        }
        _ => format!("{field}: {error}"),
    }
}

fn argument_field(error: &jsonschema::ValidationError<'_>, property: Option<&str>) -> String {
    let mut path: Vec<String> = error
        .instance_path()
        .as_str()
        .split('/')
        .skip(1)
        .filter(|segment| !segment.is_empty())
        .map(|segment| segment.replace("~1", "/").replace("~0", "~"))
        .collect();
    if let Some(property) = property {
        path.push(property.to_owned());
    }
    if path.is_empty() {
        "arguments".into()
    } else {
        path.join(".")
    }
}

fn error_schema<'a>(
    schema: &'a serde_json::Value,
    error: &jsonschema::ValidationError<'_>,
) -> Option<&'a serde_json::Value> {
    use jsonschema::error::ValidationErrorKind;

    let schema_path = error.schema_path().as_str();
    let parent_path = schema_path
        .rsplit_once('/')
        .map_or("", |(parent, _)| parent);
    let parent = if parent_path.is_empty() {
        schema
    } else {
        schema.pointer(parent_path)?
    };
    match error.kind() {
        ValidationErrorKind::Type { .. } => Some(parent),
        ValidationErrorKind::Required { property } => {
            parent.get("properties")?.get(property.as_str()?)
        }
        _ => None,
    }
}

fn schema_shape(schema: &serde_json::Value) -> Option<String> {
    if let Some(value) = schema.get("const") {
        return Some(format!("exactly {value}"));
    }
    if let Some(values) = schema.get("enum").and_then(serde_json::Value::as_array) {
        return Some(format!(
            "one of {}",
            serde_json::Value::Array(values.clone())
        ));
    }
    let kind = schema.get("type")?.as_str()?;
    let mut shape = match kind {
        "array" => {
            let item = schema
                .get("items")
                .and_then(schema_shape)
                .unwrap_or_else(|| "any value".into());
            let item = match item.as_str() {
                "string" => "strings".into(),
                "integer" => "integers".into(),
                "number" => "numbers".into(),
                "boolean" => "booleans".into(),
                "object" => "objects".into(),
                item if item.starts_with("string ") => format!("strings{}", &item[6..]),
                item if item.starts_with("object ") => format!("objects{}", &item[6..]),
                item if item.starts_with("array of ") => format!("arrays of {}", &item[9..]),
                _ => format!("{item} values"),
            };
            format!("array of {item}")
        }
        "object" => {
            let required: Vec<&str> = schema
                .get("required")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .collect();
            if required.is_empty() {
                "object".into()
            } else {
                format!("object with required fields {}", required.join(", "))
            }
        }
        "string" => "string".into(),
        "integer" => "integer".into(),
        "number" => "number".into(),
        "boolean" => "boolean".into(),
        "null" => "null".into(),
        _ => return None,
    };
    if let Some(format) = schema.get("format").and_then(serde_json::Value::as_str) {
        shape.push_str(&format!(" in {format} format"));
    }
    if let Some(pattern) = schema.get("pattern").and_then(serde_json::Value::as_str) {
        shape.push_str(&format!(" matching pattern `{pattern}`"));
    }
    Some(shape)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(schema: serde_json::Value) -> ToolSpec {
        ToolSpec {
            name: ToolName::new("example"),
            label: String::new(),
            description: String::new(),
            schema,
            read_only: false,
            core: false,
            governance: GovernanceClass::Plain,
            executor: ExecutorKind::InProcess,
        }
    }

    #[test]
    fn invalid_shapes_name_the_field_and_expected_schema_shape() {
        let spec = spec(serde_json::json!({
            "type": "object",
            "required": ["resource_id", "record_ids"],
            "properties": {
                "resource_id": {"type": "string", "format": "uuid"},
                "record_ids": {"type": "array", "items": {"type": "string"}}
            }
        }));
        let reason = validate_args(&spec, &serde_json::json!({"record_ids": "r-1"}))
            .expect_err("the required id and list shape are invalid");
        assert!(
            reason.contains("resource_id: missing required field; expected string in uuid format"),
            "{reason}"
        );
        assert!(
            reason.contains("record_ids: expected array of strings, got string"),
            "{reason}"
        );
    }

    #[test]
    fn invalid_enum_names_the_exact_accepted_values() {
        let spec = spec(serde_json::json!({
            "type": "object",
            "properties": {
                "state": {"type": "string", "enum": ["Draft", "InProgress"]}
            }
        }));
        let reason = validate_args(&spec, &serde_json::json!({"state": "draft"}))
            .expect_err("enum casing is exact");
        assert!(
            reason.contains("state: expected one of [\"Draft\",\"InProgress\"]"),
            "{reason}"
        );
    }
}
