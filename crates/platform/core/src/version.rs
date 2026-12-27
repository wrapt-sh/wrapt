//! Optimistic-concurrency versions (ADR-0003, ADR-0004).
//!
//! A [`Version`] counts the writes of one row, starting at [`Version::INITIAL`]. `-api` crates take
//! `expected: Option<Version>` on updates; an implementation that finds a different stored version
//! returns a [`VersionConflict`], which maps to the `version_conflict` code (HTTP 412).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// A version value that is not a positive `i64`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VersionError {
    /// The number is below 1.
    #[error("invalid version {0}: versions start at 1")]
    OutOfRange(i64),
    /// The text is not a decimal integer.
    #[error("invalid version: expected a positive integer")]
    Syntax,
}

impl crate::error::HasErrorCode for VersionError {
    fn error_code(&self) -> crate::error::ErrorCode {
        crate::error::ErrorCode::MalformedRequest
    }
}

/// The version of a row: an `i64` that is at least 1.
///
/// Serialises as a bare JSON number; deserialising 0 or a negative number fails. With the `sqlx`
/// feature it maps to `INT8`, and decoding a value below 1 fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct Version(i64);

impl Version {
    /// The version of a freshly inserted row.
    pub const INITIAL: Self = Self(1);

    /// The underlying number (always at least 1).
    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }

    /// The following version, or `None` at `i64::MAX`.
    #[must_use]
    pub const fn next(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(n) => Some(Self(n)),
            None => None,
        }
    }
}

impl TryFrom<i64> for Version {
    type Error = VersionError;

    fn try_from(n: i64) -> Result<Self, Self::Error> {
        if n >= 1 {
            Ok(Self(n))
        } else {
            Err(VersionError::OutOfRange(n))
        }
    }
}

impl From<Version> for i64 {
    fn from(v: Version) -> Self {
        v.0
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl FromStr for Version {
    type Err = VersionError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let n: i64 = s.parse().map_err(|_| VersionError::Syntax)?;
        Self::try_from(n)
    }
}

impl<'de> Deserialize<'de> for Version {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let n = i64::deserialize(d)?;
        Self::try_from(n).map_err(serde::de::Error::custom)
    }
}

/// An update expected one version and found another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("version conflict: expected version {expected}, found version {actual}")]
pub struct VersionConflict {
    /// The version the caller sent.
    pub expected: Version,
    /// The version currently stored.
    pub actual: Version,
}

impl crate::error::HasErrorCode for VersionConflict {
    fn error_code(&self) -> crate::error::ErrorCode {
        crate::error::ErrorCode::VersionConflict
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{ErrorCode, HasErrorCode};

    #[test]
    fn initial_is_one() {
        assert_eq!(Version::INITIAL.get(), 1);
    }

    #[test]
    fn try_from_rejects_zero_and_negatives() {
        assert!(Version::try_from(0).is_err());
        assert!(Version::try_from(-1).is_err());
        assert!(Version::try_from(i64::MIN).is_err());
        assert_eq!(Version::try_from(1).unwrap(), Version::INITIAL);
        assert_eq!(Version::try_from(i64::MAX).unwrap().get(), i64::MAX);
    }

    #[test]
    fn next_increments_and_ends_at_max() {
        assert_eq!(Version::INITIAL.next().unwrap().get(), 2);
        let max = Version::try_from(i64::MAX).unwrap();
        assert_eq!(max.next(), None);
        let below = Version::try_from(i64::MAX - 1).unwrap();
        assert_eq!(below.next(), Some(max));
    }

    #[test]
    fn serde_is_a_bare_number_and_rejects_zero() {
        let v = Version::try_from(7).unwrap();
        assert_eq!(serde_json::to_string(&v).unwrap(), "7");
        assert_eq!(serde_json::from_str::<Version>("7").unwrap(), v);
        assert!(serde_json::from_str::<Version>("0").is_err());
        assert!(serde_json::from_str::<Version>("-3").is_err());
        assert!(serde_json::from_str::<Version>("\"7\"").is_err());
    }

    #[test]
    fn display_and_from_str_round_trip() {
        let v = Version::try_from(42).unwrap();
        assert_eq!(v.to_string(), "42");
        assert_eq!("42".parse::<Version>().unwrap(), v);
        assert!("0".parse::<Version>().is_err());
        assert!("-1".parse::<Version>().is_err());
        assert!("abc".parse::<Version>().is_err());
        assert!("".parse::<Version>().is_err());
    }

    #[test]
    fn conflict_maps_to_412_and_names_both_versions() {
        let c = VersionConflict {
            expected: Version::try_from(3).unwrap(),
            actual: Version::try_from(5).unwrap(),
        };
        assert_eq!(c.error_code(), ErrorCode::VersionConflict);
        assert_eq!(c.error_code().status(), 412);
        let msg = c.to_string();
        assert!(msg.contains('3') && msg.contains('5'), "{msg}");
        let _: &dyn std::error::Error = &c;
    }
}
