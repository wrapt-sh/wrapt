//! Pure normalisation vectors (CC4 D3, ADR-0082). No database.

use rstest::rstest;
use wrapt_crm::matching::normalize::{
    NormalizeError, derive_name, normalize_domain, normalize_email, normalize_website,
};

#[rstest]
#[case("kestrel-robotics.example", "kestrel-robotics.example")]
#[case("KESTREL-Robotics.Example", "kestrel-robotics.example")]
#[case(
    "https://www.kestrel-robotics.example/pricing?x=1",
    "kestrel-robotics.example"
)]
#[case("http://kestrel-robotics.example:8080/a/b", "kestrel-robotics.example")]
#[case("kestrel-robotics.example.", "kestrel-robotics.example")]
#[case("www.kestrel-robotics.example", "kestrel-robotics.example")]
#[case("mail.eu.kestrel-robotics.example", "kestrel-robotics.example")]
#[case("  kestrel-robotics.example  ", "kestrel-robotics.example")]
#[case("bücher.example", "xn--bcher-kva.example")]
#[case("https://www.bücher.example/x", "xn--bcher-kva.example")]
#[case("foo.github.io", "foo.github.io")]
#[case("docs.foo.github.io", "foo.github.io")]
#[case("shop.example.co.uk", "example.co.uk")]
fn domains_reduce_to_the_registrable_ascii_form(#[case] input: &str, #[case] expected: &str) {
    assert_eq!(normalize_domain(input).unwrap(), expected);
}

#[rstest]
#[case("")]
#[case("   ")]
#[case("localhost")]
#[case("github.io")]
#[case("192.168.0.1")]
#[case("https://192.168.0.1/x")]
#[case("not a domain")]
#[case("user@kestrel-robotics.example")]
#[case("https://")]
#[case("a..example")]
fn bad_domains_are_refused(#[case] input: &str) {
    assert_eq!(normalize_domain(input), Err(NormalizeError::Domain));
}

#[rstest]
#[case(
    "Jonas.Example@Kestrel-Robotics.Example",
    "jonas.example@kestrel-robotics.example",
    "jonas.example@kestrel-robotics.example"
)]
#[case(
    "jonas+demo@kestrel-robotics.example",
    "jonas+demo@kestrel-robotics.example",
    "jonas@kestrel-robotics.example"
)]
#[case(
    "  jonas@bücher.example ",
    "jonas@xn--bcher-kva.example",
    "jonas@xn--bcher-kva.example"
)]
#[case("j.o.n.a.s+x@gmail.com", "j.o.n.a.s+x@gmail.com", "jonas@gmail.com")]
#[case(
    "Jonas.Example@googlemail.com",
    "jonas.example@googlemail.com",
    "jonasexample@gmail.com"
)]
#[case("jo.nas@outlook.com", "jo.nas@outlook.com", "jo.nas@outlook.com")]
fn emails_are_lowercased_and_get_a_match_key(
    #[case] input: &str,
    #[case] email: &str,
    #[case] match_key: &str,
) {
    let n = normalize_email(input).unwrap();
    assert_eq!(n.email, email);
    assert_eq!(n.match_key, match_key);
    assert_eq!(n.domain, email.rsplit_once('@').unwrap().1);
}

#[rstest]
#[case("")]
#[case("no-at-sign")]
#[case("@kestrel-robotics.example")]
#[case("jonas@")]
#[case("jo nas@kestrel-robotics.example")]
#[case("a@b@kestrel-robotics.example")]
#[case("jonas@localhost")]
fn bad_emails_are_refused(#[case] input: &str) {
    assert_eq!(normalize_email(input), Err(NormalizeError::Email));
}

#[test]
fn a_plus_tag_only_local_part_is_refused() {
    assert_eq!(
        normalize_email("+tag@kestrel-robotics.example"),
        Err(NormalizeError::Email)
    );
}

#[rstest]
#[case(
    "https://kestrel-robotics.example",
    "https://kestrel-robotics.example",
    "kestrel-robotics.example"
)]
#[case(
    "http://www.kestrel-robotics.example/about",
    "http://www.kestrel-robotics.example/about",
    "kestrel-robotics.example"
)]
#[case(
    "kestrel-robotics.example",
    "https://kestrel-robotics.example",
    "kestrel-robotics.example"
)]
#[case(
    "  Kestrel-Robotics.Example/pricing ",
    "https://kestrel-robotics.example/pricing",
    "kestrel-robotics.example"
)]
#[case(
    "https://bücher.example",
    "https://xn--bcher-kva.example",
    "xn--bcher-kva.example"
)]
fn websites_accept_http_urls_and_bare_domains(
    #[case] input: &str,
    #[case] website: &str,
    #[case] domain: &str,
) {
    let w = normalize_website(input).unwrap();
    assert_eq!(w.website, website);
    assert_eq!(w.domain, domain);
}

#[rstest]
#[case("")]
#[case("ftp://kestrel-robotics.example")]
#[case("javascript:alert(1)")]
#[case("mailto:a@kestrel-robotics.example")]
#[case("http://")]
#[case("localhost")]
#[case("https://192.168.0.1")]
#[case("not a website")]
#[case("https://user:pw@kestrel-robotics.example")]
fn websites_refuse_everything_else(#[case] input: &str) {
    assert_eq!(normalize_website(input), Err(NormalizeError::Website));
}

#[rstest]
#[case("kestrel-robotics.example", "Kestrel Robotics")]
#[case("tessellate.example", "Tessellate")]
#[case("big_data-labs.example", "Big Data Labs")]
#[case("foo.github.io", "Foo")]
fn derived_names_title_case_the_first_label(#[case] domain: &str, #[case] name: &str) {
    assert_eq!(derive_name(domain), name);
}
