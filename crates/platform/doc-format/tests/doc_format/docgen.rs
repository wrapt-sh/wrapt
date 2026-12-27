//! A seeded generator of documents over the whole schema: an exact port of WK0's `test-gen.ts`
//! (mulberry32 and the same sequence of draws), so seed `n` makes the same document here and in
//! the TypeScript property tests. `generate_doc` makes documents anywhere in the schema (empty
//! paragraphs, edge spaces, merged cells, ...); the tests pass them through `canonicalize` to get
//! documents in the canonical domain.
#![allow(dead_code)]
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::needless_pass_by_value
)]

use serde_json::Value;
use wrapt_doc_format::{Mark, Node};

/// mulberry32.
pub struct Rng(u32);

impl Rng {
    pub fn new(seed: u32) -> Self {
        Self(seed)
    }

    pub fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x6d2b_79f5);
        let mut t = self.0;
        t = (t ^ (t >> 15)).wrapping_mul(t | 1);
        t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
        f64::from(t ^ (t >> 14)) / 4_294_967_296.0
    }
}

fn int(rng: &mut Rng, n: usize) -> usize {
    (rng.next() * n as f64).floor() as usize
}

fn pick<'a, T>(rng: &mut Rng, list: &'a [T]) -> &'a T {
    &list[int(rng, list.len())]
}

fn chance(rng: &mut Rng, p: f64) -> bool {
    rng.next() < p
}

const WORDS: &[&str] = &[
    "alpha",
    "beta",
    "Gamma",
    "delta1",
    "x",
    "q",
    "2024",
    "é",
    "日本語",
    "naïve",
    "a_b",
    "snake_case",
    "foo-bar",
    "a.b",
    "it's",
    "ok",
    "Zed",
    "7",
];
const PUNCT: &[&str] = &[
    ",", ".", ";", ":", "(", ")", "\"", "'", "?", "!", "/", "%", "+", "-", "$",
];
const SYNTAX: &[&str] = &[
    "~",
    "~~",
    "~x~",
    "~~x~~",
    "==",
    "=",
    "==x==",
    "===",
    "https://wrapt.example",
    "http://x.example/a_b",
    "www.wrapt.example",
    "maya@wrapt.example",
    "@maya",
    "@a.b",
    "@",
    "a@b",
    "@@x",
    "[[T-1]]",
    "[[T-1|x]]",
    "[x]",
    "[x](y)",
    "![i](u)",
    "<u>",
    "</u>",
    "<u>x</u>",
    "<p>x</p>",
    "<br>",
    "<br/>",
    "<!-- c -->",
    "<!-- id:abc -->",
    "&amp;",
    "&#35;",
    "&",
    "\\",
    "\\*",
    "*",
    "**",
    "_",
    "__",
    "_x_",
    "`",
    "``",
    "```",
    "~~~",
    "#",
    "# h",
    "##",
    ">",
    "> q",
    "-",
    "- x",
    "+",
    "+ x",
    "1.",
    "1. x",
    "2)",
    "1) x",
    "|",
    "| x |",
    "---",
    "***",
    "___",
    "===",
    "--- | ---",
    ":--- | ---",
    "* * *",
    "<details>",
    "</details>",
    "<summary>",
    "[!NOTE]",
    "[^1]",
    "$x$",
    "!",
    "![",
    "<",
    "<a",
    "</a>",
    "<?x",
    "<!x",
    "ftp://x.example",
    "HTTP://X.EXAMPLE",
    "mailto:a@b.example",
    "www.",
    "wwww.x",
    "@maya.",
    "@maya-x",
    " ",
    "\t",
];
const HANDLES: &[&str] = &[
    "maya",
    "jo",
    "a1",
    "Jo.Lee",
    "x_y-z",
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
];
const REFS: &[&str] = &[
    "T-205",
    "M-41@01:40",
    "N-12",
    "T-9#frag",
    "P-3",
    "D-77",
    "gh:org.repo",
    "T-1/c-2",
];
const LABELS: &[Option<&str>] = &[
    Some("the task"),
    Some("east | west"),
    Some("a*b*"),
    Some("x_y_"),
    Some("[b]"),
    Some("back\\slash"),
    Some("日本語"),
    Some("a`b"),
    Some("q\"q"),
    Some("#1"),
    Some("a]"),
    Some("  padded  "),
    Some(""),
    Some("x]]y"),
    Some("two\nlines"),
    None,
    None,
    None,
];
const HREFS: &[&str] = &[
    "https://wrapt.example/a",
    "https://wrapt.example/a_(b)",
    "https://wrapt.example/a b",
    "http://x.example/?q=1&r=2",
    "/notes/N-12",
    "/a(b",
    "mailto:maya@wrapt.example",
    "https://wrapt.example/x\\y",
    "harness-file:0190c5e0-aaaa-7bbb-8ccc-0123456789ab",
];
const UUIDS: &[&str] = &[
    "0190c5e0-aaaa-7bbb-8ccc-0123456789ab",
    "0190c5e0-bbbb-7bbb-8ccc-0123456789cd",
];
const LANGS: &[Option<&str>] = &[
    None,
    Some("js"),
    Some("rust"),
    Some("harness-view"),
    Some("c++"),
    Some("harness-embed"),
    Some("harness-subpage"),
];
const CODE_BITS: &[&str] = &[
    "let x = 1;",
    "  indented",
    "\tTabbed",
    "",
    "   ",
    "```",
    "~~~",
    "`",
    "``",
    "| a | b |",
    "</details>",
    "# not a heading",
    "- not a list",
    "> quote",
    "T-205",
    "N-12",
    "not a ref",
    "trailing   ",
    "\\",
    "$",
    "<br>",
    "<u>x</u>",
    "&amp;",
    "é",
];

fn is_w(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_ws(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

fn words(rng: &mut Rng, alnum: bool) -> String {
    let n = 1 + int(rng, 4);
    let mut parts: Vec<&str> = Vec::new();
    for _ in 0..n {
        let kind = rng.next();
        if kind < 0.55 {
            parts.push(pick(rng, WORDS));
        } else if kind < 0.85 {
            parts.push(pick(rng, SYNTAX));
        } else {
            parts.push(pick(rng, PUNCT));
        }
    }
    let mut out = String::new();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 && chance(rng, 0.7) {
            out.push(' ');
        }
        out.push_str(part);
    }
    if alnum {
        let starts: Vec<&&str> = WORDS
            .iter()
            .filter(|w| w.chars().next().is_some_and(is_w))
            .collect();
        let first = **pick(rng, &starts);
        let ends: Vec<&&str> = WORDS
            .iter()
            .filter(|w| w.chars().last().is_some_and(is_w))
            .collect();
        let last = **pick(rng, &ends);
        out = format!("{first} {out} {last}");
        if chance(rng, 0.4) {
            let mut collapsed = String::new();
            let mut prev_space = false;
            for c in out.chars() {
                if c == ' ' {
                    if !prev_space {
                        collapsed.push(c);
                    }
                    prev_space = true;
                } else {
                    collapsed.push(c);
                    prev_space = false;
                }
            }
            out = collapsed;
        }
    } else {
        if chance(rng, 0.2) {
            out = format!(" {out}");
        }
        if chance(rng, 0.2) {
            out = format!("{out} ");
        }
    }
    out
}

fn mark(name: &str) -> Mark {
    Mark::new(name)
}

fn marks(rng: &mut Rng, allow_code: bool) -> Vec<Mark> {
    let mut out = Vec::new();
    if chance(rng, 0.12) {
        out.push(Mark::link(pick(rng, HREFS)));
    }
    for m in ["bold", "italic", "underline", "strike", "highlight"] {
        if chance(rng, 0.14) {
            out.push(mark(m));
        }
    }
    if allow_code && chance(rng, 0.15) {
        out.push(mark("code"));
    }
    out
}

fn without(marks: Vec<Mark>, names: &[&str]) -> Vec<Mark> {
    marks
        .into_iter()
        .filter(|m| !names.contains(&m.r#type.as_str()))
        .collect()
}

fn text_with(value: &str, marks: Vec<Mark>) -> Node {
    Node::text(value).marked(marks)
}

fn inline(rng: &mut Rng, max: usize) -> Vec<Node> {
    let mut nodes = Vec::new();
    let count = int(rng, max + 1);
    for i in 0..count {
        let kind = rng.next();
        let mut m = marks(rng, true);
        let is_code = m.iter().any(|x| x.r#type == "code");
        if is_code || kind >= 0.62 {
            m = without(m, &["bold", "italic", "strike"]);
        }
        let has = |m: &[Mark], n: &str| m.iter().any(|x| x.r#type == n);
        if has(&m, "strike") && (has(&m, "bold") || has(&m, "italic")) {
            m = without(m, &["strike"]);
        }
        if kind < 0.62 {
            let mut value: String;
            if is_code {
                let n = 1 + int(rng, 3);
                let mut pool: Vec<&str> = WORDS.to_vec();
                pool.extend_from_slice(SYNTAX);
                pool.extend_from_slice(&[" ", "  ", "`", "``", "a`b", "|"]);
                let items: Vec<&str> = (0..n).map(|_| *pick(rng, &pool)).collect();
                let sep = if chance(rng, 0.5) { " " } else { "" };
                value = items.join(sep);
                if chance(rng, 0.3) {
                    value = format!(" {value}");
                }
                if chance(rng, 0.3) {
                    value = format!("{value} ");
                }
                if value.is_empty() {
                    value = "x".to_owned();
                }
            } else {
                value = words(rng, !m.is_empty());
            }
            if !value.is_empty() && value.chars().all(is_ws) && !is_code {
                value = "w".to_owned();
            }
            let link_href = m
                .iter()
                .find(|x| x.r#type == "link")
                .and_then(|x| x.attrs.get("href"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            if let Some(href) = link_href
                && !is_code
                && chance(rng, 0.4)
            {
                value = if href.starts_with("mailto:") && chance(rng, 0.5) {
                    href["mailto:".len()..].to_owned()
                } else {
                    href
                };
            }
            let chars: Vec<char> = value.chars().collect();
            let edge_ok = chars.len() >= 2
                && (chars[0].is_alphabetic() || chars[0].is_numeric())
                && chars
                    .last()
                    .is_some_and(|c| c.is_alphabetic() || c.is_numeric());
            if !edge_ok {
                m = without(m, &["bold", "italic", "strike"]);
            }
            nodes.push(text_with(&value, m));
        } else if kind < 0.72 {
            let label = *pick(rng, LABELS);
            let reference = *pick(rng, REFS);
            let mut n = Node::new("entityRef").attr("ref", reference);
            if let Some(l) = label {
                n = n.attr("label", l);
            }
            nodes.push(n.marked(without(m, &["code"])));
        } else if kind < 0.8 {
            let handle = *pick(rng, HANDLES);
            nodes.push(
                Node::new("mention")
                    .attr("handle", handle)
                    .marked(without(m, &["code"])),
            );
        } else if kind < 0.88 && i > 0 {
            nodes.push(Node::new("hardBreak"));
        } else if kind < 0.9 {
            let a = *pick(rng, WORDS);
            let b = *pick(rng, WORDS);
            nodes.push(text_with(&format!("{a}\n{b}"), m));
        } else {
            nodes.push(text_with(pick(rng, SYNTAX), Vec::new()));
        }
    }
    nodes
}

fn text_block(rng: &mut Rng, heading: bool) -> Node {
    let content = inline(rng, 5);
    let mut n = Node::new(if heading { "heading" } else { "paragraph" });
    if heading {
        n = n.attr("level", 1 + int(rng, 5) as u64);
    }
    if !content.is_empty() || chance(rng, 0.5) {
        n.content = content;
    }
    n
}

fn code_block(rng: &mut Rng) -> Node {
    let n = int(rng, 5);
    let lines: Vec<&str> = (0..n).map(|_| *pick(rng, CODE_BITS)).collect();
    let mut value = lines.join("\n");
    if chance(rng, 0.2) {
        value.push('\n');
    }
    if chance(rng, 0.1) {
        value = format!("\n{value}");
    }
    let language = *pick(rng, LANGS);
    let mut node = Node::new("codeBlock");
    if let Some(l) = language {
        node = node.attr("language", l);
    }
    if !value.is_empty() {
        node.content = vec![Node::text(&value)];
    }
    node
}

fn table(rng: &mut Rng) -> Node {
    let cols = 1 + int(rng, 3);
    let row_count = 1 + int(rng, 3);
    let mut rows = Vec::new();
    for r in 0..row_count {
        let width = if chance(rng, 0.15) {
            1 + int(rng, 4)
        } else {
            cols
        };
        let mut cells = Vec::new();
        for _ in 0..width {
            let mut attrs: Vec<(&str, Value)> = Vec::new();
            if chance(rng, 0.3) {
                attrs.push((
                    "align",
                    Value::from(*pick(rng, &["left", "center", "right"])),
                ));
            }
            if chance(rng, 0.08) {
                attrs.push(("colspan", Value::from(2)));
            }
            if chance(rng, 0.05) {
                attrs.push(("rowspan", Value::from(2)));
            }
            let content = inline(rng, 3);
            let header = r == 0 || chance(rng, 0.05);
            let mut cell = Node::with_content(
                if header { "tableHeader" } else { "tableCell" },
                vec![Node::with_content("paragraph", content)],
            );
            for (k, v) in attrs {
                cell = cell.attr(k, v);
            }
            cells.push(cell);
        }
        rows.push(Node::with_content("tableRow", cells));
    }
    Node::with_content("table", rows)
}

fn block(rng: &mut Rng, depth: usize) -> Node {
    let kind = rng.next();
    let nest = depth < 3;
    if kind < 0.3 {
        return text_block(rng, false);
    }
    if kind < 0.38 {
        return text_block(rng, true);
    }
    if kind < 0.46 {
        return code_block(rng);
    }
    if kind < 0.5 {
        return Node::new("horizontalRule");
    }
    if kind < 0.56 && nest {
        return Node::with_content("blockquote", blocks(rng, depth + 1));
    }
    if kind < 0.62 && nest {
        let variant = *pick(rng, &["info", "success", "warning", "danger"]);
        return Node::with_content("callout", blocks(rng, depth + 1)).attr("variant", variant);
    }
    if kind < 0.76 && nest {
        let ty = *pick(rng, &["bulletList", "orderedList", "taskList"]);
        let n = 1 + int(rng, 3);
        let mut items = Vec::new();
        for _ in 0..n {
            let task = ty == "taskList";
            let checked = task && chance(rng, 0.4);
            let mut content = vec![text_block(rng, false)];
            if chance(rng, 0.4) {
                content.extend(blocks(rng, depth + 1));
            }
            let mut item = Node::with_content(if task { "taskItem" } else { "listItem" }, content);
            if checked {
                item = item.attr("checked", true);
            }
            items.push(item);
        }
        let mut list = Node::with_content(ty, items);
        if ty == "orderedList" && chance(rng, 0.4) {
            list = list.attr("start", int(rng, 120) as u64);
        }
        return list;
    }
    if kind < 0.82 {
        return table(rng);
    }
    if kind < 0.88 && nest {
        let summary = *pick(
            rng,
            &[
                "Title",
                "A & B <c>",
                "</summary>",
                "x  y",
                "",
                "&amp;",
                "**not bold**",
            ],
        );
        let mut head = Node::new("detailsSummary");
        if !summary.is_empty() {
            head.content = vec![Node::text(summary)];
        }
        let body = Node::with_content("detailsContent", blocks(rng, depth + 1));
        return Node::with_content("details", vec![head, body]);
    }
    if kind < 0.91 {
        let mut pool: Vec<&str> = REFS.to_vec();
        pool.push("bad ref");
        return Node::new("entityCard").attr("ref", *pick(rng, &pool));
    }
    if kind < 0.94 {
        return Node::new("childPage").attr("note_id", *pick(rng, &["N-12", "N-9", "T-5", "n-3"]));
    }
    if kind < 0.97 {
        let mut n = Node::new("harnessImage").attr("file_id", *pick(rng, UUIDS));
        if chance(rng, 0.6) {
            n = n.attr("alt", *pick(rng, &["A cat", "a*b]", "", "q\"q", "x\ny"]));
        }
        if chance(rng, 0.4) {
            n = n.attr(
                "caption",
                *pick(rng, &["The \"cat\"", "back\\slash", "plain"]),
            );
        }
        if chance(rng, 0.3) {
            n = n.attr("width", 320);
        }
        return n;
    }
    let mut n = Node::new("harnessFile")
        .attr("file_id", *pick(rng, UUIDS))
        .attr(
            "name",
            *pick(rng, &["report.pdf", "a [b].txt", "x_y*z", "two\nlines"]),
        );
    if chance(rng, 0.5) {
        n = n.attr("size", 1024);
    }
    n
}

fn blocks(rng: &mut Rng, depth: usize) -> Vec<Node> {
    let n = 1 + int(rng, if depth == 0 { 5 } else { 3 });
    (0..n).map(|_| block(rng, depth)).collect()
}

/// A valid document anywhere in the schema (most are outside the canonical domain).
pub fn generate_doc(rng: &mut Rng) -> Node {
    Node::with_content("doc", blocks(rng, 0))
}
