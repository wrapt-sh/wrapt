//! Rendering results: pretty JSON, ndjson and aligned tables.

use serde_json::Value;

use crate::config::Format;

/// What a result looks like, which decides its table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// No table: JSON in every format.
    Plain,
    /// `wrapt.whoami`.
    Whoami,
    /// `wrapt.get`.
    Get,
    /// `links.list`.
    Links,
    /// `tools/list`.
    Tools,
    /// `thread list`.
    ThreadList,
    /// `thread show`.
    ThreadShow,
    /// `thread usage`.
    ThreadUsage,
    /// `thread brief`: a table is the context text itself.
    ThreadBrief,
    /// `pool list`.
    PoolList,
    /// A thread after `start`, `resume`, `suspend` or `finish`: one line.
    ThreadAction,
    /// A thread after `handover`: one line.
    ThreadHandover,
    /// `thread logs`.
    ThreadLogs,
    /// `pool show`.
    PoolShow,
    /// A bucket after a pool action: one line.
    PoolAction,
    /// `runner list`.
    RunnerList,
    /// `runner show`.
    RunnerShow,
    /// A profile or default after a runner action: one line.
    RunnerAction,
    /// `runner secret list`.
    RunnerSecrets,
    /// `runner secret set` or `delete`: one line.
    RunnerSecretAction,
    /// A list of rows with these `(header, path)` columns (`wrapt loop list`).
    Columns(&'static [(&'static str, &'static str)]),
    /// One document as `field  value` rows with these `(label, path)` fields.
    Fields(&'static [(&'static str, &'static str)]),
    /// Key fields followed by a complete multiline text field in table mode.
    FieldsAndText(&'static [(&'static str, &'static str)], &'static str),
    /// A complete text field in table mode; JSON formats retain the original document.
    Text(&'static str),
    /// The privacy registry (`admin privacy ropa`): Markdown in table and markdown modes.
    Ropa,
}

/// The list inside a list-shaped result: `items`, or `tools` for `tools/list`.
fn list(value: &Value) -> Option<&Vec<Value>> {
    value
        .get("items")
        .or_else(|| value.get("tools"))
        .or_else(|| value.get("events"))
        .or_else(|| value.get("rows"))
        .and_then(Value::as_array)
}

fn compact(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

/// The text to print (ending in a newline, or empty for `null`).
#[must_use]
pub fn render(format: Format, shape: Shape, value: &Value) -> String {
    if value.is_null() {
        return String::new();
    }
    let mut text = match format {
        Format::Json => pretty(value),
        Format::Ndjson => match list(value) {
            Some(items) => items.iter().map(compact).collect::<Vec<_>>().join("\n"),
            None => compact(value),
        },
        Format::Table | Format::Md => match table(shape, value) {
            Some(table) => table,
            None => pretty(value),
        },
    };
    let full_text = format == Format::Table
        && matches!(
            shape,
            Shape::Text(_) | Shape::FieldsAndText(_, _) | Shape::Ropa
        );
    if !text.is_empty() && !(full_text && text.ends_with('\n')) {
        text.push('\n');
    }
    text
}

/// A cell: strings as they are, `null` empty, other values as compact JSON.
pub(crate) fn cell(value: Option<&Value>) -> String {
    let text = match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) if a.iter().all(Value::is_string) => a
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(","),
        Some(other) => compact(other),
    };
    // One line per row, whatever the text holds.
    text.lines().next().unwrap_or("").trim().to_owned()
}

pub(crate) fn path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(value, |v, key| v.get(key))
}

pub(crate) fn columns(items: &[Value], spec: &[(&str, &str)]) -> String {
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|item| spec.iter().map(|(_, p)| cell(path(item, p))).collect())
        .collect();
    let headers: Vec<String> = spec.iter().map(|(h, _)| (*h).to_owned()).collect();
    align(&headers, &rows)
}

/// Pads every column to its widest cell; the last column is not padded.
pub(crate) fn align(headers: &[String], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, c) in row.iter().enumerate() {
            widths[i] = widths[i].max(c.chars().count());
        }
    }
    let line = |cells: &[String]| {
        let last = cells.len().saturating_sub(1);
        cells
            .iter()
            .enumerate()
            .map(|(i, c)| {
                if i == last {
                    c.clone()
                } else {
                    format!("{c:<width$}", width = widths[i])
                }
            })
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_owned()
    };
    let mut out = vec![line(headers)];
    out.extend(rows.iter().map(|r| line(r)));
    out.join("\n")
}

fn table(shape: Shape, value: &Value) -> Option<String> {
    match shape {
        Shape::Plain => None,
        Shape::Ropa => Some(ropa_markdown(value)),
        Shape::Text(p) => Some(path(value, p)?.as_str()?.to_owned()),
        Shape::FieldsAndText(spec, p) => {
            let mut out = table(Shape::Fields(spec), value)?;
            if let Some(text) = path(value, p).and_then(Value::as_str)
                && !text.is_empty()
            {
                out.push_str("\n\n");
                out.push_str(text);
            }
            Some(out)
        }
        Shape::Columns(spec) => {
            let mut out = columns(list(value)?, spec);
            let cursor = cell(value.get("next_cursor"));
            if !cursor.is_empty() {
                out.push_str("\n(more) pass `--cursor ");
                out.push_str(&cursor);
                out.push('`');
            }
            Some(out)
        }
        Shape::Fields(spec) => {
            let rows: Vec<Vec<String>> = spec
                .iter()
                .filter_map(|(label, p)| {
                    let c = cell(path(value, p));
                    (!c.is_empty()).then(|| vec![(*label).to_owned(), c])
                })
                .collect();
            Some(align(&["field".to_owned(), "value".to_owned()], &rows))
        }
        Shape::Whoami => {
            let rows: Vec<Vec<String>> = [
                ("user", "user.handle"),
                ("name", "user.display_name"),
                ("role", "user.role"),
                ("kind", "kind"),
                ("scopes", "scopes"),
                ("data_classes", "data_classes"),
                ("toolsets", "toolsets"),
                ("agent", "agent"),
            ]
            .iter()
            .filter_map(|(label, p)| {
                let c = cell(path(value, p));
                (!c.is_empty()).then(|| vec![(*label).to_owned(), c])
            })
            .collect();
            Some(align(&["field".to_owned(), "value".to_owned()], &rows))
        }
        Shape::Get => Some(columns(
            list(value)?,
            &[
                ("REF", "ref"),
                ("STATE", "state"),
                ("MODULE", "module"),
                ("TYPE", "type"),
                ("CHIP", "chip_state"),
                ("TITLE", "title"),
            ],
        )),
        Shape::Links => {
            let mut out = columns(
                list(value)?,
                &[
                    ("KIND", "kind"),
                    ("DIR", "direction"),
                    ("REF", "other.ref"),
                    ("STATE", "other.state"),
                    ("TITLE", "other.title"),
                    ("CREATED", "created_at"),
                ],
            );
            let cursor = cell(value.get("next_cursor"));
            if !cursor.is_empty() {
                out.push_str("\n(more) next cursor: ");
                out.push_str(&cursor);
                out.push_str(" (pass `--cursor ");
                out.push_str(&cursor);
                out.push_str("`)");
            }
            Some(out)
        }
        Shape::Tools => Some(columns(
            list(value)?,
            &[("NAME", "name"), ("DESCRIPTION", "description")],
        )),
        Shape::ThreadList
        | Shape::ThreadShow
        | Shape::ThreadUsage
        | Shape::ThreadBrief
        | Shape::PoolList
        | Shape::ThreadAction
        | Shape::ThreadHandover
        | Shape::ThreadLogs
        | Shape::PoolShow
        | Shape::PoolAction => crate::threads::table(shape, value),
        Shape::RunnerList
        | Shape::RunnerShow
        | Shape::RunnerAction
        | Shape::RunnerSecrets
        | Shape::RunnerSecretAction => crate::runner_profiles::table(shape, value),
    }
}

/// A Markdown table cell: one line, no pipes.
fn md_cell(value: Option<&Value>) -> String {
    let text = match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .map(|s| format!("`{s}`"))
            .collect::<Vec<_>>()
            .join(", "),
        Some(Value::Bool(b)) => (if *b { "yes" } else { "no" }).to_owned(),
        Some(other) => compact(other),
    };
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('|', "\\|")
}

fn md_table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let mut out = format!("| {} |\n", headers.join(" | "));
    out.push_str(&format!("|{}\n", " --- |".repeat(headers.len())));
    for row in rows {
        out.push_str(&format!("| {} |\n", row.join(" | ")));
    }
    out
}

/// The Record of Processing Activities as Markdown: one section per module with its data
/// categories (purpose, legal basis, grant class, stores) and a retention table (default and
/// enforcement), then the activities an administrator switches on and off.
pub(crate) fn ropa_markdown(value: &Value) -> String {
    let mut out = String::from("# Record of Processing Activities\n");
    let modules = value
        .get("modules")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    for module in modules {
        let name = md_cell(module.get("module"));
        out.push_str(&format!("\n## {name}\n\n"));
        let handler = if module.get("has_handler").and_then(Value::as_bool) == Some(true) {
            "yes".to_owned()
        } else {
            format!("no ({})", md_cell(module.get("no_handler_reason")))
        };
        out.push_str(&format!(
            "Phase: {}. Privacy handler: {handler}.\n",
            md_cell(module.get("phase"))
        ));
        let categories = module
            .get("categories")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        if !categories.is_empty() {
            out.push_str("\n### Data categories\n\n");
            let rows: Vec<Vec<String>> = categories
                .iter()
                .map(|c| {
                    [
                        "category",
                        "purpose",
                        "legal_basis",
                        "grant_class",
                        "stores",
                    ]
                    .iter()
                    .map(|k| md_cell(c.get(*k)))
                    .collect()
                })
                .collect();
            out.push_str(&md_table(
                &[
                    "Category",
                    "Purpose",
                    "Legal basis",
                    "Grant class",
                    "Stores",
                ],
                &rows,
            ));
        }
        let not_personal = md_cell(module.get("not_personal"));
        if !not_personal.is_empty() {
            out.push_str(&format!("\nHolds no personal data: {not_personal}.\n"));
        }
        let retention = module
            .get("retention")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        if !retention.is_empty() {
            out.push_str("\n### Retention\n\n");
            let rows: Vec<Vec<String>> = retention
                .iter()
                .map(|r| {
                    [
                        "rule",
                        "category",
                        "data",
                        "default",
                        "enforcement",
                        "overridable",
                    ]
                    .iter()
                    .map(|k| md_cell(r.get(*k)))
                    .collect()
                })
                .collect();
            out.push_str(&md_table(
                &[
                    "Rule",
                    "Category",
                    "Data",
                    "Default",
                    "Enforcement",
                    "Overridable",
                ],
                &rows,
            ));
        }
    }
    let activities = value
        .get("activities")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    if !activities.is_empty() {
        out.push_str("\n## Activities with a switch\n\n");
        let rows: Vec<Vec<String>> = activities
            .iter()
            .map(|a| {
                [
                    "label",
                    "module",
                    "purpose",
                    "legal_basis",
                    "data",
                    "grant_class",
                    "state",
                ]
                .iter()
                .map(|k| md_cell(a.get(*k)))
                .collect()
            })
            .collect();
        out.push_str(&md_table(
            &[
                "Activity",
                "Module",
                "Purpose",
                "Legal basis",
                "Data",
                "Grant class",
                "State",
            ],
            &rows,
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn ndjson_writes_one_line_per_item_and_one_otherwise() {
        let v = json!({"items": [{"a": 1}, {"a": 2}]});
        assert_eq!(
            render(Format::Ndjson, Shape::Plain, &v),
            "{\"a\":1}\n{\"a\":2}\n"
        );
        let v = json!({"a": {"b": 1}});
        assert_eq!(
            render(Format::Ndjson, Shape::Plain, &v),
            "{\"a\":{\"b\":1}}\n"
        );
        assert_eq!(
            render(Format::Ndjson, Shape::Plain, &json!({"items": []})),
            ""
        );
    }

    #[test]
    fn tables_align_and_trim() {
        let v = json!({"items": [
            {"ref": "WG-1", "state": "ok", "title": "A\nsecond line"},
            {"ref": "WG-22", "state": "missing"}
        ]});
        let t = render(Format::Table, Shape::Get, &v);
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines[0], "REF    STATE    MODULE  TYPE  CHIP  TITLE");
        assert_eq!(lines[1], "WG-1   ok                           A");
        assert_eq!(lines[2], "WG-22  missing");
    }

    #[test]
    fn a_table_without_a_shape_is_pretty_json() {
        let t = render(Format::Table, Shape::Plain, &json!({"a": 1}));
        assert_eq!(t, "{\n  \"a\": 1\n}\n");
    }

    #[test]
    fn a_links_table_shows_the_cursor_on_ordinary_pagination() {
        let v = json!({
            "items": [{"kind": "relates", "direction": "out", "other": {"ref": "WG-2"}}],
            "truncated": false,
            "next_cursor": "abc123"
        });
        let t = render(Format::Table, Shape::Links, &v);
        assert!(t.contains("abc123"), "{t}");
        assert!(t.contains("--cursor abc123"), "{t}");
        let last = json!({"items": [], "truncated": false, "next_cursor": null});
        assert!(!render(Format::Table, Shape::Links, &last).contains("cursor"));
    }
}
