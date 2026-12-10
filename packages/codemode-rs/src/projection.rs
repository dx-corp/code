//! A bounded projection of a script's returned value. A script whose nested
//! calls all succeeded but whose return value is larger than the output
//! budget keeps its run: it returns a shortened copy that fits, with every
//! cut marked, instead of failing the whole script on the size alone.
//! Explicit `text()` output keeps the hard limit.

use serde_json::{Map, Value};

/// Item and character limits tried in order, loosest first, until the
/// projection fits.
const LIMITS: &[(usize, usize)] = &[
    (100, 4096),
    (50, 2048),
    (25, 1024),
    (12, 512),
    (6, 256),
    (3, 128),
    (1, 64),
];

/// How deep the projection keeps nested objects and arrays.
const MAX_DEPTH: usize = 12;

/// `returned` shortened to at most `budget` bytes, starting with a one-line
/// note naming its full size. `None` when not even the note fits.
pub(crate) fn project(returned: &str, budget: usize) -> Option<String> {
    let note = format!(
        "[Returned value is {} bytes, over the 64 KiB script output limit; showing a shortened projection where every cut is marked. Return only the fields you need, or read fewer rows per script.]\n",
        returned.len()
    );
    if note.len() >= budget {
        return None;
    }
    let room = budget - note.len();
    if let Ok(value) = serde_json::from_str::<Value>(returned) {
        for &(items, chars) in LIMITS {
            let projected = shorten(&value, items, chars, 0).to_string();
            if projected.len() <= room {
                return Some(note + &projected);
            }
        }
    }
    // Last resort, and the path for a plain string: the head of the text.
    const CUT: &str = "\n[... rest omitted]";
    if room <= CUT.len() {
        return Some(note.trim_end().to_owned());
    }
    let mut end = room - CUT.len();
    while !returned.is_char_boundary(end) {
        end -= 1;
    }
    Some(format!("{note}{}{CUT}", &returned[..end]))
}

fn shorten(value: &Value, items: usize, chars: usize, depth: usize) -> Value {
    match value {
        Value::String(text) => {
            let count = text.chars().count();
            if count <= chars {
                return value.clone();
            }
            let kept: String = text.chars().take(chars).collect();
            Value::String(format!("{kept}... [{} more chars omitted]", count - chars))
        }
        Value::Array(rows) if depth >= MAX_DEPTH => {
            Value::String(format!("[array of {} items omitted]", rows.len()))
        }
        Value::Object(fields) if depth >= MAX_DEPTH => {
            Value::String(format!("[object of {} fields omitted]", fields.len()))
        }
        Value::Array(rows) => {
            let mut kept: Vec<Value> = rows
                .iter()
                .take(items)
                .map(|row| shorten(row, items, chars, depth + 1))
                .collect();
            if rows.len() > items {
                kept.push(Value::String(format!(
                    "[{} more items omitted]",
                    rows.len() - items
                )));
            }
            Value::Array(kept)
        }
        Value::Object(fields) => {
            // Objects keep every key up to a wider limit than arrays: field
            // names are what the model needs to ask for a smaller projection.
            let keep = items.saturating_mul(4).max(8);
            let mut kept: Map<String, Value> = fields
                .iter()
                .take(keep)
                .map(|(key, field)| (key.clone(), shorten(field, items, chars, depth + 1)))
                .collect();
            if fields.len() > keep {
                kept.insert(
                    "[omitted]".into(),
                    Value::String(format!("{} more fields omitted", fields.len() - keep)),
                );
            }
            Value::Object(kept)
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_large_value_is_projected_within_the_budget_with_cuts_marked() {
        let rows: Vec<Value> = (0..5000)
            .map(|index| json!({"id": index, "detail": "x".repeat(300)}))
            .collect();
        let returned = json!({"results": rows, "next": "token"}).to_string();
        assert!(returned.len() > 1_000_000);
        for budget in [65_536, 16_384, 2048] {
            let projected = project(&returned, budget).unwrap();
            assert!(projected.len() <= budget, "{budget}: {}", projected.len());
            assert!(projected.starts_with(&format!("[Returned value is {} bytes", returned.len())));
            assert!(projected.contains("more items omitted"), "{projected}");
            let json = projected.split_once('\n').unwrap().1;
            let value: Value = serde_json::from_str(json).unwrap();
            assert_eq!(value["next"], "token");
            assert_eq!(value["results"][0]["id"], 0);
        }
    }

    #[test]
    fn long_strings_deep_nesting_and_plain_text_stay_bounded() {
        let mut deep = json!("leaf");
        for _ in 0..40 {
            deep = json!([deep, "y".repeat(10_000)]);
        }
        let projected = project(&deep.to_string(), 4096).unwrap();
        assert!(projected.len() <= 4096);
        assert!(projected.contains("more chars omitted") || projected.contains("omitted]"));

        let plain = "é".repeat(100_000);
        let projected = project(&plain, 1000).unwrap();
        assert!(projected.len() <= 1000);
        assert!(projected.ends_with("[... rest omitted]"));

        assert_eq!(project(&plain, 10), None);
    }
}
