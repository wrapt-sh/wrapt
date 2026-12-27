//! Exact decimal spend to minor units. No floating point anywhere: LinkedIn sends `costInLocalCurrency` as a decimal
//! string (`"19.91833"`), and money is read digit by digit.

/// The number of minor-unit digits of `currency` (ISO 4217).
#[must_use]
pub fn exponent(currency: &str) -> u32 {
    match currency.to_ascii_uppercase().as_str() {
        "BIF" | "CLP" | "DJF" | "GNF" | "JPY" | "KMF" | "KRW" | "MGA" | "PYG" | "RWF" | "UGX"
        | "VND" | "VUV" | "XAF" | "XOF" | "XPF" => 0,
        "BHD" | "IQD" | "JOD" | "KWD" | "LYD" | "OMR" | "TND" => 3,
        _ => 2,
    }
}

/// Parses a plain decimal (`12.34`, `-1.5`, `7`) to minor units of `currency`, exactly. Digits
/// beyond the currency's exponent round half up. Anything else (exponent notation, separators,
/// spaces, overflow) is `None`.
#[must_use]
pub fn parse_minor(amount: &str, currency: &str) -> Option<i64> {
    let exp = usize::try_from(exponent(currency)).ok()?;
    let (negative, digits) = match amount.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, amount),
    };
    let (whole, fraction) = match digits.split_once('.') {
        Some((w, f)) => (w, f),
        None => (digits, ""),
    };
    let plain = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if (whole.is_empty() && fraction.is_empty()) || !plain(whole) || !plain(fraction) {
        return None;
    }
    let mut value: i64 = 0;
    let mut push = |digit: u8| -> Option<()> {
        value = value
            .checked_mul(10)?
            .checked_add(i64::from(digit - b'0'))?;
        Some(())
    };
    for d in whole.bytes() {
        push(d)?;
    }
    let frac = fraction.as_bytes();
    for i in 0..exp {
        push(frac.get(i).copied().unwrap_or(b'0'))?;
    }
    if frac.get(exp).is_some_and(|d| *d >= b'5') {
        value = value.checked_add(1)?;
    }
    Some(if negative { -value } else { value })
}
