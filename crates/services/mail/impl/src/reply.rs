//! Pure extraction of the only reply-derived values the service may retain.

/// Keep the entire token after `queued as ` only if it is a bounded opaque identifier.
pub(crate) fn provider_id(first_line: &str) -> Option<String> {
    let prefix = b"queued as ";
    let offset = first_line
        .as_bytes()
        .windows(prefix.len())
        .position(|part| part.eq_ignore_ascii_case(prefix))?;
    let token = &first_line[offset + prefix.len()..];
    (matches!(token.len(), 1..=100)
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')))
    .then(|| token.to_owned())
}

/// Parse a leading `class.subject.detail` token, with no free text in the result.
pub(crate) fn enhanced_status(text: &str) -> Option<(u8, u16, u16)> {
    // A status must start at byte zero and end at whitespace or the end of the reply.
    let token = text.split_ascii_whitespace().next()?;
    if !text.starts_with(token) {
        return None;
    }
    let mut parts = token.split('.');
    let class = match parts.next()? {
        "2" => 2,
        "4" => 4,
        "5" => 5,
        _ => return None,
    };
    let component = |part: &str| -> Option<u16> {
        if !(1..=3).contains(&part.len()) || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    };
    let subject = component(parts.next()?)?;
    let detail = component(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some((class, subject, detail))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case("2.0.0 Ok: queued as ABC123", Some("ABC123"))]
    #[case("Ok: QuEuEd As a_b.c-9", Some("a_b.c-9"))]
    #[case("queued as <maya@wrapt.example>", None)]
    #[case("queued as maya@wrapt.example", None)]
    #[case("queued as two tokens", None)]
    #[case("queued as token ", None)]
    #[case("queued as ", None)]
    #[case("queued as id\r\n", None)]
    #[case("queued as 😺", None)]
    #[case("Ok", None)]
    fn provider_id_keeps_only_the_allowed_token(
        #[case] text: &str,
        #[case] expected: Option<&str>,
    ) {
        assert_eq!(provider_id(text).as_deref(), expected);
    }

    #[test]
    fn provider_id_is_limited_to_one_hundred_ascii_bytes() {
        assert_eq!(
            provider_id(&format!("queued as {}", "a".repeat(100))),
            Some("a".repeat(100))
        );
        assert_eq!(provider_id(&format!("queued as {}", "a".repeat(101))), None);
    }

    #[rstest]
    #[case("5.1.1 recipient rejected", Some((5, 1, 1)))]
    #[case("4.2.999", Some((4, 2, 999)))]
    #[case("2.000.000 ok", Some((2, 0, 0)))]
    #[case("5.1", None)]
    #[case("6.1.1", None)]
    #[case("3.1.1", None)]
    #[case("5.1.1000", None)]
    #[case("5.1000.1", None)]
    #[case("5.1.1oops", None)]
    #[case("5.1.1.2", None)]
    #[case("55.1.1", None)]
    #[case("5.-1.1", None)]
    #[case("5..1", None)]
    #[case(" 5.1.1", None)]
    #[case("Ok 5.1.1", None)]
    #[case("", None)]
    fn enhanced_status_parses_only_a_leading_well_formed_code(
        #[case] text: &str,
        #[case] expected: Option<(u8, u16, u16)>,
    ) {
        assert_eq!(enhanced_status(text), expected);
    }
}
