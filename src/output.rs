// zigbeectl - CLI for operating a Zigbee2MQTT mesh and SLZB hardware
// Copyright (C) 2026 Mathias Uhl <mathiasuhl@gmx.de>
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.

//! Output rendering — a single dispatcher over the supported formats, modelled
//! on `unifictl`'s `render_response`. All formats operate on a
//! [`serde_json::Value`]; tabular formats extract rows from either a top-level
//! array or the object's `data`/`devices` array.

use anyhow::Result;
use clap::ValueEnum;
use regex::Regex;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum OutputFormat {
    /// Human-readable aligned table (default).
    #[default]
    Table,
    /// Compact JSON.
    Json,
    /// Comma-separated values.
    Csv,
    /// The raw value, pretty-printed JSON.
    Raw,
    /// JSON wrapped with lightweight metadata for LLM consumption.
    Llm,
}

/// Column / filter / sort options shared by the tabular formats.
#[derive(Debug, Default, Clone)]
pub struct RenderOpts {
    pub columns: Option<Vec<String>>,
    pub sort_by: Option<String>,
    pub filter: Option<String>,
    pub filter_regex: Option<String>,
}

/// Render `value` in the requested `format`. `default_columns` is the preferred
/// column set for table/csv output when the caller has one.
pub fn render(
    value: &Value,
    format: OutputFormat,
    opts: &RenderOpts,
    default_columns: &[&str],
) -> Result<()> {
    match format {
        OutputFormat::Raw => println!("{}", serde_json::to_string_pretty(value)?),
        OutputFormat::Json => println!("{}", serde_json::to_string(value)?),
        OutputFormat::Csv => print_csv(value, opts, default_columns)?,
        OutputFormat::Llm => print_llm(value)?,
        OutputFormat::Table => {
            if !print_table(value, opts, default_columns) {
                println!("{}", serde_json::to_string_pretty(value)?);
            }
        }
    }
    Ok(())
}

/// Extract the row array from a value, applying filters. Returns `None` when the
/// value is not naturally tabular (a scalar or a plain object with no row array).
pub fn rows(value: &Value, opts: &RenderOpts) -> Option<Vec<Value>> {
    let arr = match value {
        Value::Array(a) => a.clone(),
        Value::Object(o) => o
            .get("data")
            .or_else(|| o.get("devices"))
            .and_then(|v| v.as_array())
            .cloned()?,
        _ => return None,
    };

    let re = opts.filter_regex.as_ref().and_then(|p| Regex::new(p).ok());
    let needle = opts.filter.as_ref().map(|s| s.to_lowercase());

    let mut filtered: Vec<Value> = arr
        .into_iter()
        .filter(|row| {
            let hay = row.to_string();
            let by_sub = needle
                .as_ref()
                .map(|n| hay.to_lowercase().contains(n))
                .unwrap_or(true);
            let by_re = re.as_ref().map(|r| r.is_match(&hay)).unwrap_or(true);
            by_sub && by_re
        })
        .collect();

    if let Some(key) = &opts.sort_by {
        filtered.sort_by(|a, b| {
            let av = field_string(a, key);
            let bv = field_string(b, key);
            av.cmp(&bv)
        });
    }

    Some(filtered)
}

/// Choose the columns to display: explicit `--columns` wins, else the caller's
/// defaults filtered to those actually present, else the union of keys.
fn choose_columns(rows: &[Value], opts: &RenderOpts, default_columns: &[&str]) -> Vec<String> {
    if let Some(cols) = &opts.columns {
        return cols.clone();
    }
    if !default_columns.is_empty() {
        let present: Vec<String> = default_columns
            .iter()
            .filter(|c| rows.iter().any(|r| r.get(**c).is_some()))
            .map(|c| c.to_string())
            .collect();
        if !present.is_empty() {
            return present;
        }
    }
    // Fall back to the union of keys across rows, order-stable.
    let mut seen = Vec::new();
    for row in rows {
        if let Some(obj) = row.as_object() {
            for k in obj.keys() {
                if !seen.contains(k) {
                    seen.push(k.clone());
                }
            }
        }
    }
    seen
}

/// Print an aligned table. Returns false if the value is not tabular so the
/// caller can fall back to pretty JSON.
pub fn print_table(value: &Value, opts: &RenderOpts, default_columns: &[&str]) -> bool {
    let Some(rows) = rows(value, opts) else {
        return false;
    };
    if rows.is_empty() {
        println!("(no rows)");
        return true;
    }
    let columns = choose_columns(&rows, opts, default_columns);
    if columns.is_empty() {
        return false;
    }

    // Widths in character counts (Rust's `{:width$}` pads by chars, not bytes),
    // so multi-byte friendly names stay aligned.
    let mut widths: Vec<usize> = columns.iter().map(|c| c.chars().count()).collect();
    let mut table: Vec<Vec<String>> = Vec::with_capacity(rows.len());
    for row in &rows {
        let cells: Vec<String> = columns.iter().map(|c| field_string(row, c)).collect();
        for (i, cell) in cells.iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count());
        }
        table.push(cells);
    }

    // Header
    let header: Vec<String> = columns
        .iter()
        .enumerate()
        .map(|(i, c)| format!("{:width$}", c.to_uppercase(), width = widths[i]))
        .collect();
    println!("{}", header.join("  "));

    for cells in table {
        let line: Vec<String> = cells
            .iter()
            .enumerate()
            .map(|(i, cell)| format!("{cell:width$}", width = widths[i]))
            .collect();
        println!("{}", line.join("  "));
    }
    true
}

fn print_csv(value: &Value, opts: &RenderOpts, default_columns: &[&str]) -> Result<()> {
    let Some(rows) = rows(value, opts) else {
        // Non-tabular: emit compact JSON so the pipe still gets something.
        println!("{}", serde_json::to_string(value)?);
        return Ok(());
    };
    let columns = choose_columns(&rows, opts, default_columns);
    let mut wtr = csv::Writer::from_writer(std::io::stdout());
    wtr.write_record(&columns)?;
    for row in &rows {
        let record: Vec<String> = columns.iter().map(|c| field_string(row, c)).collect();
        wtr.write_record(&record)?;
    }
    wtr.flush()?;
    Ok(())
}

fn print_llm(value: &Value) -> Result<()> {
    let (data_type, item_count) = match value {
        Value::Array(a) => ("array", a.len()),
        Value::Object(o) => o
            .get("data")
            .or_else(|| o.get("devices"))
            .and_then(|v| v.as_array())
            .map(|a| ("collection", a.len()))
            .unwrap_or(("object", 1)),
        _ => ("scalar", 1),
    };
    let est_tokens = serde_json::to_string(value)?.len() / 4;
    let wrapped = serde_json::json!({
        "llm_metadata": {
            "data_type": data_type,
            "item_count": item_count,
            "estimated_tokens": est_tokens,
        },
        "data": value,
    });
    println!("{}", serde_json::to_string_pretty(&wrapped)?);
    Ok(())
}

/// Render a single field of a row as a display string. Nested objects/arrays are
/// compacted to JSON; scalars are shown bare.
pub fn field_string(row: &Value, key: &str) -> String {
    match row.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> Value {
        json!([
            {"ieee_address": "0x1", "type": "Router", "interview_completed": true},
            {"ieee_address": "0x2", "type": "EndDevice", "interview_completed": false},
        ])
    }

    #[test]
    fn rows_from_top_level_array() {
        let r = rows(&sample(), &RenderOpts::default()).unwrap();
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn rows_from_data_wrapper() {
        let v = json!({"data": [{"a": 1}]});
        assert_eq!(rows(&v, &RenderOpts::default()).unwrap().len(), 1);
    }

    #[test]
    fn scalar_is_not_tabular() {
        assert!(rows(&json!("hello"), &RenderOpts::default()).is_none());
    }

    #[test]
    fn substring_filter_narrows_rows() {
        let opts = RenderOpts {
            filter: Some("EndDevice".into()),
            ..Default::default()
        };
        let r = rows(&sample(), &opts).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0]["ieee_address"], "0x2");
    }

    #[test]
    fn regex_filter_narrows_rows() {
        let opts = RenderOpts {
            filter_regex: Some("0x1".into()),
            ..Default::default()
        };
        let r = rows(&sample(), &opts).unwrap();
        assert_eq!(r.len(), 1);
    }

    #[test]
    fn sort_by_orders_rows() {
        let opts = RenderOpts {
            sort_by: Some("type".into()),
            ..Default::default()
        };
        let r = rows(&sample(), &opts).unwrap();
        assert_eq!(r[0]["type"], "EndDevice");
    }

    #[test]
    fn default_columns_filtered_to_present() {
        let r = rows(&sample(), &RenderOpts::default()).unwrap();
        let cols = choose_columns(&r, &RenderOpts::default(), &["ieee_address", "missing"]);
        assert_eq!(cols, vec!["ieee_address"]);
    }

    #[test]
    fn field_string_handles_types() {
        let row = json!({"s": "x", "b": true, "n": 5, "nested": {"k": 1}});
        assert_eq!(field_string(&row, "s"), "x");
        assert_eq!(field_string(&row, "b"), "true");
        assert_eq!(field_string(&row, "n"), "5");
        assert_eq!(field_string(&row, "missing"), "");
        assert!(field_string(&row, "nested").contains("\"k\""));
    }

    #[test]
    fn table_renders_without_panicking() {
        // Just exercise the code path; output goes to stdout.
        assert!(print_table(
            &sample(),
            &RenderOpts::default(),
            &["ieee_address", "type"]
        ));
        assert!(!print_table(&json!(3), &RenderOpts::default(), &[]));
    }
}
