#![allow(clippy::unwrap_used)]

use rstest::rstest;
use wrapt_egress_api::host::{Host, HostError, HostPattern};

#[rstest]
#[case("Example.COM", "example.com")]
#[case("example.com.", "example.com")]
#[case("a-b.example.com", "a-b.example.com")]
#[case("xn--bcher-kva.example", "xn--bcher-kva.example")]
#[case("a1.b2.example.co.uk", "a1.b2.example.co.uk")]
fn normalises(#[case] input: &str, #[case] want: &str) {
    assert_eq!(Host::parse(input).unwrap().as_str(), want);
}

#[rstest]
#[case("", HostError::Empty)]
#[case(".", HostError::Empty)]
#[case("example.com..", HostError::InvalidLabel)]
#[case(".example.com", HostError::InvalidLabel)]
#[case("a..example.com", HostError::InvalidLabel)]
#[case("-a.example.com", HostError::InvalidLabel)]
#[case("a-.example.com", HostError::InvalidLabel)]
#[case("a_b.example.com", HostError::InvalidLabel)]
#[case("a b.example.com", HostError::InvalidLabel)]
#[case("example.com/path", HostError::InvalidLabel)]
#[case("user@example.com", HostError::InvalidLabel)]
#[case("localhost", HostError::TooFewLabels)]
#[case("bücher.example", HostError::NonAscii)]
#[case("例え.jp", HostError::NonAscii)]
fn refuses(#[case] input: &str, #[case] want: HostError) {
    assert_eq!(Host::parse(input).unwrap_err(), want);
}

#[test]
fn label_and_total_length_limits() {
    let l63 = "a".repeat(63);
    let l64 = "a".repeat(64);
    assert!(Host::parse(&format!("{l63}.example.com")).is_ok());
    assert_eq!(
        Host::parse(&format!("{l64}.example.com")).unwrap_err(),
        HostError::InvalidLabel
    );
    // 253 characters in total is the limit: 3 x 63 + "." x 3 + "com" = 195 + 3... build exactly.
    let label = "a".repeat(63);
    let ok = format!("{label}.{label}.{label}.{}", "b".repeat(61)); // 63*3+3+61 = 253
    assert_eq!(ok.len(), 253);
    assert!(Host::parse(&ok).is_ok());
    let too_long = format!("{label}.{label}.{label}.{}", "b".repeat(62));
    assert_eq!(too_long.len(), 254);
    assert_eq!(Host::parse(&too_long).unwrap_err(), HostError::TooLong);
}

#[rstest]
#[case("127.0.0.1")]
#[case("10.0.0.1")]
#[case("169.254.169.254")]
#[case("8.8.8.8")]
#[case("8.8.8.8.")]
#[case("[::1]")]
#[case("[2001:db8::1]")]
#[case("::1")]
#[case("2001:db8::1")]
#[case("::ffff:127.0.0.1")]
#[case("2130706433")]
#[case("0x7f000001")]
#[case("0x7f.1")]
#[case("0X7F.0.0.1")]
#[case("0177.0.0.1")]
#[case("127.1")]
#[case("1.2.3")]
#[case("127.0.0.1.")]
#[case("0")]
fn refuses_ip_literals_in_every_form(#[case] input: &str) {
    assert_eq!(
        Host::parse(input).unwrap_err(),
        HostError::IpLiteral,
        "{input}"
    );
    assert!(HostPattern::parse(input).is_err(), "{input} as a pattern");
}

#[test]
fn names_that_merely_contain_digits_are_names() {
    for ok in [
        "1password.com",
        "a1.example.com",
        "123.example.com",
        "x.0x.example.com",
        "example.c0m",
    ] {
        assert!(Host::parse(ok).is_ok(), "{ok}");
    }
}

fn p(s: &str) -> HostPattern {
    HostPattern::parse(s).unwrap()
}
fn h(s: &str) -> Host {
    Host::parse(s).unwrap()
}

#[test]
fn exact_pattern_matches_only_itself() {
    let pat = p("github.com");
    assert!(pat.matches(&h("github.com")));
    assert!(pat.matches(&h("GitHub.com.")));
    assert!(!pat.matches(&h("api.github.com")));
    assert!(!pat.matches(&h("xgithub.com")));
}

#[test]
fn wildcard_matches_any_depth_but_not_the_apex() {
    let pat = p("*.vscode-cdn.net");
    assert!(pat.matches(&h("a.vscode-cdn.net")));
    assert!(pat.matches(&h("a.b.c.vscode-cdn.net")));
    assert!(!pat.matches(&h("vscode-cdn.net")));
    assert!(!pat.matches(&h("xvscode-cdn.net")));
    assert!(!pat.matches(&h("vscode-cdn.net.evil.example")));
    assert!(!pat.matches(&h("a.vscode-cdn.net.evil.example")));
}

#[rstest]
#[case("*", HostError::BadWildcard)]
#[case("*.", HostError::Empty)]
#[case("**.example.com", HostError::BadWildcard)]
#[case("*.*.example.com", HostError::BadWildcard)]
#[case("a.*.example.com", HostError::BadWildcard)]
#[case("www.*", HostError::BadWildcard)]
#[case("ex*mple.com", HostError::BadWildcard)]
#[case("*example.com", HostError::BadWildcard)]
#[case("*.com", HostError::PublicSuffixWildcard)]
#[case("*.co.uk", HostError::PublicSuffixWildcard)]
#[case("*.github.io", HostError::PublicSuffixWildcard)]
#[case("*.localhost", HostError::PublicSuffixWildcard)]
fn refuses_bad_patterns(#[case] input: &str, #[case] want: HostError) {
    assert_eq!(HostPattern::parse(input).unwrap_err(), want, "{input}");
}

#[test]
fn wildcard_below_a_registrable_domain_is_fine() {
    for ok in [
        "*.example.com",
        "*.example.co.uk",
        "*.user.github.io",
        "*.vscode-cdn.net",
    ] {
        assert!(HostPattern::parse(ok).is_ok(), "{ok}");
    }
}

#[test]
fn pattern_serde_round_trip_is_a_string() {
    let pat = p("*.Example.com");
    let json = serde_json::to_string(&pat).unwrap();
    assert_eq!(json, "\"*.example.com\"");
    assert_eq!(serde_json::from_str::<HostPattern>(&json).unwrap(), pat);
    assert!(serde_json::from_str::<HostPattern>("\"*.com\"").is_err());
}
