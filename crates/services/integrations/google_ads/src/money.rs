//! `cost_micros` to minor units, exactly. Google reports money in micros of the account currency
//! (1 unit = 1_000_000 micros) as an int64, which JSON carries as a string. Integer arithmetic
//! only; no floating point anywhere.

use serde_json::Value;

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

/// `micros` to minor units of `currency`: `micros / 10^(6 - decimals)`, the remainder rounded
/// half up (half away from zero for a credit). `None` on overflow.
#[must_use]
pub fn micros_to_minor(micros: i64, currency: &str) -> Option<i64> {
    let drop = 6_u32.checked_sub(exponent(currency))?;
    let divisor = 10_i64.checked_pow(drop)?;
    let quotient = micros / divisor;
    let remainder = micros % divisor;
    if remainder.checked_mul(2)?.checked_abs()? >= divisor {
        quotient.checked_add(micros.signum())
    } else {
        Some(quotient)
    }
}

/// A `cost_micros` JSON value (an integer string, or an integer number) to minor units. Anything
/// else (a fraction, exponent, sign prefix, spaces, overflow, a non-number) is `None`.
#[must_use]
pub fn cost_micros_to_minor(value: &Value, currency: &str) -> Option<i64> {
    let micros = match value {
        Value::String(s) => {
            let digits = s.strip_prefix('-').unwrap_or(s);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            s.parse::<i64>().ok()?
        }
        Value::Number(n) => n.as_i64()?,
        _ => return None,
    };
    micros_to_minor(micros, currency)
}
