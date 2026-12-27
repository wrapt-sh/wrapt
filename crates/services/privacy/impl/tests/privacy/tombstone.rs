//! `tombstone::hash`: HMAC-SHA256(pepper, kind ":" value).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_privacy::tombstone::hash;
use wrapt_privacy_api::IdentifierKind;

const PEPPER: &[u8] = b"test-pepper-0123456789abcdef0123456789";
const OTHER: &[u8] = b"another-pepper-0123456789abcdef012345";
const EMAIL: &str = "rowan.vale@harness.example";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn matches_the_reference_vectors() {
    // Computed independently with Python's hmac module.
    assert_eq!(
        hex(&hash(PEPPER, IdentifierKind::Email, EMAIL)),
        "51f66a96c36fe7e322c8b88d4e4fa212212aa5fafe0a1b8937dcbc17e6518ab5"
    );
    assert_eq!(
        hex(&hash(PEPPER, IdentifierKind::UserId, EMAIL)),
        "e84366146c0a3f619f5abe9279c24f792159aef4dbad47b7156a0b4d468ca181"
    );
    assert_eq!(
        hex(&hash(OTHER, IdentifierKind::Email, EMAIL)),
        "c7ba72b49e26ed96231eef11773a58a91300a230f6246a006e2c11a560441b93"
    );
}

#[test]
fn kinds_and_peppers_separate_hashes() {
    let kinds = [
        IdentifierKind::Email,
        IdentifierKind::UserId,
        IdentifierKind::PersonRef,
        IdentifierKind::VisitorId,
        IdentifierKind::StripeCustomer,
    ];
    let hashes: std::collections::BTreeSet<_> =
        kinds.iter().map(|k| hash(PEPPER, *k, "same")).collect();
    assert_eq!(hashes.len(), kinds.len());
    assert_ne!(
        hash(PEPPER, IdentifierKind::Email, EMAIL),
        hash(OTHER, IdentifierKind::Email, EMAIL)
    );
    assert_eq!(
        hash(PEPPER, IdentifierKind::Email, EMAIL),
        hash(PEPPER, IdentifierKind::Email, EMAIL)
    );
}
