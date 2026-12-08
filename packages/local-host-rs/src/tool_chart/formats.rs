//! The declared result formats in `formats.toml`, loaded once.

use serde::Deserialize;
use std::sync::LazyLock;

static FORMATS: LazyLock<Formats> = LazyLock::new(|| {
    toml::from_str(include_str!("formats.toml")).expect("tool_chart/formats.toml is valid")
});

pub(super) fn formats() -> &'static Formats {
    &FORMATS
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Formats {
    pub sources: Vec<Source>,
    pub text: TextFormat,
    pub series: Vec<SeriesLayout>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Source {
    pub id: String,
    pub mcp_server_segment: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TextFormat {
    pub trends_time_column: String,
    pub trends_missing_cell: String,
    pub comparison_previous_heading: String,
    pub comparison_current_heading: String,
    pub open_bucket_note: String,
    pub open_bucket_row_suffix: String,
    pub chart_data_preamble: String,
    pub chart_data_items: String,
    pub displayed_decimals: u8,
    pub ignorable_sections: Vec<IgnorableSection>,
    pub incomplete: IncompleteMarkers,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IgnorableSection {
    pub heading: String,
    pub item_prefix: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IncompleteMarkers {
    pub contains: Vec<String>,
    pub line_prefixes: Vec<String>,
    pub lines_with: Vec<LineMarker>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LineMarker {
    pub prefix: String,
    pub contains: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SeriesLayout {
    pub items: String,
    pub label_fields: Vec<String>,
    #[serde(default)]
    pub breakdown_field: Option<String>,
    #[serde(default)]
    pub skip_when: Vec<FieldEquals>,
    pub points: Points,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FieldEquals {
    pub field: String,
    pub equals: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Points {
    /// One array of `[time, value]` pairs.
    Pairs { field: String },
    /// Equal-length arrays of times and values.
    Parallel { times: String, values: String },
}

impl TextFormat {
    /// A trends table's header row starts with this.
    pub fn trends_header(&self) -> String {
        format!("{}|", self.trends_time_column)
    }
}

impl Source {
    pub fn matches_mcp_tool(&self, tool_name: &str) -> bool {
        tool_name
            .strip_prefix("mcp__")
            .and_then(|name| name.split_once("__"))
            .is_some_and(|(server, _)| {
                server
                    .split(['_', '-', ':'])
                    .any(|segment| segment.eq_ignore_ascii_case(&self.mcp_server_segment))
            })
    }
}
