//! The shared email key (CC6 D16): one canonical form, one HMAC.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_analytics_api::identity::{canonical_email, email_hmac};

const PEPPER: &[u8] = b"test-pepper";

#[test]
fn known_answer_vector() {
    // printf 'jonas@kestrel-robotics.example' | openssl dgst -sha256 -hmac test-pepper
    assert_eq!(
        email_hmac("jonas@kestrel-robotics.example", Some(PEPPER)).unwrap(),
        "ab016be91e52ae597de48f8f30b115ca447f06a43c15665f6fc13548b9ce457d"
    );
}

#[test]
fn trim_lowercase_and_idna_give_one_key() {
    let a = email_hmac("  Jonas@BÜCHER.example ", Some(PEPPER)).unwrap();
    let b = email_hmac("jonas@xn--bcher-kva.example", Some(PEPPER)).unwrap();
    assert_eq!(a, b);
    assert_eq!(a.len(), 64);
    assert!(
        a.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    );
    assert_eq!(
        canonical_email("  Jonas@BÜCHER.example ").unwrap(),
        "jonas@xn--bcher-kva.example"
    );
}

#[test]
fn the_local_part_is_kept_as_is() {
    assert_eq!(
        canonical_email("Jo.Nas+tag@Kestrel-Robotics.example").unwrap(),
        "jo.nas+tag@kestrel-robotics.example"
    );
}

#[test]
fn no_pepper_or_invalid_email_gives_none() {
    assert_eq!(email_hmac("jonas@kestrel-robotics.example", None), None);
    assert_eq!(
        email_hmac("jonas@kestrel-robotics.example", Some(b"")),
        None
    );
    for bad in [
        "not-an-email",
        "",
        "@kestrel-robotics.example",
        "jonas@",
        "jonas@bad domain.example",
        "jonas@a..example",
    ] {
        assert_eq!(canonical_email(bad), None, "{bad}");
        assert_eq!(email_hmac(bad, Some(PEPPER)), None, "{bad}");
    }
}
