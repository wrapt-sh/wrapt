//! Content-type sniffing, serving disposition and file names (plan D7, "Sniffing and type").
//!
//! The bytes decide the type: `infer` wins over the client's declaration whenever it recognises
//! them. Otherwise the declared type survives only if it is a plain-text type from a short
//! allow-list **and** the head is valid UTF-8. Everything else is `application/octet-stream`.

use wrapt_files_api::Purpose;

/// The type of anything not recognised.
pub const OCTET_STREAM: &str = "application/octet-stream";

/// Declared types kept for UTF-8 text `infer` cannot recognise.
const TEXT_ALLOW_LIST: [&str; 4] = [
    "text/plain",
    "text/csv",
    "text/markdown",
    "application/json",
];

/// Raster image types accepted for [`Purpose::Image`].
const RASTER_IMAGES: [&str; 9] = [
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/avif",
    "image/bmp",
    "image/tiff",
    "image/heic",
    "image/heif",
];

/// `type/subtype` of a `Content-Type` value, lowercased, parameters dropped; `None` when it is
/// not a syntactically valid MIME type.
#[must_use]
pub fn parse_mime(value: &str) -> Option<String> {
    let base = value.split(';').next()?.trim().to_ascii_lowercase();
    let (ty, sub) = base.split_once('/')?;
    let token = |s: &str| {
        !s.is_empty()
            && s.len() <= 127
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$&-^_.+".contains(&b))
    };
    (token(ty) && token(sub)).then_some(base)
}

/// Whether `head` is UTF-8, allowing a final sequence cut off by the end of the sample.
fn is_utf8_prefix(head: &[u8]) -> bool {
    match std::str::from_utf8(head) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none(),
    }
}

/// The content type to store and serve for bytes starting with `head` and a client who said
/// `declared`.
#[must_use]
pub fn sniff(declared: &str, head: &[u8]) -> String {
    if let Some(found) = infer::get(head) {
        return found.mime_type().to_owned();
    }
    match parse_mime(declared) {
        Some(ty) if TEXT_ALLOW_LIST.contains(&ty.as_str()) && is_utf8_prefix(head) => ty,
        _ => OCTET_STREAM.to_owned(),
    }
}

/// Whether the sniffed type is acceptable for `purpose`.
#[must_use]
pub fn purpose_accepts(purpose: Purpose, content_type: &str) -> bool {
    match purpose {
        Purpose::Attachment => true,
        Purpose::Image => RASTER_IMAGES.contains(&content_type),
        Purpose::Media => content_type.starts_with("video/") || content_type.starts_with("audio/"),
    }
}

/// `true` when a browser may render the type in place: images except SVG, video and audio.
/// Every other type is served as an attachment (ADR-0014).
#[must_use]
pub fn is_inline(content_type: &str) -> bool {
    (content_type.starts_with("image/") && content_type != "image/svg+xml")
        || content_type.starts_with("video/")
        || content_type.starts_with("audio/")
}

fn is_bidi_or_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Sanitises a client's file name: path components, control and bidirectional characters are
/// removed, the result is trimmed and cut to 255 characters. `None` when nothing is left.
#[must_use]
pub fn sanitize_filename(raw: &str) -> Option<String> {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let cleaned: String = last
        .chars()
        .filter(|c| !c.is_control() && !is_bidi_or_invisible(*c))
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return None;
    }
    let cut: String = trimmed.chars().take(255).collect();
    let cut = cut.trim_end();
    (!cut.is_empty()).then(|| cut.to_owned())
}

/// RFC 5987 `attr-char` percent-encoding of the UTF-8 bytes.
fn encode_ext_value(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// The ASCII fallback of the quoted `filename` parameter.
fn ascii_fallback(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() && !matches!(c, '"' | '\\' | '%' | ';') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The `Content-Disposition` header value for a file of `content_type` named `filename` (already
/// sanitised): RFC 6266 with an ASCII fallback and `filename*=UTF-8''...`.
#[must_use]
pub fn content_disposition(content_type: &str, filename: &str) -> String {
    let kind = if is_inline(content_type) {
        "inline"
    } else {
        "attachment"
    };
    format!(
        "{kind}; filename=\"{}\"; filename*=UTF-8''{}",
        ascii_fallback(filename),
        encode_ext_value(filename)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_parsing() {
        assert_eq!(
            parse_mime("Text/Plain; charset=utf-8").as_deref(),
            Some("text/plain")
        );
        assert_eq!(
            parse_mime("image/svg+xml").as_deref(),
            Some("image/svg+xml")
        );
        for bad in ["", "text", "/x", "x/", "a b/c", "text/pl ain", "a/b/c"] {
            assert_eq!(parse_mime(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_cut_utf8_sequence_at_the_end_is_text_but_a_bad_byte_is_not() {
        let snowman = "a☃".as_bytes();
        assert_eq!(
            sniff("text/plain", &snowman[..snowman.len() - 1]),
            "text/plain"
        );
        assert_eq!(sniff("text/plain", b"ab\xFFcd"), OCTET_STREAM);
    }

    #[test]
    fn filename_edge_cases() {
        assert_eq!(sanitize_filename("  ..").as_deref(), None);
        assert_eq!(sanitize_filename("a/b/").as_deref(), None);
        assert_eq!(sanitize_filename("x\u{0}y.txt").as_deref(), Some("xy.txt"));
        let long = "é".repeat(300);
        assert_eq!(sanitize_filename(&long).unwrap().chars().count(), 255);
    }
}
