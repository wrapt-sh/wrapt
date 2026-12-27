//! The password policy (ADR-0120 D5): 12 to 256 characters, no composition rules, no forced
//! rotation; refused when on the bundled list of the 10,000 most common passwords or when it contains
//! the email's local part (when that is at least four characters). No third-party breach lookup.
//!
//! The list is the SecLists `10k-most-common.txt` (MIT licence, Daniel Miessler and Jason Haddix).

use std::collections::HashSet;
use std::sync::LazyLock;

/// The shortest accepted password, in characters.
pub const MIN_LEN: usize = 12;
/// The longest accepted password, in characters.
pub const MAX_LEN: usize = 256;
/// The shortest email local part the "contains the email" rule applies to.
const LOCAL_PART_MIN: usize = 4;

static COMMON: LazyLock<HashSet<String>> = LazyLock::new(|| {
    include_str!("common_passwords.txt")
        .lines()
        .map(|l| l.trim().to_lowercase())
        .filter(|l| !l.is_empty())
        .collect()
});

/// Why a password is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PolicyViolation {
    /// Fewer characters than the minimum.
    #[error("the password is too short")]
    TooShort,
    /// More than 256 characters.
    #[error("the password is too long")]
    TooLong,
    /// On the list of common passwords.
    #[error("the password is too common")]
    Common,
    /// Contains the part of the email before the `@`.
    #[error("the password contains the email address")]
    ContainsEmail,
}

impl PolicyViolation {
    /// A stable code for responses and audit rows.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::TooShort => "password_too_short",
            Self::TooLong => "password_too_long",
            Self::Common => "password_too_common",
            Self::ContainsEmail => "password_contains_email",
        }
    }
}

/// How many entries the bundled list has.
#[must_use]
pub fn common_password_count() -> usize {
    COMMON.len()
}

/// Checks `password` for the person with `email` against the policy (minimum [`MIN_LEN`]).
///
/// # Errors
/// The first [`PolicyViolation`], in the order: length, list, email.
pub fn check(password: &str, email: &str) -> Result<(), PolicyViolation> {
    check_min(password, email, MIN_LEN)
}

/// [`check`] with a configured minimum. A `min` below [`MIN_LEN`] is raised to it.
///
/// # Errors
/// As for [`check`].
pub fn check_min(password: &str, email: &str, min: usize) -> Result<(), PolicyViolation> {
    // Count in characters, stopping early: a hostile body is not walked to its end.
    let count = password.chars().take(MAX_LEN + 1).count();
    if count < min.max(MIN_LEN) {
        return Err(PolicyViolation::TooShort);
    }
    if count > MAX_LEN {
        return Err(PolicyViolation::TooLong);
    }
    let lower = password.to_lowercase();
    if COMMON.contains(&lower) {
        return Err(PolicyViolation::Common);
    }
    let local = email
        .trim()
        .split_once('@')
        .map_or(email.trim(), |(local, _)| local)
        .to_lowercase();
    if local.chars().count() >= LOCAL_PART_MIN && lower.contains(&local) {
        return Err(PolicyViolation::ContainsEmail);
    }
    Ok(())
}
