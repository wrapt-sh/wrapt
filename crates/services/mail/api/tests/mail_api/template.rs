//! The typed template boundary: only static markup and already-safe HTML pass through.
#![allow(clippy::unwrap_used)]

use proptest::prelude::*;
use wrapt_mail_api::html;
use wrapt_mail_api::template::{Html, IntoHtml, TemplateError, single_line};

#[test]
fn escape_encodes_all_five_html_characters() {
    assert_eq!(Html::escape("&<>\"'").as_str(), "&amp;&lt;&gt;&quot;&#39;");
    assert_eq!(Html::escape("Maya é 🦀").as_str(), "Maya é 🦀");
}

#[test]
fn macro_trusts_literals_escapes_strings_and_passes_html_through() {
    let name: &str = "<b>&\"'";
    let owned = String::from("<i>");
    let borrowed = String::from("<u>");
    let markup = Html::trusted("<br>");
    let html = html![
        "<p>",
        name,
        owned,
        &borrowed,
        markup.clone(),
        &markup,
        "</p>"
    ];
    assert_eq!(
        html.as_str(),
        "<p>&lt;b&gt;&amp;&quot;&#39;&lt;i&gt;&lt;u&gt;<br><br></p>"
    );
    assert_eq!(
        html!("<p>", name, "</p>").as_str(),
        "<p>&lt;b&gt;&amp;&quot;&#39;</p>"
    );
    assert_eq!(html!["<p>{name}</p>"].as_str(), "<p>{name}</p>");
    assert_eq!(html![].as_str(), "");
}

#[test]
fn builders_compose_html_without_double_escaping() {
    let mut html = Html::new();
    html.push_trusted("<p>");
    html.push("<&>".into_html());
    html.push_trusted("</p>");
    assert_eq!(html.to_string(), "<p>&lt;&amp;&gt;</p>");
    assert_eq!(html.into_string(), "<p>&lt;&amp;&gt;</p>");
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

proptest! {
    #[test]
    fn interpolated_text_round_trips_without_html_injection(s: String) {
        let html = html!["<p>", s.as_str(), "</p>"];
        let rendered = html.as_str();
        prop_assert!(rendered.starts_with("<p>"));
        prop_assert!(rendered.ends_with("</p>"));
        let inner = &rendered[3..rendered.len() - 4];
        prop_assert!(!inner.contains(['<', '>', '"', '\'']));
        prop_assert_eq!(unescape(inner), s);
    }

    #[test]
    fn single_line_always_respects_the_character_limit(s: String, limit in 0usize..100) {
        let line = single_line(&s, limit);
        prop_assert!(line.chars().count() <= limit);
        prop_assert!(!line.chars().any(char::is_control));
        prop_assert!(!line.contains("  "));
        prop_assert!(!line.starts_with(' '));
        // Truncation can leave a space immediately before the ellipsis, but no trailing space.
        prop_assert!(!line.ends_with(' '));
    }
}

#[test]
fn links_reject_unsafe_targets_without_echoing_them() {
    for href in [
        "javascript:alert(1)",
        "data:text/html,x",
        "/relative",
        "example.com",
        "https://",
        "http://",
        "HTTPS://app.wrapt.example",
        "https://app.wrapt.example/\"x",
        "https://app.wrapt.example/'x",
        "https://app.wrapt.example/a b",
        "https://app.wrapt.example/a\tb",
        "https://app.wrapt.example/a\nb",
        "https://app.wrapt.example/a\rb",
        "https://app.wrapt.example/<b>",
        "https://app.wrapt.example/\\x",
        "https://app.wrapt.example/\0",
        "https://app.wrapt.example/\u{a0}",
    ] {
        let error = Html::link(href, "open").unwrap_err();
        assert!(
            matches!(error, TemplateError::Invalid { field: "href", rule } if !rule.is_empty())
        );
        assert!(!error.to_string().contains(href));
        assert!(!error.to_string().contains('@'));
    }
}

#[test]
fn links_escape_attributes_and_labels() {
    assert_eq!(
        Html::link(
            "https://app.wrapt.example/r/T-1?a=1&b=2",
            "<b>\"open\" & 'go'"
        )
        .unwrap()
        .as_str(),
        "<a href=\"https://app.wrapt.example/r/T-1?a=1&amp;b=2\">&lt;b&gt;&quot;open&quot; &amp; &#39;go&#39;</a>"
    );
    for href in [
        "https://app.wrapt.example/r/T-1",
        "http://localhost:5173/r/T-1",
    ] {
        assert_eq!(
            Html::link(href, "open").unwrap().as_str(),
            format!("<a href=\"{href}\">open</a>")
        );
    }
}

#[test]
fn document_wraps_safe_body_and_escapes_title() {
    let html = Html::document("</title><script>\"&'", Html::trusted("<p>hello</p>"));
    assert!(html.as_str().starts_with("<!DOCTYPE html>"));
    assert!(html.as_str().contains("<meta charset=\"utf-8\">"));
    assert!(
        html.as_str()
            .contains("<title>&lt;/title&gt;&lt;script&gt;&quot;&amp;&#39;</title>")
    );
    assert!(html.as_str().contains("max-width: 600px"));
    assert!(html.as_str().contains("system-ui"));
    assert!(html.as_str().contains("<p>hello</p></div>"));
    assert!(html.as_str().ends_with("</body></html>"));
}

#[test]
fn single_line_folds_controls_and_whitespace_and_truncates_unicode() {
    assert_eq!(
        single_line(" \r\n Maya\t  Lind\0\u{7f}\u{85} é\u{a0}🦀 \n", 100),
        "Maya Lind é 🦀"
    );
    assert_eq!(single_line("é🦀é🦀", 3), "é🦀…");
    assert_eq!(single_line("é🦀", 2), "é🦀");
    assert_eq!(single_line("é🦀", 1), "…");
    assert_eq!(single_line("é🦀", 0), "");
    assert_eq!(single_line("\r\n\t ", 10), "");
    assert_eq!(single_line("a  b", 3), "a b");
}
