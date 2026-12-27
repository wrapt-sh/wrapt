//! The pre-pass: recognises the dialect's own syntax in the source text (ports of WK0's
//! tokenizers in `tokenizers/*.ts`, `skip.ts` and `mention-grammar.ts`) and replaces it with
//! sentinels (see `table.rs`) before comrak parses the CommonMark structure.

use super::table::{AMP, ESC_AMP, Entry, LBR, LT, LTB, Span, Table, in_sentinel_range};
use super::text_ref::parse_text_ref;
use crate::grammar::{is_js_space, match_mention};

/// Replaces the dialect's syntax in `src` by sentinels.
pub(super) fn run(src: &str, table: &mut Table) -> String {
    let mut pre = Pre {
        chars: src.chars().collect(),
        out: String::with_capacity(src.len() + 16),
        table,
        closers: Vec::new(),
    };
    pre.scan();
    pre.out
}

struct Pre<'t> {
    chars: Vec<char>,
    out: String,
    table: &'t mut Table,
    /// Pending span closers, innermost last: (position, span, pair id).
    closers: Vec<(usize, Span, u32)>,
}

impl Pre<'_> {
    fn n(&self) -> usize {
        self.chars.len()
    }

    fn starts_with(&self, i: usize, pat: &str) -> bool {
        pat.chars()
            .enumerate()
            .all(|(k, p)| self.chars.get(i + k) == Some(&p))
    }

    fn push_entry(&mut self, entry: Entry, fallback: &str) {
        match self.table.add(entry) {
            Some(c) => self.out.push(c),
            None => self.out.push_str(fallback),
        }
    }

    /// Copies `[from, to)` verbatim.
    fn copy(&mut self, from: usize, to: usize) {
        self.out.extend(self.chars[from..to].iter());
    }

    /// Copies `[from, to)` replacing only `&` and `\&`.
    fn copy_amp(&mut self, from: usize, to: usize) {
        let mut i = from;
        while i < to {
            let c = self.chars[i];
            if c == '\\' && i + 1 < to {
                if self.chars[i + 1] == '&' {
                    self.out.push(ESC_AMP);
                } else {
                    self.out.push('\\');
                    self.out.push(self.chars[i + 1]);
                }
                i += 2;
                continue;
            }
            self.out.push(if c == '&' { AMP } else { c });
            i += 1;
        }
    }

    fn prev(&self, i: usize) -> Option<char> {
        i.checked_sub(1).map(|p| self.chars[p])
    }

    fn scan(&mut self) {
        let n = self.n();
        let mut i = 0;
        while i < n {
            if let Some(&(pos, span, _)) = self.closers.last() {
                if i == pos {
                    let (_, span2, id) = self.closers.pop().unwrap_or((pos, span, 0));
                    self.push_entry(Entry::Close(span2, id), span2.close_raw());
                    i += span2.close_raw().chars().count();
                    continue;
                }
                if i > pos {
                    // a skipped region swallowed the closer: the opener stays unpaired
                    self.closers.pop();
                }
            }
            if (i == 0 || self.chars[i - 1] == '\n') && self.line_marker(&mut i) {
                continue;
            }
            let c = self.chars[i];
            i = match c {
                '\\' => self.escape(i),
                '`' => self.backticks(i),
                '[' => self.bracket(i),
                ']' => self.close_bracket(i),
                '<' => self.angle(i),
                '&' => {
                    self.out.push(AMP);
                    i + 1
                }
                '=' => self.equals(i),
                '@' => self.at(i),
                'h' | 'H' | 'w' | 'W' => self.url(i),
                c if in_sentinel_range(c) => {
                    self.push_entry(Entry::Lit(c), "\u{FFFD}");
                    i + 1
                }
                c => {
                    self.out.push(c);
                    i + 1
                }
            };
        }
    }

    // ------------------------------------------------------------ line markers

    /// A line that is only `<details …>`, `</details>` or `<summary>…</summary>`, after the
    /// container prefix (`>`, list markers). Returns whether the line was consumed.
    fn line_marker(&mut self, i: &mut usize) -> bool {
        let n = self.n();
        let start = *i;
        let mut end = start;
        while end < n && self.chars[end] != '\n' {
            end += 1;
        }
        let line = &self.chars[start..end];
        let prefix = prefix_end(line);
        let rest: String = line[prefix..].iter().collect();
        let entry = if let Some(raw) = details_open(&rest) {
            Entry::DOpen(raw)
        } else if let Some(raw) = details_close(&rest) {
            Entry::DClose(raw)
        } else if let Some((raw, inner)) = summary(&rest) {
            Entry::DSummary { raw, inner }
        } else {
            return false;
        };
        let fallback = rest.clone();
        self.copy(start, start + prefix);
        self.push_entry(entry, &fallback);
        *i = end;
        true
    }

    // ------------------------------------------------------------ escapes, code, brackets

    fn escape(&mut self, i: usize) -> usize {
        match self.chars.get(i + 1) {
            Some('&') => {
                self.out.push(ESC_AMP);
                i + 2
            }
            Some(&next) if in_sentinel_range(next) => {
                self.out.push('\\');
                i + 1
            }
            Some(&next) => {
                self.out.push('\\');
                self.out.push(next);
                i + 2
            }
            None => {
                self.out.push('\\');
                i + 1
            }
        }
    }

    fn backticks(&mut self, i: usize) -> usize {
        match code_span_end(&self.chars, i, self.n()) {
            Some((_, end)) => {
                self.copy(i, end);
                end
            }
            None => {
                let mut run = 0;
                while self.chars.get(i + run) == Some(&'`') {
                    run += 1;
                }
                self.copy(i, i + run);
                i + run
            }
        }
    }

    fn bracket(&mut self, i: usize) -> usize {
        if self.starts_with(i, "[[") {
            if let Some(next) = self.chip(i) {
                return next;
            }
            self.out.push('[');
            return i + 1;
        }
        if self.chars.get(i + 1) == Some(&'^') {
            self.out.push(LBR);
            return i + 1;
        }
        self.out.push('[');
        i + 1
    }

    fn chip(&mut self, i: usize) -> Option<usize> {
        let n = self.n();
        let mut close = i + 2;
        while close + 1 < n {
            if self.chars[close] == '\n' {
                return None;
            }
            if self.chars[close] == ']' && self.chars[close + 1] == ']' {
                break;
            }
            close += 1;
        }
        if close + 1 >= n {
            return None;
        }
        let raw: String = self.chars[i..close + 2].iter().collect();
        let plain = parse_text_ref(&raw);
        let cell = raw
            .contains("\\|")
            .then(|| parse_text_ref(&raw.replace("\\|", "|")))
            .flatten();
        if plain.is_none() && cell.is_none() {
            return None;
        }
        let fallback = raw.clone();
        self.push_entry(Entry::Chip { raw, plain, cell }, &fallback);
        Some(close + 2)
    }

    /// `](`: the destination and title are copied (only `&` is replaced), so HTML-looking text
    /// and `@` inside them stay as written.
    fn close_bracket(&mut self, i: usize) -> usize {
        if self.chars.get(i + 1) == Some(&'(')
            && let Some(end) = link_destination_end(&self.chars, i + 2)
        {
            self.out.push_str("](");
            self.copy_amp(i + 2, end);
            return end;
        }
        self.out.push(']');
        i + 1
    }

    // ------------------------------------------------------------ angle brackets

    fn angle(&mut self, i: usize) -> usize {
        let rest: String = self.chars[i..self.n().min(i + 200)].iter().collect();
        // <br>
        if let Some(len) = br_len(&rest) {
            let raw: String = self.chars[i..i + len].iter().collect();
            let fallback = raw.clone();
            self.push_entry(Entry::Br(raw), &fallback);
            return i + len;
        }
        // <u> ... </u>
        if rest.starts_with("<u>") {
            let limit = self.closers.last().map_or(self.n(), |c| c.0);
            if let Some(close) = find_closing(&self.chars, i + 3, "</u>", limit)
                && close > i + 3
            {
                let id = self.table.pair_id();
                self.push_entry(Entry::Open(Span::Underline, id), "<u>");
                self.closers.push((close, Span::Underline, id));
                return i + 3;
            }
        }
        // <!-- id:… -->, <!-- wrapt:… -->
        if let Some((len, entry)) = comment_entry(&rest) {
            let fallback: String = self.chars[i..i + len].iter().collect();
            self.push_entry(entry, &fallback);
            return i + len;
        }
        // <https://…>, <a@b.c>
        if let Some(len) = autolink_len(&self.chars, i) {
            self.out.push('<');
            self.copy_amp(i + 1, i + len);
            return i + len;
        }
        if starts_html_block(&rest) {
            self.out.push(LTB);
        } else {
            self.out.push(LT);
        }
        i + 1
    }

    // ------------------------------------------------------------ == and @ and URLs

    fn equals(&mut self, i: usize) -> usize {
        if self.starts_with(i, "==") {
            let limit = self.closers.last().map_or(self.n(), |c| c.0);
            if let Some(close) = match_highlight(&self.chars, i, limit) {
                let id = self.table.pair_id();
                self.push_entry(Entry::Open(Span::Highlight, id), "==");
                self.closers.push((close, Span::Highlight, id));
                return i + 2;
            }
        }
        self.out.push('=');
        i + 1
    }

    fn at(&mut self, i: usize) -> usize {
        let prev = self.prev(i);
        if let Some(handle) = match_mention(&self.chars, i, prev) {
            let len = 1 + handle.chars().count();
            let fallback = format!("@{handle}");
            self.push_entry(Entry::Mention(handle), &fallback);
            return i + len;
        }
        self.out.push('@');
        i + 1
    }

    /// A bare `http(s)://` or `www.` URL: copied as one unit so nothing inside it is read as
    /// syntax (a mention-looking `@` or `==` in a query string).
    fn url(&mut self, i: usize) -> usize {
        let boundary = self.prev(i).is_none_or(|p| !p.is_alphanumeric());
        let lower: String = self.chars[i..self.n().min(i + 8)]
            .iter()
            .map(char::to_ascii_lowercase)
            .collect();
        if boundary
            && (lower.starts_with("http://")
                || lower.starts_with("https://")
                || lower.starts_with("www."))
        {
            let mut end = i;
            let limit = self.closers.last().map_or(self.n(), |c| c.0);
            while end < limit && !is_js_space(self.chars[end]) && self.chars[end] != '<' {
                end += 1;
            }
            self.copy_amp(i, end);
            return end;
        }
        self.out.push(self.chars[i]);
        i + 1
    }
}

// ---------------------------------------------------------------- helpers

/// The end of the container prefix (`>` and list markers) of a line, plus the spaces after it.
fn prefix_end(line: &[char]) -> usize {
    let mut pos = 0;
    loop {
        while matches!(line.get(pos), Some(' ' | '\t')) {
            pos += 1;
        }
        match line.get(pos) {
            Some('>') => pos += 1,
            Some('-' | '*' | '+') if matches!(line.get(pos + 1), Some(' ' | '\t')) => pos += 1,
            Some(d) if d.is_ascii_digit() => {
                let mut k = pos;
                while line.get(k).is_some_and(char::is_ascii_digit) {
                    k += 1;
                }
                if k - pos <= 9
                    && matches!(line.get(k), Some('.' | ')'))
                    && matches!(line.get(k + 1), Some(' ' | '\t'))
                {
                    pos = k + 1;
                } else {
                    return pos;
                }
            }
            _ => return pos,
        }
    }
}

fn trim_hspace_end(s: &str) -> &str {
    s.trim_end_matches([' ', '\t'])
}

/// `<details>` or `<details attrs>`.
fn details_open(rest: &str) -> Option<String> {
    let body = trim_hspace_end(rest);
    let inner = body.strip_prefix("<details")?.strip_suffix('>')?;
    if inner.is_empty() || (inner.starts_with([' ', '\t']) && !inner.contains(['>', '\n'])) {
        Some(body.to_owned())
    } else {
        None
    }
}

fn details_close(rest: &str) -> Option<String> {
    (trim_hspace_end(rest) == "</details>").then(|| "</details>".to_owned())
}

fn summary(rest: &str) -> Option<(String, String)> {
    let body = trim_hspace_end(rest);
    let inner = body.strip_prefix("<summary>")?.strip_suffix("</summary>")?;
    Some((body.to_owned(), inner.to_owned()))
}

fn br_len(rest: &str) -> Option<usize> {
    // `^<br ?\/?>`
    let b = rest.as_bytes();
    if !rest.starts_with("<br") {
        return None;
    }
    let mut k = 3;
    if b.get(k) == Some(&b' ') {
        k += 1;
    }
    if b.get(k) == Some(&b'/') {
        k += 1;
    }
    (b.get(k) == Some(&b'>')).then_some(k + 1)
}

/// `<!-- id:abc -->`, `<!-- harness:block … -->` and `<!-- harness:inline … -->`.
fn comment_entry(rest: &str) -> Option<(usize, Entry)> {
    let body = rest.strip_prefix("<!--")?;
    let end = body.find("-->")?;
    let inner = &body[..end];
    let len = 4 + end + 3;
    let raw = &rest[..len];
    let trimmed = inner.trim_matches([' ', '\t']);
    if let Some(id) = trimmed.strip_prefix("id:") {
        let id = id.trim_end_matches([' ', '\t']);
        let ok = !id.is_empty()
            && id.len() <= 64
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if ok {
            return Some((len, Entry::IdMarker(raw.to_owned())));
        }
    }
    if let Some(fields) = trimmed
        .strip_prefix("harness:block")
        .or_else(|| trimmed.strip_prefix("workplace:block"))
    {
        let mut id = None;
        let mut ty = None;
        for part in fields.split([' ', '\t']).filter(|s| !s.is_empty()) {
            if let Some(v) = part.strip_prefix("id=") {
                id = Some(v.to_owned());
            } else {
                let v = part.strip_prefix("type=")?;
                ty = Some(v.to_owned());
            }
        }
        if !fields.starts_with([' ', '\t']) {
            return None;
        }
        return Some((
            len,
            Entry::BlockPh {
                raw: raw.to_owned(),
                id,
                ty: ty?,
            },
        ));
    }
    if let Some(fields) = trimmed
        .strip_prefix("harness:inline")
        .or_else(|| trimmed.strip_prefix("workplace:inline"))
    {
        let mut ty = None;
        for part in fields.split([' ', '\t']).filter(|s| !s.is_empty()) {
            ty = Some(part.strip_prefix("type=")?.to_owned());
        }
        if !fields.starts_with([' ', '\t']) {
            return None;
        }
        return Some((
            len,
            Entry::InlinePh {
                raw: raw.to_owned(),
                ty: ty?,
            },
        ));
    }
    None
}

/// The length of an autolink `<scheme:…>` or `<mail@host.tld>` that starts at `i`.
fn autolink_len(chars: &[char], i: usize) -> Option<usize> {
    let mut j = i + 1;
    let first = *chars.get(j)?;
    if first.is_ascii_alphabetic() {
        // scheme: [a-zA-Z][a-zA-Z0-9+.-]{1,31} ':'
        let mut k = j;
        while chars
            .get(k)
            .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
        {
            k += 1;
        }
        if chars.get(k) == Some(&':') && (2..=32).contains(&(k - j)) {
            let mut m = k + 1;
            while let Some(&c) = chars.get(m) {
                if c.is_whitespace() || c.is_control() || c == '<' {
                    return None;
                }
                if c == '>' {
                    return Some(m + 1 - i);
                }
                m += 1;
            }
            return None;
        }
    }
    // email
    let local = j;
    while chars
        .get(j)
        .is_some_and(|c| c.is_ascii_alphanumeric() || ".!#$%&'*+/=?^_`{|}~-".contains(*c))
    {
        j += 1;
    }
    if j == local || chars.get(j) != Some(&'@') {
        return None;
    }
    j += 1;
    let mut labels = 0;
    loop {
        let start = j;
        while chars
            .get(j)
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '-')
        {
            j += 1;
        }
        if j == start {
            return None;
        }
        labels += 1;
        match chars.get(j) {
            Some('.') => j += 1,
            Some('>') => return (labels >= 2).then_some(j + 1 - i),
            _ => return None,
        }
    }
}

/// A line start that begins an HTML block which can interrupt a paragraph in marked.
fn starts_html_block(rest: &str) -> bool {
    let b = rest.strip_prefix('<').unwrap_or(rest);
    if b.starts_with("!--") || b.starts_with('?') || b.starts_with("![") {
        return true;
    }
    if b.starts_with('!') && b[1..].starts_with(|c: char| c.is_ascii_alphabetic()) {
        return true;
    }
    let (closing, b) = match b.strip_prefix('/') {
        Some(r) => (true, r),
        None => (false, b),
    };
    let name_end = b
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(b.len());
    let name = b[..name_end].to_ascii_lowercase();
    let after = &b[name_end..];
    let boundary =
        after.is_empty() || after.starts_with([' ', '\n', '>']) || after.starts_with("/>");
    const BLOCK: &[&str] = &[
        "address",
        "article",
        "aside",
        "base",
        "basefont",
        "blockquote",
        "body",
        "caption",
        "center",
        "col",
        "colgroup",
        "dd",
        "details",
        "dialog",
        "dir",
        "div",
        "dl",
        "dt",
        "fieldset",
        "figcaption",
        "figure",
        "footer",
        "form",
        "frame",
        "frameset",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "head",
        "header",
        "hr",
        "html",
        "iframe",
        "legend",
        "li",
        "link",
        "main",
        "menu",
        "menuitem",
        "meta",
        "nav",
        "noframes",
        "ol",
        "optgroup",
        "option",
        "p",
        "param",
        "search",
        "section",
        "summary",
        "table",
        "tbody",
        "td",
        "tfoot",
        "th",
        "thead",
        "title",
        "tr",
        "track",
        "ul",
    ];
    if boundary && BLOCK.contains(&name.as_str()) {
        return true;
    }
    !closing
        && matches!(name.as_str(), "script" | "pre" | "style" | "textarea")
        && (after.is_empty() || after.starts_with([' ', '\n', '>']))
}

/// The run length and the end of the code span that opens at `at`, or `None` when it has no
/// closing run, or when a blank line comes first (a code span stays inside its paragraph).
fn code_span_end(chars: &[char], at: usize, limit: usize) -> Option<(usize, usize)> {
    let mut run = 1;
    while chars.get(at + run) == Some(&'`') {
        run += 1;
    }
    let mut j = at + run;
    while j < limit {
        let mut k = j;
        while k < limit && chars[k] != '`' {
            if chars[k] == '\n' && blank_line_follows(chars, k, limit) {
                return None;
            }
            k += 1;
        }
        if k >= limit {
            return None;
        }
        let mut end = k;
        while end < limit && chars[end] == '`' {
            end += 1;
        }
        if end - k == run {
            return Some((run, end));
        }
        j = end;
    }
    None
}

/// Whether the line after the newline at `nl` is blank.
fn blank_line_follows(chars: &[char], nl: usize, limit: usize) -> bool {
    let mut k = nl + 1;
    while k < limit && matches!(chars[k], ' ' | '\t') {
        k += 1;
    }
    k >= limit || chars[k] == '\n'
}

/// `skipChip` of WK0's `scan.ts`: the end of a valid chip at `i`.
fn skip_chip(chars: &[char], i: usize, limit: usize) -> Option<usize> {
    let mut k = i + 2;
    while k + 1 < limit {
        if chars[k] == ']' && chars[k + 1] == ']' {
            let raw: String = chars[i..k + 2].iter().collect();
            // inside a table cell `\|` reads as `|` before the inline parse
            let readable = parse_text_ref(&raw).is_some()
                || (raw.contains("\\|") && parse_text_ref(&raw.replace("\\|", "|")).is_some());
            return readable.then_some(k + 2);
        }
        k += 1;
    }
    None
}

/// `findClosing`: the first `closer` at or after `from` (before `limit`), skipping escapes,
/// chips and code spans.
fn find_closing(chars: &[char], from: usize, closer: &str, limit: usize) -> Option<usize> {
    let pat: Vec<char> = closer.chars().collect();
    let mut i = from;
    while i < limit {
        let c = chars[i];
        if c == '\\' {
            i += 2;
        } else if c == '[' && chars.get(i + 1) == Some(&'[') && skip_chip(chars, i, limit).is_some()
        {
            i = skip_chip(chars, i, limit).unwrap_or(i + 1);
        } else if c == '`' {
            let mut run = 1;
            while chars.get(i + run) == Some(&'`') {
                run += 1;
            }
            let mut j = i + run;
            let mut close = None;
            while j < limit {
                let Some(off) = chars[j..limit].iter().position(|x| *x == '`') else {
                    break;
                };
                let at = j + off;
                let mut end = at;
                while end < limit && chars[end] == '`' {
                    end += 1;
                }
                if end - at == run {
                    close = Some(end);
                    break;
                }
                j = end;
            }
            i = close.unwrap_or(i + run);
        } else if i + pat.len() <= limit && chars[i..i + pat.len()] == pat[..] {
            return Some(i);
        } else {
            i += 1;
        }
    }
    None
}

/// The highlight tokenizer: the position of the closing `==` of the span that opens at `i`.
fn match_highlight(chars: &[char], i: usize, limit: usize) -> Option<usize> {
    let after_open = chars.get(i + 2).copied();
    if after_open.is_none_or(|c| is_js_space(c) || c == '=') || limit.saturating_sub(i) < 5 {
        return None;
    }
    let mut from = i + 2;
    loop {
        let close = find_closing(chars, from, "==", limit)?;
        let before = chars[close - 1];
        let after = if close + 2 < limit {
            Some(chars[close + 2])
        } else {
            None
        };
        if !is_js_space(before) && before != '=' && after != Some('=') {
            return (close > i + 2).then_some(close);
        }
        from = close + 1;
    }
}

/// The end (exclusive) of the destination and title that follow `](` at `from`; the closing
/// `)` included. Port of `destination` in WK0's `link.ts`.
fn link_destination_end(chars: &[char], from: usize) -> Option<usize> {
    let n = chars.len();
    let mut i = from;
    let skip = |i: &mut usize| {
        let mut newlines = 0;
        while *i < n && (matches!(chars[*i], ' ' | '\t') || chars[*i] == '\n') {
            if chars[*i] == '\n' {
                newlines += 1;
                if newlines > 1 {
                    return;
                }
            }
            *i += 1;
        }
    };
    skip(&mut i);
    if chars.get(i) == Some(&'<') {
        let mut j = i + 1;
        while j < n && chars[j] != '>' {
            if chars[j] == '\n' || chars[j] == '<' {
                return None;
            }
            j += if chars[j] == '\\' { 2 } else { 1 };
        }
        if chars.get(j) != Some(&'>') {
            return None;
        }
        i = j + 1;
    } else {
        let mut depth = 0usize;
        let mut j = i;
        while j < n {
            let ch = chars[j];
            if ch.is_whitespace() || ch.is_control() {
                break;
            }
            if ch == '\\' && chars.get(j + 1).is_some_and(char::is_ascii_punctuation) {
                j += 2;
                continue;
            }
            if ch == '(' {
                depth += 1;
            } else if ch == ')' {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            j += 1;
        }
        if depth != 0 {
            return None;
        }
        i = j;
    }
    let before_title = i;
    skip(&mut i);
    if i > before_title
        && let Some(&opener) = chars.get(i)
        && matches!(opener, '"' | '\'' | '(')
    {
        let closer = if opener == '(' { ')' } else { opener };
        let mut j = i + 1;
        while j < n && chars[j] != closer {
            j += if chars[j] == '\\' { 2 } else { 1 };
        }
        if chars.get(j) != Some(&closer) {
            return None;
        }
        i = j + 1;
        skip(&mut i);
    }
    (chars.get(i) == Some(&')')).then_some(i + 1)
}
