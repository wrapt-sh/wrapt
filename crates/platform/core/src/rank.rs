//! Fractional ordering, ported from `fractional-indexing` 4.0.0 (CC0).
//!
//! Only the default alphabets are supported: `0-9A-Za-z` digits and `A-Za-z`
//! integer heads. Keys compare byte-wise, like Postgres `COLLATE "C"`.

const DIGITS: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const HEADS: &[u8; 52] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const SMALLEST: &str = "A00000000000000000000000000";

/// Why an ordering key could not be generated.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RankError {
    /// A bound is not a key in the default alphabet, or has a trailing fractional zero.
    #[error("invalid order key: {0}")]
    InvalidKey(String),
    /// Both bounds name the same key; there is no open interval.
    #[error("equal order keys")]
    EqualKeys,
    /// The integer part cannot be incremented or decremented further.
    #[error("exhausted order key integer range")]
    ExhaustedIntegerRange,
}

fn integer_len(head: u8) -> Option<usize> {
    match head {
        b'A'..=b'Z' => Some(usize::from(b'Z' - head) + 2),
        b'a'..=b'z' => Some(usize::from(head - b'a') + 2),
        _ => None,
    }
}

/// Whether `key` is a valid default-alphabet ordering key.
///
/// The reserved smallest integer, incomplete integer parts, non-alphabet bytes
/// and fractional parts ending in `0` are invalid. Integer parts may end in `0`.
#[must_use]
pub fn is_valid(key: &str) -> bool {
    let Some(len) = key.as_bytes().first().and_then(|&head| integer_len(head)) else {
        return false;
    };
    key.len() >= len
        && key != SMALLEST
        && key.bytes().all(|b| b.is_ascii_alphanumeric())
        && (key.len() == len || !key.ends_with('0'))
}

fn integer_part(key: &str) -> Result<&str, RankError> {
    key.as_bytes()
        .first()
        .and_then(|&head| integer_len(head))
        .and_then(|len| key.get(..len))
        .ok_or_else(|| RankError::InvalidKey(key.to_owned()))
}

// Iterative rather than recursive: HTTP clients can supply very long fractions.
// Inputs are ASCII fractions of validated keys, with a < b when b is present.
fn midpoint(mut a: &[u8], mut b: Option<&[u8]>) -> String {
    let mut result = String::new();
    loop {
        if let Some(upper) = b {
            let common = upper
                .iter()
                .enumerate()
                .take_while(|&(i, digit)| a.get(i).copied().unwrap_or(b'0') == *digit)
                .count();
            if common > 0 {
                result.extend(upper[..common].iter().copied().map(char::from));
                a = a.get(common..).unwrap_or_default();
                b = Some(&upper[common..]);
                continue;
            }
        }
        let digit_a = a
            .first()
            .and_then(|d| DIGITS.iter().position(|x| x == d))
            .unwrap_or(0);
        let digit_b = b
            .and_then(|s| s.first())
            .and_then(|d| DIGITS.iter().position(|x| x == d))
            .unwrap_or(DIGITS.len());
        if digit_b - digit_a > 1 {
            // JavaScript Math.round rounds a positive half up.
            result.push(char::from(DIGITS[(digit_a + digit_b).div_ceil(2)]));
            return result;
        }
        if let Some(upper) = b.filter(|upper| upper.len() > 1) {
            result.push(char::from(upper[0]));
            return result;
        }
        result.push(char::from(DIGITS[digit_a]));
        a = a.get(1..).unwrap_or_default();
        b = None;
    }
}

fn step_integer(integer: &str, increment: bool) -> Option<String> {
    let mut bytes = integer.as_bytes().to_vec();
    for i in (1..bytes.len()).rev() {
        let digit = DIGITS.iter().position(|d| *d == bytes[i])?;
        if increment && digit + 1 < DIGITS.len() {
            bytes[i] = DIGITS[digit + 1];
            return Some(bytes.into_iter().map(char::from).collect());
        }
        if !increment && digit > 0 {
            bytes[i] = DIGITS[digit - 1];
            return Some(bytes.into_iter().map(char::from).collect());
        }
        bytes[i] = if increment { b'0' } else { b'z' };
    }
    let old_head = *bytes.first()?;
    let head_index = HEADS.iter().position(|&h| h == old_head)?;
    let next = if increment {
        head_index.checked_add(1)?
    } else {
        head_index.checked_sub(1)?
    };
    let head = *HEADS.get(next)?;
    let len = integer_len(head)?;
    bytes[0] = head;
    bytes.resize(len, if increment { b'0' } else { b'z' });
    Some(bytes.into_iter().map(char::from).collect())
}

/// Generates a key strictly between the bounds (`None` means unbounded).
///
/// Like npm 4.0.0, reversed bounds are swapped. Without bounds the key is `a0`.
///
/// # Errors
/// Returns [`RankError`] for invalid or equal keys, or an exhausted integer range.
pub fn between(a: Option<&str>, b: Option<&str>) -> Result<String, RankError> {
    for key in [a, b].into_iter().flatten() {
        if !is_valid(key) {
            return Err(RankError::InvalidKey(key.to_owned()));
        }
    }
    let (a, b) = match (a, b) {
        (Some(left), Some(right)) if left == right => return Err(RankError::EqualKeys),
        (Some(left), Some(right)) if left > right => (Some(right), Some(left)),
        bounds => bounds,
    };
    match (a, b) {
        (None, None) => Ok("a0".to_owned()),
        (None, Some(b)) => {
            let ib = integer_part(b)?;
            if ib == SMALLEST {
                Ok(format!(
                    "{ib}{}",
                    midpoint(b"", Some(&b.as_bytes()[ib.len()..]))
                ))
            } else if ib < b {
                Ok(ib.to_owned())
            } else {
                step_integer(ib, false).ok_or(RankError::ExhaustedIntegerRange)
            }
        }
        (Some(a), None) => {
            let ia = integer_part(a)?;
            Ok(step_integer(ia, true)
                .unwrap_or_else(|| format!("{ia}{}", midpoint(&a.as_bytes()[ia.len()..], None))))
        }
        (Some(a), Some(b)) => {
            let ia = integer_part(a)?;
            let ib = integer_part(b)?;
            let fa = &a.as_bytes()[ia.len()..];
            if ia == ib {
                return Ok(format!(
                    "{ia}{}",
                    midpoint(fa, Some(&b.as_bytes()[ib.len()..]))
                ));
            }
            let next = step_integer(ia, true).ok_or(RankError::ExhaustedIntegerRange)?;
            if next.as_str() < b {
                Ok(next)
            } else {
                Ok(format!("{ia}{}", midpoint(fa, None)))
            }
        }
    }
}

/// Generates a key strictly before `b`.
///
/// # Errors
/// Returns [`RankError`] if `b` is invalid or its integer range is exhausted.
pub fn before(b: &str) -> Result<String, RankError> {
    between(None, Some(b))
}

/// Generates a key strictly after `a`.
///
/// # Errors
/// Returns [`RankError`] if `a` is invalid or its integer range is exhausted.
pub fn after(a: &str) -> Result<String, RankError> {
    between(Some(a), None)
}

/// Generates `n` keys using npm's consecutive-integer or balanced-midpoint algorithm.
///
/// Ordered bounds produce strictly increasing keys inside the open interval.
/// Like npm, `n == 0` returns an empty list without validating the bounds.
///
/// # Errors
/// Returns the same errors as [`between`].
pub fn n_between(a: Option<&str>, b: Option<&str>, n: usize) -> Result<Vec<String>, RankError> {
    match n {
        0 => Ok(Vec::new()),
        1 => Ok(vec![between(a, b)?]),
        _ if b.is_none() => {
            let mut keys = vec![between(a, b)?];
            for _ in 1..n {
                keys.push(after(&keys[keys.len() - 1])?);
            }
            Ok(keys)
        }
        _ if a.is_none() => {
            let mut keys = vec![between(a, b)?];
            for _ in 1..n {
                keys.push(before(&keys[keys.len() - 1])?);
            }
            keys.reverse();
            Ok(keys)
        }
        _ => {
            let middle = between(a, b)?;
            let half = n / 2;
            let mut keys = n_between(a, Some(&middle), half)?;
            let upper = n_between(Some(&middle), b, n - half - 1)?;
            keys.push(middle);
            keys.extend(upper);
            Ok(keys)
        }
    }
}
