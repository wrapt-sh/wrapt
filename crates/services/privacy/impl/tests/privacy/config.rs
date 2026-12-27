//! `[privacy]` settings: the pepper (plan D10).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;
use wrapt_privacy::PrivacyConfig;
use wrapt_privacy::config::{DEV_PEPPER, MIN_PEPPER_BYTES};

/// 32 bytes, base64.
const PEPPER: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
/// 31 bytes, base64.
const SHORT: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHg==";

fn config(value: serde_json::Value) -> PrivacyConfig {
    serde_json::from_value(value).unwrap()
}

#[test]
fn an_absent_section_has_no_pepper() {
    let c = config(json!({}));
    assert!(c.pepper.is_none());
}

#[test]
fn unknown_keys_are_refused() {
    assert!(
        serde_json::from_value::<PrivacyConfig>(json!({"pepper": PEPPER, "peper": "x"})).is_err()
    );
}

#[test]
fn production_without_a_pepper_is_refused() {
    let c = config(json!({}));
    for env in ["production", "staging", ""] {
        let problems = c.check(env);
        assert_eq!(problems.len(), 1, "{env}: {problems:?}");
        assert!(problems[0].starts_with("privacy.pepper"), "{problems:?}");
        assert!(c.pepper_bytes(env).is_err());
    }
}

#[test]
fn development_and_test_fall_back_to_the_documented_pepper() {
    let c = config(json!({}));
    for env in ["development", "test"] {
        assert!(c.check(env).is_empty());
        assert_eq!(c.pepper_bytes(env).unwrap(), DEV_PEPPER);
    }
    assert!(DEV_PEPPER.len() >= MIN_PEPPER_BYTES);
}

#[test]
fn a_configured_pepper_is_decoded_and_wins_over_the_fallback() {
    let c = config(json!({"pepper": PEPPER}));
    for env in ["development", "production"] {
        assert!(c.check(env).is_empty(), "{env}");
        let bytes = c.pepper_bytes(env).unwrap();
        assert_eq!(bytes.len(), 32);
        assert_eq!(bytes[1], 1);
    }
}

#[test]
fn a_short_or_malformed_pepper_is_refused_everywhere() {
    for value in [SHORT, "not base64!!", ""] {
        let c = config(json!({"pepper": value}));
        for env in ["development", "test", "production"] {
            let problems = c.check(env);
            assert_eq!(problems.len(), 1, "{value:?} {env}: {problems:?}");
            assert!(problems[0].contains("at least 32 bytes"), "{problems:?}");
            assert!(c.pepper_bytes(env).is_err());
        }
    }
}

#[test]
fn the_pepper_never_shows_in_debug() {
    let c = config(json!({"pepper": PEPPER}));
    assert!(!format!("{c:?}").contains(PEPPER));
}
