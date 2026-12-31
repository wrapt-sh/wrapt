//! Typed HTML composition: static markup is trusted and runtime text is escaped.

use std::fmt;

pub use crate::error::TemplateError;

/// Safe HTML assembled from escaped text, static markup and other safe fragments.
///
/// Runtime strings cannot be converted directly or deserialized into HTML:
///
/// ```compile_fail
/// use wrapt_mail_api::Html;
/// let html: Html = String::from("<script>unsafe</script>").into();
/// ```
///
/// ```compile_fail
/// use wrapt_mail_api::Html;
/// let html: Html = serde_json::from_str("\"<script>unsafe</script>\"").unwrap();
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Html(String);

impl Html {
    /// An empty fragment.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Escapes all five HTML-sensitive characters in runtime text.
    #[must_use]
    pub fn escape(text: &str) -> Self {
        let mut escaped = String::with_capacity(text.len());
        for c in text.chars() {
            match c {
                '&' => escaped.push_str("&amp;"),
                '<' => escaped.push_str("&lt;"),
                '>' => escaped.push_str("&gt;"),
                '"' => escaped.push_str("&quot;"),
                '\'' => escaped.push_str("&#39;"),
                _ => escaped.push(c),
            }
        }
        Self(escaped)
    }

    /// Trusted compile-time markup. Runtime strings must go through [`Self::escape`].
    ///
    /// ```compile_fail
    /// use wrapt_mail_api::Html;
    /// let input = String::from("<script>unsafe</script>");
    /// let html = Html::trusted(input.as_str());
    /// ```
    #[must_use]
    pub fn trusted(markup: &'static str) -> Self {
        Self(markup.to_owned())
    }

    /// An HTTP(S) link, with an escaped attribute and label.
    ///
    /// # Errors
    /// Returns [`TemplateError::Invalid`] for a missing HTTP(S) prefix, an empty remainder,
    /// whitespace, controls, quotes, angle brackets or a backslash. The URL is never in the error.
    pub fn link(href: &str, label: &str) -> Result<Self, TemplateError> {
        let rest = href
            .strip_prefix("https://")
            .or_else(|| href.strip_prefix("http://"));
        let Some(rest) = rest else {
            return Err(TemplateError::Invalid {
                field: "href",
                rule: "http_or_https",
            });
        };
        if rest.is_empty() {
            return Err(TemplateError::Invalid {
                field: "href",
                rule: "non_empty_target",
            });
        }
        if href.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '<' | '>' | '\\')
        }) {
            return Err(TemplateError::Invalid {
                field: "href",
                rule: "safe_url_characters",
            });
        }
        Ok(crate::html!["<a href=\"", href, "\">", label, "</a>"])
    }

    /// A minimal HTML5 document with an escaped title and a small inline-styled body wrapper.
    #[must_use]
    pub fn document(title: &str, body: Self) -> Self {
        crate::html![
            "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>",
            title,
            "</title></head><body><div style=\"font-family: system-ui, -apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif; max-width: 600px; margin: 0 auto; padding: 24px;\">",
            body,
            "</div></body></html>",
        ]
    }

    /// Appends an already-safe fragment without escaping it again.
    #[allow(clippy::needless_pass_by_value)] // Fragments are consumed when composing HTML.
    pub fn push(&mut self, html: Self) {
        self.0.push_str(&html.0);
    }

    /// Appends trusted compile-time markup.
    pub fn push_trusted(&mut self, markup: &'static str) {
        self.0.push_str(markup);
    }

    /// The rendered HTML.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Takes ownership of the rendered HTML.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Display for Html {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Converts template expressions to safe HTML: strings escape, safe fragments pass through.
#[wrapt_core::contract(in_process = "a template is code of the program that sends")]
pub trait IntoHtml {
    /// A safe fragment for this expression.
    fn into_html(self) -> Html;
}

impl IntoHtml for &str {
    fn into_html(self) -> Html {
        Html::escape(self)
    }
}

impl IntoHtml for String {
    fn into_html(self) -> Html {
        Html::escape(&self)
    }
}

impl IntoHtml for &String {
    fn into_html(self) -> Html {
        Html::escape(self)
    }
}

impl IntoHtml for Html {
    fn into_html(self) -> Html {
        self
    }
}

impl IntoHtml for &Html {
    fn into_html(self) -> Html {
        self.clone()
    }
}

/// Composes a list of HTML parts. String literals are trusted markup; every other expression
/// goes through [`IntoHtml`], escaping runtime strings and passing safe fragments through.
/// Both `html![...]` and `html!(...)` accept comma-separated parts and an optional trailing comma.
///
/// ```
/// use wrapt_mail_api::{Html, TemplateError, html};
/// # fn example() -> Result<(), TemplateError> {
/// let name: &str = "<b>";
/// let html = html!["<p>Hello ", name, "!</p>", Html::link("https://app.wrapt.example", "open")?];
/// assert_eq!(html.as_str(), "<p>Hello &lt;b&gt;!</p><a href=\"https://app.wrapt.example\">open</a>");
/// assert_eq!(html!("<p>", name, "</p>",).as_str(), "<p>&lt;b&gt;</p>");
/// # Ok(())
/// # }
/// # example().unwrap();
/// ```
///
/// Literal braces never capture values from scope:
///
/// ```
/// use wrapt_mail_api::html;
/// let name = "<b>";
/// assert_eq!(html!["<p>{name}</p>"].as_str(), "<p>{name}</p>");
/// ```
#[macro_export]
macro_rules! html {
    (@parts $html:ident;) => {};
    (@parts $html:ident; $lit:literal $(, $($rest:tt)*)?) => {
        $html.push_trusted($lit);
        $crate::html!(@parts $html; $($($rest)*)?);
    };
    (@parts $html:ident; $e:expr $(, $($rest:tt)*)?) => {
        $html.push($crate::template::IntoHtml::into_html($e));
        $crate::html!(@parts $html; $($($rest)*)?);
    };
    () => { $crate::template::Html::new() };
    ($($parts:tt)+) => {{
        let mut html = $crate::template::Html::new();
        $crate::html!(@parts html; $($parts)+);
        html
    }};
}

/// A typed email template. Modules own their templates; this crate owns safe composition.
#[wrapt_core::contract(in_process = "a template is code of the program that sends")]
pub trait EmailTemplate {
    /// Stable dotted template identifier, such as `mail.test`.
    const ID: &'static str;
    /// The plain subject, without control characters.
    fn subject(&self) -> String;
    /// The plain-text body.
    fn text(&self) -> String;
    /// The safe HTML body.
    fn html(&self) -> Html;
}

/// Folds controls and runs of whitespace into spaces, trims, then limits Unicode characters.
/// A truncated line ends in `…`, included in `max_chars`; a zero limit returns an empty string.
#[must_use]
pub fn single_line(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut line = String::new();
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() || c.is_control() {
            space = !line.is_empty();
        } else {
            if space {
                line.push(' ');
            }
            line.push(c);
            space = false;
        }
    }
    let mut chars = line.char_indices();
    if let Some((cut, _)) = chars.nth(max_chars - 1)
        && chars.next().is_some()
    {
        line.truncate(cut);
        line.push('…');
    }
    line
}
