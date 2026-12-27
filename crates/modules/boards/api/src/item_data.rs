//! Per-kind validation of an item's type data `d` and style `s`, shared by every writer that
//! takes data from outside the editor (the agent batch validator and the patch path; plan BD7a,
//! ADR-0100 "As built"). The conventions per kind:
//!
//! | Kind | `d` |
//! |---|---|
//! | `stroke` | `pts` (flat `[x0,y0,x1,y1,...]`, even count, at most 2,000 numbers), `bw` and `bh` (positive base space) |
//! | `table` | `cells` (rectangular rows, 1-20 by 1-20, cell at most 500 chars, all cells at most 8,000), `widths` optional |
//! | `embed` | `url` (http or https, at most 2,000), `title` (200), `description` (500), `site` (100) |
//! | `file` | `file` (files service id), `name` (255), `size`, `mime` (100) |
//! | any | `tags`: at most 10 strings of at most 24 characters |
//!
//! Whatever the kind, the serialized `d` and `s` together stay within [`MAX_ITEM_DATA_CHARS`],
//! so one item always fits into a 24,000-character read page (ADR-0103).

use serde_json::{Map, Value};
use wrapt_core::FieldError;

/// Most serialized characters of `d` plus `s` of one item.
pub const MAX_ITEM_DATA_CHARS: usize = 16_000;
/// Most serialized characters of `d`, `s` and the text of one item together, so that one item
/// and the envelope of its read page stay under the 24,000-character page of ADR-0103.
pub const MAX_ITEM_TOTAL_CHARS: usize = 22_000;
/// Most numbers in a stroke's `pts` (1,000 points).
pub const MAX_STROKE_NUMBERS: usize = 2_000;
/// Most rows and most columns of a table.
pub const MAX_TABLE_SIDE: usize = 20;
/// Most characters of one table cell.
pub const MAX_CELL_CHARS: usize = 500;
/// Most characters of all table cells together.
pub const MAX_TABLE_CHARS: usize = 8_000;
/// Most characters of an embed URL.
pub const MAX_URL_CHARS: usize = 2_000;
/// Most tags on an item.
pub const MAX_TAGS: usize = 10;
/// Most characters of a tag.
pub const MAX_TAG_CHARS: usize = 24;

/// The values of `s.shape`: the fifteen engine shapes plus `pill`
/// (`packages/board-engine/src/painter/paint-item.ts`).
pub const SHAPE_KINDS: &[&str] = &[
    "rect",
    "roundrect",
    "ellipse",
    "diamond",
    "triangle",
    "parallelogram",
    "hexagon",
    "star",
    "cylinder",
    "arrow",
    "callout",
    "process",
    "decision",
    "terminator",
    "document",
    "pill",
];

/// Whether `url` is an absolute `http` or `https` URL a card may keep: a host, no whitespace or
/// control characters, no user information.
#[must_use]
pub fn is_http_url(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &url[8..]
    } else if lower.starts_with("http://") {
        &url[7..]
    } else {
        return false;
    };
    if rest.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    !authority.is_empty() && !authority.contains('@') && !authority.starts_with(':')
}

fn problem(out: &mut Vec<FieldError>, pointer: String, code: &str, message: impl Into<String>) {
    out.push(FieldError::new(pointer, code, message));
}

fn chars(v: &Value) -> Option<usize> {
    v.as_str().map(|s| s.chars().count())
}

fn finite(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite())
}

fn check_string(
    out: &mut Vec<FieldError>,
    d: &Map<String, Value>,
    at: &str,
    key: &str,
    max: usize,
) {
    match d.get(key) {
        None | Some(Value::Null) => {}
        Some(v) => match chars(v) {
            Some(n) if n <= max => {}
            Some(_) => problem(
                out,
                format!("{at}/d/{key}"),
                "too_long",
                format!("at most {max} characters"),
            ),
            None => problem(out, format!("{at}/d/{key}"), "invalid", "must be a string"),
        },
    }
}

/// Checks a list of tags at `pointer`: at most [`MAX_TAGS`] non-empty strings of at most
/// [`MAX_TAG_CHARS`] characters.
pub fn check_tags(out: &mut Vec<FieldError>, pointer: &str, tags: &Value) {
    let Some(list) = tags.as_array() else {
        problem(
            out,
            pointer.to_owned(),
            "invalid",
            "tags are an array of strings",
        );
        return;
    };
    if list.len() > MAX_TAGS {
        problem(
            out,
            pointer.to_owned(),
            "too_many",
            format!("at most {MAX_TAGS} tags"),
        );
    }
    for (n, tag) in list.iter().enumerate() {
        match tag.as_str() {
            None => problem(
                out,
                format!("{pointer}/{n}"),
                "invalid",
                "a tag is a string",
            ),
            Some(t) if t.trim().is_empty() => {
                problem(
                    out,
                    format!("{pointer}/{n}"),
                    "invalid",
                    "a tag is not empty",
                );
            }
            Some(t) if t.chars().count() > MAX_TAG_CHARS => problem(
                out,
                format!("{pointer}/{n}"),
                "too_long",
                format!("at most {MAX_TAG_CHARS} characters"),
            ),
            Some(_) => {}
        }
    }
}

fn check_stroke(
    out: &mut Vec<FieldError>,
    s: &Map<String, Value>,
    d: &Map<String, Value>,
    at: &str,
    require: bool,
) {
    match d.get("pts") {
        None if require => problem(
            out,
            format!("{at}/d/pts"),
            "required",
            "a stroke needs `pts`",
        ),
        None => {}
        Some(Value::Array(pts)) => {
            if pts.is_empty() || pts.len() % 2 != 0 || pts.iter().any(|n| finite(n).is_none()) {
                problem(
                    out,
                    format!("{at}/d/pts"),
                    "invalid",
                    "a flat list of finite numbers, x and y pairs, at least one point",
                );
            } else if pts.len() > MAX_STROKE_NUMBERS {
                problem(
                    out,
                    format!("{at}/d/pts"),
                    "too_many",
                    format!("at most {} points", MAX_STROKE_NUMBERS / 2),
                );
            }
        }
        Some(_) => problem(
            out,
            format!("{at}/d/pts"),
            "invalid",
            "must be an array of numbers",
        ),
    }
    for key in ["bw", "bh"] {
        match d.get(key) {
            None if require => problem(
                out,
                format!("{at}/d/{key}"),
                "required",
                "the base size of the points",
            ),
            None => {}
            Some(v) if finite(v).is_some_and(|n| n > 0.0) => {}
            Some(_) => problem(
                out,
                format!("{at}/d/{key}"),
                "invalid",
                "must be a positive number",
            ),
        }
    }
    if let Some(w) = s.get("width")
        && !finite(w).is_some_and(|n| (1.0..=24.0).contains(&n))
    {
        problem(out, format!("{at}/s/width"), "invalid", "1 to 24");
    }
}

fn check_table(out: &mut Vec<FieldError>, d: &Map<String, Value>, at: &str, require: bool) {
    match d.get("cells") {
        None if require => problem(
            out,
            format!("{at}/d/cells"),
            "required",
            "a table needs `cells`",
        ),
        None => {}
        Some(Value::Array(rows)) => {
            if rows.is_empty() || rows.len() > MAX_TABLE_SIDE {
                problem(
                    out,
                    format!("{at}/d/cells"),
                    "invalid",
                    format!("1 to {MAX_TABLE_SIDE} rows"),
                );
            }
            let width = rows.first().and_then(Value::as_array).map(Vec::len);
            let mut total = 0_usize;
            for (r, row) in rows.iter().enumerate() {
                let row_at = format!("{at}/d/cells/{r}");
                let Some(cells) = row.as_array() else {
                    problem(out, row_at, "invalid", "a row is an array of strings");
                    continue;
                };
                if cells.is_empty() || cells.len() > MAX_TABLE_SIDE {
                    problem(
                        out,
                        row_at.clone(),
                        "invalid",
                        format!("1 to {MAX_TABLE_SIDE} columns"),
                    );
                } else if Some(cells.len()) != width {
                    problem(
                        out,
                        row_at.clone(),
                        "invalid",
                        "every row has the same number of cells",
                    );
                }
                for (c, cell) in cells.iter().enumerate() {
                    match chars(cell) {
                        None => problem(
                            out,
                            format!("{row_at}/{c}"),
                            "invalid",
                            "a cell is a string",
                        ),
                        Some(n) if n > MAX_CELL_CHARS => problem(
                            out,
                            format!("{row_at}/{c}"),
                            "too_long",
                            format!("at most {MAX_CELL_CHARS} characters"),
                        ),
                        Some(n) => total += n,
                    }
                }
            }
            if total > MAX_TABLE_CHARS {
                problem(
                    out,
                    format!("{at}/d/cells"),
                    "too_long",
                    format!("at most {MAX_TABLE_CHARS} characters in all cells"),
                );
            }
        }
        Some(_) => problem(
            out,
            format!("{at}/d/cells"),
            "invalid",
            "must be an array of rows",
        ),
    }
    match d.get("widths") {
        None | Some(Value::Null) => {}
        Some(Value::Array(w))
            if w.len() <= MAX_TABLE_SIDE
                && w.iter().all(|n| finite(n).is_some_and(|n| n > 0.0)) => {}
        Some(_) => problem(
            out,
            format!("{at}/d/widths"),
            "invalid",
            "at most 20 positive numbers",
        ),
    }
}

fn check_embed(out: &mut Vec<FieldError>, d: &Map<String, Value>, at: &str, require: bool) {
    match d.get("url") {
        None if require => problem(
            out,
            format!("{at}/d/url"),
            "required",
            "an embed needs `url`",
        ),
        None => {}
        Some(Value::String(u)) if u.chars().count() <= MAX_URL_CHARS && is_http_url(u) => {}
        Some(_) => problem(
            out,
            format!("{at}/d/url"),
            "invalid",
            format!("an http or https URL of at most {MAX_URL_CHARS} characters"),
        ),
    }
    check_string(out, d, at, "title", 200);
    check_string(out, d, at, "description", 500);
    check_string(out, d, at, "site", 100);
}

fn check_file(out: &mut Vec<FieldError>, d: &Map<String, Value>, at: &str, require: bool) {
    match d.get("file") {
        None if require => problem(
            out,
            format!("{at}/d/file"),
            "required",
            "a file card needs `file`",
        ),
        None => {}
        Some(Value::String(f)) if !f.is_empty() && f.chars().count() <= 100 => {}
        Some(_) => problem(out, format!("{at}/d/file"), "invalid", "a files service id"),
    }
    check_string(out, d, at, "name", 255);
    check_string(out, d, at, "mime", 100);
    if let Some(size) = d.get("size")
        && !size.is_null()
        && !finite(size).is_some_and(|n| n >= 0.0)
    {
        problem(
            out,
            format!("{at}/d/size"),
            "invalid",
            "must be a non-negative number",
        );
    }
}

/// Checks the `d` and `s` of one item of kind `t`; `at` is the JSON pointer of the item. With
/// `require`, the keys a kind cannot exist without are demanded (creation); without it only the
/// keys present are checked (a merged patch).
#[must_use]
pub fn check_item_data(
    t: &str,
    s: &Map<String, Value>,
    d: &Map<String, Value>,
    at: &str,
    require: bool,
) -> Vec<FieldError> {
    let mut out = Vec::new();
    match t {
        "stroke" => check_stroke(&mut out, s, d, at, require),
        "table" => check_table(&mut out, d, at, require),
        "embed" => check_embed(&mut out, d, at, require),
        "file" => check_file(&mut out, d, at, require),
        "shape" => match s.get("shape") {
            None | Some(Value::Null) => {}
            Some(Value::String(k)) if SHAPE_KINDS.contains(&k.as_str()) => {}
            Some(_) => problem(
                &mut out,
                format!("{at}/s/shape"),
                "invalid",
                format!("one of {SHAPE_KINDS:?}"),
            ),
        },
        _ => {}
    }
    if let Some(tags) = d.get("tags") {
        check_tags(&mut out, &format!("{at}/d/tags"), tags);
    }
    let size = |m: &Map<String, Value>| serde_json::to_string(m).map_or(0, |j| j.chars().count());
    if size(d) + size(s) > MAX_ITEM_DATA_CHARS {
        problem(
            &mut out,
            format!("{at}/d"),
            "too_large",
            format!("`d` and `s` together are at most {MAX_ITEM_DATA_CHARS} characters"),
        );
    }
    out
}

/// Checks that `d`, `s` and `text` of one item together stay within [`MAX_ITEM_TOTAL_CHARS`], so
/// that a read page can always hold the item. `at` is the JSON pointer of the item.
#[must_use]
pub fn check_item_total(
    s: &Map<String, Value>,
    d: &Map<String, Value>,
    text: Option<&str>,
    at: &str,
) -> Option<FieldError> {
    let size = |m: &Map<String, Value>| serde_json::to_string(m).map_or(0, |j| j.chars().count());
    let text = text.map_or(0, |t| {
        serde_json::to_string(t).map_or(t.chars().count(), |j| j.chars().count())
    });
    (size(d) + size(s) + text > MAX_ITEM_TOTAL_CHARS).then(|| {
        FieldError::new(
            format!("{at}/d"),
            "too_large",
            format!("`d`, `s` and the text together are at most {MAX_ITEM_TOTAL_CHARS} characters"),
        )
    })
}
