//! Reading a page's body (plan D16, ADR-0034 "Reading"): `content` as Markdown windows or
//! ProseMirror JSON, sections, block ids and `min_version`; and `export`.
//!
//! # Windows
//!
//! A Markdown result over [`WINDOW_CHARS`] characters is cut at a block boundary (a blank line
//! outside a code fence), or, inside a block longer than a window, at a character boundary. The
//! window's `next_cursor` is an opaque base64url string of `{v, a, o, e, b, s}`: the document
//! version, the range being read (`a..e`, a section or the whole page), the offset of the next
//! window and whether block ids are on. A continuation is served from the `projection_history`
//! row of version `v` (or from the current projection when that is still `v`), so the windows of
//! one read come from one version while people edit.
//!
//! **Block ids and cursors.** History keeps the Markdown without id markers, so a window with
//! `block_ids=true` can only be served from the *current* projection: when the page has moved
//! on, the continuation is `409 conflict` ("re-read the page"). Plain windows survive edits.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_doc_format::{Node, Rendered, SerializeOptions, serialize};
use wrapt_notes_api::{
    ContentFormat, ContentRead, ContentRequest, NoteContent, NoteExport, NotesError, OutlineEntry,
};

use crate::collab::{Caller, OpError};
use crate::page_sql::{self, Loaded, Which, parse_key};
use crate::pages::{read_role, space_role};
use crate::service::{Failure, Service, unavailable};

/// The most characters of one Markdown window (plan D16).
pub const WINDOW_CHARS: usize = 24_000;

/// The stored projection a read serves.
#[derive(Debug, Clone)]
pub(crate) struct Stored {
    pub(crate) doc_seq: i64,
    pub(crate) markdown: String,
    pub(crate) doc_json: Value,
    pub(crate) outline: Value,
}

// ------------------------------------------------------------------------------- base64url

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64url(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..=chunk.len() {
            let index = ((n >> (18 - 6 * i)) & 63) as usize;
            out.push(char::from(ALPHABET[index]));
        }
    }
    out
}

fn unbase64url(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0u32;
    for byte in text.bytes() {
        let value = u32::try_from(ALPHABET.iter().position(|c| *c == byte)?).ok()?;
        acc = (acc << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((acc >> bits) & 0xff).ok()?);
        }
    }
    // Leftover bits must be zero padding of a canonical encoding.
    (bits < 6 && acc & ((1 << bits) - 1) == 0).then_some(out)
}

// ------------------------------------------------------------------------------- cursor

/// The decoded `cursor` of a window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Cursor {
    /// The document version the windows come from.
    pub(crate) v: i64,
    /// Start of the range being read.
    pub(crate) a: usize,
    /// Offset of the next window.
    pub(crate) o: usize,
    /// End of the range being read.
    pub(crate) e: usize,
    /// Whether the text has block id markers.
    pub(crate) b: bool,
    /// The section asked for, informational.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) s: Option<String>,
}

impl Cursor {
    pub(crate) fn encode(&self) -> String {
        base64url(&serde_json::to_vec(self).unwrap_or_default())
    }

    pub(crate) fn decode(text: &str) -> Option<Self> {
        let cursor: Self = serde_json::from_slice(&unbase64url(text)?).ok()?;
        (cursor.a <= cursor.o && cursor.o <= cursor.e).then_some(cursor)
    }
}

// ------------------------------------------------------------------------------- windows

/// The byte offset `chars` characters after `from`, or the end of `text`.
fn after_chars(text: &str, from: usize, chars: usize) -> usize {
    text[from..]
        .char_indices()
        .nth(chars)
        .map_or(text.len(), |(i, _)| from + i)
}

/// Whether `line` opens or closes a fenced code block with the fence `open`.
fn fence_of(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let c = trimmed.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let run = trimmed.chars().take_while(|x| *x == c).count();
    (run >= 3).then_some((c, run))
}

/// The end of the window that starts at `offset` inside `range_start..end` of `text`: at most
/// [`WINDOW_CHARS`] characters, cut at the start of the block after a blank line outside a code
/// fence when there is one past `offset`, else at a character boundary.
pub(crate) fn window_end(
    text: &str,
    range_start: usize,
    offset: usize,
    end: usize,
    window_chars: usize,
) -> usize {
    let limit = after_chars(text, offset, window_chars).min(end);
    if limit >= end {
        return end;
    }
    let mut best = None;
    let mut fence: Option<(char, usize)> = None;
    let mut blank_seen = false;
    let mut at = range_start;
    for line in text[range_start..limit].split_inclusive('\n') {
        let start = at;
        at += line.len();
        let body = line.trim_end_matches(['\n', '\r']);
        if let Some((c, len)) = fence {
            // Inside a fence only its closing line matters.
            if let Some((c2, len2)) = fence_of(body)
                && c2 == c
                && len2 >= len
                && body
                    .trim_start_matches(' ')
                    .trim_start_matches(c)
                    .trim()
                    .is_empty()
            {
                fence = None;
            }
            blank_seen = false;
            continue;
        }
        if body.trim().is_empty() {
            blank_seen = true;
            continue;
        }
        if blank_seen && start > offset && start <= limit {
            best = Some(start);
        }
        blank_seen = false;
        fence = fence_of(body);
    }
    // A candidate at `limit` itself is found by the loop only when a line starts there; the
    // line that straddles the limit is cut at a boundary found before it.
    best.unwrap_or(limit)
}

// ------------------------------------------------------------------------------- sections

fn heading_level(markdown: &str, at: usize) -> Option<usize> {
    let line = markdown[at..].lines().next()?;
    let level = line.bytes().take_while(|b| *b == b'#').count();
    (1..=6)
        .contains(&level)
        .then_some(level)
        .filter(|l| line.as_bytes().get(*l) == Some(&b' ') || line.len() == *l)
}

fn heading_text(markdown: &str, at: usize) -> String {
    let line = markdown[at..].lines().next().unwrap_or_default();
    let text = line.trim_start_matches('#').trim();
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(next) = chars.next()
        {
            out.push(next);
        } else {
            out.push(c);
        }
    }
    out
}

/// The start of the block that begins at `at`, including the `<!-- id:… -->` line before it.
fn with_marker(markdown: &str, at: usize) -> usize {
    let before = &markdown[..at];
    let Some(line) = before.strip_suffix('\n') else {
        return at;
    };
    let start = line.rfind('\n').map_or(0, |i| i + 1);
    let candidate = line[start..].trim();
    if candidate.starts_with("<!-- id:") && candidate.ends_with("-->") {
        start
    } else {
        at
    }
}

/// The byte range of the section whose heading is `want` (its block id or its text): from the
/// heading to the next heading of the same or a higher level.
pub(crate) fn section_range(rendered: &Rendered, want: &str) -> Option<std::ops::Range<usize>> {
    let markdown = &rendered.markdown;
    let headings: Vec<(usize, usize, Option<&str>)> = rendered
        .blocks
        .iter()
        .filter(|b| b.node_type == "heading" && b.path.len() == 1)
        .filter_map(|b| {
            let level = heading_level(markdown, b.range.start)?;
            Some((b.range.start, level, b.id.as_deref()))
        })
        .collect();
    let want = want.trim();
    let by_id = headings.iter().position(|(_, _, id)| *id == Some(want));
    let index = by_id
        .or_else(|| {
            headings
                .iter()
                .position(|(at, _, _)| heading_text(markdown, *at) == want)
        })
        .or_else(|| {
            let lower = want.to_lowercase();
            headings
                .iter()
                .position(|(at, _, _)| heading_text(markdown, *at).to_lowercase() == lower)
        })?;
    let (at, level, _) = headings[index];
    let end = headings[index + 1..]
        .iter()
        .find(|(_, l, _)| *l <= level)
        .map_or(markdown.len(), |(next, _, _)| with_marker(markdown, *next));
    Some(with_marker(markdown, at)..end)
}

// ------------------------------------------------------------------------------- outline

fn outline_of(value: &Value) -> Vec<OutlineEntry> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            Some(OutlineEntry {
                id: entry["id"].as_str().unwrap_or_default().to_owned(),
                level: u8::try_from(entry["level"].as_u64()?).ok()?,
                text: entry["text"].as_str().unwrap_or_default().to_owned(),
            })
        })
        .collect()
}

fn invalid(pointer: &str, code: &str, message: &str) -> NotesError {
    NotesError::Invalid(vec![wrapt_core::FieldError::new(pointer, code, message)])
}

fn stale_cursor() -> NotesError {
    NotesError::Conflict(
        "The cursor no longer matches the page; re-read the page from its start.".into(),
    )
}

fn op_error(error: OpError) -> NotesError {
    match error {
        OpError::NotFound => NotesError::NotFound,
        OpError::Forbidden => NotesError::Forbidden,
        OpError::Disabled => NotesError::Disabled,
        other => unavailable(other),
    }
}

impl Service {
    /// The page's content (plan D16).
    #[tracing::instrument(skip_all)]
    pub(crate) async fn note_content(
        &self,
        cx: &Ctx,
        key: &str,
        request: ContentRequest,
    ) -> Result<ContentRead, Failure> {
        self.note_content_window(cx, key, request, WINDOW_CHARS)
            .await
    }

    /// The same read path with a smaller Markdown window for the complete MCP envelope.
    pub(crate) async fn note_content_window(
        &self,
        cx: &Ctx,
        key: &str,
        request: ContentRequest,
        window_chars: usize,
    ) -> Result<ContentRead, Failure> {
        self.enabled(cx)?;
        if request.format == ContentFormat::Prosemirror && request.cursor.is_some() {
            return Err(invalid(
                "/cursor",
                "invalid",
                "ProseMirror JSON is returned whole and takes no cursor.",
            )
            .into());
        }
        if request.min_version.is_some_and(|v| v < 0) {
            return Err(invalid("/min_version", "invalid", "Not a document version.").into());
        }
        let cursor = request
            .cursor
            .as_deref()
            .map(|c| Cursor::decode(c).ok_or_else(stale_cursor))
            .transpose()?;
        let which = parse_key(key).ok_or(NotesError::NotFound)?;
        let (mut loaded, mut stored) = self.read_stored(cx, which).await?;
        if let Some(min) = request.min_version
            && cursor.is_none()
            && min > stored.doc_seq
        {
            let caller = Caller::new(cx.actor().clone(), cx.principal().clone());
            self.ops
                .render_live(loaded.row.id, &caller)
                .await
                .map_err(|e| op_error(e.for_caller()))?;
            (loaded, stored) = self.read_stored(cx, which).await?;
        }
        let note = loaded.row.id;
        let content = match (request.format, cursor) {
            (ContentFormat::Prosemirror, _) => NoteContent {
                doc_version: stored.doc_seq,
                format: ContentFormat::Prosemirror,
                body: stored.doc_json.clone(),
                outline: outline_of(&stored.outline),
                truncated: false,
                next_cursor: None,
            },
            (ContentFormat::Markdown, Some(cursor)) => {
                self.continue_window(cx, note, &stored, &cursor, window_chars)
                    .await?
            }
            (ContentFormat::Markdown, None) => first_window(&request, &stored, window_chars)?,
        };
        Ok(ContentRead {
            content,
            note_id: wrapt_notes_api::NoteId::from_uuid(note),
            version: loaded.row.version,
        })
    }

    /// The page and its stored projection in one statement with the Content predicate; a page
    /// that was never projected reads as an empty document.
    async fn read_stored(&self, cx: &Ctx, which: Which) -> Result<(Loaded, Stored), Failure> {
        let principal = cx.principal();
        let mut tx = self.begin(cx).await?;
        let found = page_sql::load_content(&mut tx, principal, which).await?;
        tx.rollback().await.map_err(unavailable)?;
        let (loaded, stored) = found.ok_or(NotesError::NotFound)?;
        read_role(principal, &loaded)?;
        let stored = stored.unwrap_or(Stored {
            doc_seq: loaded.doc_version,
            markdown: String::new(),
            doc_json: serde_json::json!({"type": "doc", "content": [{"type": "paragraph"}]}),
            outline: Value::Array(Vec::new()),
        });
        Ok((loaded, stored))
    }

    /// A continuation window, from the version the cursor names.
    async fn continue_window(
        &self,
        cx: &Ctx,
        note: Uuid,
        stored: &Stored,
        cursor: &Cursor,
        window_chars: usize,
    ) -> Result<NoteContent, Failure> {
        let current = cursor.v == stored.doc_seq;
        let text: String = if cursor.b {
            // History holds no id markers: only the current version can be shown with them.
            if !current {
                return Err(stale_cursor().into());
            }
            render_with_ids(&stored.doc_json)?.markdown
        } else if current {
            stored.markdown.clone()
        } else {
            self.history_markdown(cx, note, cursor.v)
                .await?
                .ok_or_else(stale_cursor)?
        };
        let valid = cursor.e <= text.len()
            && text.is_char_boundary(cursor.a)
            && text.is_char_boundary(cursor.o)
            && text.is_char_boundary(cursor.e);
        if !valid {
            return Err(stale_cursor().into());
        }
        let outline = if current {
            outline_of(&stored.outline)
        } else {
            Vec::new()
        };
        Ok(window(&text, cursor.clone(), outline, window_chars))
    }

    /// The Markdown of version `doc_seq` from the projection history.
    async fn history_markdown(
        &self,
        cx: &Ctx,
        note: Uuid,
        doc_seq: i64,
    ) -> Result<Option<String>, Failure> {
        let principal = cx.principal();
        let mut tx = self.begin(cx).await?;
        // The same Content predicate as the page read: a reader who lost access gets nothing.
        let mut q = sqlx::QueryBuilder::new(
            "SELECT h.markdown FROM notes.projection_history h
             JOIN notes.note n ON n.id = h.note_id
             WHERE n.deleted_at IS NULL AND h.note_id = ",
        );
        q.push_bind(note)
            .push(" AND h.doc_seq = ")
            .push_bind(doc_seq)
            .push(" AND ");
        page_sql::visible(&mut q, principal, "n")?;
        let row = q.build().fetch_optional(&mut *tx).await?;
        tx.rollback().await.map_err(unavailable)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let packed: Vec<u8> = sqlx::Row::try_get(&row, "markdown")?;
        let bytes = zstd::bulk::decompress(&packed, 256 * 1024 * 1024).map_err(unavailable)?;
        Ok(Some(String::from_utf8(bytes).map_err(unavailable)?))
    }

    /// The page as a document with front matter.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn note_export(&self, cx: &Ctx, key: &str) -> Result<NoteExport, Failure> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(NotesError::NotFound)?;
        let principal = cx.principal();
        let mut tx = self.begin(cx).await?;
        let found = page_sql::load_content(&mut tx, principal, which).await?;
        let (loaded, stored) = found.ok_or(NotesError::NotFound)?;
        read_role(principal, &loaded)?;
        let attached = self.attached_of(&mut tx, principal, loaded.row.id).await?;
        tx.rollback().await.map_err(unavailable)?;
        let owner = self
            .deps
            .identity
            .user(wrapt_core::id::UserId::from_uuid(loaded.row.owner_id))
            .await
            .map_err(unavailable)?
            .map_or_else(|| loaded.row.owner_id.to_string(), |u| u.display_name);
        let row = &loaded.row;
        let quote = |text: &str| serde_json::to_string(text).unwrap_or_default();
        let mut front = String::from("---\n");
        front.push_str(&format!("key: {}\n", row.key()));
        front.push_str(&format!("title: {}\n", quote(&row.title)));
        // Left out for somebody who has the page through a share only (NTS-FR-91).
        if space_role(principal, &loaded.space).is_some() {
            front.push_str(&format!("space: {}\n", quote(&loaded.space.name)));
        }
        front.push_str(&format!("owner: {}\n", quote(&owner)));
        if attached.is_empty() {
            front.push_str("attached: []\n");
        } else {
            front.push_str("attached:\n");
            for (reference, _) in &attached {
                front.push_str(&format!("  - {}\n", quote(&reference.reference)));
            }
        }
        front.push_str(&format!("updated: {}\n---\n\n", row.updated_at));
        let markdown = stored.map(|s| s.markdown).unwrap_or_default();
        Ok(NoteExport {
            key: row.key(),
            note_id: wrapt_notes_api::NoteId::from_uuid(row.id),
            version: row.version,
            document: format!("{front}{markdown}"),
        })
    }
}

/// The serialization of `doc_json` with id markers.
fn render_with_ids(doc_json: &Value) -> Result<Rendered, NotesError> {
    let node: Node = serde_json::from_value(doc_json.clone()).map_err(unavailable)?;
    Ok(serialize(&node, &SerializeOptions { block_ids: true }))
}

/// The first window of a Markdown read: the whole page or a section.
fn first_window(
    request: &ContentRequest,
    stored: &Stored,
    window_chars: usize,
) -> Result<NoteContent, Failure> {
    let outline = outline_of(&stored.outline);
    let rendered;
    let (text, range): (&str, std::ops::Range<usize>) = if request.block_ids
        || request.section.is_some()
    {
        let node: Node = serde_json::from_value(stored.doc_json.clone()).map_err(unavailable)?;
        rendered = serialize(
            &node,
            &SerializeOptions {
                block_ids: request.block_ids,
            },
        );
        let range = match request.section.as_deref() {
            Some(section) => section_range(&rendered, section)
                .ok_or_else(|| invalid("/section", "not_found", "No such section."))?,
            None => 0..rendered.markdown.len(),
        };
        (&rendered.markdown, range)
    } else {
        (&stored.markdown, 0..stored.markdown.len())
    };
    let cursor = Cursor {
        v: stored.doc_seq,
        a: range.start,
        o: range.start,
        e: range.end,
        b: request.block_ids,
        s: request.section.clone(),
    };
    Ok(window(text, cursor, outline, window_chars))
}

/// The window of `text` the cursor points at.
fn window(
    text: &str,
    cursor: Cursor,
    outline: Vec<OutlineEntry>,
    window_chars: usize,
) -> NoteContent {
    let cut = window_end(text, cursor.a, cursor.o, cursor.e, window_chars);
    let truncated = cut < cursor.e;
    NoteContent {
        doc_version: cursor.v,
        format: ContentFormat::Markdown,
        body: Value::String(text[cursor.o..cut].to_owned()),
        outline,
        truncated,
        next_cursor: truncated.then(|| Cursor { o: cut, ..cursor }.encode()),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn base64url_round_trips_every_length() {
        for len in 0..40_usize {
            let bytes: Vec<u8> = (0..len)
                .map(|i| u8::try_from(i * 7 % 251).unwrap())
                .collect();
            let text = base64url(&bytes);
            assert!(
                text.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            );
            assert_eq!(unbase64url(&text).unwrap(), bytes, "{len}");
        }
        assert!(unbase64url("a b").is_none());
        assert!(unbase64url("A").is_none() || unbase64url("A") == Some(Vec::new()));
    }

    #[test]
    fn cursors_round_trip_and_refuse_nonsense() {
        let cursor = Cursor {
            v: 7,
            a: 1,
            o: 5,
            e: 90,
            b: true,
            s: Some("Intro".into()),
        };
        assert_eq!(Cursor::decode(&cursor.encode()), Some(cursor));
        assert!(Cursor::decode("").is_none());
        assert!(Cursor::decode("e30").is_none(), "{{}} lacks the fields");
        let backwards = Cursor {
            v: 1,
            a: 9,
            o: 5,
            e: 90,
            b: false,
            s: None,
        };
        assert!(Cursor::decode(&backwards.encode()).is_none());
    }

    #[test]
    fn a_window_ends_at_the_start_of_a_block_and_never_inside_a_code_fence() {
        let paragraph = "word ".repeat(2_000); // 10,000 characters
        let text =
            format!("{paragraph}\n\n{paragraph}\n\n```\n{paragraph}\n\n{paragraph}\n```\n\nlast\n");
        let end = text.len();
        let mut at = 0;
        let mut pieces = Vec::new();
        while at < end {
            let cut = window_end(&text, 0, at, end, WINDOW_CHARS);
            assert!(cut > at);
            assert!(text[at..cut].chars().count() <= WINDOW_CHARS);
            pieces.push(&text[at..cut]);
            at = cut;
        }
        assert_eq!(pieces.concat(), text);
        // The fence holds a blank line: no window may end inside it.
        let mut at = 0;
        for piece in &pieces[..pieces.len() - 1] {
            at += piece.len();
            let fences = text[..at].lines().filter(|l| l.starts_with("```")).count();
            assert_eq!(fences % 2, 0, "a window ended inside the code fence");
        }
        assert!(pieces.len() >= 2);
    }

    #[test]
    fn a_block_longer_than_a_window_is_cut_at_a_character_boundary() {
        let text = "é😀".repeat(30_000);
        let cut = window_end(&text, 0, 0, text.len(), WINDOW_CHARS);
        assert_eq!(text[..cut].chars().count(), WINDOW_CHARS);
        assert!(text.is_char_boundary(cut));
        let rest = window_end(&text, 0, cut, text.len(), WINDOW_CHARS);
        assert_eq!(text[cut..rest].chars().count(), WINDOW_CHARS);
    }

    #[test]
    fn short_text_is_one_window() {
        let text = "a\n\nb\n";
        assert_eq!(window_end(text, 0, 0, text.len(), WINDOW_CHARS), text.len());
    }
}
