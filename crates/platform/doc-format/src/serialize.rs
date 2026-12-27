//! The deterministic Wrapt Markdown serializer (WK0 plan 4.3 "Serialize"; port of
//! `serialize.ts`) with a source map (ADR-0034 "Source map details").
//!
//! [`serialize`] canonicalizes first, then writes the canonical form: the same document always
//! gives the same string, whatever its block ids. With [`SerializeOptions::block_ids`] a line
//! `<!-- id:<id> -->` precedes each block that has an id, at its indentation. Unknown block nodes
//! are written as `<!-- harness:block id=… type=… -->` and unknown inline nodes as
//! `<!-- harness:inline type=… -->`; their content stays in the document, never in the Markdown.
//!
//! # The source map
//!
//! [`Rendered::blocks`] lists every block that has Markdown (blocks, list items, unknown blocks)
//! in document order, with its Yjs identity (if the node had one), its public id, its path in
//! the **canonicalized** document (child indexes from the root, through `detailsContent` at
//! index 1), its type, and its byte range in the Markdown. The range starts after the container
//! prefix of the first line (the `- ` of a list item belongs to the item, not to its first
//! paragraph) and excludes the id marker line.
//!
//! For `paragraph` and `heading` blocks, [`BlockMap::text`] is the table between Markdown byte
//! offsets and *inline offsets*: one unit per UTF-16 code unit of text and one per inline atom
//! (`entityRef`, `mention`, `hardBreak`, unknown inline nodes), as ProseMirror counts them. It is
//! built while escaping and adding mark syntax, so it knows which bytes are syntax.

use std::ops::Range;

use serde_json::Value;

use crate::canonicalize::canonicalize;
use crate::escape::{EscapeContext, Piece, escape_html, escape_text, escape_to_string};
use crate::grammar::js_trim;
use crate::model::{Mark, Node, YId};

/// Options of [`serialize`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SerializeOptions {
    /// Write a `<!-- id:<id> -->` line before each block that has an id.
    pub block_ids: bool,
}

/// What a segment of the inline source map is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegKind {
    /// Characters written as they are: one inline unit per UTF-16 unit of the text.
    Text,
    /// Markdown syntax (mark delimiters, escaping backslashes, link destinations, code fences):
    /// no inline units.
    Syntax,
    /// An inline atom (chip, mention, unknown inline node): one inline unit.
    Atom,
    /// A hard break: one inline unit (the backslash before the newline, or `<br>` in a cell).
    Break,
}

/// A run of the Markdown of a text block and the inline units it stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seg {
    /// Byte range in the whole Markdown.
    pub md: Range<usize>,
    /// First inline unit.
    pub text_start: u32,
    /// Number of inline units (0 for syntax).
    pub text_len: u32,
    /// What the run is.
    pub kind: SegKind,
}

/// The table between Markdown byte offsets and inline offsets of one text block.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TextMap {
    /// The runs in order. Gaps (the newline and container prefix after a hard break) belong to no
    /// run.
    pub segs: Vec<Seg>,
    /// The number of inline units of the block.
    pub len: u32,
    /// Where an empty block's (empty) content sits: the end of its range. Unused otherwise.
    pub anchor: usize,
}

fn utf16_len(s: &str) -> u32 {
    u32::try_from(s.encode_utf16().count()).unwrap_or(u32::MAX)
}

impl TextMap {
    /// The inline offset of the Markdown byte offset `md`. A byte inside syntax maps to the
    /// offset where the syntax sits; a byte in a gap or past the end maps to the next boundary.
    #[must_use]
    pub fn md_to_text(&self, markdown: &str, md: usize) -> u32 {
        for seg in &self.segs {
            if md < seg.md.start {
                return seg.text_start;
            }
            if md < seg.md.end {
                return match seg.kind {
                    SegKind::Text => {
                        let mut at = md.min(markdown.len());
                        while !markdown.is_char_boundary(at) {
                            at -= 1;
                        }
                        seg.text_start + utf16_len(&markdown[seg.md.start..at])
                    }
                    _ => seg.text_start,
                };
            }
        }
        self.len
    }

    /// The Markdown byte offset of the inline offset `text`. At a boundary between runs it is the
    /// start of the run that begins there (after the syntax that opens it), and at the end of the
    /// block the end of the last run that has text (before the syntax that closes it).
    #[must_use]
    pub fn text_to_md(&self, markdown: &str, text: u32) -> usize {
        let mut last_end = self.segs.first().map_or(self.anchor, |s| s.md.start);
        for seg in &self.segs {
            if seg.text_len == 0 {
                continue;
            }
            if text < seg.text_start + seg.text_len {
                if seg.kind == SegKind::Text {
                    let mut units = seg.text_start;
                    for (i, c) in markdown[seg.md.clone()].char_indices() {
                        if units >= text {
                            return seg.md.start + i;
                        }
                        units += u32::try_from(c.len_utf16()).unwrap_or(1);
                    }
                    return seg.md.end;
                }
                return seg.md.start;
            }
            last_end = seg.md.end;
        }
        last_end
    }
}

/// The source-map entry of one block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockMap {
    /// The Yjs identity of the block, when its node had one.
    pub yid: Option<YId>,
    /// The public block id, when the node had one.
    pub id: Option<String>,
    /// Child indexes from the document root in the canonicalized document.
    pub path: Vec<u32>,
    /// The node type.
    pub node_type: String,
    /// The byte range of the block in the Markdown.
    pub range: Range<usize>,
    /// The inline source map of a `paragraph` or `heading`.
    pub text: Option<TextMap>,
}

/// The result of [`serialize`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    /// The Wrapt Markdown (empty, or ending with one newline).
    pub markdown: String,
    /// The source map, in document order.
    pub blocks: Vec<BlockMap>,
}

// ---------------------------------------------------------------- lines with annotations

#[derive(Debug, Clone)]
struct LSeg {
    owner: usize,
    col: usize,
    len: usize,
    text_len: u32,
    kind: SegKind,
}

#[derive(Debug, Clone, Default)]
struct Line {
    text: String,
    segs: Vec<LSeg>,
}

#[derive(Debug, Clone)]
struct Span {
    owner: usize,
    start: (usize, usize),
    end: (usize, usize),
}

/// Lines of Markdown with the block spans and inline segments that refer to them.
#[derive(Debug, Default)]
struct Out {
    lines: Vec<Line>,
    spans: Vec<Span>,
}

impl Out {
    fn one(text: &str) -> Self {
        let mut out = Self::default();
        out.push(text);
        out
    }

    fn push(&mut self, text: &str) {
        self.lines.push(Line {
            text: text.to_owned(),
            segs: Vec::new(),
        });
    }

    fn append(&mut self, other: Out) {
        let base = self.lines.len();
        for mut span in other.spans {
            span.start.0 += base;
            span.end.0 += base;
            self.spans.push(span);
        }
        self.lines.extend(other.lines);
    }

    /// Rewrites every line; `f` must keep the old text as a suffix (a prefix is added) or, for an
    /// empty line, return the whole new text. Annotations shift with the prefix.
    fn remap(&mut self, f: impl Fn(usize, &str) -> String) {
        let mut shifts = Vec::with_capacity(self.lines.len());
        for (i, line) in self.lines.iter_mut().enumerate() {
            let new = f(i, &line.text);
            let shift = if line.text.is_empty() {
                new.len()
            } else {
                new.len() - line.text.len()
            };
            for seg in &mut line.segs {
                seg.col += shift;
            }
            line.text = new;
            shifts.push(shift);
        }
        for span in &mut self.spans {
            span.start.1 += shifts.get(span.start.0).copied().unwrap_or(0);
            span.end.1 += shifts.get(span.end.0).copied().unwrap_or(0);
        }
    }

    /// `prefixLines`: `first` before the first line, `rest` before the others; empty lines get no
    /// trailing spaces.
    fn prefix(&mut self, first: &str, rest: &str) {
        self.remap(|i, l| {
            if l.is_empty() {
                if i == 0 {
                    first.trim_end().to_owned()
                } else {
                    String::new()
                }
            } else {
                format!("{}{l}", if i == 0 { first } else { rest })
            }
        });
    }
}

// ---------------------------------------------------------------- inline

const NESTING: [&str; 6] = ["link", "underline", "highlight", "bold", "italic", "strike"];

fn is_outer(m: &Mark) -> bool {
    matches!(m.r#type.as_str(), "link" | "underline" | "highlight")
}

fn nesting_rank(m: &Mark) -> isize {
    NESTING
        .iter()
        .position(|n| *n == m.r#type)
        .map_or(-1, |p| p as isize)
}

fn same_mark(a: &Mark, b: &Mark) -> bool {
    a.r#type == b.r#type && (a.r#type != "link" || a.attrs.get("href") == b.attrs.get("href"))
}

fn delimiters(kind: &str) -> (&'static str, &'static str) {
    match kind {
        "bold" => ("**", "**"),
        "italic" => ("*", "*"),
        "underline" => ("<u>", "</u>"),
        "strike" => ("~~", "~~"),
        _ => ("==", "=="),
    }
}

fn href_of(mark: &Mark) -> String {
    match mark.attrs.get("href") {
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => "undefined".to_owned(),
    }
}

fn is_email(address: &str) -> bool {
    let Some((local, domain)) = address.split_once('@') else {
        return false;
    };
    let local_ok = !local.is_empty()
        && local
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".!#$%&'*+/=?^_`{|}~-".contains(c));
    let labels: Vec<&str> = domain.split('.').collect();
    let label_ok = |l: &str| {
        (1..=63).contains(&l.len())
            && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    local_ok && labels.len() >= 2 && labels.iter().all(|l| label_ok(l))
}

fn is_absolute_url(href: &str) -> bool {
    let lower = href.to_ascii_lowercase();
    let Some(rest) = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
    else {
        return false;
    };
    !rest.is_empty()
        && !rest
            .chars()
            .any(|c| crate::grammar::is_js_space(c) || matches!(c, '\u{0}'..='\u{1f}' | '<' | '>'))
}

/// The text between `<` and `>` when `<…>` reads back as exactly this link, else `None`.
fn autolink_body<'a>(href: &'a str, text: &'a str, cell: bool) -> Option<&'a str> {
    // an autolink has no backslash escapes, and in a cell the splitter reads `\|` as an escaped
    // pipe: a backslash before a pipe cannot be written, so the link takes the `[text](<dest>)` form
    if cell && href.contains("\\|") {
        return None;
    }
    if is_absolute_url(href) {
        return (text == href).then_some(href);
    }
    if let Some(address) = href.strip_prefix("mailto:") {
        if is_email(address) && text == address {
            return Some(address);
        }
        if text == href && is_email(address) {
            return Some(href);
        }
    }
    None
}

/// `(dest)` for `[text](dest)`: `<…>` when it holds spaces, controls, brackets or unbalanced parens.
fn destination(href: &str, cell: bool) -> String {
    let pipes = |value: String| {
        if cell {
            value.replace('|', "\\|")
        } else {
            value
        }
    };
    let mut depth: i64 = 0;
    let mut balanced = true;
    for c in href.chars() {
        if c == '(' {
            depth += 1;
        } else if c == ')' {
            depth -= 1;
            if depth < 0 {
                balanced = false;
            }
        }
    }
    let special = href.chars().any(|c| {
        crate::grammar::is_js_space(c) || matches!(c, '\u{0}'..='\u{1f}' | '<' | '>' | '\\')
    });
    if href.is_empty() || !balanced || depth != 0 || special {
        let mut out = String::from("<");
        for c in href.chars() {
            if matches!(c, '\\' | '<' | '>') {
                out.push('\\');
            }
            out.push(c);
        }
        out.push('>');
        pipes(out)
    } else {
        pipes(href.to_owned())
    }
}

/// `[safe]` characters of a placeholder field; everything else becomes `_` so that the field can
/// neither end the comment nor split the line.
fn safe_field(s: &str) -> String {
    let out: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() { "_".to_owned() } else { out }
}

fn last_char(node: Option<&Node>) -> Option<char> {
    let node = node?;
    match node.r#type.as_str() {
        "text" => node.text.as_deref().and_then(|t| t.chars().last()),
        "mention" => node.str_attr("handle").and_then(|h| h.chars().last()),
        "entityRef" => Some(']'),
        _ => None,
    }
}

fn mark_signature(node: &Node) -> String {
    node.marks
        .iter()
        .map(|m| {
            let href = match m.attrs.get("href") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Number(n)) => n.to_string(),
                _ => String::new(),
            };
            format!("{}:{href}", m.r#type)
        })
        .collect::<Vec<_>>()
        .join("|")
}

fn chip(node: &Node, cell: bool) -> String {
    let reference = node.str_attr("ref").unwrap_or("undefined");
    let body = match node.str_attr("label") {
        Some(label) => format!("{reference}|{label}"),
        None => reference.to_owned(),
    };
    format!("[[{}]]", if cell { body.replace('|', "\\|") } else { body })
}

/// A run of the inline string, relative to its start.
#[derive(Debug, Clone)]
struct ISeg {
    start: usize,
    len: usize,
    text_len: u32,
    kind: SegKind,
}

#[derive(Debug, Default)]
struct Inline {
    text: String,
    segs: Vec<ISeg>,
    line_start: bool,
}

impl Inline {
    fn seg(&mut self, value: &str, kind: SegKind, text_len: u32) {
        if value.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(value);
        self.line_start = false;
        if kind == SegKind::Text
            && let Some(last) = self.segs.last_mut()
            && last.kind == SegKind::Text
            && last.start + last.len == start
        {
            last.len += value.len();
            last.text_len += text_len;
            return;
        }
        self.segs.push(ISeg {
            start,
            len: value.len(),
            text_len,
            kind,
        });
    }

    fn syntax(&mut self, value: &str) {
        self.seg(value, SegKind::Syntax, 0);
    }

    fn plain(&mut self, value: &str) {
        self.seg(value, SegKind::Text, utf16_len(value));
    }

    fn atom(&mut self, value: &str) {
        self.seg(value, SegKind::Atom, 1);
    }

    fn pieces(&mut self, pieces: &[Piece]) {
        let mut buf = String::new();
        for piece in pieces {
            if piece.escaped {
                self.plain(&buf);
                buf.clear();
                self.syntax("\\");
            }
            buf.push(piece.ch);
            if piece.escaped {
                self.plain(&buf);
                buf.clear();
            }
        }
        self.plain(&buf);
    }

    /// Inserts a backslash at byte `at` as a syntax run.
    fn insert_backslash(&mut self, at: usize) {
        self.text.insert(at, '\\');
        let mut out = Vec::with_capacity(self.segs.len() + 2);
        let mut placed = false;
        for seg in std::mem::take(&mut self.segs) {
            if seg.start >= at {
                if !placed {
                    out.push(ISeg {
                        start: at,
                        len: 1,
                        text_len: 0,
                        kind: SegKind::Syntax,
                    });
                    placed = true;
                }
                out.push(ISeg {
                    start: seg.start + 1,
                    ..seg
                });
            } else if seg.start + seg.len > at {
                // split a text run around the new backslash
                let left_len = at - seg.start;
                let left_text = &self.text[seg.start..at];
                let left_units = utf16_len(left_text);
                out.push(ISeg {
                    start: seg.start,
                    len: left_len,
                    text_len: left_units,
                    kind: seg.kind,
                });
                out.push(ISeg {
                    start: at,
                    len: 1,
                    text_len: 0,
                    kind: SegKind::Syntax,
                });
                out.push(ISeg {
                    start: at + 1,
                    len: seg.len - left_len,
                    text_len: seg.text_len - left_units,
                    kind: seg.kind,
                });
                placed = true;
            } else {
                out.push(seg);
            }
        }
        if !placed {
            out.push(ISeg {
                start: at,
                len: 1,
                text_len: 0,
                kind: SegKind::Syntax,
            });
        }
        self.segs = out;
    }
}

fn code_span(inline: &mut Inline, text: &str, cell: bool) {
    let body = if cell {
        text.replace('|', "\\|")
    } else {
        text.to_owned()
    };
    let mut longest = 0usize;
    let mut run = 0usize;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let ticks = "`".repeat(longest + 1);
    // a closing backtick right after a backslash would read as an escaped backtick when marked
    // masks escapes before it looks for emphasis, so such a span is padded too
    let pad = text.starts_with('`')
        || text.ends_with('`')
        || text.ends_with('\\')
        || (text.starts_with(' ') && text.ends_with(' ') && text.chars().any(|c| c != ' '));
    inline.syntax(&if pad {
        format!("{ticks} ")
    } else {
        ticks.clone()
    });
    if cell {
        let mut buf = String::new();
        for c in text.chars() {
            if c == '|' {
                inline.plain(&buf);
                buf.clear();
                inline.syntax("\\");
            }
            buf.push(c);
            if c == '|' {
                inline.plain(&buf);
                buf.clear();
            }
        }
        inline.plain(&buf);
    } else {
        inline.plain(&body);
    }
    inline.syntax(&if pad { format!(" {ticks}") } else { ticks });
}

fn close_marks(inline: &mut Inline, stack: &mut Vec<Mark>, to: usize, cell: bool) {
    while stack.len() > to {
        let Some(mark) = stack.pop() else { break };
        if mark.r#type == "link" {
            inline.syntax(&format!("]({})", destination(&href_of(&mark), cell)));
        } else {
            inline.syntax(delimiters(&mark.r#type).1);
        }
    }
}

/// The last node index of the run of `mark` that covers node `i`.
fn run_end(list: &[Node], i: usize, mark: &Mark) -> usize {
    let mut end = i;
    while end + 1 < list.len() && list[end + 1].marks.iter().any(|m| same_mark(m, mark)) {
        end += 1;
    }
    end
}

/// The inline content of one text block as Markdown (hard breaks produce line breaks) and its
/// source map.
fn inline_to_string(list: &[Node], cell: bool) -> Inline {
    let mut inline = Inline {
        line_start: true,
        ..Inline::default()
    };
    let mut stack: Vec<Mark> = Vec::new();
    for (i, node) in list.iter().enumerate() {
        if node.r#type == "hardBreak" {
            close_marks(&mut inline, &mut stack, 0, cell);
            if cell {
                inline.seg("<br>", SegKind::Break, 1);
            } else {
                inline.seg("\\", SegKind::Break, 1);
                inline.text.push('\n');
            }
            inline.line_start = true;
            continue;
        }
        let mut target: Vec<(Mark, usize)> = node
            .marks
            .iter()
            .filter(|m| m.r#type != "code")
            .map(|m| (m.clone(), run_end(list, i, m)))
            .collect();
        target.sort_by(|(x, xe), (y, ye)| {
            is_outer(y)
                .cmp(&is_outer(x))
                .then(ye.cmp(xe))
                .then(nesting_rank(x).cmp(&nesting_rank(y)))
        });
        let target: Vec<Mark> = target.into_iter().map(|(m, _)| m).collect();
        let mut keep = 0;
        while keep < stack.len() && keep < target.len() && same_mark(&stack[keep], &target[keep]) {
            keep += 1;
        }
        close_marks(&mut inline, &mut stack, keep, cell);
        let open = &target[keep..];
        let mut autolinked = false;
        for mark in open {
            if mark.r#type == "link" {
                let href = href_of(mark);
                let next = list.get(i + 1);
                let alone = stack.is_empty()
                    && open.len() == 1
                    && target.len() == 1
                    && node.r#type == "text"
                    && !node.marks.iter().any(|m| m.r#type == "code")
                    && !next.is_some_and(|n| n.marks.iter().any(|m| same_mark(m, mark)));
                let body = if alone {
                    autolink_body(&href, node.text.as_deref().unwrap_or(""), cell)
                } else {
                    None
                };
                if let Some(body) = body {
                    inline.syntax("<");
                    inline.plain(&if cell {
                        body.replace('|', "\\|")
                    } else {
                        body.to_owned()
                    });
                    inline.syntax(">");
                    autolinked = true;
                    break;
                }
                inline.syntax("[");
            } else {
                inline.syntax(delimiters(&mark.r#type).0);
            }
            stack.push(mark.clone());
        }
        if autolinked {
            continue;
        }
        match node.r#type.as_str() {
            "text" => {
                let value = node.text.as_deref().unwrap_or("");
                if node.marks.iter().any(|m| m.r#type == "code") {
                    code_span(&mut inline, value, cell);
                } else {
                    let prev = i.checked_sub(1).and_then(|p| list.get(p));
                    let ctx = EscapeContext {
                        cell,
                        line_start: inline.line_start,
                        prev: prev
                            .filter(|p| mark_signature(p) == mark_signature(node))
                            .and_then(|p| last_char(Some(p))),
                        has_next: i + 1 < list.len(),
                    };
                    let pieces = escape_text(value, ctx);
                    inline.pieces(&pieces);
                }
            }
            "entityRef" => inline.atom(&chip(node, cell)),
            "mention" => inline.atom(&format!(
                "@{}",
                node.str_attr("handle").unwrap_or("undefined")
            )),
            other => inline.atom(&format!(
                "<!-- harness:inline type={} -->",
                safe_field(other)
            )),
        }
    }
    close_marks(&mut inline, &mut stack, 0, cell);
    inline
}

// ---------------------------------------------------------------- blocks

struct Info {
    yid: Option<YId>,
    id: Option<String>,
    path: Vec<u32>,
    node_type: String,
    has_text: bool,
}

struct Writer {
    arena: Vec<Info>,
    block_ids: bool,
}

fn fence(text: &str, language: Option<&str>) -> Vec<String> {
    let mut longest = 0usize;
    let mut run = 0usize;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let ticks = "`".repeat(3.max(longest + 1));
    let mut lines = vec![format!("{ticks}{}", language.unwrap_or(""))];
    if !text.is_empty() {
        lines.extend(text.split('\n').map(str::to_owned));
    }
    lines.push(ticks);
    lines
}

fn lines_of(lines: Vec<String>) -> Out {
    let mut out = Out::default();
    for l in lines {
        out.push(&l);
    }
    out
}

fn align_delimiter(align: Option<&str>) -> &'static str {
    match align {
        Some("left") => ":---",
        Some("center") => ":---:",
        Some("right") => "---:",
        _ => "---",
    }
}

fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
}

fn text_of_children(node: &Node) -> String {
    node.content
        .iter()
        .filter_map(|n| n.text.as_deref())
        .collect()
}

impl Writer {
    fn alloc(&mut self, node: &Node, path: &[u32], has_text: bool) -> usize {
        self.arena.push(Info {
            yid: node.yid,
            id: node.id().map(str::to_owned),
            path: path.to_vec(),
            node_type: node.r#type.clone(),
            has_text,
        });
        self.arena.len() - 1
    }

    /// Blocks separated by one blank line. `offset` is the index of `blocks[0]` in its parent.
    fn blocks(&mut self, blocks: &[Node], path: &mut Vec<u32>, offset: usize) -> Out {
        let mut out = Out::default();
        for (i, block) in blocks.iter().enumerate() {
            if i > 0 {
                out.push("");
            }
            path.push(u32::try_from(offset + i).unwrap_or(u32::MAX));
            let lines = self.block(block, path);
            path.pop();
            out.append(lines);
        }
        out
    }

    /// One block with its id marker and its span.
    fn block(&mut self, node: &Node, path: &mut Vec<u32>) -> Out {
        let has_text = matches!(node.r#type.as_str(), "paragraph" | "heading");
        let owner = self.alloc(node, path, has_text);
        let mut out = Out::default();
        if self.block_ids
            && let Some(id) = node.id()
            && is_safe_id(id)
            && !is_unknown_block(node)
        {
            out.push(&format!("<!-- id:{id} -->"));
        }
        let first = out.lines.len();
        let body = self.block_body(node, owner, path);
        out.append(body);
        let last = out.lines.len().saturating_sub(1).max(first);
        let end_col = out.lines.get(last).map_or(0, |l| l.text.len());
        out.spans.push(Span {
            owner,
            start: (first, 0),
            end: (last, if out.lines.len() > first { end_col } else { 0 }),
        });
        out
    }

    fn text_block(&mut self, owner: usize, inline: &Inline) -> Out {
        let mut out = Out::default();
        let mut start = 0usize;
        let pieces: Vec<&str> = inline.text.split('\n').collect();
        for piece in pieces {
            let end = start + piece.len();
            let segs = inline
                .segs
                .iter()
                .filter(|s| s.start >= start && s.start + s.len <= end)
                .map(|s| LSeg {
                    owner,
                    col: s.start - start,
                    len: s.len,
                    text_len: s.text_len,
                    kind: s.kind,
                })
                .collect();
            out.lines.push(Line {
                text: piece.to_owned(),
                segs,
            });
            start = end + 1;
        }
        out
    }

    fn block_body(&mut self, node: &Node, owner: usize, path: &mut Vec<u32>) -> Out {
        match node.r#type.as_str() {
            "paragraph" => {
                let inline = inline_to_string(&node.content, false);
                self.text_block(owner, &inline)
            }
            "heading" => {
                let level = heading_level(node);
                let mut inline = inline_to_string(&node.content, false);
                // a trailing run of `#` after a space would be read as the optional closing sequence
                let bytes = inline.text.as_bytes();
                let mut s = bytes.len();
                while s > 0 && bytes[s - 1] == b'#' {
                    s -= 1;
                }
                if s < bytes.len() && (s == 0 || matches!(bytes[s - 1], b' ' | b'\t')) {
                    inline.insert_backslash(s);
                }
                let hashes = "#".repeat(level);
                if inline.text.is_empty() {
                    Out::one(&hashes)
                } else {
                    let mut out = self.text_block(owner, &inline);
                    out.remap(|_, l| format!("{hashes} {l}"));
                    out
                }
            }
            "horizontalRule" => Out::one("---"),
            "codeBlock" => {
                let text = text_of_children(node);
                lines_of(fence(&text, node.str_attr("language")))
            }
            "blockquote" => {
                let mut out = self.blocks(&node.content, path, 0);
                out.prefix("> ", "> ");
                out.remap(|_, l| {
                    if l.is_empty() {
                        ">".to_owned()
                    } else {
                        l.to_owned()
                    }
                });
                out
            }
            "callout" => {
                let variant = node.str_attr("variant").unwrap_or("info");
                let tag = match variant {
                    "success" => "TIP",
                    "warning" => "WARNING",
                    "danger" => "CAUTION",
                    _ => "NOTE",
                };
                let mut out = Out::one(&format!("[!{tag}]"));
                if node.content.first().map(|c| c.r#type.as_str()) != Some("paragraph") {
                    out.push("");
                }
                let body = self.blocks(&node.content, path, 0);
                out.append(body);
                out.prefix("> ", "> ");
                out.remap(|_, l| {
                    if l.is_empty() {
                        ">".to_owned()
                    } else {
                        l.to_owned()
                    }
                });
                out
            }
            "bulletList" | "orderedList" | "taskList" => self.list(node, path),
            "table" => table(node),
            "details" => {
                let summary = node
                    .content
                    .first()
                    .map(text_of_children)
                    .unwrap_or_default();
                let mut out = Out::one("<details>");
                out.push(&format!("<summary>{}</summary>", escape_html(&summary)));
                out.push("");
                path.push(1);
                let body =
                    self.blocks(node.content.get(1).map_or(&[][..], |c| &c.content), path, 0);
                path.pop();
                out.append(body);
                out.push("");
                out.push("</details>");
                out
            }
            "entityCard" => lines_of(fence(
                node.str_attr("ref").unwrap_or("undefined"),
                Some("harness-embed"),
            )),
            "childPage" => lines_of(fence(
                node.str_attr("note_id").unwrap_or("undefined"),
                Some("harness-subpage"),
            )),
            "harnessImage" => {
                let ctx = EscapeContext::default();
                let label = node
                    .str_attr("alt")
                    .map(|a| escape_to_string(a, ctx))
                    .unwrap_or_default();
                let title = node.str_attr("caption").map_or(String::new(), |c| {
                    let mut t = String::from(" \"");
                    for ch in c.chars() {
                        if matches!(ch, '\\' | '"') {
                            t.push('\\');
                        }
                        t.push(ch);
                    }
                    t.push('"');
                    t
                });
                Out::one(&format!(
                    "![{label}](harness-file:{}{title})",
                    node.str_attr("file_id").unwrap_or("undefined")
                ))
            }
            "harnessFile" => {
                let name = escape_to_string(
                    node.str_attr("name").unwrap_or(""),
                    EscapeContext::default(),
                );
                Out::one(&format!(
                    "[{name}](harness-file:{})",
                    node.str_attr("file_id").unwrap_or("undefined")
                ))
            }
            other => {
                let id = node
                    .id()
                    .map(|i| format!("id={} ", safe_field(i)))
                    .unwrap_or_default();
                Out::one(&format!(
                    "<!-- harness:block {id}type={} -->",
                    safe_field(other)
                ))
            }
        }
    }

    fn list(&mut self, list: &Node, path: &mut Vec<u32>) -> Out {
        let loose = list.content.iter().any(|item| item.content.len() > 1);
        let start = if list.r#type == "orderedList" {
            list.attrs.get("start").and_then(Value::as_i64).unwrap_or(1)
        } else {
            0
        };
        let mut out = Out::default();
        for (i, item) in list.content.iter().enumerate() {
            if i > 0 && loose {
                out.push("");
            }
            path.push(u32::try_from(i).unwrap_or(u32::MAX));
            let lines = match list.r#type.as_str() {
                "orderedList" => {
                    let n = (start + i64::try_from(i).unwrap_or(0)).to_string();
                    self.item(item, &format!("{n}. "), n.len() + 2, &format!("{n}."), path)
                }
                "taskList" => {
                    let checked = item.attrs.get("checked") == Some(&Value::Bool(true));
                    let bx = if checked { "[x]" } else { "[ ]" };
                    self.item(item, &format!("- {bx} "), 2, &format!("- {bx}"), path)
                }
                _ => self.item(item, "- ", 2, "-", path),
            };
            path.pop();
            out.append(lines);
        }
        out
    }

    /// One list item. `marker` starts the first line, `width` is the content column that later
    /// lines are indented to. An item whose first paragraph is empty is written as its bare
    /// marker; any other blocks follow on the next lines (after a blank line for a task item, so
    /// that `[ ]` stays a paragraph of its own).
    fn item(
        &mut self,
        item: &Node,
        marker: &str,
        width: usize,
        bare: &str,
        path: &mut Vec<u32>,
    ) -> Out {
        let owner = self.alloc(item, path, false);
        let first = item.content.first();
        let empty_first = first.is_some_and(|f| f.r#type == "paragraph" && f.content.is_empty());
        let skip = usize::from(empty_first);
        let rest = &item.content[skip.min(item.content.len())..];
        let mut out;
        if rest.is_empty() {
            out = Out::one(bare);
        } else {
            let mut lines = self.blocks(rest, path, skip);
            let indent = " ".repeat(width);
            if empty_first {
                let task = marker.starts_with("- [");
                out = Out::one(bare);
                if task {
                    out.push("");
                }
                lines.remap(|_, l| {
                    if l.is_empty() {
                        String::new()
                    } else {
                        format!("{indent}{l}")
                    }
                });
                out.append(lines);
            } else {
                lines.prefix(marker, &indent);
                out = lines;
            }
        }
        let last = out.lines.len() - 1;
        out.spans.push(Span {
            owner,
            start: (0, 0),
            end: (last, out.lines[last].text.len()),
        });
        out
    }
}

fn is_unknown_block(node: &Node) -> bool {
    !matches!(
        node.r#type.as_str(),
        "paragraph"
            | "heading"
            | "horizontalRule"
            | "codeBlock"
            | "blockquote"
            | "callout"
            | "bulletList"
            | "orderedList"
            | "taskList"
            | "table"
            | "details"
            | "entityCard"
            | "childPage"
            | "harnessImage"
            | "harnessFile"
    )
}

fn heading_level(node: &Node) -> usize {
    node.attrs
        .get("level")
        .and_then(Value::as_u64)
        .map_or(1, |l| usize::try_from(l.clamp(1, 3)).unwrap_or(1))
}

fn table(table: &Node) -> Out {
    let rows = &table.content;
    let row = |cells: Vec<String>| {
        let inner: Vec<String> = cells
            .iter()
            .map(|c| {
                if c.is_empty() {
                    " ".to_owned()
                } else {
                    format!(" {c} ")
                }
            })
            .collect();
        format!("|{}|", inner.join("|"))
    };
    let text = |r: &Node| -> Vec<String> {
        r.content
            .iter()
            .map(|cell| {
                inline_to_string(cell.content.first().map_or(&[][..], |p| &p.content), true).text
            })
            .collect()
    };
    let Some(head) = rows.first() else {
        return Out::default();
    };
    let mut lines = vec![
        row(text(head)),
        row(head
            .content
            .iter()
            .map(|c| align_delimiter(c.str_attr("align")).to_owned())
            .collect()),
    ];
    lines.extend(rows[1..].iter().map(|r| row(text(r))));
    lines_of(lines)
}

/// Serializes a document to Wrapt Markdown (canonicalized first) with its source map.
#[must_use]
pub fn serialize(doc: &Node, options: &SerializeOptions) -> Rendered {
    let canonical = canonicalize(doc);
    let mut writer = Writer {
        arena: Vec::new(),
        block_ids: options.block_ids,
    };
    let mut path = Vec::new();
    let out = writer.blocks(&canonical.content, &mut path, 0);

    let joined = out
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let empty = js_trim(&joined).is_empty();
    let mut starts = Vec::with_capacity(out.lines.len());
    let mut at = 0usize;
    for line in &out.lines {
        starts.push(at);
        at += line.text.len() + 1;
    }
    let mut maps: Vec<Option<TextMap>> = writer
        .arena
        .iter()
        .map(|i| i.has_text.then(TextMap::default))
        .collect();
    let mut running = vec![0u32; writer.arena.len()];
    for (l, line) in out.lines.iter().enumerate() {
        for seg in &line.segs {
            if let Some(Some(map)) = maps.get_mut(seg.owner) {
                let start = running[seg.owner];
                running[seg.owner] += seg.text_len;
                map.segs.push(Seg {
                    md: starts[l] + seg.col..starts[l] + seg.col + seg.len,
                    text_start: start,
                    text_len: seg.text_len,
                    kind: seg.kind,
                });
            }
        }
    }
    let mut ranges: Vec<Range<usize>> = vec![0..0; writer.arena.len()];
    for span in &out.spans {
        let a = starts.get(span.start.0).copied().unwrap_or(0) + span.start.1;
        let b = starts.get(span.end.0).copied().unwrap_or(0) + span.end.1;
        ranges[span.owner] = a..b.max(a);
    }
    let blocks = writer
        .arena
        .into_iter()
        .zip(maps)
        .zip(ranges)
        .enumerate()
        .map(|(i, ((info, map), range))| BlockMap {
            yid: info.yid,
            id: info.id,
            path: info.path,
            node_type: info.node_type,
            range: if empty { 0..0 } else { range.clone() },
            text: map.map(|mut m| {
                m.len = running[i];
                m.anchor = if empty { 0 } else { range.end };
                m
            }),
        })
        .collect();
    Rendered {
        markdown: if empty {
            String::new()
        } else {
            format!("{joined}\n")
        },
        blocks,
    }
}
