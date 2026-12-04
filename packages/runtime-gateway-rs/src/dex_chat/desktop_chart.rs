//! Bounded chart presentation for native desktop tool results.

use maestro_dex_host::dex_loop::{Output, OutputBlock};
use maestro_local_host::tool_chart::{ToolChart, mcp_chart_source};
use serde_json::{Value, json};

const MAX_CHART_BYTES: usize = 12 * 1024;

pub(super) fn project(
    call_id: &str,
    tool_name: &str,
    args: Option<&Value>,
    output: &Output,
) -> Option<Value> {
    let code_mode = tool_name == "codemode";
    let source = if code_mode {
        "codemode"
    } else {
        mcp_chart_source(tool_name)?
    };
    let raw = match output {
        Output::Text(text) => text,
        Output::Blocks(blocks) if code_mode => {
            return blocks.iter().rev().find_map(|block| match block {
                OutputBlock::Text { text } => project_text(call_id, source, args, text.as_str()),
                OutputBlock::Image { .. } => None,
            });
        }
        _ => return None,
    };
    project_text(call_id, source, args, raw)
}

fn project_text(call_id: &str, source: &str, args: Option<&Value>, raw: &str) -> Option<Value> {
    if raw.len() > MAX_CHART_BYTES {
        return None;
    }
    let chart = ToolChart::from_result(raw, None)?;
    let date_only = chart
        .axis
        .iter()
        .all(|time| time.time() == chrono::NaiveTime::MIN);
    let time_format = if date_only {
        "%Y-%m-%d"
    } else {
        "%Y-%m-%d %H:%M:%S%.f"
    };
    let axis: Vec<_> = chart
        .axis
        .iter()
        .map(|time| {
            [
                json!(time.timestamp_micros()),
                json!(time.format(time_format).to_string()),
            ]
        })
        .collect();
    let series: Vec<_> = chart
        .plotted()
        .iter()
        .map(|series| json!({ "name": series.name, "values": series.values }))
        .collect();
    let projection = json!({
        "callId": call_id,
        "source": source,
        "axis": axis,
        "dateOnly": date_only,
        "utcAxis": chart.utc_axis,
        "series": series,
        "omittedOpenBuckets": chart.omitted_open_buckets,
        "omittedSeries": chart.omitted_series(),
        "args": args,
        "raw": raw,
    });
    (projection.to_string().len() <= MAX_CHART_BYTES).then_some(projection)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRENDS: &str = "Date|turns\n2026-11-15|5\n2026-11-16|N/A\n2026-11-17|11\n2026-11-18 (partial)|2\n\nNote: rows marked \"(partial)\" cover an interval that is still in progress.";

    #[test]
    fn projects_posthog_tool_and_code_mode_with_shared_terminal_semantics() {
        let direct = Output::Text(TRENDS.to_owned());
        let script = Output::Blocks(vec![OutputBlock::Text {
            text: TRENDS.to_owned(),
        }]);
        for (tool, output) in [
            ("mcp__plugin_posthog_posthog__posthog_exec", &direct),
            ("codemode", &script),
        ] {
            let args = json!({"query": "turns"});
            let chart = project("call-1", tool, Some(&args), output).unwrap();
            assert_eq!(chart["series"][0]["values"], json!([5.0, null, 11.0]));
            assert_eq!(chart["axis"][2][1], "2026-11-17");
            assert_eq!(chart["omittedOpenBuckets"], 1);
            assert_eq!(chart["args"], args);
            assert_eq!(chart["raw"], TRENDS);
        }
    }

    #[test]
    fn chart_sources_come_from_the_declared_formats() {
        let table = Output::Text(TRENDS.to_owned());
        for tool in ["mcp__posthog__exec", "mcp__plugin_PostHog-eu__query"] {
            let source = mcp_chart_source(tool).unwrap();
            let chart = project("a", tool, None, &table).unwrap();
            assert_eq!(chart["source"], source);
        }
        // A segment must match whole, and only MCP tools are sources.
        for tool in ["mcp__posthogx__exec", "posthog", "mcp__github__list"] {
            assert!(mcp_chart_source(tool).is_none());
            assert!(project("a", tool, None, &table).is_none());
        }
    }

    #[test]
    fn unavailable_and_unrelated_results_have_no_projection() {
        let table = Output::Text(TRENDS.to_owned());
        assert!(project("a", "shell", None, &table).is_none());
        let preview = Output::Text(format!(
            "{TRENDS}\n[SQL result preview: Showing 3 of 4 rows.]"
        ));
        assert!(project("a", "mcp__posthog__exec", None, &preview).is_none());
        let large_args = json!({"code": "x".repeat(MAX_CHART_BYTES)});
        assert!(project("a", "codemode", Some(&large_args), &table).is_none());
    }
}
