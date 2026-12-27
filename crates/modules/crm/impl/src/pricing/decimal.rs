//! Exact fixed-point decimals: `i128` scaled by 10^12.

use super::evaluate::EvalError;

/// Fractional digits kept (Stripe allows up to 12 in `unit_amount_decimal`).
pub(super) const SCALE_DIGITS: u32 = 12;
/// 10^12.
pub(super) const SCALE: i128 = 1_000_000_000_000;

/// Parses a non-negative decimal string (`"6000"`, `"0.5"`) into fixed point.
///
/// # Errors
/// `Invalid` for anything else, for more than 12 significant fractional digits, `Overflow` for a
/// value that does not fit.
pub fn parse_decimal(s: &str) -> Result<i128, EvalError> {
    let bad = || EvalError::Invalid(format!("not a decimal amount: {s:?}"));
    let (int_part, frac_part) = match s.split_once('.') {
        Some((i, f)) => (i, f),
        None => (s, ""),
    };
    if int_part.is_empty() && frac_part.is_empty() {
        return Err(bad());
    }
    if !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(bad());
    }
    let frac_trim = frac_part.trim_end_matches('0');
    if frac_trim.len() > SCALE_DIGITS as usize {
        return Err(bad());
    }
    let int: i128 = if int_part.is_empty() {
        0
    } else {
        int_part.parse().map_err(|_| EvalError::Overflow)?
    };
    let mut frac: i128 = 0;
    for b in frac_trim.bytes() {
        frac = frac * 10 + i128::from(b - b'0');
    }
    for _ in frac_trim.len()..SCALE_DIGITS as usize {
        frac *= 10;
    }
    int.checked_mul(SCALE)
        .and_then(|v| v.checked_add(frac))
        .ok_or(EvalError::Overflow)
}

/// Rounds a fixed-point value half up to a whole number.
pub(super) fn round_half_up(v: i128) -> i128 {
    (v + SCALE / 2).div_euclid(SCALE)
}
