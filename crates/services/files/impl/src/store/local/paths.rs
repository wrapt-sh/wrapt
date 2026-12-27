//! Validation of buckets, keys and prefixes, and the hash a key is stored under (plan D1, D2).
//! A key never becomes a path; the validators are defence in depth.

use sha2::{Digest, Sha256};

use crate::store::StoreError;

const MAX_KEY_BYTES: usize = 1024;

fn invalid(what: &str) -> StoreError {
    StoreError::Other(format!("invalid {what}"))
}

/// A bucket is `[a-z0-9][a-z0-9-]{0,62}`.
///
/// # Errors
/// `StoreError::Other("invalid bucket")`.
pub(crate) fn validate_bucket(bucket: &str) -> Result<(), StoreError> {
    let bytes = bucket.as_bytes();
    let ok = (1..=63).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-');
    if ok { Ok(()) } else { Err(invalid("bucket")) }
}

fn bad_chars(s: &str) -> bool {
    s.bytes().any(|b| b == 0 || b == b'\\')
}

/// A key: non-empty, at most 1024 bytes, no NUL or backslash, no leading or trailing `/`, and
/// no empty, `.` or `..` segment.
///
/// # Errors
/// `StoreError::Other("invalid key")`.
pub(crate) fn validate_key(key: &str) -> Result<(), StoreError> {
    if key.is_empty()
        || key.len() > MAX_KEY_BYTES
        || bad_chars(key)
        || key
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == "..")
    {
        return Err(invalid("key"));
    }
    Ok(())
}

/// A prefix for `list_keys` and `delete_key_or_prefix`: empty is allowed, a trailing `/` and a
/// partial last segment are allowed; NUL, backslash and `.` or `..` segments are not.
///
/// # Errors
/// `StoreError::Other("invalid prefix")`.
pub(crate) fn validate_prefix(prefix: &str) -> Result<(), StoreError> {
    if prefix.len() > MAX_KEY_BYTES
        || bad_chars(prefix)
        || prefix.starts_with('/')
        || prefix.contains("//")
        || prefix.split('/').any(|s| s == "." || s == "..")
    {
        return Err(invalid("prefix"));
    }
    Ok(())
}

/// The lowercase hex SHA-256 of the key: the file stem of its record and bytes.
pub(crate) fn object_hash(key: &str) -> String {
    hex(&Sha256::digest(key.as_bytes()))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_keys_pass() {
        for k in [
            "a",
            "a/b",
            "a.json/b",
            "incoming/0198-x/file name.png",
            "ключ/файл",
            "A",
            "..a",
            "a..b/c",
            ".hidden",
            "a/.b",
        ] {
            validate_key(k).unwrap_or_else(|_| panic!("{k}"));
        }
        validate_key(&"k".repeat(1024)).unwrap();
    }

    #[test]
    fn hostile_keys_are_refused() {
        let long = "k".repeat(1025);
        for k in [
            "",
            ".",
            "..",
            "../x",
            "x/..",
            "x/../y",
            "x/./y",
            "/abs",
            "x/",
            "x//y",
            "a\\b",
            "a\0b",
            long.as_str(),
        ] {
            assert!(validate_key(k).is_err(), "{k:?}");
        }
    }

    #[test]
    fn prefixes() {
        for p in ["", "a", "a/", "a/b", "a/par", "incoming/"] {
            validate_prefix(p).unwrap_or_else(|_| panic!("{p}"));
        }
        for p in ["..", "a/../b", "./a", "/a", "a\\b", "a\0", "a//b", "../"] {
            assert!(validate_prefix(p).is_err(), "{p:?}");
        }
    }

    #[test]
    fn buckets() {
        for b in ["a", "harness-dev-files", "0abc", &"a".repeat(63)] {
            validate_bucket(b).unwrap_or_else(|_| panic!("{b}"));
        }
        for b in [
            "",
            "-a",
            "A",
            "a/b",
            "a_b",
            "a.b",
            "..",
            "a\0",
            &"a".repeat(64),
        ] {
            assert!(validate_bucket(b).is_err(), "{b:?}");
        }
    }

    #[test]
    fn hash_is_hex_sha256_and_case_sensitive() {
        assert_eq!(
            object_hash("a"),
            "ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb"
        );
        assert_ne!(object_hash("a"), object_hash("A"));
        assert_ne!(object_hash("a"), object_hash("a/b"));
        assert_eq!(object_hash("x").len(), 64);
    }
}
