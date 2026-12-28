//! A11: the signed consent policy (plan DT3 D13, ADR-0071 "As implemented (DT9)"): the edge's
//! JWS verifies with its public key and carries the policy, and our verifier passes every case of
//! DT9's `vectors/flags/policy/cases.json`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use jiff::Timestamp;
use serde_json::Value;
use wrapt_analytics_api::{ConsentMode, SnapshotConsentPolicy};
use wrapt_collect::policy::{PolicyFailure, PolicySigner, generate_keypair, verify_policy};

fn vectors() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../sdks/conformance/vectors/flags/policy")
}

fn keyring() -> BTreeMap<String, String> {
    serde_json::from_slice(&std::fs::read(vectors().join("public-keys.json")).unwrap()).unwrap()
}

fn reason(failure: PolicyFailure) -> &'static str {
    failure.as_str()
}

#[test]
fn our_verifier_passes_every_policy_vector() {
    let cases: Vec<Value> =
        serde_json::from_slice(&std::fs::read(vectors().join("cases.json")).unwrap()).unwrap();
    let keys = keyring();
    assert!(cases.len() >= 20);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let token = case["jws_segments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap())
            .collect::<Vec<_>>()
            .join(".");
        let now = case["now"].as_i64().unwrap();
        let result = verify_policy(&token, &keys, now);
        let expect = &case["expect"];
        if expect["ok"].as_bool().unwrap() {
            let policy = result.unwrap_or_else(|f| panic!("{name}: {}", reason(f)));
            let got = serde_json::to_value(&policy).unwrap();
            assert_eq!(got, expect["policy"], "{name}");
        } else {
            let failure = result.expect_err(name);
            assert_eq!(
                reason(failure),
                expect["reason"].as_str().unwrap(),
                "{name}"
            );
        }
    }
}

fn policy() -> SnapshotConsentPolicy {
    SnapshotConsentPolicy {
        version: 3,
        default_mode: ConsentMode::Full,
        modes: BTreeMap::from([
            ("DE".to_owned(), ConsentMode::ConsentRequired),
            ("FR".to_owned(), ConsentMode::ExemptMeasurement),
            ("US-CA".to_owned(), ConsentMode::ConsentRequired),
        ]),
    }
}

fn at(secs: i64) -> Timestamp {
    Timestamp::from_second(secs).unwrap()
}

fn signer() -> (PolicySigner, BTreeMap<String, String>) {
    let (seed, public) = generate_keypair();
    let signer = PolicySigner::from_seed(&seed, "policy-test-1").unwrap();
    assert_eq!(signer.public_key(), public);
    (
        signer,
        BTreeMap::from([("policy-test-1".to_owned(), public)]),
    )
}

#[test]
fn the_edge_output_verifies_with_the_public_key_and_carries_the_policy() {
    let (signer, keys) = signer();
    let now = 1_793_000_000;
    let token = signer.token(7, &policy(), at(now));
    let verified = verify_policy(&token, &keys, now + 5).unwrap();
    assert_eq!(verified.version, 3);
    assert_eq!(verified.issued_at, now);
    assert_eq!(verified.expires_at, now + 24 * 3600);
    assert_eq!(verified.default_mode, "full");
    assert_eq!(verified.consent_cookie, "_hx_consent");
    // Subdivision keys are the edge's own business: the signed document lists countries only
    // (the verifiers of the SDKs accept two-letter keys).
    assert_eq!(
        verified.modes,
        BTreeMap::from([
            ("DE".to_owned(), "consent_required".to_owned()),
            ("FR".to_owned(), "exempt_measurement".to_owned()),
            // The SDKs cannot tell California from the rest: the strictest mode of the country.
            ("US".to_owned(), "consent_required".to_owned()),
        ])
    );
    // The header is `{"alg":"EdDSA","kid":...}`.
    let header = token.split('.').next().unwrap();
    let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header).unwrap()).unwrap();
    assert_eq!(header["alg"], "EdDSA");
    assert_eq!(header["kid"], "policy-test-1");
}

#[test]
fn the_edge_output_is_refused_by_another_key_and_after_expiry() {
    let (signer, keys) = signer();
    let (_, other_keys) = self::signer();
    let now = 1_793_000_000;
    let token = signer.token(7, &policy(), at(now));
    let wrong = BTreeMap::from([(
        "policy-test-1".to_owned(),
        other_keys.values().next().unwrap().clone(),
    )]);
    assert_eq!(
        verify_policy(&token, &wrong, now).unwrap_err(),
        PolicyFailure::Signature
    );
    assert_eq!(
        verify_policy(&token, &keys, now + 24 * 3600).unwrap_err(),
        PolicyFailure::Expired
    );
}

#[test]
fn a_policy_is_re_signed_at_most_every_ten_minutes_per_property_and_version() {
    let (signer, _) = signer();
    let now = 1_793_000_000;
    let first = signer.token(7, &policy(), at(now));
    assert_eq!(signer.token(7, &policy(), at(now + 599)), first);
    let later = signer.token(7, &policy(), at(now + 600));
    assert_ne!(later, first);
    // Another property and another version have their own entries.
    let other_property = signer.token(8, &policy(), at(now + 700));
    assert_ne!(other_property, later);
    assert_eq!(signer.token(8, &policy(), at(now + 1_200)), other_property);
    let mut v4 = policy();
    v4.version = 4;
    let signed = signer.token(7, &v4, at(now + 601));
    assert_ne!(signed, later);
    assert_eq!(signer.token(7, &v4, at(now + 700)), signed);
}

#[test]
fn keygen_makes_a_seed_the_signer_accepts_and_a_matching_public_key() {
    let (seed, public) = generate_keypair();
    assert_eq!(STANDARD.decode(&seed).unwrap().len(), 32);
    assert_eq!(URL_SAFE_NO_PAD.decode(&public).unwrap().len(), 32);
    let (other, _) = generate_keypair();
    assert_ne!(seed, other);
    assert!(PolicySigner::from_seed("not base64!", "k").is_err());
    assert!(PolicySigner::from_seed(&STANDARD.encode([1_u8; 7]), "k").is_err());
}
