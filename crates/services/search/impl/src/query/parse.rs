//! Parsing the query text (plan D11): words, the `to_tsquery` text, the exact key and the
//! reference candidate.

use wrapt_core::refs::{KeyRef, Ref};

/// Most words that reach the full-text retriever.
pub(crate) const MAX_WORDS: usize = 12;
/// Longest word, in characters (longer ones are cut).
pub(crate) const MAX_WORD_CHARS: usize = 64;
/// Shortest query, in characters, that uses the trigram retriever.
pub(crate) const TRIGRAM_MIN_CHARS: usize = 3;

/// The words of `q`: maximal runs of Unicode letters and digits, at most [`MAX_WORDS`] of them,
/// each cut to [`MAX_WORD_CHARS`] characters. Everything else separates.
pub(crate) fn words(q: &str) -> Vec<String> {
    q.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .take(MAX_WORDS)
        .map(|w| w.chars().take(MAX_WORD_CHARS).collect())
        .collect()
}

/// A word quoted for `to_tsquery`: single quotes, with `'` and `\` doubled.
fn quote(word: &str) -> String {
    let mut out = String::with_capacity(word.len() + 2);
    out.push('\'');
    for c in word.chars() {
        if c == '\'' || c == '\\' {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// The text handed to `to_tsquery` (once per configuration): the words quoted, the last one a
/// prefix (`:*`), joined with `&`. `None` when the query has no word.
pub(crate) fn tsquery_text(words: &[String]) -> Option<String> {
    let (last, rest) = words.split_last()?;
    let mut parts: Vec<String> = rest.iter().map(|w| quote(w)).collect();
    parts.push(format!("{}:*", quote(last)));
    Some(parts.join(" & "))
}

/// Whether the trigram retriever runs for `q`.
pub(crate) fn trigram_eligible(q: &str) -> bool {
    q.chars().count() >= TRIGRAM_MIN_CHARS
}

/// The query as an upper-cased key, the form keywords are stored in.
pub(crate) fn exact_key(q: &str) -> String {
    q.trim().to_uppercase()
}

/// The query read as an entity reference, anchor removed (`m-41@00:02:10` is `M-41`): the text
/// as typed first, then upper-cased (keys are upper case).
pub(crate) fn reference_candidate(q: &str) -> Option<Ref> {
    let q = q.trim();
    let parsed = q
        .parse::<Ref>()
        .or_else(|_| q.to_uppercase().parse::<Ref>());
    match parsed.ok()? {
        Ref::Key(key) => Some(Ref::Key(KeyRef {
            anchor: None,
            ..key
        })),
        external @ Ref::External(_) => Some(external),
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn w(q: &str) -> Vec<String> {
        words(q)
    }

    #[test]
    fn words_are_runs_of_letters_and_digits() {
        assert_eq!(w("Northwind pilot"), ["Northwind", "pilot"]);
        assert_eq!(w("  WG-12, (café)  "), ["WG", "12", "café"]);
        assert_eq!(w("日本語 テスト"), ["日本語", "テスト"]);
        assert_eq!(w("münchen_2026"), ["münchen", "2026"]);
        assert!(w("!!! ... ---").is_empty());
    }

    #[test]
    fn at_most_twelve_words_of_sixty_four_characters() {
        let many = (0..20)
            .map(|i| format!("w{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(w(&many).len(), 12);
        assert_eq!(w(&many)[11], "w11");
        let long = "x".repeat(100);
        assert_eq!(w(&long)[0].chars().count(), 64);
        let accents = "é".repeat(70);
        assert_eq!(w(&accents)[0].chars().count(), 64);
    }

    #[rstest]
    #[case("nort", Some("'nort':*"))]
    #[case("Northwind pilot", Some("'Northwind' & 'pilot':*"))]
    #[case("WG-12", Some("'WG' & '12':*"))]
    #[case("???", None)]
    fn the_tsquery_quotes_every_word_and_prefixes_the_last(
        #[case] q: &str,
        #[case] expected: Option<&str>,
    ) {
        assert_eq!(tsquery_text(&words(q)).as_deref(), expected);
    }

    #[test]
    fn quoting_survives_operator_characters() {
        // `words` never lets these through, but the quoting must hold on its own.
        let hostile = vec!["a'b".to_owned(), "c\\d".to_owned(), "e:*&|!()".to_owned()];
        assert_eq!(
            tsquery_text(&hostile).as_deref(),
            Some("'a''b' & 'c\\\\d' & 'e:*&|!()':*")
        );
    }

    #[rstest]
    #[case("ab", false)]
    #[case("abc", true)]
    #[case("日本語", true)]
    #[case("日本", false)]
    fn trigrams_need_three_characters(#[case] q: &str, #[case] ok: bool) {
        assert_eq!(trigram_eligible(q), ok);
    }

    #[test]
    fn the_exact_key_is_upper_case() {
        assert_eq!(exact_key("  legacy-77 "), "LEGACY-77");
        assert_eq!(exact_key("straße"), "STRASSE");
    }

    #[rstest]
    #[case("WG-12", Some("WG-12"))]
    #[case("wg-12", Some("WG-12"))]
    #[case("M-41@00:02:10", Some("M-41"))]
    #[case("L-3/run-42", Some("L-3/run-42"))]
    #[case("stripe:acme:cus_123", Some("stripe:acme:cus_123"))]
    #[case("northwind", None)]
    #[case("WG12", None)]
    fn references_are_read_without_anchors(#[case] q: &str, #[case] expected: Option<&str>) {
        assert_eq!(
            reference_candidate(q).map(|r| r.to_string()).as_deref(),
            expected
        );
    }
}
