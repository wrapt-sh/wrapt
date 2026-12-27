//! `seal`: AES-256-GCM under a key derived from the pepper.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_privacy::seal::{SealError, open, seal};

const PEPPER: &[u8] = b"test-pepper-0123456789abcdef0123456789";
const OTHER: &[u8] = b"another-pepper-0123456789abcdef012345";

#[test]
fn round_trips() {
    let plain = br#"{"emails":["rowan.vale@wrapt.example"],"names":["Rowan Vale"]}"#;
    let sealed = seal(PEPPER, plain).unwrap();
    assert!(
        !sealed.windows(5).any(|w| w == b"Rowan"),
        "no plaintext in the envelope"
    );
    assert_eq!(open(PEPPER, &sealed).unwrap(), plain);
    // 96-bit nonce + ciphertext + 128-bit tag.
    assert_eq!(sealed.len(), 12 + plain.len() + 16);
}

#[test]
fn every_seal_uses_a_fresh_nonce() {
    let a = seal(PEPPER, b"same").unwrap();
    let b = seal(PEPPER, b"same").unwrap();
    assert_ne!(a, b);
    assert_eq!(open(PEPPER, &a).unwrap(), open(PEPPER, &b).unwrap());
}

#[test]
fn empty_plaintext_round_trips() {
    let sealed = seal(PEPPER, b"").unwrap();
    assert_eq!(open(PEPPER, &sealed).unwrap(), b"");
}

#[test]
fn tampering_is_refused() {
    let sealed = seal(PEPPER, b"selectors").unwrap();
    for i in 0..sealed.len() {
        let mut bad = sealed.clone();
        bad[i] ^= 0x01;
        assert_eq!(open(PEPPER, &bad), Err(SealError::Decrypt), "byte {i}");
    }
    let mut truncated = sealed.clone();
    truncated.pop();
    assert_eq!(open(PEPPER, &truncated), Err(SealError::Decrypt));
}

#[test]
fn a_wrong_pepper_is_refused() {
    let sealed = seal(PEPPER, b"selectors").unwrap();
    assert_eq!(open(OTHER, &sealed), Err(SealError::Decrypt));
}

#[test]
fn a_short_envelope_is_malformed() {
    assert_eq!(open(PEPPER, &[0u8; 5]), Err(SealError::Malformed));
}
