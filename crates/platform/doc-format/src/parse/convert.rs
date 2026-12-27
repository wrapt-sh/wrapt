//! comrak's tree to nodes, with the sentinels of the pre-pass looked up again.

use comrak::nodes::{ListType, Node as Ast, NodeValue, TableAlignment};
use comrak::{Arena, Options, parse_document};
use serde_json::{Map, Value};

use super::prepass;
use super::table::{AMP, Entry, LBR, LT, LTB, Span, Table};
use crate::canonicalize::canonicalize;
use crate::grammar::{is_allowed_href, is_uuid};
use crate::model::{Mark, Node};
use crate::refs::{canonical_ref, page_key};

/// `parse`: see the parent module.
pub(super) fn parse(markdown: &str) -> Node {
    let normalized = markdown.replace("\r\n", "\n").replace('\r', "\n");
    let mut table = Table::default();
    let prepared = prepass::run(&normalized, &mut table);
    let mut options = Options::default();
    options.extension.table = true;
    options.extension.strikethrough = true;
    options.extension.tasklist = true;
    options.extension.autolink = true;
    let arena = Arena::new();
    let root = parse_document(&arena, &prepared, &options);
    let conv = Conv { table: &table };
    let mut content = conv.blocks_of(root);
    if content.is_empty() {
        content.push(Node::new("paragraph"));
    }
    canonicalize(&Node::with_content("doc", content))
}

struct Conv<'t> {
    table: &'t Table,
}

/// A block-level item before the `<details>` lines are paired.
#[derive(Clone)]
enum Item {
    Block(Node, Option<u64>),
    Marker(Marker, u64),
}

#[derive(Clone)]
enum Marker {
    Open(String),
    Close(String),
    Summary { raw: String, inner: String },
}

/// Inline output before spans (`<u>`, `==`) are paired.
enum Piece {
    N(Node),
    Open(Span, u32, Vec<Mark>),
    Close(Span, u32, Vec<Mark>),
}

fn text_node(value: &str, marks: &[Mark]) -> Node {
    Node::text(value).marked(marks.to_vec())
}

fn unescape_html(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

fn attrs(pairs: &[(&str, Value)]) -> Map<String, Value> {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert((*k).to_owned(), v.clone());
    }
    m
}

impl Conv<'_> {
    // ------------------------------------------------------------ blocks

    fn blocks_of<'a>(&self, parent: Ast<'a>) -> Vec<Node> {
        let mut items = Vec::new();
        let mut group = 0;
        for child in parent.children() {
            self.block_items(child, &mut items, &mut group);
        }
        self.build(&items)
    }

    fn block_items<'a>(&self, node: Ast<'a>, items: &mut Vec<Item>, group: &mut u64) {
        let value = node.data().value.clone();
        match value {
            NodeValue::Paragraph => {
                let kids: Vec<Ast<'a>> = node.children().collect();
                self.paragraph_items(&kids, items, group);
                *group += 1;
            }
            NodeValue::Heading(h) => {
                let content = self.inline_children(node, &[], false);
                let level = h.level.min(3);
                let mut n = Node::with_content("heading", content);
                if level != 1 {
                    n.attrs = attrs(&[("level", Value::from(level))]);
                }
                items.push(Item::Block(n, None));
            }
            NodeValue::ThematicBreak => items.push(Item::Block(Node::new("horizontalRule"), None)),
            NodeValue::CodeBlock(code) => {
                items.push(Item::Block(
                    self.code_block(&code.info, &code.literal),
                    None,
                ));
            }
            NodeValue::BlockQuote => items.push(Item::Block(self.block_quote(node), None)),
            NodeValue::List(list) => {
                for n in self.list(node, list.list_type == ListType::Ordered, list.start) {
                    items.push(Item::Block(n, None));
                }
            }
            NodeValue::Table(t) => {
                items.push(Item::Block(self.table(node, &t.alignments), None));
            }
            NodeValue::HtmlBlock(h) => {
                let raw = self.table.restore_raw(&h.literal);
                items.push(Item::Block(
                    Node::with_content("paragraph", vec![Node::text(raw.trim_end())]),
                    None,
                ));
            }
            _ => {
                // front matter, footnotes and the like are off; anything else holds blocks
                for child in node.children() {
                    self.block_items(child, items, group);
                }
            }
        }
    }

    fn code_block(&self, info: &str, literal: &str) -> Node {
        let info = self.table.restore_raw(info);
        let language = info.split_whitespace().next().unwrap_or("").to_owned();
        let mut body = self.table.restore_raw(literal);
        if body.ends_with('\n') {
            body.pop();
        }
        let lang = if language.is_empty() {
            None
        } else {
            Some(language.as_str())
        };
        let probe = body.strip_suffix('\n').unwrap_or(&body);
        match lang {
            Some("harness-embed") => {
                if let Some(reference) = canonical_ref(probe) {
                    let mut n = Node::new("entityCard");
                    n.attrs = attrs(&[("ref", Value::from(reference))]);
                    return n;
                }
            }
            Some("harness-subpage") => {
                if let Some(key) = page_key(probe) {
                    let mut n = Node::new("childPage");
                    n.attrs = attrs(&[("note_id", Value::from(key))]);
                    return n;
                }
            }
            _ => {}
        }
        let mut n = Node::new("codeBlock");
        if let Some(l) = lang {
            n.attrs = attrs(&[("language", Value::from(l))]);
        }
        if !body.is_empty() {
            n.content = vec![Node::text(&body)];
        }
        n
    }

    fn block_quote<'a>(&self, node: Ast<'a>) -> Node {
        let children: Vec<Ast<'a>> = node.children().collect();
        if let Some(&first) = children.first()
            && matches!(first.data().value, NodeValue::Paragraph)
        {
            let kids: Vec<Ast<'a>> = first.children().collect();
            let split = kids.iter().position(|k| {
                matches!(k.data().value, NodeValue::SoftBreak | NodeValue::LineBreak)
            });
            let (line, rest) = match split {
                Some(at) => (&kids[..at], &kids[at + 1..]),
                None => (&kids[..], &kids[0..0]),
            };
            if let Some(variant) = self.alert_variant(line) {
                let mut items = Vec::new();
                let mut group = 0;
                if !rest.is_empty() {
                    self.paragraph_items(rest, &mut items, &mut group);
                    group += 1;
                }
                for child in &children[1..] {
                    self.block_items(child, &mut items, &mut group);
                }
                let mut content = self.build(&items);
                if content.is_empty() {
                    content.push(Node::new("paragraph"));
                }
                let mut n = Node::with_content("callout", content);
                if variant != "info" {
                    n.attrs = attrs(&[("variant", Value::from(variant))]);
                }
                return n;
            }
        }
        Node::with_content("blockquote", self.blocks_of(node))
    }

    /// The callout variant of a first line `[!NOTE]`, `[!TIP]`, `[!WARNING]` or `[!CAUTION]`.
    fn alert_variant<'a>(&self, line: &[Ast<'a>]) -> Option<&'static str> {
        let mut text = String::new();
        for k in line {
            match &k.data().value {
                NodeValue::Text(t) => text.push_str(&self.table.restore_raw(t)),
                _ => return None,
            }
        }
        let t = text.trim_end_matches([' ', '\t']);
        match t {
            "[!NOTE]" => Some("info"),
            "[!TIP]" => Some("success"),
            "[!WARNING]" => Some("warning"),
            "[!CAUTION]" => Some("danger"),
            _ => None,
        }
    }

    fn list<'a>(&self, node: Ast<'a>, ordered: bool, start: usize) -> Vec<Node> {
        struct Group {
            task: bool,
            items: Vec<Node>,
        }
        let mut groups: Vec<Group> = Vec::new();
        for item in node.children() {
            let mut task = false;
            let mut checked = false;
            let mut skip_first = false;
            match &item.data().value {
                NodeValue::TaskItem(t) => {
                    task = true;
                    checked = t.symbol.is_some();
                }
                _ => {
                    // `- [ ]` alone: a task item with no text
                    if let Some(first) = item.first_child()
                        && matches!(first.data().value, NodeValue::Paragraph)
                    {
                        let kids: Vec<Ast<'a>> = first.children().collect();
                        let text: String = kids
                            .iter()
                            .filter_map(|k| match &k.data().value {
                                NodeValue::Text(t) => Some(t.to_string()),
                                _ => None,
                            })
                            .collect();
                        let only_text = kids
                            .iter()
                            .all(|k| matches!(k.data().value, NodeValue::Text(_)));
                        if only_text {
                            let t = text.trim();
                            if matches!(t, "[ ]" | "[x]" | "[X]") {
                                task = true;
                                checked = t != "[ ]";
                                skip_first = true;
                            }
                        }
                    }
                }
            }
            let mut items = Vec::new();
            let mut group_id = 0;
            for (idx, child) in item.children().enumerate() {
                if skip_first && idx == 0 {
                    continue;
                }
                self.block_items(child, &mut items, &mut group_id);
            }
            let mut content = self.build(&items);
            if content.first().is_none_or(|c| c.r#type != "paragraph") {
                content.insert(0, Node::new("paragraph"));
            }
            let n = if task {
                let mut n = Node::with_content("taskItem", content);
                if checked {
                    n.attrs = attrs(&[("checked", Value::Bool(true))]);
                }
                n
            } else {
                Node::with_content("listItem", content)
            };
            match groups.last_mut() {
                Some(g) if g.task == task => g.items.push(n),
                _ => groups.push(Group {
                    task,
                    items: vec![n],
                }),
            }
        }
        groups
            .into_iter()
            .enumerate()
            .map(|(i, g)| {
                if g.task {
                    Node::with_content("taskList", g.items)
                } else if ordered {
                    let mut n = Node::with_content("orderedList", g.items);
                    if i == 0 && start != 1 {
                        n.attrs = attrs(&[("start", Value::from(start))]);
                    }
                    n
                } else {
                    Node::with_content("bulletList", g.items)
                }
            })
            .collect()
    }

    fn table<'a>(&self, node: Ast<'a>, aligns: &[TableAlignment]) -> Node {
        let mut rows = Vec::new();
        for (r, row) in node.children().enumerate() {
            let mut cells = Vec::new();
            for (c, cell) in row.children().enumerate() {
                let content = self.inline_children(cell, &[], true);
                let mut n = Node::with_content(
                    if r == 0 { "tableHeader" } else { "tableCell" },
                    vec![if content.is_empty() {
                        Node::new("paragraph")
                    } else {
                        Node::with_content("paragraph", content)
                    }],
                );
                let align = match aligns.get(c) {
                    Some(TableAlignment::Left) => Some("left"),
                    Some(TableAlignment::Center) => Some("center"),
                    Some(TableAlignment::Right) => Some("right"),
                    _ => None,
                };
                if let Some(a) = align {
                    n.attrs = attrs(&[("align", Value::from(a))]);
                }
                cells.push(n);
            }
            rows.push(Node::with_content("tableRow", cells));
        }
        Node::with_content("table", rows)
    }

    // ------------------------------------------------------------ paragraphs and markers

    /// The marker a line consists of, if any.
    fn marker_line<'a>(&self, line: &[Ast<'a>]) -> Option<Entry> {
        if line.is_empty() {
            return None;
        }
        let mut text = String::new();
        for k in line {
            match &k.data().value {
                NodeValue::Text(t) => text.push_str(t),
                _ => return None,
            }
        }
        let t = text.trim_matches([' ', '\t']);
        let mut chars = t.chars();
        let c = chars.next()?;
        if chars.next().is_some() {
            return None;
        }
        match self.table.get(c)? {
            e @ (Entry::IdMarker(_)
            | Entry::DOpen(_)
            | Entry::DClose(_)
            | Entry::DSummary { .. }
            | Entry::BlockPh { .. }) => Some(e.clone()),
            _ => None,
        }
    }

    fn starts_with_ltb(line: &[Ast<'_>]) -> bool {
        line.first().is_some_and(|k| match &k.data().value {
            NodeValue::Text(t) => t.starts_with(LTB),
            _ => false,
        })
    }

    /// A paragraph's children (or the tail of one) as blocks and `<details>` markers.
    fn paragraph_items<'a>(&self, kids: &[Ast<'a>], items: &mut Vec<Item>, group: &mut u64) {
        if let Some(file) = self.file_block(kids) {
            items.push(Item::Block(file, None));
            return;
        }
        // split into lines at the breaks
        let mut lines: Vec<Vec<Ast<'a>>> = vec![Vec::new()];
        let mut breaks: Vec<Ast<'a>> = Vec::new();
        for &k in kids {
            if matches!(k.data().value, NodeValue::SoftBreak | NodeValue::LineBreak) {
                breaks.push(k);
                lines.push(Vec::new());
            } else if let Some(last) = lines.last_mut() {
                last.push(k);
            }
        }
        let mut current: Vec<Ast<'a>> = Vec::new();
        let mut have_current = false;
        let flush = |this: &Self,
                     current: &mut Vec<Ast<'a>>,
                     have: &mut bool,
                     items: &mut Vec<Item>,
                     group: u64| {
            if *have {
                let content = this.inline_nodes(current, &[], false);
                let n = if content.is_empty() {
                    Node::new("paragraph")
                } else {
                    Node::with_content("paragraph", content)
                };
                items.push(Item::Block(n, Some(group)));
            }
            current.clear();
            *have = false;
        };
        for (idx, line) in lines.iter().enumerate() {
            let marker = self.marker_line(line);
            let ltb = idx > 0 && Self::starts_with_ltb(line);
            match marker {
                Some(Entry::IdMarker(_)) => {
                    flush(self, &mut current, &mut have_current, items, *group);
                    *group += 1;
                }
                Some(Entry::BlockPh { id, ty, .. }) => {
                    flush(self, &mut current, &mut have_current, items, *group);
                    let mut pairs = vec![("type", Value::from(ty))];
                    if let Some(id) = id {
                        pairs.insert(0, ("id", Value::from(id)));
                    }
                    let mut n = Node::new("harness:placeholder");
                    n.attrs = attrs(&pairs);
                    items.push(Item::Block(n, None));
                    *group += 1;
                }
                Some(Entry::DOpen(raw)) => {
                    flush(self, &mut current, &mut have_current, items, *group);
                    items.push(Item::Marker(Marker::Open(raw), *group));
                }
                Some(Entry::DClose(raw)) => {
                    flush(self, &mut current, &mut have_current, items, *group);
                    items.push(Item::Marker(Marker::Close(raw), *group));
                }
                Some(Entry::DSummary { raw, inner }) => {
                    flush(self, &mut current, &mut have_current, items, *group);
                    items.push(Item::Marker(Marker::Summary { raw, inner }, *group));
                }
                _ => {
                    if ltb && have_current {
                        flush(self, &mut current, &mut have_current, items, *group);
                        *group += 1;
                    }
                    if have_current {
                        // the break before this line
                        if let Some(b) = breaks.get(idx - 1) {
                            current.push(*b);
                        }
                    }
                    current.extend(line.iter().copied());
                    have_current = true;
                }
            }
        }
        flush(self, &mut current, &mut have_current, items, *group);
    }

    /// `harnessImage` / `harnessFile` when the paragraph is just one `harness-file:` image or link.
    fn file_block<'a>(&self, kids: &[Ast<'a>]) -> Option<Node> {
        let real: Vec<&Ast<'a>> = kids
            .iter()
            .filter(|k| {
                if let NodeValue::Text(t) = &k.data().value {
                    !t.chars()
                        .all(|c| matches!(self.table.get(c), Some(Entry::IdMarker(_))))
                } else {
                    true
                }
            })
            .collect();
        if real.len() != 1 {
            return None;
        }
        let only = *real[0];
        let value = only.data().value.clone();
        match value {
            NodeValue::Image(link) => {
                let url = self.table.restore_text(&link.url);
                let id = file_id(&url)?;
                let mut a = Map::new();
                a.insert("file_id".to_owned(), Value::from(id));
                let alt = self.plain(only);
                if !alt.is_empty() {
                    a.insert("alt".to_owned(), Value::from(alt));
                }
                let caption = self.table.restore_text(&link.title);
                if !caption.is_empty() {
                    a.insert("caption".to_owned(), Value::from(caption));
                }
                let mut n = Node::new("harnessImage");
                n.attrs = a;
                Some(n)
            }
            NodeValue::Link(link) => {
                let url = self.table.restore_text(&link.url);
                let id = file_id(&url)?;
                let name = self.plain(only);
                if !self.plain_label(only) || name == url {
                    return None;
                }
                let mut n = Node::new("harnessFile");
                n.attrs = attrs(&[("file_id", Value::from(id)), ("name", Value::from(name))]);
                Some(n)
            }
            _ => None,
        }
    }

    /// True when a link label holds only text, code and the marks around them (no chip, mention,
    /// `<br>` or hard break).
    fn plain_label<'a>(&self, node: Ast<'a>) -> bool {
        node.children().all(|k| match &k.data().value {
            NodeValue::Text(t) => t.chars().all(|c| match self.table.get(c) {
                None | Some(Entry::Open(..) | Entry::Close(..) | Entry::Lit(_)) => true,
                Some(_) => false,
            }),
            NodeValue::SoftBreak | NodeValue::Code(_) => true,
            NodeValue::Emph | NodeValue::Strong | NodeValue::Strikethrough => self.plain_label(k),
            _ => false,
        })
    }

    /// Pairs the `<details>` lines, merges the pieces of one source paragraph that were split by
    /// an unpaired marker.
    fn build(&self, items: &[Item]) -> Vec<Node> {
        let mut out: Vec<(Node, Option<u64>)> = Vec::new();
        let mut i = 0;
        while i < items.len() {
            match &items[i] {
                Item::Block(n, g) => {
                    out.push((n.clone(), *g));
                    i += 1;
                }
                Item::Marker(Marker::Open(raw), g) => {
                    if let Some(close) = find_close(items, i) {
                        let mut inner: Vec<Item> = items[i + 1..close].to_vec();
                        let summary = match inner.first() {
                            Some(Item::Marker(Marker::Summary { inner: s, .. }, _)) => {
                                let s = unescape_html(s);
                                inner.remove(0);
                                s
                            }
                            _ => String::new(),
                        };
                        let body = self.build(&inner);
                        let mut head = Node::new("detailsSummary");
                        if !summary.is_empty() {
                            head.content = vec![Node::text(&summary)];
                        }
                        let mut content = Node::new("detailsContent");
                        content.content = body;
                        out.push((Node::with_content("details", vec![head, content]), None));
                        i = close + 1;
                    } else {
                        out.push((literal(raw), Some(*g)));
                        i += 1;
                    }
                }
                Item::Marker(Marker::Close(raw) | Marker::Summary { raw, .. }, g) => {
                    out.push((literal(raw), Some(*g)));
                    i += 1;
                }
            }
        }
        let mut merged: Vec<(Node, Option<u64>)> = Vec::new();
        for (node, group) in out {
            if let Some((prev, prev_group)) = merged.last_mut()
                && group.is_some()
                && *prev_group == group
                && prev.r#type == "paragraph"
                && node.r#type == "paragraph"
            {
                prev.content.push(Node::text(" "));
                prev.content.extend(node.content);
                continue;
            }
            merged.push((node, group));
        }
        merged.into_iter().map(|(n, _)| n).collect()
    }

    // ------------------------------------------------------------ inline

    fn inline_children<'a>(&self, node: Ast<'a>, marks: &[Mark], cell: bool) -> Vec<Node> {
        let kids: Vec<Ast<'a>> = node.children().collect();
        self.inline_nodes(&kids, marks, cell)
    }

    fn inline_nodes<'a>(&self, kids: &[Ast<'a>], marks: &[Mark], cell: bool) -> Vec<Node> {
        let mut pieces = Vec::new();
        for k in kids {
            self.piece(k, marks, cell, &mut pieces);
        }
        finish(pieces)
    }

    fn piece<'a>(&self, node: Ast<'a>, marks: &[Mark], cell: bool, out: &mut Vec<Piece>) {
        let value = node.data().value.clone();
        match value {
            NodeValue::Text(t) => self.text(&t, marks, cell, out),
            NodeValue::SoftBreak => out.push(Piece::N(text_node(" ", marks))),
            NodeValue::LineBreak => out.push(Piece::N(Node::new("hardBreak"))),
            NodeValue::Code(c) => {
                let mut m = marks.to_vec();
                m.push(Mark::new("code"));
                out.push(Piece::N(text_node(&self.table.restore_raw(&c.literal), &m)));
            }
            NodeValue::Emph => self.with_mark(node, marks, "italic", cell, out),
            NodeValue::Strong => self.with_mark(node, marks, "bold", cell, out),
            NodeValue::Strikethrough => self.with_mark(node, marks, "strike", cell, out),
            NodeValue::Link(link) => {
                let mut url = link.url.clone();
                let kids: Vec<Ast<'a>> = node.children().collect();
                // a bare autolink ends at `<` (the pre-pass hides raw `<` behind a sentinel)
                if let [only] = kids.as_slice()
                    && let NodeValue::Text(t) = &only.data().value
                {
                    let cut = t.find([LT, LTB]);
                    let bare = [t.to_string(), format!("http://{t}"), format!("mailto:{t}")]
                        .contains(&url);
                    if let (Some(cut), true) = (cut, bare) {
                        let prefix = url.len() - t.len();
                        url.truncate(prefix + cut);
                        let tail = self.table.restore_text(&t[cut..]);
                        let label = t[..cut].to_owned();
                        let href = self.table.restore_text(&url);
                        let mut m = marks.to_vec();
                        if is_allowed_href(&href) {
                            m.push(Mark::link(&href));
                        }
                        let shown =
                            if label.starts_with("www.") && href == format!("http://{label}") {
                                href.clone()
                            } else {
                                self.table.restore_text(&label)
                            };
                        out.push(Piece::N(text_node(&shown, &m)));
                        self.text(&tail, marks, cell, out);
                        return;
                    }
                }
                let href = self.table.restore_text(&url);
                let mut m = marks.to_vec();
                if is_allowed_href(&href) {
                    m.push(Mark::link(&href));
                }
                // GFM `www.` autolinks: the text is the (absolute) href it was given
                if let [only] = kids.as_slice()
                    && let NodeValue::Text(t) = &only.data().value
                {
                    let label = self.table.restore_text(t);
                    if label.starts_with("www.") && href == format!("http://{label}") {
                        out.push(Piece::N(text_node(&href, &m)));
                        return;
                    }
                }
                for k in kids {
                    self.piece(k, &m, cell, out);
                }
            }
            NodeValue::Image(link) => {
                let href = self.table.restore_text(&link.url);
                let mut alt = self.plain(node);
                if alt.is_empty() {
                    alt.clone_from(&href);
                }
                if alt.is_empty() {
                    return;
                }
                let mut m = marks.to_vec();
                if is_allowed_href(&href) {
                    m.push(Mark::link(&href));
                }
                out.push(Piece::N(text_node(&alt, &m)));
            }
            NodeValue::HtmlInline(h) => {
                out.push(Piece::N(text_node(&self.table.restore_raw(&h), marks)));
            }
            _ => {
                for k in node.children() {
                    self.piece(k, marks, cell, out);
                }
            }
        }
    }

    fn with_mark<'a>(
        &self,
        node: Ast<'a>,
        marks: &[Mark],
        name: &str,
        cell: bool,
        out: &mut Vec<Piece>,
    ) {
        let mut m = marks.to_vec();
        m.push(Mark::new(name));
        for k in node.children() {
            self.piece(k, &m, cell, out);
        }
    }

    /// Text with sentinels: literal runs, chips, mentions, breaks, span ends, placeholders.
    fn text(&self, s: &str, marks: &[Mark], cell: bool, out: &mut Vec<Piece>) {
        let mut buf = String::new();
        let flush = |buf: &mut String, out: &mut Vec<Piece>| {
            if !buf.is_empty() {
                out.push(Piece::N(text_node(buf, marks)));
                buf.clear();
            }
        };
        for c in s.chars() {
            match c {
                AMP => buf.push('&'),
                crate::parse::table::ESC_AMP => buf.push('&'),
                LT | LTB => buf.push('<'),
                LBR => buf.push('['),
                _ => match self.table.get(c) {
                    None => buf.push(c),
                    Some(entry) => match entry {
                        Entry::Lit(l) => buf.push(*l),
                        Entry::Chip {
                            raw,
                            plain,
                            cell: in_cell,
                        } => {
                            let chosen = if cell && raw.contains("\\|") {
                                in_cell.as_ref()
                            } else {
                                plain.as_ref()
                            };
                            match chosen {
                                Some((reference, label)) => {
                                    flush(&mut buf, out);
                                    let mut n = Node::new("entityRef");
                                    n.attrs
                                        .insert("ref".to_owned(), Value::from(reference.clone()));
                                    if let Some(l) = label {
                                        n.attrs.insert("label".to_owned(), Value::from(l.clone()));
                                    }
                                    n.marks = marks.to_vec();
                                    out.push(Piece::N(n));
                                }
                                None => buf.push_str(&raw.replace("\\|", "|")),
                            }
                        }
                        Entry::Mention(handle) => {
                            flush(&mut buf, out);
                            let mut n = Node::new("mention");
                            n.attrs
                                .insert("handle".to_owned(), Value::from(handle.clone()));
                            n.marks = marks.to_vec();
                            out.push(Piece::N(n));
                        }
                        Entry::Br(raw) => {
                            if cell {
                                flush(&mut buf, out);
                                out.push(Piece::N(Node::new("hardBreak")));
                            } else {
                                buf.push_str(raw);
                            }
                        }
                        Entry::IdMarker(_) => {}
                        Entry::Open(span, id) => {
                            flush(&mut buf, out);
                            out.push(Piece::Open(*span, *id, marks.to_vec()));
                        }
                        Entry::Close(span, id) => {
                            flush(&mut buf, out);
                            out.push(Piece::Close(*span, *id, marks.to_vec()));
                        }
                        Entry::InlinePh { ty, .. } => {
                            flush(&mut buf, out);
                            let mut n = Node::new("harness:inline_placeholder");
                            n.attrs.insert("type".to_owned(), Value::from(ty.clone()));
                            out.push(Piece::N(n));
                        }
                        other => buf.push_str(&other.raw()),
                    },
                },
            }
        }
        flush(&mut buf, out);
    }

    /// The plain text of a node's children (image alt text, file names): no marks, no structure.
    fn plain<'a>(&self, node: Ast<'a>) -> String {
        let mut out = String::new();
        self.plain_into(node, &mut out);
        soft_breaks(&out)
    }

    fn plain_into<'a>(&self, node: Ast<'a>, out: &mut String) {
        for k in node.children() {
            let value = k.data().value.clone();
            match value {
                NodeValue::Text(t) => {
                    for c in t.chars() {
                        match c {
                            AMP | crate::parse::table::ESC_AMP => out.push('&'),
                            LT | LTB => out.push('<'),
                            LBR => out.push('['),
                            _ => match self.table.get(c) {
                                None => out.push(c),
                                Some(Entry::Lit(l)) => out.push(*l),
                                Some(Entry::Chip { raw, plain, .. }) => match plain {
                                    Some((r, label)) => {
                                        out.push_str(label.as_deref().unwrap_or(r));
                                    }
                                    None => out.push_str(raw),
                                },
                                Some(Entry::Mention(h)) => {
                                    out.push('@');
                                    out.push_str(h);
                                }
                                Some(Entry::Open(..) | Entry::Close(..) | Entry::IdMarker(_)) => {}
                                Some(other) => out.push_str(&other.raw()),
                            },
                        }
                    }
                }
                NodeValue::Code(c) => out.push_str(&self.table.restore_raw(&c.literal)),
                NodeValue::SoftBreak | NodeValue::LineBreak => out.push(' '),
                _ => self.plain_into(k, out),
            }
        }
    }
}

fn soft_breaks(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\n' {
            while out.ends_with([' ', '\t']) {
                out.pop();
            }
            while chars.peek().is_some_and(|c| matches!(c, ' ' | '\t')) {
                chars.next();
            }
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    out
}

fn file_id(url: &str) -> Option<String> {
    let id = url.strip_prefix("harness-file:")?;
    is_uuid(id).then(|| id.to_owned())
}

fn literal(raw: &str) -> Node {
    Node::with_content("paragraph", vec![Node::text(raw)])
}

fn find_close(items: &[Item], open: usize) -> Option<usize> {
    let mut depth = 1;
    for (k, item) in items.iter().enumerate().skip(open + 1) {
        match item {
            Item::Marker(Marker::Open(_), _) => depth += 1,
            Item::Marker(Marker::Close(_), _) => {
                depth -= 1;
                if depth == 0 {
                    return Some(k);
                }
            }
            _ => {}
        }
    }
    None
}

/// Pairs the span sentinels (a mark over everything between) and writes unpaired ones as the
/// literal text they replaced.
fn finish(mut pieces: Vec<Piece>) -> Vec<Node> {
    let mut a = 0;
    while a < pieces.len() {
        if let Piece::Open(span, id, _) = &pieces[a] {
            let (span, id) = (*span, *id);
            let close = pieces
                .iter()
                .enumerate()
                .skip(a + 1)
                .find(|(_, p)| matches!(p, Piece::Close(s, i, _) if *s == span && *i == id))
                .map(|(k, _)| k);
            if let Some(b) = close {
                for piece in &mut pieces[a + 1..b] {
                    if let Piece::N(n) = piece
                        && matches!(n.r#type.as_str(), "text" | "entityRef" | "mention")
                    {
                        n.marks.push(Mark::new(span.mark()));
                    }
                }
                // mark the pair as consumed
                pieces[a] = Piece::N(Node::default());
                pieces[b] = Piece::N(Node::default());
            }
        }
        a += 1;
    }
    let mut out = Vec::new();
    for piece in pieces {
        match piece {
            Piece::N(n) if n.r#type.is_empty() => {}
            Piece::N(n) => out.push(n),
            Piece::Open(span, _, marks) => out.push(text_node(span.open_raw(), &marks)),
            Piece::Close(span, _, marks) => out.push(text_node(span.close_raw(), &marks)),
        }
    }
    out.retain(|n| n.text.as_deref() != Some(""));
    out
}
