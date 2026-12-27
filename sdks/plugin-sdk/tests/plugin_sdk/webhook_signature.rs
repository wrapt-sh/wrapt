//! PL8 T1: the webhook signature (plan D4): sign and verify with a tolerance.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_plugin_sdk::webhook_signature::{
    SignatureError, TOLERANCE_SECS, sign, verify, verify_signature,
};

const SECRET: &[u8] = b"whsec_fictional_secret";
const BODY: &[u8] = br#"{"type":"notes.page.updated"}"#;
const NOW: i64 = 1_800_000_000;

#[test]
fn header_shape_is_t_and_v1_hex() {
    let h = sign(SECRET, NOW, BODY);
    let (t, v1) = h.split_once(',').unwrap();
    assert_eq!(t, format!("t={NOW}"));
    let hex = v1.strip_prefix("v1=").unwrap();
    assert_eq!(hex.len(), 64);
    assert!(
        hex.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
}

#[test]
fn known_vector() {
    // HMAC-SHA256(key = "key", msg = "1.body"), computed with openssl.
    let h = sign(b"key", 1, b"body");
    assert_eq!(
        h,
        "t=1,v1=91b5374b153842ad05b2c4eab9349b8321b14703165bd3fb8b034dfb8be98ae5"
    );
    assert_eq!(h, sign(b"key", 1, b"body"));
    assert_ne!(h, sign(b"key", 2, b"body"));
}

#[test]
fn good_signature_verifies() {
    let h = sign(SECRET, NOW, BODY);
    verify(SECRET, &h, BODY, NOW, TOLERANCE_SECS).unwrap();
    verify_signature(SECRET, &h, BODY, NOW + 10, TOLERANCE_SECS).unwrap();
}

#[test]
fn wrong_secret_and_tampered_body_fail() {
    let h = sign(SECRET, NOW, BODY);
    assert_eq!(
        verify(b"other", &h, BODY, NOW, 300),
        Err(SignatureError::Mismatch)
    );
    assert_eq!(
        verify(SECRET, &h, b"{\"type\":\"x\"}", NOW, 300),
        Err(SignatureError::Mismatch)
    );
}

#[test]
fn stale_and_future_timestamps_fail() {
    let h = sign(SECRET, NOW, BODY);
    assert_eq!(
        verify(SECRET, &h, BODY, NOW + 301, 300),
        Err(SignatureError::TimestampOutOfTolerance)
    );
    assert_eq!(
        verify(SECRET, &h, BODY, NOW - 301, 300),
        Err(SignatureError::TimestampOutOfTolerance)
    );
    verify(SECRET, &h, BODY, NOW + 300, 300).unwrap();
    verify(SECRET, &h, BODY, NOW - 300, 300).unwrap();
}

#[test]
fn a_replayed_timestamp_swap_fails() {
    // The signature binds the timestamp: changing t invalidates it.
    let h = sign(SECRET, NOW, BODY);
    let swapped = h.replacen(&format!("t={NOW}"), &format!("t={}", NOW + 1), 1);
    assert_eq!(
        verify(SECRET, &swapped, BODY, NOW, 300),
        Err(SignatureError::Mismatch)
    );
}

#[test]
fn malformed_headers_fail() {
    for h in [
        "",
        "garbage",
        "t=abc,v1=00",
        "t=1",
        "v1=00",
        "t=1,v1=zz",
        "t=1,v1=",
        "t=1,v1=abc",
        "t=1;v1=00",
    ] {
        assert_eq!(
            verify(SECRET, h, BODY, 1, 300),
            Err(SignatureError::Malformed),
            "{h:?}"
        );
    }
}

#[test]
fn extra_and_repeated_schemes_are_handled() {
    let h = sign(SECRET, NOW, BODY);
    let v1 = h.split_once(',').unwrap().1;
    // An unknown scheme is ignored; a second v1 (rotation) is accepted when any matches.
    let rotated = format!("t={NOW},v0=ignored,v1={},{v1}", "0".repeat(64));
    verify(SECRET, &rotated, BODY, NOW, 300).unwrap();
    // Two timestamps are refused.
    assert_eq!(
        verify(SECRET, &format!("t={NOW},t={NOW},{v1}"), BODY, NOW, 300),
        Err(SignatureError::Malformed)
    );
}
