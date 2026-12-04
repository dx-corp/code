//! Decode visible MCP time-series results without reading app-only metadata.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use super::{
    ChartSeries, MAX_COLUMNS, MAX_LABEL_BYTES, MAX_ROWS, MAX_TEXT_BYTES, ToolChart, chart_number,
    formats::{Points, SeriesLayout, formats},
    parse_time,
};
use serde_json::Value;

pub(super) fn is_unavailable_result(value: &Value) -> bool {
    ["isError", "truncated"]
        .into_iter()
        .any(|key| value.get(key).and_then(Value::as_bool) == Some(true))
}

pub(super) fn is_incomplete_text(text: &str) -> bool {
    let markers = &formats().text.incomplete;
    markers
        .contains
        .iter()
        .any(|marker| text.contains(marker.as_str()))
        || text.lines().any(|line| {
            let line = line.trim_start();
            markers
                .line_prefixes
                .iter()
                .any(|prefix| line.starts_with(prefix.as_str()))
                || markers.lines_with.iter().any(|marker| {
                    line.starts_with(marker.prefix.as_str())
                        && line.contains(marker.contains.as_str())
                })
        })
}

pub(super) fn content_text(content: &Value) -> Option<Cow<'_, str>> {
    if let Some(text) = content.as_str() {
        return Some(Cow::Borrowed(text));
    }
    let blocks = content.as_array()?;
    if blocks.len() > MAX_COLUMNS {
        return None;
    }
    let mut text = String::new();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        let body = block.get("text")?.as_str()?;
        let separator = usize::from(!text.is_empty());
        if text
            .len()
            .saturating_add(body.len())
            .saturating_add(separator)
            > MAX_TEXT_BYTES
        {
            return None;
        }
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(body);
    }
    (!text.is_empty()).then_some(Cow::Owned(text))
}

/// The charted table of a trends result: its current period when it compares
/// periods. `None` when a comparison lacks its current period.
fn current_period(text: &str) -> Option<&str> {
    let format = &formats().text;
    match text.strip_prefix(format.comparison_previous_heading.as_str()) {
        Some(comparison) => Some(
            comparison
                .split_once(format.comparison_current_heading.as_str())?
                .1,
        ),
        None => Some(text),
    }
}

/// Strip only declared footer sections so a ragged row cannot be mistaken for a notice.
pub(super) fn pipe_table_body(text: &str) -> Option<(&str, bool)> {
    let format = &formats().text;
    let text = current_period(text)?;
    let mut sections = text.split("\n\n");
    let table = sections.next()?;
    let mut partial_buckets = false;
    for section in sections {
        let section = section.trim();
        if section.starts_with(format.open_bucket_note.as_str()) && !section.contains('\n') {
            partial_buckets = true;
        } else if format.ignorable_sections.iter().any(|ignorable| {
            section.starts_with(ignorable.heading.as_str())
                && section
                    .lines()
                    .skip(1)
                    .all(|line| line.starts_with(ignorable.item_prefix.as_str()))
        }) {
            continue;
        } else if parse_chart_section(section).is_none() {
            return None;
        }
    }
    Some((table, partial_buckets))
}

pub(super) fn chart_data(text: &str) -> Option<Value> {
    text.split("\n\n").find_map(parse_chart_section)
}

pub(super) fn has_partial_bucket_note(text: &str) -> bool {
    let note = formats().text.open_bucket_note.as_str();
    text.lines().any(|line| line.starts_with(note))
}

pub(super) fn is_trends_text(text: &str) -> bool {
    let format = &formats().text;
    let text = text.trim_start();
    if text.starts_with(format.comparison_previous_heading.as_str()) {
        return current_period(text)
            .is_some_and(|current| current.starts_with(&format.trends_header()));
    }
    text.starts_with(&format.trends_header())
}

fn parse_chart_section(section: &str) -> Option<Value> {
    let (preamble, json) = section.split_once('\n')?;
    preamble
        .starts_with(formats().text.chart_data_preamble.as_str())
        .then_some(())?;
    let decoded: Value = serde_json::from_str(json).ok()?;
    decoded
        .get(formats().text.chart_data_items.as_str())?
        .as_array()?;
    Some(decoded)
}

/// Decode the first declared series layout whose items key the value has.
pub(super) fn from_series(value: &Value) -> Option<ToolChart> {
    let (layout, items) = formats()
        .series
        .iter()
        .find_map(|layout| Some((layout, value.get(layout.items.as_str())?)))?;
    let items = items.as_array()?;
    if !(1..=MAX_COLUMNS).contains(&items.len()) {
        return None;
    }

    let mut axis = BTreeSet::new();
    let mut utc_axis = true;
    let mut columns = Vec::new();
    for item in items {
        if layout.skip_when.iter().any(|skip| {
            item.get(skip.field.as_str()).and_then(Value::as_str) == Some(skip.equals.as_str())
        }) {
            continue;
        }
        let name = series_name(item, layout)?;
        let pairs: Vec<_> = match &layout.points {
            Points::Pairs { field } => {
                let data = item.get(field.as_str())?.as_array()?;
                if data.len() > MAX_ROWS {
                    return None;
                }
                data.iter()
                    .map(|point| match point.as_array()?.as_slice() {
                        [time, number] => Some((time, number)),
                        _ => None,
                    })
                    .collect::<Option<_>>()?
            }
            Points::Parallel { times, values } => {
                let data = item.get(values.as_str())?.as_array()?;
                if data.len() > MAX_ROWS {
                    return None;
                }
                let times = item.get(times.as_str())?.as_array()?;
                if times.len() != data.len() {
                    return None;
                }
                times.iter().zip(data).collect()
            }
        };
        let mut points = BTreeMap::new();
        let mut zoned = true;
        for (timestamp, number) in pairs {
            let (time, explicit_zone) = parse_time(timestamp.as_str()?)?;
            if points.insert(time, chart_number(number)?).is_some() {
                return None;
            }
            zoned &= explicit_zone;
        }
        if points.values().flatten().take(2).count() < 2 {
            continue;
        }
        axis.extend(points.keys().copied());
        if axis.len() > MAX_ROWS {
            return None;
        }
        utc_axis &= zoned;
        columns.push((name, points));
    }

    let axis: Vec<_> = axis.into_iter().collect();
    let series: Vec<_> = columns
        .into_iter()
        .filter_map(|(name, points)| {
            let values = axis
                .iter()
                .map(|time| points.get(time).copied().flatten())
                .collect();
            ChartSeries::from_values(&name, values)
        })
        .collect();
    if series
        .iter()
        .map(|entry| &entry.name)
        .collect::<BTreeSet<_>>()
        .len()
        != series.len()
    {
        return None;
    }
    ToolChart::from_ordered_series(axis, utc_axis, series)
}

fn series_name(value: &Value, layout: &SeriesLayout) -> Option<String> {
    let label = layout
        .label_fields
        .iter()
        .filter_map(|field| value.get(field.as_str())?.as_str())
        .find(|label| !label.trim().is_empty())?;
    if label.len() > MAX_LABEL_BYTES {
        return None;
    }
    let breakdown = layout
        .breakdown_field
        .as_deref()
        .and_then(|field| value.get(field)?.as_str());
    let name = match breakdown {
        Some(breakdown) if !breakdown.is_empty() && breakdown != label => {
            if label
                .len()
                .saturating_add(breakdown.len())
                .saturating_add(3)
                > MAX_LABEL_BYTES
            {
                return None;
            }
            format!("{label} ({breakdown})")
        }
        _ => label.to_string(),
    };
    Some(name)
}
