//! The password policy (OS6a, ADR-0120 D5): 12 to 256 characters, no composition rules, refused
//! when on the bundled list of the 10,000 most common passwords or when it contains the email's local
//! part. Pure functions; no database.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_identity::password::policy::{
    MAX_LEN, MIN_LEN, PolicyViolation, check, common_password_count,
};

const EMAIL: &str = "maya@wrapt.example";

#[test]
fn the_limits_are_twelve_and_two_hundred_fifty_six() {
    assert_eq!((MIN_LEN, MAX_LEN), (12, 256));
}

#[test]
fn eleven_characters_are_refused_and_twelve_accepted() {
    assert_eq!(check("kv9#mQ2$wL8", EMAIL), Err(PolicyViolation::TooShort));
    assert_eq!(check("kv9#mQ2$wL8x", EMAIL), Ok(()));
    assert_eq!(check("", EMAIL), Err(PolicyViolation::TooShort));
}

#[test]
fn the_longest_accepted_is_256_characters() {
    assert_eq!(check(&"k".repeat(256), EMAIL), Ok(()));
    assert_eq!(
        check(&"k".repeat(257), EMAIL),
        Err(PolicyViolation::TooLong)
    );
}

#[test]
fn characters_are_counted_not_bytes() {
    // Six two-byte characters are 12 bytes but six characters.
    assert_eq!(check(&"é".repeat(6), EMAIL), Err(PolicyViolation::TooShort));
    assert_eq!(check(&"é".repeat(12), EMAIL), Ok(()));
    assert_eq!(check(&"é".repeat(256), EMAIL), Ok(()));
    assert_eq!(
        check(&"é".repeat(257), EMAIL),
        Err(PolicyViolation::TooLong)
    );
    // A four-byte character counts once.
    assert_eq!(
        check(&"😀".repeat(11), EMAIL),
        Err(PolicyViolation::TooShort)
    );
    assert_eq!(check(&"😀".repeat(12), EMAIL), Ok(()));
}

#[test]
fn there_are_no_composition_rules() {
    // Only lowercase letters, only digits, one repeated character: accepted when not on the list.
    assert_eq!(check("aaaaaaaaaaaa", EMAIL), Ok(()));
    assert_eq!(check("739104856271", EMAIL), Ok(()));
    assert_eq!(check("correct horse battery", EMAIL), Ok(()));
}

#[test]
fn the_bundled_list_has_ten_thousand_entries() {
    // SecLists' 10k-most-common.txt has 10,001 lines.
    assert!((10_000..=10_100).contains(&common_password_count()));
}

#[test]
fn a_common_password_is_refused_in_any_case() {
    // Entries of the list that are long enough to pass the length rule.
    assert_eq!(check("unbelievable", EMAIL), Err(PolicyViolation::Common));
    assert_eq!(check("UNBELIEVABLE", EMAIL), Err(PolicyViolation::Common));
    assert_eq!(check("UnBelievable", EMAIL), Err(PolicyViolation::Common));
    // One more character is another password.
    assert_eq!(check("unbelievable1", EMAIL), Ok(()));
}

#[test]
fn a_password_containing_the_email_local_part_is_refused() {
    let email = "jonathan.doe@wrapt.example";
    assert_eq!(
        check("xx-jonathan.doe-xx", email),
        Err(PolicyViolation::ContainsEmail)
    );
    assert_eq!(
        check("XX-Jonathan.DOE-xx", email),
        Err(PolicyViolation::ContainsEmail)
    );
    assert_eq!(check("xx-jonathan-doe-xx", email), Ok(()));
}

#[test]
fn the_local_part_rule_applies_only_from_four_characters() {
    // A three-character local part is too short to forbid.
    assert_eq!(check("my-bob-secret-phrase", "bob@wrapt.example"), Ok(()));
    // Exactly four characters applies.
    assert_eq!(
        check("my-anna-secret-phrase", "anna@wrapt.example"),
        Err(PolicyViolation::ContainsEmail)
    );
}

#[test]
fn the_length_rule_is_reported_before_the_others() {
    assert_eq!(check("maya", EMAIL), Err(PolicyViolation::TooShort));
}
