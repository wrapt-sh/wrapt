//! The Markdown subset of item text and its mapping to the `tx` fragment (ADR-0101 section 2,
//! the `harness-board-text` schema of ADR-0100). A port of `board-engine`'s `portable/markdown.ts`:
//! `**bold**`, `*italic*`, `~~strike~~`, `[label](url)`, `- ` bullet lists and `[[REF]]` chips.
//! One line is one paragraph (or one list item); a backslash escapes `\ * ~ [ ] ( ) -`. Parsing
//! is lenient: markers toggle, an unclosed marker formats the rest of the line.

use wrapt_doc_format::model::{Mark, Node};
use wrapt_doc_format::yjs;
use yrs::{Transact, TransactionMut, XmlFragmentRef};

const ESCAPABLE: &str = "\\*~[]()-";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Active {
    bold: bool,
    italic: bool,
    strike: bool,
    link: Option<String>,
}

fn escape_text(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            '\n' | '\r' => out.push(' '),
            '\\' | '*' | '~' | '[' | ']' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn escape_url(url: &str) -> String {
    let mut out = String::new();
    for ch in url.chars() {
        match ch {
            '\\' | '(' | ')' => {
                out.push('\\');
                out.push(ch);
            }
            '\n' | '\r' | ' ' => out.push_str(&format!("%{:02X}", ch as u32)),
            _ => out.push(ch),
        }
    }
    out
}

fn active_of(node: &Node) -> Active {
    let mut a = Active::default();
    for mark in &node.marks {
        match mark.r#type.as_str() {
            "bold" => a.bold = true,
            "italic" => a.italic = true,
            "strike" => a.strike = true,
            "link" => {
                a.link = mark
                    .attrs
                    .get("href")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned);
            }
            _ => {}
        }
    }
    a
}

fn transition(from: &Active, to: &Active) -> String {
    let mut out = String::new();
    if from.link != to.link {
        let close = Active {
            link: from.link.clone(),
            ..Active::default()
        };
        out += &transition(from, &close);
        if let Some(link) = &from.link {
            out += &format!("]({})", escape_url(link));
        }
        if to.link.is_some() {
            out.push('[');
        }
        let open = Active {
            link: to.link.clone(),
            ..Active::default()
        };
        out += &transition(&open, to);
        return out;
    }
    if from.bold != to.bold {
        out += "**";
    }
    if from.italic != to.italic {
        out += "*";
    }
    if from.strike != to.strike {
        out += "~~";
    }
    out
}

/// The Markdown of the inline children of one paragraph or list item.
fn inline_to_markdown(nodes: &[Node]) -> String {
    let none = Active::default();
    let mut out = String::new();
    let mut current = Active::default();
    for node in nodes {
        if node.r#type == "text" {
            let text = node.text.as_deref().unwrap_or("");
            if text.is_empty() {
                continue;
            }
            let next = active_of(node);
            out += &transition(&current, &next);
            out += &escape_text(text);
            current = next;
        } else if node.r#type == "entityRef" {
            out += &transition(&current, &none);
            current = Active::default();
            let reference = node.str_attr("ref").unwrap_or("");
            let label = node.str_attr("label").unwrap_or("");
            if !reference.is_empty() && !reference.contains(['[', ']', '\n', '\r']) {
                out += &format!("[[{reference}]]");
            } else {
                out += &escape_text(if label.is_empty() { reference } else { label });
            }
        }
    }
    out + &transition(&current, &none)
}

fn paragraph_inline(node: &Node) -> &[Node] {
    &node.content
}

/// The Markdown of a `doc` node read from a `tx` fragment (paragraphs and bullet lists).
#[must_use]
pub(crate) fn doc_to_markdown(doc: &Node) -> String {
    let mut lines: Vec<String> = Vec::new();
    for block in &doc.content {
        match block.r#type.as_str() {
            "paragraph" => {
                let line = inline_to_markdown(paragraph_inline(block));
                if line == "-" || line.starts_with("- ") {
                    lines.push(format!("\\{line}"));
                } else {
                    lines.push(line);
                }
            }
            "bulletList" => {
                for item in &block.content {
                    if item.r#type != "listItem" {
                        continue;
                    }
                    for paragraph in item.content.iter().filter(|n| n.r#type == "paragraph") {
                        lines.push(format!(
                            "- {}",
                            inline_to_markdown(paragraph_inline(paragraph))
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    lines.join("\n")
}

fn marks_of(active: &Active) -> Vec<Mark> {
    let mut marks = Vec::new();
    if active.bold {
        marks.push(Mark::new("bold"));
    }
    if active.italic {
        marks.push(Mark::new("italic"));
    }
    if active.strike {
        marks.push(Mark::new("strike"));
    }
    if let Some(link) = &active.link {
        marks.push(Mark::link(link));
    }
    marks
}

fn merge_text(nodes: Vec<Node>) -> Vec<Node> {
    let mut out: Vec<Node> = Vec::new();
    for node in nodes {
        if let Some(last) = out.last_mut()
            && last.r#type == "text"
            && node.r#type == "text"
            && last.marks == node.marks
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

struct LinkParse {
    label: String,
    url: String,
    end: usize,
}

/// Reads `[label](url)` at `start` (which holds `[`); `end` is the index after the closing paren.
fn parse_link(src: &[char], start: usize) -> Option<LinkParse> {
    let mut j = start + 1;
    while j < src.len() && src[j] != ']' {
        if src[j] == '\\' && j + 1 < src.len() {
            j += 1;
        }
        j += 1;
    }
    if j >= src.len() || src.get(j + 1) != Some(&'(') {
        return None;
    }
    let mut url = String::new();
    let mut k = j + 2;
    while k < src.len() && src[k] != ')' {
        let ch = src[k];
        if ch == '\\' && k + 1 < src.len() && ESCAPABLE.contains(src[k + 1]) {
            url.push(src[k + 1]);
            k += 2;
        } else {
            url.push(ch);
            k += 1;
        }
    }
    if k >= src.len() || url.is_empty() {
        return None;
    }
    Some(LinkParse {
        label: src[start + 1..j].iter().collect(),
        url,
        end: k + 1,
    })
}

fn starts_with(src: &[char], at: usize, pat: &str) -> bool {
    pat.chars()
        .enumerate()
        .all(|(i, c)| src.get(at + i) == Some(&c))
}

fn find_close(src: &[char], from: usize) -> Option<usize> {
    (from..src.len().saturating_sub(1)).find(|&i| src[i] == ']' && src[i + 1] == ']')
}

fn parse_inline(src: &[char], base: &Active) -> Vec<Node> {
    let mut out: Vec<Node> = Vec::new();
    let (mut bold, mut italic, mut strike) = (base.bold, base.italic, base.strike);
    let link = base.link.clone();
    let mut buf = String::new();
    let flush = |buf: &mut String, out: &mut Vec<Node>, bold: bool, italic: bool, strike: bool| {
        if buf.is_empty() {
            return;
        }
        let marks = marks_of(&Active {
            bold,
            italic,
            strike,
            link: link.clone(),
        });
        out.push(Node::text(buf).marked(marks));
        buf.clear();
    };
    let mut i = 0;
    while i < src.len() {
        let ch = src[i];
        if ch == '\\' && i + 1 < src.len() && ESCAPABLE.contains(src[i + 1]) {
            buf.push(src[i + 1]);
            i += 2;
        } else if starts_with(src, i, "**") {
            flush(&mut buf, &mut out, bold, italic, strike);
            bold = !bold;
            i += 2;
        } else if ch == '*' {
            flush(&mut buf, &mut out, bold, italic, strike);
            italic = !italic;
            i += 1;
        } else if starts_with(src, i, "~~") {
            flush(&mut buf, &mut out, bold, italic, strike);
            strike = !strike;
            i += 2;
        } else if starts_with(src, i, "[[") && find_close(src, i + 2).is_some_and(|e| e > i + 2) {
            // `find_close` is `Some` here.
            let end = find_close(src, i + 2).unwrap_or(i + 2);
            let reference: String = src[i + 2..end].iter().collect();
            if reference.contains(['[', ']', '\n']) {
                buf.push(ch);
                i += 1;
            } else {
                flush(&mut buf, &mut out, bold, italic, strike);
                out.push(
                    Node::new("entityRef")
                        .attr("ref", reference.as_str())
                        .attr("label", reference.as_str()),
                );
                i = end + 2;
            }
        } else if ch == '[' && link.is_none() {
            if let Some(parsed) = parse_link(src, i) {
                flush(&mut buf, &mut out, bold, italic, strike);
                let label: Vec<char> = parsed.label.chars().collect();
                out.extend(parse_inline(
                    &label,
                    &Active {
                        bold,
                        italic,
                        strike,
                        link: Some(parsed.url),
                    },
                ));
                i = parsed.end;
            } else {
                buf.push(ch);
                i += 1;
            }
        } else {
            buf.push(ch);
            i += 1;
        }
    }
    flush(&mut buf, &mut out, bold, italic, strike);
    merge_text(out)
}

/// Parses the Markdown subset into a `doc` node. The empty string gives no blocks.
#[must_use]
pub(crate) fn markdown_to_doc(markdown: &str) -> Node {
    let mut blocks: Vec<Node> = Vec::new();
    if markdown.is_empty() {
        return Node::new("doc");
    }
    let normalized = markdown.replace("\r\n", "\n").replace('\r', "\n");
    for line in normalized.split('\n') {
        if line == "-" || line.starts_with("- ") {
            let rest: Vec<char> = line.chars().skip(2).collect();
            let item = Node::with_content(
                "listItem",
                vec![Node::with_content(
                    "paragraph",
                    parse_inline(&rest, &Active::default()),
                )],
            );
            if let Some(last) = blocks.last_mut()
                && last.r#type == "bulletList"
            {
                last.content.push(item);
            } else {
                blocks.push(Node::with_content("bulletList", vec![item]));
            }
        } else {
            let chars: Vec<char> = line.chars().collect();
            blocks.push(Node::with_content(
                "paragraph",
                parse_inline(&chars, &Active::default()),
            ));
        }
    }
    Node::with_content("doc", blocks)
}

/// The number of characters the text shows: plain text, chips as their label.
#[must_use]
pub(crate) fn plain_len(doc: &Node) -> usize {
    fn inline(nodes: &[Node]) -> usize {
        nodes
            .iter()
            .map(|n| {
                if n.r#type == "text" {
                    n.text.as_deref().unwrap_or("").chars().count()
                } else {
                    n.str_attr("label")
                        .filter(|l| !l.is_empty())
                        .or_else(|| n.str_attr("ref"))
                        .map_or(0, |l| l.chars().count())
                }
            })
            .sum()
    }
    doc.content
        .iter()
        .map(|block| match block.r#type.as_str() {
            "bulletList" => block
                .content
                .iter()
                .flat_map(|item| item.content.iter())
                .map(|p| inline(&p.content))
                .sum(),
            _ => inline(&block.content),
        })
        .sum()
}

/// Replaces the content of `fragment` with `markdown`.
pub(crate) fn set_fragment(txn: &mut TransactionMut, fragment: &XmlFragmentRef, markdown: &str) {
    use yrs::XmlFragment;
    let len = fragment.len(txn);
    if len > 0 {
        fragment.remove_range(txn, 0, len);
    }
    yjs::write(txn, fragment, &markdown_to_doc(markdown));
}

/// Whether a block is a paragraph of unformatted text only.
fn is_plain_paragraph(block: &Node) -> bool {
    block.r#type == "paragraph"
        && block
            .content
            .iter()
            .all(|n| n.r#type == "text" && n.marks.is_empty())
}

fn plain_text(block: &Node) -> String {
    block
        .content
        .iter()
        .filter_map(|n| n.text.as_deref())
        .collect()
}

fn block_markdown(block: &Node) -> String {
    doc_to_markdown(&Node::with_content("doc", vec![block.clone()]))
}

fn utf16(chars: &[char]) -> u32 {
    u32::try_from(chars.iter().map(|c| c.len_utf16()).sum::<usize>()).unwrap_or(u32::MAX)
}

/// Rewrites the one unformatted paragraph at `index` to read `new`, touching only the characters
/// between the common prefix and the common suffix. Returns `false` (nothing written) when the
/// paragraph is not shaped as expected: it then needs the caller's fallback.
fn patch_plain_paragraph(
    txn: &mut TransactionMut,
    fragment: &XmlFragmentRef,
    index: u32,
    old: &str,
    new: &str,
) -> bool {
    use yrs::types::xml::XmlOut;
    use yrs::{Text, XmlFragment, XmlTextPrelim};
    let Some(XmlOut::Element(element)) = fragment.get(txn, index) else {
        return false;
    };
    let texts: Vec<_> = element
        .children(txn)
        .map(|c| match c {
            XmlOut::Text(t) => Some(t),
            _ => None,
        })
        .collect();
    if texts.iter().any(Option::is_none) || texts.len() > 1 {
        return false;
    }
    let Some(Some(text)) = texts.into_iter().next() else {
        // An empty paragraph: nothing to preserve.
        if !new.is_empty() {
            element.push_back(txn, XmlTextPrelim::new(new));
        }
        return true;
    };
    let (old, new): (Vec<char>, Vec<char>) = (old.chars().collect(), new.chars().collect());
    let limit = old.len().min(new.len());
    let mut prefix = 0;
    while prefix < limit && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < limit - prefix && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix] {
        suffix += 1;
    }
    let at = utf16(&old[..prefix]);
    let removed = utf16(&old[prefix..old.len() - suffix]);
    let added: String = new[prefix..new.len() - suffix].iter().collect();
    if removed > 0 {
        text.remove_range(txn, at, removed);
    }
    if !added.is_empty() {
        text.insert(txn, at, &added);
    }
    true
}

/// Makes `fragment` read as `markdown` while keeping the CRDT identity of what did not change,
/// so a person's concurrent typing next to the change survives the merge (the agent write path;
/// [`set_fragment`] deletes and recreates everything).
///
/// 1. Blocks (lines) equal at the start and at the end are left alone.
/// 2. Paragraphs of unformatted text that changed in place are edited with a common-prefix and
///    common-suffix splice: only the characters between them are deleted and inserted.
/// 3. Any other changed block (formatted, list, added or removed) is replaced on its own; the
///    blocks before and after the changed run keep their identity.
pub(crate) fn patch_fragment(txn: &mut TransactionMut, fragment: &XmlFragmentRef, markdown: &str) {
    use yrs::XmlFragment;
    let old = yjs::read(txn, fragment).content;
    let new = markdown_to_doc(markdown).content;
    let (old_md, new_md): (Vec<String>, Vec<String>) = (
        old.iter().map(block_markdown).collect(),
        new.iter().map(block_markdown).collect(),
    );
    let limit = old.len().min(new.len());
    let mut prefix = 0;
    while prefix < limit && old_md[prefix] == new_md[prefix] {
        prefix += 1;
    }
    if prefix == old.len() && prefix == new.len() {
        return;
    }
    let mut suffix = 0;
    while suffix < limit - prefix
        && old_md[old.len() - 1 - suffix] == new_md[new.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let (old_mid, new_mid) = (
        &old[prefix..old.len() - suffix],
        &new[prefix..new.len() - suffix],
    );
    let at = u32::try_from(prefix).unwrap_or(u32::MAX);
    if old_mid.len() == new_mid.len() && !old_mid.is_empty() {
        // Same number of changed blocks: edit each in place when it is plain text, replace
        // only that block otherwise.
        for (i, (o, n)) in old_mid.iter().zip(new_mid).enumerate() {
            let index = at + u32::try_from(i).unwrap_or(0);
            let patched = is_plain_paragraph(o)
                && is_plain_paragraph(n)
                && patch_plain_paragraph(txn, fragment, index, &plain_text(o), &plain_text(n));
            if !patched {
                fragment.remove_range(txn, index, 1);
                yjs::insert_block(txn, fragment, index, n);
            }
        }
        return;
    }
    // Blocks added or removed: only the changed middle is replaced; the blocks before and
    // after it keep their identity.
    let removed = u32::try_from(old_mid.len()).unwrap_or(u32::MAX);
    if removed > 0 {
        fragment.remove_range(txn, at, removed);
    }
    for (i, block) in new_mid.iter().enumerate() {
        yjs::insert_block(txn, fragment, at + u32::try_from(i).unwrap_or(0), block);
    }
}

/// The Markdown held by `fragment`.
pub(crate) fn fragment_markdown<T: yrs::ReadTxn>(txn: &T, fragment: &XmlFragmentRef) -> String {
    doc_to_markdown(&yjs::read(txn, fragment))
}

#[allow(dead_code)]
fn _assert_transact<T: Transact>(_: &T) {}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use yrs::updates::decoder::Decode;

    fn round(md: &str) -> String {
        doc_to_markdown(&markdown_to_doc(md))
    }

    #[test]
    fn markdown_round_trips() {
        for md in [
            "plain",
            "**bold** and *italic* and ~~gone~~",
            "[site](https://docs.example/a)",
            "- one\n- two",
            "line one\nline two",
            "see [[T-205]] now",
            "a \\* star",
            "",
        ] {
            assert_eq!(round(md), md, "{md}");
        }
    }

    #[test]
    fn a_fragment_holds_the_text_and_replacing_it_replaces_it() {
        let doc = yjs::new_doc(Some(7));
        let fragment = doc.get_or_insert_xml_fragment("tx");
        {
            let mut txn = doc.transact_mut();
            set_fragment(&mut txn, &fragment, "**Fictional** [[T-1]]\n- item");
        }
        assert_eq!(
            fragment_markdown(&doc.transact(), &fragment),
            "**Fictional** [[T-1]]\n- item"
        );
        {
            let mut txn = doc.transact_mut();
            set_fragment(&mut txn, &fragment, "new");
        }
        assert_eq!(fragment_markdown(&doc.transact(), &fragment), "new");
    }

    /// Two forks of one state: the agent patches the text, a person types next to it; both
    /// merge in either order and keep both changes.
    fn fork_of(state: &[u8], client: u64) -> yrs::Doc {
        let doc = yjs::new_doc(Some(client));
        let update = yrs::Update::decode_v1(state).unwrap();
        doc.transact_mut().apply_update(update).unwrap();
        doc
    }

    fn state_of(doc: &yrs::Doc) -> Vec<u8> {
        yjs::encode_state(doc)
    }

    fn merged(a: &yrs::Doc, b: &yrs::Doc) -> String {
        let doc = fork_of(&state_of(a), 99);
        let update = yrs::Update::decode_v1(&state_of(b)).unwrap();
        doc.transact_mut().apply_update(update).unwrap();
        let fragment = doc.get_or_insert_xml_fragment("tx");
        fragment_markdown(&doc.transact(), &fragment)
    }

    fn base(md: &str) -> yrs::Doc {
        let doc = yjs::new_doc(Some(1));
        let fragment = doc.get_or_insert_xml_fragment("tx");
        set_fragment(&mut doc.transact_mut(), &fragment, md);
        doc
    }

    #[test]
    fn a_patched_paragraph_keeps_a_concurrent_human_insert() {
        let start = base("Ship the draft on Friday");
        let agent = fork_of(&state_of(&start), 2);
        let human = fork_of(&state_of(&start), 3);
        // The agent rewrites the end; the person types at the start, withheld until later.
        let fragment = agent.get_or_insert_xml_fragment("tx");
        patch_fragment(
            &mut agent.transact_mut(),
            &fragment,
            "Ship the draft on Monday",
        );
        let fragment = human.get_or_insert_xml_fragment("tx");
        {
            use yrs::{Text, XmlFragment, types::xml::XmlOut};
            let mut txn = human.transact_mut();
            let Some(XmlOut::Element(p)) = fragment.get(&txn, 0) else {
                panic!("a paragraph")
            };
            let Some(XmlOut::Text(t)) = p.children(&txn).next() else {
                panic!("a text")
            };
            t.insert(&mut txn, 0, "URGENT: ");
        }
        assert_eq!(
            merged(&agent, &human),
            "URGENT: Ship the draft on Monday",
            "the person's typing survives the agent's patch"
        );
        assert_eq!(merged(&human, &agent), "URGENT: Ship the draft on Monday");
    }

    #[test]
    fn a_set_fragment_rewrite_would_lose_the_concurrent_insert() {
        // The contrast that motivates the splice: delete-and-recreate drops the other client's
        // characters (they sit inside the deleted run).
        let start = base("Ship the draft on Friday");
        let agent = fork_of(&state_of(&start), 2);
        let human = fork_of(&state_of(&start), 3);
        let fragment = agent.get_or_insert_xml_fragment("tx");
        set_fragment(
            &mut agent.transact_mut(),
            &fragment,
            "Ship the draft on Monday",
        );
        let fragment = human.get_or_insert_xml_fragment("tx");
        {
            use yrs::{Text, XmlFragment, types::xml::XmlOut};
            let mut txn = human.transact_mut();
            let Some(XmlOut::Element(p)) = fragment.get(&txn, 0) else {
                panic!("a paragraph")
            };
            let Some(XmlOut::Text(t)) = p.children(&txn).next() else {
                panic!("a text")
            };
            t.insert(&mut txn, 0, "URGENT: ");
        }
        assert!(!merged(&agent, &human).contains("URGENT"));
    }

    #[test]
    fn patching_changes_only_what_differs() {
        for (from, to) in [
            ("one\ntwo\nthree", "one\n2\nthree"),
            ("one\ntwo", "one\ntwo\nthree"),
            ("one\ntwo\nthree", "one\nthree"),
            ("**bold** word", "**bold** words"),
            ("- a\n- b", "- a\n- c"),
            ("", "new"),
            ("gone", ""),
            ("emoji \u{1F600} end", "emoji \u{1F601} end"),
            ("same", "same"),
        ] {
            let doc = base(from);
            let fragment = doc.get_or_insert_xml_fragment("tx");
            patch_fragment(&mut doc.transact_mut(), &fragment, to);
            assert_eq!(
                fragment_markdown(&doc.transact(), &fragment),
                to,
                "{from} -> {to}"
            );
        }
    }

    /// The person types into the block at `block` (start of its text) on `doc`.
    fn human_types(doc: &yrs::Doc, block: u32, at_start: &str) {
        use yrs::{Text, XmlFragment, types::xml::XmlOut};
        let fragment = doc.get_or_insert_xml_fragment("tx");
        let mut txn = doc.transact_mut();
        let Some(XmlOut::Element(p)) = fragment.get(&txn, block) else {
            panic!("a paragraph")
        };
        let Some(XmlOut::Text(t)) = p.children(&txn).next() else {
            panic!("a text")
        };
        t.insert(&mut txn, 0, at_start);
    }

    /// The agent changes blocks before an unchanged one; a withheld human insertion
    /// into the unchanged block (after the first difference) must survive.
    fn survives(from: &str, to: &str, block: u32, expect: &str) {
        let start = base(from);
        let agent = fork_of(&state_of(&start), 2);
        let human = fork_of(&state_of(&start), 3);
        let fragment = agent.get_or_insert_xml_fragment("tx");
        patch_fragment(&mut agent.transact_mut(), &fragment, to);
        human_types(&human, block, ">> ");
        assert_eq!(merged(&agent, &human), expect, "{from} -> {to}");
        assert_eq!(
            merged(&human, &agent),
            expect,
            "{from} -> {to} (other order)"
        );
    }

    #[test]
    fn a_paragraph_inserted_before_an_unchanged_one_keeps_its_human_typing() {
        survives("one\ntwo", "new\none\ntwo", 1, "new\none\n>> two");
        survives("one\ntwo", "one\nnew\ntwo", 1, "one\nnew\n>> two");
        survives("one\ntwo\nthree", "one\nthree", 2, "one\n>> three");
    }

    #[test]
    fn a_formatted_or_list_change_keeps_the_unchanged_blocks_after_it() {
        survives(
            "**bold** word\nlast",
            "**bold** words\nlast",
            1,
            "**bold** words\n>> last",
        );
        survives("- a\n- b\ntail", "- a\n- c\ntail", 1, "- a\n- c\n>> tail");
        survives(
            "head\n**x** y\nlast",
            "head\n**x** z\nplus\nlast",
            2,
            "head\n**x** z\nplus\n>> last",
        );
    }

    #[test]
    fn an_untouched_block_keeps_its_identity_when_another_is_patched() {
        let start = base("keep me\nchange me");
        let human = fork_of(&state_of(&start), 3);
        let agent = fork_of(&state_of(&start), 2);
        let fragment = agent.get_or_insert_xml_fragment("tx");
        patch_fragment(&mut agent.transact_mut(), &fragment, "keep me\nchanged");
        // The person edits the untouched first block.
        let fragment = human.get_or_insert_xml_fragment("tx");
        {
            use yrs::{Text, XmlFragment, types::xml::XmlOut};
            let mut txn = human.transact_mut();
            let Some(XmlOut::Element(p)) = fragment.get(&txn, 0) else {
                panic!("a paragraph")
            };
            let Some(XmlOut::Text(t)) = p.children(&txn).next() else {
                panic!("a text")
            };
            t.insert(&mut txn, 0, ">> ");
        }
        assert_eq!(merged(&agent, &human), ">> keep me\nchanged");
    }
}

/// The plain text the Markdown shows, for the search index: formatting dropped, a chip as its
/// label (or its reference), paragraphs and list items on their own lines.
#[must_use]
pub(crate) fn markdown_plain(markdown: &str) -> String {
    fn inline(nodes: &[Node], out: &mut String) {
        for node in nodes {
            if node.r#type == "text" {
                out.push_str(node.text.as_deref().unwrap_or(""));
            } else if let Some(label) = node
                .str_attr("label")
                .filter(|l| !l.is_empty())
                .or_else(|| node.str_attr("ref"))
            {
                out.push_str(label);
            }
        }
    }
    let doc = markdown_to_doc(markdown);
    let mut lines: Vec<String> = Vec::new();
    for block in &doc.content {
        if block.r#type == "bulletList" {
            for item in &block.content {
                for paragraph in &item.content {
                    let mut line = String::new();
                    inline(&paragraph.content, &mut line);
                    lines.push(line);
                }
            }
        } else {
            let mut line = String::new();
            inline(&block.content, &mut line);
            lines.push(line);
        }
    }
    lines.retain(|l| !l.trim().is_empty());
    lines.join("\n")
}

#[cfg(test)]
mod plain_tests {
    use super::markdown_plain;

    #[test]
    fn formatting_is_dropped_and_chips_show_their_reference() {
        assert_eq!(markdown_plain("**Ship** the *beta*"), "Ship the beta");
        assert_eq!(markdown_plain("see [[T-1]] now"), "see T-1 now");
        assert_eq!(markdown_plain("- one\n- two"), "one\ntwo");
        assert_eq!(markdown_plain(""), "");
    }
}
