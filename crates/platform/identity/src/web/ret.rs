//! Return paths (plan D11): where a sign-in sends the browser afterwards.

use url::Url;

/// The path, query and fragment to redirect to for `raw`, or `/` when `raw` is anything else.
///
/// See [`validate_checked`] for the rules; this is the variant for a sign-in's `return`, where
/// an unusable value is not an error.
pub(crate) fn validate(origin: &Url, raw: &str) -> String {
    validate_checked(origin, raw).unwrap_or_else(|| "/".to_owned())
}

/// The path, query and fragment to redirect to for `raw`, or `None` when `raw` is anything else.
///
/// `raw` is used only if, after query decoding, it has no control character (U+0000-U+001F,
/// U+007F) and no backslash, starts with `/` but not `//`, and joining it to `origin` (WHATWG
/// parsing) keeps `origin`'s origin. The result is the re-serialized path, query and fragment of
/// the joined URL, never the raw input, and it never starts with `//`.
pub(crate) fn validate_checked(origin: &Url, raw: &str) -> Option<String> {
    if raw.is_empty()
        || raw
            .chars()
            .any(|c| c == '\\' || c == '\u{7f}' || ('\u{0}'..='\u{1f}').contains(&c))
        || !raw.starts_with('/')
        || raw.starts_with("//")
    {
        return None;
    }
    let joined = origin.join(raw).ok()?;
    if joined.origin() != origin.origin() {
        return None;
    }
    let mut out = joined.path().to_owned();
    // `/a/..//evil.example` resolves to `//evil.example`, which a browser takes as another host.
    if !out.starts_with('/') || out.starts_with("//") {
        return None;
    }
    if let Some(query) = joined.query() {
        out.push('?');
        out.push_str(query);
    }
    if let Some(fragment) = joined.fragment() {
        out.push('#');
        out.push_str(fragment);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin() -> Url {
        Url::parse("http://localhost:5173").unwrap_or_else(|_| unreachable!())
    }

    #[test]
    fn keeps_a_local_path_with_query_and_fragment() {
        assert_eq!(
            validate(&origin(), "/tasks?view=board#top"),
            "/tasks?view=board#top"
        );
        assert_eq!(validate(&origin(), "/"), "/");
        assert_eq!(validate(&origin(), "/a/./b/../c"), "/a/c");
    }

    #[test]
    fn everything_else_is_the_root() {
        for bad in [
            "",
            "tasks",
            "//evil.example",
            "/\\evil.example",
            "/\\/evil.example",
            "/\t/evil.example",
            "/\r\nSet-Cookie:x",
            "/\u{0}",
            "/\u{7f}",
            "https://evil.example",
            "javascript:alert(1)",
            "/a/..//evil.example",
            "/..//evil.example",
        ] {
            assert_eq!(validate(&origin(), bad), "/", "{bad:?}");
        }
    }

    #[test]
    fn the_checked_variant_says_none_where_validate_falls_back() {
        assert_eq!(
            validate_checked(&origin(), "/tasks?view=board#top").as_deref(),
            Some("/tasks?view=board#top")
        );
        assert_eq!(validate_checked(&origin(), "/").as_deref(), Some("/"));
        for bad in [
            "",
            "tasks",
            "//evil.example",
            "/\\evil.example",
            "/\t/evil.example",
            "/\u{7f}",
            "https://evil.example",
            "javascript:alert(1)",
            "/a/..//evil.example",
        ] {
            assert_eq!(validate_checked(&origin(), bad), None, "{bad:?}");
            assert_eq!(validate(&origin(), bad), "/", "{bad:?}");
        }
    }
}
