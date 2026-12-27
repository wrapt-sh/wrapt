//! `canonicalize`: maps any valid document into the canonical domain, the set of documents
//! Wrapt Markdown can express exactly (WK0 plan D14 and 4.3, steps 1 to 9, plus the rules in
//! `packages/editor/fixtures/README.md`). It is a behaviour-for-behaviour port of WK0's
//! `canonicalizeDoc`, and idempotent.
//!
//! Attributes that equal their default are omitted, so the canonical JSON of a document is
//! unique. Block ids and the other attributes Markdown does not carry (`harnessImage.width`,
//! `harnessFile.size`, `colwidth`) are kept untouched. Yjs identities follow their nodes. Unknown
//! node types pass through untouched; unknown marks are dropped (Markdown cannot carry them).

#![allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]

use serde_json::{Map, Value};

use crate::grammar::{
    is_allowed_href, is_js_space, is_uuid, is_valid_handle, js_trim, match_mention,
};
use crate::model::{Mark, Node};
use crate::refs::{canonical_ref, page_key};
use crate::schema::mark_rank;

const MAX_LABEL: usize = 200;
/// Spans larger than this are clamped, so a hostile `colspan` cannot allocate a huge grid.
const MAX_SPAN: usize = 1000;

fn is_text_list(kind: &str) -> bool {
    matches!(kind, "bulletList" | "orderedList" | "taskList")
}

fn empty_paragraph() -> Node {
    Node::new("paragraph")
}

/// `Number(value)` of JavaScript for the values attributes can hold.
fn to_number(value: Option<&Value>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => {
            let t = js_trim(s);
            if t.is_empty() {
                0.0
            } else {
                t.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        Some(_) => f64::NAN,
    }
}

/// `str(value, '')` of WK0: a string or number as text, anything else empty.
fn str_of(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 1e21 => format!("{f:.0}"),
            _ => n.to_string(),
        },
        _ => String::new(),
    }
}

/// A copy of `base` whose attributes are exactly the non-null entries of `attrs`.
fn with_attrs(mut base: Node, attrs: Vec<(&str, Option<Value>)>) -> Node {
    base.attrs = Map::new();
    for (key, value) in attrs {
        if let Some(v) = value
            && !v.is_null()
        {
            base.attrs.insert(key.to_owned(), v);
        }
    }
    base
}

fn attr_of<'a>(node: &'a Node, key: &str) -> Option<&'a Value> {
    node.attrs.get(key)
}

fn id_of(node: &Node) -> Option<Value> {
    attr_of(node, "id").cloned()
}

/// A single line of text: line breaks (with the whitespace around them) become one space, the
/// edges are trimmed.
fn one_line(value: Option<&Value>) -> Option<String> {
    let Some(Value::String(s)) = value else {
        return None;
    };
    let mut out = String::new();
    let mut run = String::new();
    for c in s.chars() {
        if is_js_space(c) {
            run.push(c);
            continue;
        }
        flush_run(&mut run, &mut out);
        out.push(c);
    }
    flush_run(&mut run, &mut out);
    let line = js_trim(&out);
    (!line.is_empty()).then(|| line.to_owned())
}

fn flush_run(run: &mut String, out: &mut String) {
    if run.contains(['\r', '\n']) {
        out.push(' ');
    } else {
        out.push_str(run);
    }
    run.clear();
}

// ---------------------------------------------------------------- marks

fn normalize_marks(marks: &[Mark], allow_code: bool, allow_link: bool) -> Vec<Mark> {
    let mut by_type: Vec<Mark> = Vec::new();
    for mark in marks {
        if mark_rank(&mark.r#type) >= 7 {
            continue;
        }
        if mark.r#type == "code" && !allow_code {
            continue;
        }
        if mark.r#type == "link" && !allow_link {
            continue;
        }
        let normalized = if mark.r#type == "link" {
            match mark.attrs.get("href") {
                Some(Value::String(href)) if is_allowed_href(href) => Mark::link(href),
                _ => continue,
            }
        } else {
            Mark::new(&mark.r#type)
        };
        match by_type.iter_mut().find(|m| m.r#type == normalized.r#type) {
            Some(existing) => *existing = normalized,
            None => by_type.push(normalized),
        }
    }
    by_type.sort_by_key(|m| mark_rank(&m.r#type));
    by_type
}

fn mark_key(mark: &Mark) -> String {
    if mark.r#type == "link" {
        let href = match mark.attrs.get("href") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) => "null".to_owned(),
            Some(v) => v.to_string(),
            None => "undefined".to_owned(),
        };
        format!("link:{href}")
    } else {
        mark.r#type.clone()
    }
}

fn marks_key(marks: &[Mark]) -> String {
    marks.iter().map(mark_key).collect::<Vec<_>>().join("|")
}

fn has_code(node: &Node) -> bool {
    node.marks.iter().any(|m| m.r#type == "code")
}

fn text_node(value: &str, marks: &[Mark]) -> Node {
    Node::text(value).marked(marks.to_vec())
}

// ---------------------------------------------------------------- inline content

fn is_text(node: &Node) -> bool {
    node.r#type == "text" && node.text.is_some()
}

fn merge_text(nodes: Vec<Node>) -> Vec<Node> {
    let mut out: Vec<Node> = Vec::with_capacity(nodes.len());
    for node in nodes {
        if is_text(&node) && node.text.as_deref() == Some("") {
            continue;
        }
        if is_text(&node)
            && let Some(last) = out.last_mut()
            && is_text(last)
            && marks_key(&node.marks) == marks_key(&last.marks)
        {
            if let (Some(a), Some(b)) = (last.text.as_mut(), node.text.as_deref()) {
                a.push_str(b);
            }
            continue;
        }
        out.push(node);
    }
    out
}

fn label_of(value: Option<&Value>) -> Option<String> {
    let Some(Value::String(s)) = value else {
        return None;
    };
    let label = js_trim(s);
    if label.is_empty()
        || label.chars().count() > MAX_LABEL
        || label.contains("]]")
        || label.ends_with(']')
        || label.contains(['\r', '\n'])
    {
        return None;
    }
    Some(label.to_owned())
}

/// In a table cell every `|` is written `\|`, and the cell splitter reads a pipe after an odd run
/// of backslashes as escaped. A backslash run before a pipe in code or a chip label therefore
/// cannot be written inside a cell.
fn odd_backslash_pipe(s: &str) -> bool {
    let mut run = 0usize;
    for c in s.chars() {
        match c {
            '\\' => run += 1,
            '|' => {
                if run % 2 == 1 {
                    return true;
                }
                run = 0;
            }
            _ => run = 0,
        }
    }
    false
}

/// Splits on `\r\n`, `\r` and `\n`.
fn split_lines(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                parts.push(&s[start..i]);
                i += if bytes.get(i + 1) == Some(&b'\n') {
                    2
                } else {
                    1
                };
                start = i;
            }
            b'\n' => {
                parts.push(&s[start..i]);
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    parts.push(&s[start..]);
    parts
}

/// Step 1 of inline canonicalization: expand line breaks, validate marks and atoms.
fn expand_inline(content: &[Node], in_cell: bool) -> Vec<Node> {
    let mut out = Vec::new();
    for node in content {
        match node.r#type.as_str() {
            "text" => {
                let mut marks = normalize_marks(&node.marks, true, true);
                let raw = node.text.as_deref().unwrap_or("");
                if in_cell && odd_backslash_pipe(raw) {
                    marks.retain(|m| m.r#type != "code");
                }
                if marks.iter().any(|m| m.r#type == "code") {
                    out.push(text_node(&split_lines(raw).join(" "), &marks));
                } else {
                    let detabbed = raw.replace('\t', " ");
                    for (i, part) in split_lines(&detabbed).into_iter().enumerate() {
                        if i > 0 {
                            out.push(Node::new("hardBreak"));
                        }
                        out.push(text_node(part, &marks));
                    }
                }
            }
            "hardBreak" => out.push(Node::new("hardBreak")),
            "entityRef" => {
                let reference = match attr_of(node, "ref") {
                    Some(Value::String(s)) => canonical_ref(s),
                    _ => None,
                };
                let marks = normalize_marks(&node.marks, false, false);
                match reference {
                    None => {
                        let label = attr_of(node, "label").filter(|v| !v.is_null());
                        let shown = str_of(label.or_else(|| attr_of(node, "ref")));
                        out.push(text_node(&shown, &marks));
                    }
                    Some(reference) => {
                        let mut label = label_of(attr_of(node, "label"));
                        if in_cell && label.as_deref().is_some_and(odd_backslash_pipe) {
                            label = None;
                        }
                        let chip = with_attrs(
                            Node::new("entityRef"),
                            vec![
                                ("ref", Some(Value::from(reference))),
                                ("label", label.map(Value::from)),
                            ],
                        );
                        out.push(chip.marked(marks));
                    }
                }
            }
            "mention" => {
                let marks = normalize_marks(&node.marks, false, true);
                match attr_of(node, "handle") {
                    Some(Value::String(h)) if is_valid_handle(h) => {
                        out.push(
                            with_attrs(
                                Node::new("mention"),
                                vec![("handle", Some(Value::from(h.as_str())))],
                            )
                            .marked(marks),
                        );
                    }
                    other => {
                        out.push(text_node(&format!("@{}", str_of(other)), &marks));
                    }
                }
            }
            _ => out.push(node.clone()),
        }
    }
    merge_text(out)
}

fn shared_marks(a: &[Mark], b: &[Mark]) -> Vec<Mark> {
    let keys: Vec<String> = b.iter().map(mark_key).collect();
    a.iter()
        .filter(|m| keys.contains(&mark_key(m)))
        .cloned()
        .collect()
}

fn leading_space(s: &str) -> &str {
    let end = s.find(|c| !is_js_space(c)).unwrap_or(s.len());
    &s[..end]
}

fn trailing_space(s: &str) -> &str {
    let start = s
        .char_indices()
        .rev()
        .find(|(_, c)| !is_js_space(*c))
        .map_or(0, |(i, c)| i + c.len_utf8());
    &s[start..]
}

/// Moves whitespace off the edges of marks and trims line edges, until nothing changes.
fn trim_inline(input: Vec<Node>) -> Vec<Node> {
    let mut nodes = input;
    for _ in 0..50 {
        let next = trim_once(&nodes);
        let done = next == nodes;
        nodes = next;
        if done {
            break;
        }
    }
    nodes
}

fn is_break(node: Option<&Node>) -> bool {
    node.is_some_and(|n| n.r#type == "hardBreak")
}

fn trim_once(nodes: &[Node]) -> Vec<Node> {
    let mut out: Vec<Node> = Vec::new();
    for (i, node) in nodes.iter().enumerate() {
        if !is_text(node) || has_code(node) {
            out.push(node.clone());
            continue;
        }
        let prev = out.last();
        let next = nodes.get(i + 1);
        let line_start = prev.is_none() || is_break(prev);
        let line_end = next.is_none() || is_break(next);
        let mut value = node.text.clone().unwrap_or_default();
        if line_start {
            value = value.trim_start_matches(is_js_space).to_owned();
        }
        if line_end {
            value = value.trim_end_matches(is_js_space).to_owned();
        }
        if value.is_empty() {
            continue;
        }
        let prev_marks: Vec<Mark> = if line_start {
            Vec::new()
        } else {
            prev.map(|p| p.marks.clone()).unwrap_or_default()
        };
        let next_marks: Vec<Mark> = if line_end {
            Vec::new()
        } else {
            next.map(|n| n.marks.clone()).unwrap_or_default()
        };
        let prev_keys: Vec<String> = prev_marks.iter().map(mark_key).collect();
        let next_keys: Vec<String> = next_marks.iter().map(mark_key).collect();
        let starting = node.marks.iter().any(|m| !prev_keys.contains(&mark_key(m)));
        let ending = node.marks.iter().any(|m| !next_keys.contains(&mark_key(m)));
        let lead = leading_space(&value).to_owned();
        if !lead.is_empty() && starting && !line_start {
            out.push(text_node(&lead, &shared_marks(&node.marks, &prev_marks)));
            value = value[lead.len()..].to_owned();
            if value.is_empty() {
                continue;
            }
        }
        let tail = trailing_space(&value).to_owned();
        if !tail.is_empty() && ending && !line_end {
            out.push(text_node(&value[..value.len() - tail.len()], &node.marks));
            out.push(text_node(&tail, &shared_marks(&node.marks, &next_marks)));
            continue;
        }
        out.push(text_node(&value, &node.marks));
    }
    while is_break(out.first()) {
        out.remove(0);
    }
    while is_break(out.last()) {
        out.pop();
    }
    merge_text(out)
}

/// A mention whose neighbours would change what the `@handle` scanner reads becomes plain text.
fn settle_mentions(nodes: &[Node]) -> Vec<Node> {
    let mut out: Vec<Node> = Vec::new();
    for (i, node) in nodes.iter().enumerate() {
        if node.r#type != "mention" {
            out.push(node.clone());
            continue;
        }
        let handle = str_of(attr_of(node, "handle"));
        let key = marks_key(&node.marks);
        let prev = out.last();
        let next = nodes.get(i + 1);
        let mut before: Option<char> = None;
        if let Some(prev) = prev
            && marks_key(&prev.marks) == key
        {
            if is_text(prev) {
                before = prev.text.as_deref().and_then(|t| t.chars().last());
            } else if prev.r#type == "mention" {
                before = Some('a');
            }
        }
        let mut after = String::new();
        if let Some(next) = next
            && marks_key(&next.marks) == key
        {
            if is_text(next) {
                after = next.text.clone().unwrap_or_default();
            } else if next.r#type == "mention" {
                after = "@".to_owned();
            }
        }
        let probe: Vec<char> = format!("@{handle}{after}").chars().collect();
        if match_mention(&probe, 0, before).as_deref() == Some(handle.as_str()) {
            out.push(node.clone());
        } else {
            out.push(text_node(&format!("@{handle}"), &node.marks));
        }
    }
    merge_text(out)
}

#[derive(Clone, Copy, Default)]
struct InlineOptions {
    /// Headings and summaries are one line.
    single_line: bool,
    /// Inside a table cell.
    in_cell: bool,
}

fn canon_inline(content: &[Node], options: InlineOptions) -> Vec<Node> {
    let mut nodes = expand_inline(content, options.in_cell);
    if options.single_line {
        nodes = merge_text(
            nodes
                .into_iter()
                .map(|n| {
                    if n.r#type == "hardBreak" {
                        Node::text(" ")
                    } else {
                        n
                    }
                })
                .collect(),
        );
    }
    nodes = trim_inline(nodes);
    for _ in 0..5 {
        let settled = settle_mentions(&nodes);
        if settled == nodes {
            break;
        }
        nodes = trim_inline(settled);
    }
    nodes
}

// ---------------------------------------------------------------- blocks

/// A paragraph that is one `harness-file:<uuid>` link around plain text is the Markdown of a
/// `harnessFile` block, so that is what it is.
fn file_paragraph(content: &[Node], id: Option<Value>) -> Option<Node> {
    if content.is_empty() {
        return None;
    }
    let mut href: Option<&str> = None;
    for node in content {
        let h = node
            .marks
            .iter()
            .find(|m| m.r#type == "link")
            .and_then(|m| m.attrs.get("href"))
            .and_then(Value::as_str);
        match h {
            Some(h) if is_text(node) && href.is_none_or(|prev| prev == h) => href = Some(h),
            _ => return None,
        }
    }
    let file_id = href?.strip_prefix("harness-file:").filter(|f| is_uuid(f))?;
    let joined: String = content.iter().filter_map(|n| n.text.as_deref()).collect();
    let name = one_line(Some(&Value::from(joined)));
    Some(with_attrs(
        Node::new("harnessFile"),
        vec![
            ("id", id),
            ("file_id", Some(Value::from(file_id))),
            ("name", Some(Value::from(name.unwrap_or_default()))),
        ],
    ))
}

fn is_empty_paragraph(node: &Node) -> bool {
    node.r#type == "paragraph" && node.content.is_empty()
}

fn merge_lists(nodes: Vec<Node>) -> Vec<Node> {
    let mut out: Vec<Node> = Vec::new();
    for node in nodes {
        match out.last_mut() {
            Some(last) if is_text_list(&node.r#type) && last.r#type == node.r#type => {
                last.content.extend(node.content);
            }
            _ => out.push(node),
        }
    }
    out
}

/// The children of a container: canonical blocks, no removable empty paragraphs, lists merged.
fn canon_blocks(content: &[Node]) -> Vec<Node> {
    let mut out = Vec::new();
    for node in content {
        out.extend(canon_block(node));
    }
    out.retain(|n| !is_empty_paragraph(n));
    merge_lists(out)
}

fn required(blocks: Vec<Node>) -> Vec<Node> {
    if blocks.is_empty() {
        vec![empty_paragraph()]
    } else {
        blocks
    }
}

/// A list item's required first paragraph.
fn item_content(mut blocks: Vec<Node>) -> Vec<Node> {
    if blocks.first().is_some_and(|b| b.r#type == "paragraph") {
        blocks
    } else {
        blocks.insert(0, empty_paragraph());
        blocks
    }
}

/// The node a code block with this language and text means, or `None` when it is just code.
fn reserved_fence_node(language: Option<&str>, text: &str) -> Option<Node> {
    let body = text.strip_suffix('\n').unwrap_or(text);
    match language {
        Some("harness-embed") => {
            let reference = canonical_ref(body)?;
            Some(with_attrs(
                Node::new("entityCard"),
                vec![("ref", Some(Value::from(reference)))],
            ))
        }
        Some("harness-subpage") => {
            let key = page_key(body)?;
            Some(with_attrs(
                Node::new("childPage"),
                vec![("note_id", Some(Value::from(key)))],
            ))
        }
        _ => None,
    }
}

fn code_block(node: &Node) -> Node {
    let raw: String = node
        .content
        .iter()
        .filter_map(|n| n.text.as_deref())
        .collect();
    let text = raw.replace("\r\n", "\n").replace('\r', "\n");
    let language = match attr_of(node, "language") {
        Some(Value::String(l))
            if !l.is_empty() && !l.contains(|c: char| is_js_space(c) || c == '`') =>
        {
            Some(l.as_str())
        }
        _ => None,
    };
    if let Some(reserved) = reserved_fence_node(language, &text) {
        return reserved;
    }
    let base = with_attrs(
        Node::new("codeBlock"),
        vec![("id", id_of(node)), ("language", language.map(Value::from))],
    );
    if text.is_empty() {
        base
    } else {
        Node {
            content: vec![Node::text(&text)],
            ..base
        }
    }
}

fn synthetic_code_block(language: &str, body: &str) -> Node {
    code_block(&Node::with_content("codeBlock", vec![Node::text(body)]).attr("language", language))
}

fn canon_block(node: &Node) -> Vec<Node> {
    let mut out = canon_block_inner(node);
    if out.len() == 1 && out[0].yid.is_none() {
        out[0].yid = node.yid;
    }
    out
}

fn canon_block_inner(node: &Node) -> Vec<Node> {
    match node.r#type.as_str() {
        "paragraph" => {
            let content = canon_inline(&node.content, InlineOptions::default());
            if let Some(file) = file_paragraph(&content, id_of(node)) {
                return vec![file];
            }
            vec![with_attrs(
                Node::with_content("paragraph", content),
                vec![("id", id_of(node))],
            )]
        }
        "heading" => {
            let content = canon_inline(
                &node.content,
                InlineOptions {
                    single_line: true,
                    in_cell: false,
                },
            );
            let raw = to_number(attr_of(node, "level"));
            let level = if raw.is_finite() {
                raw.trunc().clamp(1.0, 3.0)
            } else {
                1.0
            };
            vec![with_attrs(
                Node::with_content("heading", content),
                vec![
                    ("id", id_of(node)),
                    (
                        "level",
                        (level > 1.0).then(|| Value::from(level.round() as i64)),
                    ),
                ],
            )]
        }
        "codeBlock" => vec![code_block(node)],
        "horizontalRule" => vec![with_attrs(
            Node::new("horizontalRule"),
            vec![("id", id_of(node))],
        )],
        "blockquote" => vec![with_attrs(
            Node::with_content("blockquote", required(canon_blocks(&node.content))),
            vec![("id", id_of(node))],
        )],
        "callout" => {
            let variant = attr_of(node, "variant")
                .and_then(Value::as_str)
                .unwrap_or("");
            let keep = matches!(variant, "success" | "warning" | "danger");
            vec![with_attrs(
                Node::with_content("callout", required(canon_blocks(&node.content))),
                vec![
                    ("id", id_of(node)),
                    ("variant", keep.then(|| Value::from(variant))),
                ],
            )]
        }
        "bulletList" | "taskList" | "orderedList" => {
            let task = node.r#type == "taskList";
            let items: Vec<Node> = node.content.iter().map(|i| canon_item(i, task)).collect();
            if items.is_empty() {
                return Vec::new();
            }
            let start = to_number(attr_of(node, "start"));
            let keep_start = node.r#type == "orderedList"
                && start.fract() == 0.0
                && (0.0..=999_999_999.0).contains(&start)
                && start != 1.0;
            vec![with_attrs(
                Node::with_content(&node.r#type, items),
                vec![
                    ("id", id_of(node)),
                    (
                        "start",
                        keep_start.then(|| Value::from(start.round() as i64)),
                    ),
                ],
            )]
        }
        "table" => vec![canon_table(node)],
        "details" => {
            let summary = node.content.first();
            let body = node.content.get(1);
            let text: String = summary
                .map(|s| s.content.iter().filter_map(|n| n.text.as_deref()).collect())
                .unwrap_or_default();
            let line = one_line(Some(&Value::from(text)));
            let summary_node = Node::with_content(
                "detailsSummary",
                line.map(|l| vec![Node::text(&l)]).unwrap_or_default(),
            );
            let content_node = Node::with_content(
                "detailsContent",
                required(canon_blocks(body.map_or(&[][..], |b| &b.content))),
            );
            vec![with_attrs(
                Node::with_content("details", vec![summary_node, content_node]),
                vec![("id", id_of(node))],
            )]
        }
        "entityCard" => {
            let reference = match attr_of(node, "ref") {
                Some(Value::String(s)) => canonical_ref(s),
                _ => None,
            };
            match reference {
                None => vec![synthetic_code_block(
                    "harness-embed",
                    &str_of(attr_of(node, "ref")),
                )],
                Some(r) => vec![with_attrs(
                    Node::new("entityCard"),
                    vec![("id", id_of(node)), ("ref", Some(Value::from(r)))],
                )],
            }
        }
        "childPage" => {
            let key = match attr_of(node, "note_id") {
                Some(Value::String(s)) => page_key(s),
                _ => None,
            };
            match key {
                None => vec![synthetic_code_block(
                    "harness-subpage",
                    &str_of(attr_of(node, "note_id")),
                )],
                Some(k) => vec![with_attrs(
                    Node::new("childPage"),
                    vec![("id", id_of(node)), ("note_id", Some(Value::from(k)))],
                )],
            }
        }
        "harnessImage" => vec![with_attrs(
            Node::new("harnessImage"),
            vec![
                ("id", id_of(node)),
                ("file_id", attr_of(node, "file_id").cloned()),
                ("alt", one_line(attr_of(node, "alt")).map(Value::from)),
                (
                    "caption",
                    one_line(attr_of(node, "caption")).map(Value::from),
                ),
                ("width", attr_of(node, "width").cloned()),
            ],
        )],
        "harnessFile" => vec![with_attrs(
            Node::new("harnessFile"),
            vec![
                ("id", id_of(node)),
                ("file_id", attr_of(node, "file_id").cloned()),
                (
                    "name",
                    Some(Value::from(
                        one_line(attr_of(node, "name")).unwrap_or_default(),
                    )),
                ),
                ("size", attr_of(node, "size").cloned()),
            ],
        )],
        _ => vec![node.clone()],
    }
}

fn canon_item(node: &Node, task: bool) -> Node {
    let blocks = item_content(canon_blocks(&node.content));
    let checked = task && attr_of(node, "checked") == Some(&Value::Bool(true));
    let mut item = with_attrs(
        Node::with_content(if task { "taskItem" } else { "listItem" }, blocks),
        vec![
            ("id", id_of(node)),
            ("checked", checked.then_some(Value::Bool(true))),
        ],
    );
    item.yid = node.yid;
    item
}

// ---------------------------------------------------------------- tables (step 4)

/// A grid slot: `None` is a hole, `Some(None)` the filler of a merged cell, `Some(Some(_))` a cell.
type Slot<'a> = Option<Option<&'a Node>>;

fn span_of(node: &Node, key: &str) -> usize {
    let value = attr_of(node, key).filter(|v| !v.is_null());
    let n = value.map_or(1.0, |v| to_number(Some(v))).trunc();
    if n.is_nan() || n < 1.0 {
        1
    } else if n > MAX_SPAN as f64 {
        MAX_SPAN
    } else {
        n as usize
    }
}

fn set_slot<'a>(row: &mut Vec<Slot<'a>>, at: usize, value: Option<&'a Node>) {
    if row.len() <= at {
        row.resize(at + 1, None);
    }
    row[at] = Some(value);
}

fn canon_table(table: &Node) -> Node {
    let rows = &table.content;
    let mut grid: Vec<Vec<Slot<'_>>> = Vec::new();
    for (r, row) in rows.iter().enumerate() {
        if grid.len() <= r {
            grid.resize_with(r + 1, Vec::new);
        }
        let mut c = 0;
        for cell in &row.content {
            while matches!(grid[r].get(c), Some(Some(_))) {
                c += 1;
            }
            let colspan = span_of(cell, "colspan");
            let rowspan = span_of(cell, "rowspan");
            for dr in 0..rowspan {
                if grid.len() <= r + dr {
                    grid.resize_with(r + dr + 1, Vec::new);
                }
                for dc in 0..colspan {
                    let value = (dr == 0 && dc == 0).then_some(cell);
                    set_slot(&mut grid[r + dr], c + dc, value);
                }
            }
            c += colspan;
        }
    }
    let height = rows.len();
    let width = grid.iter().map(Vec::len).max().unwrap_or(0).max(1);
    let source_at = |r: usize, c: usize| -> Option<&Node> {
        grid.get(r)
            .and_then(|g| g.get(c))
            .copied()
            .flatten()
            .flatten()
    };
    let aligns: Vec<Option<&str>> = (0..width)
        .map(|c| {
            source_at(0, c)
                .and_then(|first| attr_of(first, "align"))
                .and_then(Value::as_str)
                .filter(|a| matches!(*a, "left" | "center" | "right"))
        })
        .collect();
    let mut out = Vec::new();
    for r in 0..height.max(1) {
        let mut cells = Vec::new();
        for (c, align) in aligns.iter().enumerate() {
            let source = source_at(r, c);
            let content = source
                .and_then(|s| s.content.first())
                .map(|para| {
                    canon_inline(
                        &para.content,
                        InlineOptions {
                            single_line: false,
                            in_cell: true,
                        },
                    )
                })
                .unwrap_or_default();
            let spanned = source.is_some_and(|s| {
                let one = |key: &str| {
                    let v = attr_of(s, key).filter(|v| !v.is_null());
                    v.map_or(1.0, |v| to_number(Some(v))) != 1.0
                };
                one("colspan") || one("rowspan")
            });
            let colwidth = match source {
                Some(s) if !spanned => attr_of(s, "colwidth").cloned(),
                _ => None,
            };
            let paragraph = if content.is_empty() {
                empty_paragraph()
            } else {
                Node::with_content("paragraph", content)
            };
            cells.push(with_attrs(
                Node::with_content(
                    if r == 0 { "tableHeader" } else { "tableCell" },
                    vec![paragraph],
                ),
                vec![("align", align.map(Value::from)), ("colwidth", colwidth)],
            ));
        }
        out.push(Node::with_content("tableRow", cells));
    }
    with_attrs(Node::with_content("table", out), vec![("id", id_of(table))])
}

// ---------------------------------------------------------------- public

/// Code (a block or a span) inside a list item cannot carry a tab through Markdown: marked
/// expands every tab on the later lines of an item to four spaces, so it is written as four.
fn detab(node: Node, in_list: bool) -> Node {
    let nested = in_list || matches!(node.r#type.as_str(), "listItem" | "taskItem");
    if nested && is_text(&node) && has_code(&node) {
        let text = node.text.as_deref().map(|t| t.replace('\t', "    "));
        return Node { text, ..node };
    }
    if nested && node.r#type == "codeBlock" {
        let content = node
            .content
            .into_iter()
            .map(|n| {
                if is_text(&n) {
                    let text = n.text.as_deref().map(|t| t.replace('\t', "    "));
                    Node { text, ..n }
                } else {
                    n
                }
            })
            .collect();
        return Node { content, ..node };
    }
    let content = node.content.into_iter().map(|n| detab(n, nested)).collect();
    Node { content, ..node }
}

/// Maps any valid document into the canonical domain (WK0 plan D14). Idempotent. The root is
/// always a `doc`.
#[must_use]
pub fn canonicalize(doc: &Node) -> Node {
    detab(
        Node::with_content("doc", required(canon_blocks(&doc.content))),
        false,
    )
}
