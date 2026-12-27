//! Anchored regular expressions for the reference grammar (plan KR4 D11).
//!
//! The expressions use only the subset shared by Rust's `regex` crate and JavaScript: no
//! lookaround, no inline flags, no Unicode classes. They are syntactic: the parser also enforces
//! the `u32` range of time anchors and the label rules that need trimming, so a string may match
//! and still fail to parse. Whatever the parser accepts, the expressions match.

/// A key reference or an external reference (`T-205`, `L-3/run-42`, `M-41@01:40`, `stripe:acme:cus_1`).
pub const REF: &str = r"^(?:[A-Za-z]{1,4}-[1-9][0-9]{0,11}(?:/[A-Za-z][A-Za-z0-9]{0,31}-[1-9][0-9]{0,11})?(?:@(?:[0-9]+[sS]|[0-9]{1,2}:[0-5][0-9]|[0-9]+:[0-5][0-9]:[0-5][0-9])|#[A-Za-z0-9_-]{1,64})?|[A-Za-z][A-Za-z0-9_]*:[A-Za-z0-9_.:-]{1,200})$";
/// A key reference: `PREFIX-NUMBER[/kind-NUMBER][@time|#fragment]`, case-insensitive prefix and kind.
pub const KEY_REF: &str = r"^[A-Za-z]{1,4}-[1-9][0-9]{0,11}(?:/[A-Za-z][A-Za-z0-9]{0,31}-[1-9][0-9]{0,11})?(?:@(?:[0-9]+[sS]|[0-9]{1,2}:[0-5][0-9]|[0-9]+:[0-5][0-9]:[0-5][0-9])|#[A-Za-z0-9_-]{1,64})?$";
/// An external reference: `namespace:id`.
pub const EXTERNAL_REF: &str = r"^[A-Za-z][A-Za-z0-9_]*:[A-Za-z0-9_.:-]{1,200}$";
/// A text reference: `[[ref]]` or `[[ref|label]]`.
pub const TEXT_REF: &str = r"^\[\[(?:[A-Za-z]{1,4}-[1-9][0-9]{0,11}(?:/[A-Za-z][A-Za-z0-9]{0,31}-[1-9][0-9]{0,11})?(?:@(?:[0-9]+[sS]|[0-9]{1,2}:[0-5][0-9]|[0-9]+:[0-5][0-9]:[0-5][0-9])|#[A-Za-z0-9_-]{1,64})?|[A-Za-z][A-Za-z0-9_]*:[A-Za-z0-9_.:-]{1,200})(?:\|[^\r\n]+)?\]\]$";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::refs::testgen::{arb_ref, arb_text_ref};
    use crate::refs::{Ref, TextRef};
    use proptest::prelude::*;
    use regex::Regex;
    use rstest::rstest;

    fn re(pattern: &str) -> Regex {
        Regex::new(pattern).unwrap_or_else(|e| panic!("{pattern:?} should compile: {e}"))
    }

    #[test]
    fn expressions_are_anchored_and_in_the_shared_subset() {
        for pattern in [REF, KEY_REF, EXTERNAL_REF, TEXT_REF] {
            assert!(
                pattern.starts_with('^') && pattern.ends_with('$'),
                "{pattern}"
            );
            for banned in [
                "(?<", "(?=", "(?!", "(?i", "(?s", "(?m", "(?x", "\\p{", "\\P{", "\\b", "\\d",
                "\\w", "\\s", "\\z", "\\A", "[[:",
            ] {
                assert!(!pattern.contains(banned), "{pattern} contains {banned}");
            }
            re(pattern);
        }
    }

    #[test]
    fn ref_is_the_union_of_key_and_external() {
        let strip = |p: &str| {
            p.strip_prefix('^')
                .and_then(|p| p.strip_suffix('$'))
                .unwrap()
                .to_owned()
        };
        assert_eq!(
            REF,
            format!("^(?:{}|{})$", strip(KEY_REF), strip(EXTERNAL_REF))
        );
        assert_eq!(
            TEXT_REF,
            format!(
                "^\\[\\[(?:{}|{})(?:\\|[^\\r\\n]+)?\\]\\]$",
                strip(KEY_REF),
                strip(EXTERNAL_REF)
            )
        );
    }

    #[rstest]
    #[case("T-205")]
    #[case("t-205")]
    #[case("TH-1")]
    #[case("L-3/run-42")]
    #[case("l-3/RUN-42")]
    #[case("M-41@01:40")]
    #[case("M-41@100s")]
    #[case("M-41@100S")]
    #[case("M-41@1:40")]
    #[case("M-41@0s")]
    #[case("M-41@59:59")]
    #[case("M-41@75:00")]
    #[case("M-41@1:00:00")]
    #[case("M-41@99:59:59")]
    #[case("M-41@100:00:00")]
    #[case("M-41@4294967295s")]
    #[case("M-41@1193046:28:15")]
    #[case("N-4#b7f3")]
    #[case("M-41#u-311")]
    #[case("L-3/run-42@00:05")]
    #[case("T-999999999999")]
    #[case("stripe:acme:cus_123")]
    #[case("STRIPE:Quince:CUS_123")]
    #[case("x:a.b-c_d:e")]
    fn accepted_refs_match(#[case] input: &str) {
        let parsed: Ref = input.parse().unwrap();
        assert!(re(REF).is_match(input), "REF {input}");
        let is_key = matches!(parsed, Ref::Key(_));
        assert_eq!(re(KEY_REF).is_match(input), is_key, "KEY_REF {input}");
        assert_eq!(
            re(EXTERNAL_REF).is_match(input),
            !is_key,
            "EXTERNAL_REF {input}"
        );
        assert!(
            re(TEXT_REF).is_match(&format!("[[{input}]]")),
            "TEXT_REF {input}"
        );
        assert!(
            re(TEXT_REF).is_match(&format!("[[{input}|a label]]")),
            "TEXT_REF {input}"
        );
    }

    #[rstest]
    #[case("")]
    #[case("T")]
    #[case("T-")]
    #[case("-1")]
    #[case("T-0")]
    #[case("T-0123")]
    #[case("T-1234567890123")]
    #[case("TOOLONG-1")]
    #[case("T1-1")]
    #[case("T-1 ")]
    #[case(" T-1")]
    #[case("T-1/")]
    #[case("T-1/run")]
    #[case("T-1/run-")]
    #[case("T-1/run-0")]
    #[case("T-1/1-2")]
    #[case("T-1@")]
    #[case("T-1@1:61:00")]
    #[case("T-1@1:00:61")]
    #[case("T-1@1:5")]
    #[case("T-1@1:005")]
    #[case("T-1@00:60")]
    #[case("T-1@s")]
    #[case("T-1@-5s")]
    #[case("T-1#")]
    #[case("T-1#a b")]
    #[case("T-1@01:40#abc")]
    #[case("T-1#abc@01:40")]
    #[case("stripe:")]
    #[case("stripe:a/b")]
    #[case("stripe:a@01:40")]
    #[case("stripe:a b")]
    #[case(":abc")]
    #[case("1abc:def")]
    #[case("T-\u{e9}")]
    fn obvious_non_refs_do_not_match(#[case] input: &str) {
        assert!(!re(REF).is_match(input), "REF {input:?}");
    }

    #[rstest]
    #[case("[[T-1")]
    #[case("T-1")]
    #[case("[[]]")]
    #[case("[[T-1|]]")]
    #[case("[[T-1|a\nb]]")]
    #[case("[[ T-1]]")]
    #[case("[[nope]]")]
    fn obvious_non_text_refs_do_not_match(#[case] input: &str) {
        assert!(!re(TEXT_REF).is_match(input), "{input:?}");
    }

    #[rstest]
    #[case("[[T-205|the PR comment task]]")]
    #[case("[[T-205]]")]
    #[case("[[t-205|  padded  ]]")]
    #[case("[[M-41@100s|moment]]")]
    #[case("[[T-1|a|b]]")]
    #[case("[[T-1|x]]]")]
    fn text_refs_match(#[case] input: &str) {
        input.parse::<TextRef>().unwrap();
        assert!(re(TEXT_REF).is_match(input), "{input}");
    }

    proptest! {
        // The only strings the expressions accept and the parser rejects are out-of-range time
        // anchors (more than u32 seconds), overlong labels and labels that need trimming.
        #[test]
        fn whatever_the_parser_accepts_the_expressions_match(r in arb_ref()) {
            let s = r.to_string();
            prop_assert!(re(REF).is_match(&s), "{}", s);
            let is_key = matches!(r, Ref::Key(_));
            prop_assert_eq!(re(KEY_REF).is_match(&s), is_key);
            prop_assert_eq!(re(EXTERNAL_REF).is_match(&s), !is_key);
        }

        #[test]
        fn whatever_the_text_parser_accepts_the_expression_matches(t in arb_text_ref()) {
            let s = t.to_string();
            prop_assert!(re(TEXT_REF).is_match(&s), "{}", s);
        }

        #[test]
        fn parsed_arbitrary_strings_match(s in "[A-Za-z0-9_:/@#.|\\[\\]-]{0,40}") {
            if s.parse::<Ref>().is_ok() {
                prop_assert!(re(REF).is_match(&s), "{}", s);
            }
            if s.parse::<TextRef>().is_ok() {
                prop_assert!(re(TEXT_REF).is_match(&s), "{}", s);
            }
        }
    }
}
