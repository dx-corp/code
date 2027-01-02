//! A notebook as the `read` tool shows it.

use serde_json::Value;

/// Every cell in full, with its place and id. Outputs are left out and said to
/// be. `None` when this is not a notebook.
pub(super) fn notebook_text(text: &str) -> Option<String> {
    let notebook: Value = serde_json::from_str(text).ok()?;
    let cells = notebook.get("cells")?.as_array()?;
    let shown = cells.iter().enumerate().map(|(place, cell)| {
        let kind = cell.get("cell_type").and_then(Value::as_str);
        let id = cell.get("id").and_then(Value::as_str);
        let id = id.map(|id| format!(" (id: {id})")).unwrap_or_default();
        let source = match cell.get("source") {
            Some(Value::Array(lines)) => lines.iter().filter_map(Value::as_str).collect(),
            Some(Value::String(text)) => text.clone(),
            _ => String::new(),
        };
        let outputs = cell.get("outputs").and_then(Value::as_array);
        let hidden = if outputs.is_some_and(|outputs| !outputs.is_empty()) {
            "\n(its output is not shown)"
        } else {
            ""
        };
        let kind = kind.unwrap_or("code");
        format!("[{place}] {kind}{id}:\n{}{hidden}\n", source.trim_end())
    });
    Some(shown.collect::<Vec<_>>().join("\n"))
}
