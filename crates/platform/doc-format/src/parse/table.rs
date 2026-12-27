//! The sentinel characters the pre-pass leaves in the text it hands to comrak, and the table
//! that says what each one stands for.
//!
//! The dialect's own syntax (chips, mentions, `<u>`, `==`, `<br>`, id markers, `<details>`
//! lines, raw HTML, entities) is recognised on the source text before comrak sees it, and each
//! construct is replaced by one private-use character. comrak then only has to find the
//! CommonMark structure; the conversion looks the sentinels up again.

/// `&`: entities are never decoded.
pub(super) const AMP: char = '\u{F0000}';
/// `\&`: an escaped ampersand (text `&`, raw `\&`).
pub(super) const ESC_AMP: char = '\u{F0001}';
/// `<` that does not start an HTML block.
pub(super) const LT: char = '\u{F0002}';
/// `<` that starts an HTML block (it ends a paragraph, as in marked).
pub(super) const LTB: char = '\u{F0003}';
/// `[` of `[^`: a footnote is literal text.
pub(super) const LBR: char = '\u{F0004}';

const TABLE_BASE: u32 = 0xF0100;
const TABLE_END: u32 = 0x10_FFFD;

/// The two spans written with an open and a close sentinel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Span {
    /// `<u>` ... `</u>`.
    Underline,
    /// `==` ... `==`.
    Highlight,
}

impl Span {
    pub(super) fn open_raw(self) -> &'static str {
        match self {
            Span::Underline => "<u>",
            Span::Highlight => "==",
        }
    }

    pub(super) fn close_raw(self) -> &'static str {
        match self {
            Span::Underline => "</u>",
            Span::Highlight => "==",
        }
    }

    pub(super) fn mark(self) -> &'static str {
        match self {
            Span::Underline => "underline",
            Span::Highlight => "highlight",
        }
    }
}

/// A parsed `[[ref|label]]`.
pub(super) type ChipRef = (String, Option<String>);

/// What a table sentinel stands for.
#[derive(Debug, Clone)]
pub(super) enum Entry {
    /// A character of the source that lies in the sentinel range.
    Lit(char),
    /// A chip candidate: `plain` is the reading of the raw text, `cell` the reading inside a
    /// table cell (where `\|` means `|`).
    Chip {
        raw: String,
        plain: Option<ChipRef>,
        cell: Option<ChipRef>,
    },
    /// `@handle`.
    Mention(String),
    /// The start of a span.
    Open(Span, u32),
    /// The end of a span.
    Close(Span, u32),
    /// `<br>`, `<br/>`, `<br />`.
    Br(String),
    /// `<!-- id:… -->`.
    IdMarker(String),
    /// A line `<details …>`.
    DOpen(String),
    /// A line `</details>`.
    DClose(String),
    /// A line `<summary>…</summary>`.
    DSummary { raw: String, inner: String },
    /// `<!-- harness:block id=… type=… -->`.
    BlockPh {
        raw: String,
        id: Option<String>,
        ty: String,
    },
    /// `<!-- harness:inline type=… -->`.
    InlinePh { raw: String, ty: String },
}

impl Entry {
    /// The source text the entry replaced.
    pub(super) fn raw(&self) -> String {
        match self {
            Entry::Lit(c) => c.to_string(),
            Entry::Chip { raw, .. }
            | Entry::Br(raw)
            | Entry::IdMarker(raw)
            | Entry::DOpen(raw)
            | Entry::DClose(raw)
            | Entry::DSummary { raw, .. }
            | Entry::BlockPh { raw, .. }
            | Entry::InlinePh { raw, .. } => raw.clone(),
            Entry::Mention(handle) => format!("@{handle}"),
            Entry::Open(span, _) => span.open_raw().to_owned(),
            Entry::Close(span, _) => span.close_raw().to_owned(),
        }
    }
}

/// The sentinel table of one parse.
#[derive(Debug, Default)]
pub(super) struct Table {
    entries: Vec<Entry>,
    next_pair: u32,
}

impl Table {
    /// Adds an entry; `None` when the table is full (the construct then stays plain text).
    pub(super) fn add(&mut self, entry: Entry) -> Option<char> {
        let code = TABLE_BASE + u32::try_from(self.entries.len()).ok()?;
        if code > TABLE_END {
            return None;
        }
        let c = char::from_u32(code)?;
        self.entries.push(entry);
        Some(c)
    }

    /// A fresh id for a pair of span sentinels.
    pub(super) fn pair_id(&mut self) -> u32 {
        self.next_pair += 1;
        self.next_pair
    }

    /// The entry of a table sentinel.
    pub(super) fn get(&self, c: char) -> Option<&Entry> {
        let code = u32::from(c);
        if !(TABLE_BASE..=TABLE_END).contains(&code) {
            return None;
        }
        self.entries.get(usize::try_from(code - TABLE_BASE).ok()?)
    }

    /// The source text of `s` with every sentinel replaced by what it stood for.
    pub(super) fn restore_raw(&self, s: &str) -> String {
        self.restore(s, false)
    }

    /// Like `restore_raw`, but an escaped ampersand reads as `&` (text and URLs, not code).
    pub(super) fn restore_text(&self, s: &str) -> String {
        self.restore(s, true)
    }

    fn restore(&self, s: &str, unescape: bool) -> String {
        let mut out = String::with_capacity(s.len());
        for c in s.chars() {
            match c {
                AMP => out.push('&'),
                ESC_AMP => out.push_str(if unescape { "&" } else { "\\&" }),
                LT | LTB => out.push('<'),
                LBR => out.push('['),
                _ => match self.get(c) {
                    Some(entry) => out.push_str(&entry.raw()),
                    None => out.push(c),
                },
            }
        }
        out
    }
}

/// Whether `c` is in the range the pre-pass uses.
pub(super) fn in_sentinel_range(c: char) -> bool {
    u32::from(c) >= 0xF0000
}
