//! Sniffing, disposition and file names (plan task 5, D7).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_files::sniff::{
    OCTET_STREAM, content_disposition, is_inline, purpose_accepts, sanitize_filename, sniff,
};
use wrapt_files_api::Purpose;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89";
const PDF: &[u8] = b"%PDF-1.7\n1 0 obj\n<< >>\nendobj\n";

#[test]
fn png_bytes_declared_html_become_a_png_shown_inline() {
    let ty = sniff("text/html", PNG);
    assert_eq!(ty, "image/png");
    assert!(is_inline(&ty));
    assert!(content_disposition(&ty, "pic.png").starts_with("inline;"));
}

#[test]
fn a_pdf_is_an_attachment() {
    let ty = sniff("application/pdf", PDF);
    assert_eq!(ty, "application/pdf");
    assert!(!is_inline(&ty));
    assert!(content_disposition(&ty, "a.pdf").starts_with("attachment;"));
}

#[test]
fn svg_is_never_trusted_and_never_inline() {
    let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>";
    let ty = sniff("image/svg+xml", svg);
    assert_eq!(ty, OCTET_STREAM);
    assert!(content_disposition(&ty, "x.svg").starts_with("attachment;"));
    // Even if a type said SVG, it would not be inline.
    assert!(!is_inline("image/svg+xml"));
    assert!(!purpose_accepts(Purpose::Image, "image/svg+xml"));
}

#[test]
fn html_is_recognised_and_still_an_attachment() {
    let ty = sniff("image/png", b"<html><script>1</script></html>");
    assert!(!is_inline(&ty), "{ty}");
}

#[test]
fn text_survives_only_when_allow_listed_and_valid_utf8() {
    assert_eq!(sniff("text/plain", "plain ☃".as_bytes()), "text/plain");
    assert_eq!(sniff("text/plain; charset=utf-8", b"hello"), "text/plain");
    assert_eq!(sniff("text/csv", b"a,b\n1,2\n"), "text/csv");
    assert_eq!(sniff("application/json", b"{\"a\":1}"), "application/json");
    assert_eq!(sniff("text/plain", b"ab\xFF\xFEcd"), OCTET_STREAM);
    assert_eq!(sniff("application/x-sh", b"echo hi"), OCTET_STREAM);
    assert_eq!(sniff("not a mime", b"hello"), OCTET_STREAM);
    assert_eq!(sniff("text/plain", b""), "text/plain");
}

#[test]
fn a_truncated_final_utf8_sequence_is_accepted() {
    let bytes = "snow ☃".as_bytes();
    for cut in 1..=2 {
        assert_eq!(
            sniff("text/plain", &bytes[..bytes.len() - cut]),
            "text/plain"
        );
    }
}

#[test]
fn the_image_purpose_needs_a_raster_image() {
    for ok in [
        "image/png",
        "image/jpeg",
        "image/gif",
        "image/webp",
        "image/avif",
        "image/bmp",
        "image/tiff",
        "image/heic",
        "image/heif",
    ] {
        assert!(purpose_accepts(Purpose::Image, ok), "{ok}");
    }
    assert!(!purpose_accepts(Purpose::Image, "application/pdf"));
    assert!(!purpose_accepts(Purpose::Image, OCTET_STREAM));
    assert!(purpose_accepts(Purpose::Attachment, OCTET_STREAM));
}

#[test]
fn media_types_are_inline_and_everything_else_is_not() {
    for inline in ["image/png", "video/mp4", "audio/mpeg"] {
        assert!(is_inline(inline), "{inline}");
    }
    for attach in [
        "image/svg+xml",
        "application/pdf",
        "text/html",
        "text/plain",
        OCTET_STREAM,
    ] {
        assert!(!is_inline(attach), "{attach}");
    }
}

#[test]
fn filenames_lose_paths_controls_and_bidi_characters() {
    assert_eq!(
        sanitize_filename("../../etc/passwd").as_deref(),
        Some("passwd")
    );
    assert_eq!(
        sanitize_filename("C:\\dir\\report.pdf").as_deref(),
        Some("report.pdf")
    );
    assert_eq!(
        sanitize_filename("  a\tb\nc.txt  ").as_deref(),
        Some("abc.txt")
    );
    assert_eq!(
        sanitize_filename("evil\u{202E}fdp.exe").as_deref(),
        Some("evilfdp.exe")
    );
    assert_eq!(
        sanitize_filename("\u{2066}x\u{2069}.txt").as_deref(),
        Some("x.txt")
    );
    assert_eq!(sanitize_filename("   ").as_deref(), None);
    assert_eq!(sanitize_filename("..").as_deref(), None);
    assert_eq!(sanitize_filename("").as_deref(), None);
    assert_eq!(sanitize_filename(&"a".repeat(400)).unwrap().len(), 255);
}

#[test]
fn the_header_is_rfc_6266_with_an_ascii_fallback() {
    assert_eq!(
        content_disposition("application/pdf", "report.pdf"),
        "attachment; filename=\"report.pdf\"; filename*=UTF-8''report.pdf"
    );
    assert_eq!(
        content_disposition("application/pdf", "résumé ☃.pdf"),
        "attachment; filename=\"r_sum_ _.pdf\"; filename*=UTF-8''r%C3%A9sum%C3%A9%20%E2%98%83.pdf"
    );
    // Quotes, backslashes, semicolons and percent signs cannot break out of the quoted string.
    let header = content_disposition("application/pdf", "a\"b\\c;d%e.pdf");
    assert_eq!(
        header,
        "attachment; filename=\"a_b_c_d_e.pdf\"; filename*=UTF-8''a%22b%5Cc%3Bd%25e.pdf"
    );
}
