//! The evaluator, the weighted value and the ladder.

use super::decimal::{parse_decimal, round_half_up};
use super::snapshot::{PriceSnapshot, SnapshotTier};

/// Why a price cannot be evaluated.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EvalError {
    /// The snapshot or the quantity is malformed.
    #[error("{0}")]
    Invalid(String),
    /// An amount does not fit.
    #[error("the amount overflows")]
    Overflow,
    /// The snapshot is not priced in the project currency.
    #[error("the price has no amount in the project currency")]
    NoPriceInCurrency,
}

/// The result of evaluating a price at a quantity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evaluation {
    /// The billed total per interval (or once), rounded half up to a minor unit.
    pub billed_cents: i64,
    /// Monthly recurring amount; none for a one-time price.
    pub mrr_cents: Option<i64>,
    /// The amount of a one-time price; none for a recurring one.
    pub one_time_cents: Option<i64>,
}

fn invalid(m: &str) -> EvalError {
    EvalError::Invalid(m.to_string())
}

fn amount(s: Option<&String>) -> Result<i128, EvalError> {
    s.map_or(Ok(0), |s| parse_decimal(s))
}

fn mul(a: i128, b: i128) -> Result<i128, EvalError> {
    a.checked_mul(b).ok_or(EvalError::Overflow)
}

fn add(a: i128, b: i128) -> Result<i128, EvalError> {
    a.checked_add(b).ok_or(EvalError::Overflow)
}

fn tier_unit(t: &SnapshotTier, units: i128) -> Result<i128, EvalError> {
    mul(units, amount(t.unit_amount_decimal.as_ref())?)
}

fn check_tiers(tiers: &[SnapshotTier]) -> Result<(), EvalError> {
    if tiers.is_empty() {
        return Err(invalid("a tiered price has no tiers"));
    }
    let mut prev = 0_i64;
    for (i, t) in tiers.iter().enumerate() {
        match t.up_to {
            Some(u) if i + 1 < tiers.len() => {
                if u <= prev {
                    return Err(invalid("tier bounds must increase"));
                }
                prev = u;
            }
            Some(_) => {}
            None if i + 1 < tiers.len() => return Err(invalid("only the last tier is unbounded")),
            None => {}
        }
    }
    Ok(())
}

/// The billed total, fixed point, for quantity `q` (already transformed).
fn billed_fixed(p: &PriceSnapshot, q: i64) -> Result<i128, EvalError> {
    match p.billing_scheme.as_str() {
        "per_unit" => mul(i128::from(q), amount(p.unit_amount_decimal.as_ref())?),
        "tiered" => {
            check_tiers(&p.tiers)?;
            let first_flat = amount(p.tiers[0].flat_amount_decimal.as_ref())?;
            let q128 = i128::from(q);
            match p.tiers_mode.as_deref() {
                Some("volume") => {
                    if q == 0 {
                        return Ok(first_flat);
                    }
                    let t = p
                        .tiers
                        .iter()
                        .find(|t| t.up_to.is_none_or(|u| u >= q))
                        .ok_or_else(|| invalid("the quantity exceeds the last tier"))?;
                    add(tier_unit(t, q128)?, amount(t.flat_amount_decimal.as_ref())?)
                }
                Some("graduated") => {
                    if q == 0 {
                        return Ok(first_flat);
                    }
                    let mut total = 0_i128;
                    let mut prev = 0_i64;
                    for t in &p.tiers {
                        if q <= prev {
                            break;
                        }
                        let top = t.up_to.map_or(q, |u| u.min(q));
                        total = add(total, tier_unit(t, i128::from(top - prev))?)?;
                        total = add(total, amount(t.flat_amount_decimal.as_ref())?)?;
                        match t.up_to {
                            Some(u) => prev = u,
                            None => {
                                prev = q;
                            }
                        }
                    }
                    if prev < q {
                        return Err(invalid("the quantity exceeds the last tier"));
                    }
                    Ok(total)
                }
                _ => Err(invalid(
                    "a tiered price needs tiers_mode graduated or volume",
                )),
            }
        }
        _ => Err(invalid("unknown billing scheme")),
    }
}

/// Normalises a billed total to a monthly amount, rounded half up
/// (`cents_to_monthly_mrr`: month `/n`, year `/(12 n)`, week `*52/12/n`, day `*365/12/n`).
fn monthly(billed: i64, interval: &str, count: i64) -> Result<i64, EvalError> {
    if count < 1 {
        return Err(invalid("interval_count must be at least 1"));
    }
    let (mul_by, div_by): (i128, i128) = match interval {
        "month" => (1, i128::from(count)),
        "year" => (1, i128::from(count) * 12),
        "week" => (52, i128::from(count) * 12),
        "day" => (365, i128::from(count) * 12),
        _ => return Err(invalid("unknown interval")),
    };
    let num = mul(i128::from(billed), mul_by)?;
    let v = add(mul(num, 2)?, div_by)?.div_euclid(div_by * 2);
    i64::try_from(v).map_err(|_| EvalError::Overflow)
}

/// Evaluates `p` at quantity `quantity` in `project_currency`.
///
/// # Errors
/// `NoPriceInCurrency` when the snapshot is in another currency, `Invalid` for a negative
/// quantity or a malformed snapshot, `Overflow` when an amount does not fit.
pub fn evaluate(
    p: &PriceSnapshot,
    quantity: i64,
    project_currency: &str,
) -> Result<Evaluation, EvalError> {
    if !p.currency.eq_ignore_ascii_case(project_currency) {
        return Err(EvalError::NoPriceInCurrency);
    }
    if quantity < 0 {
        return Err(invalid("the quantity cannot be negative"));
    }
    let q = match &p.transform_quantity {
        None => quantity,
        Some(t) => {
            if t.divide_by < 1 {
                return Err(invalid("divide_by must be at least 1"));
            }
            match t.round.as_str() {
                "up" => quantity / t.divide_by + i64::from(quantity % t.divide_by != 0),
                "down" => quantity / t.divide_by,
                _ => return Err(invalid("transform_quantity.round must be up or down")),
            }
        }
    };
    let billed = round_half_up(billed_fixed(p, q)?);
    let billed_cents = i64::try_from(billed).map_err(|_| EvalError::Overflow)?;
    match p.price_type.as_str() {
        "one_time" => Ok(Evaluation {
            billed_cents,
            mrr_cents: None,
            one_time_cents: Some(billed_cents),
        }),
        "recurring" => {
            let interval = p
                .interval
                .as_deref()
                .ok_or_else(|| invalid("no interval"))?;
            let mrr = monthly(billed_cents, interval, p.interval_count.unwrap_or(1))?;
            Ok(Evaluation {
                billed_cents,
                mrr_cents: Some(mrr),
                one_time_cents: None,
            })
        }
        _ => Err(invalid("unknown price type")),
    }
}

/// The weighted value of a deal: `value x pct / 100`, rounded half up; none unless the deal is
/// open (a won deal counts in full and a lost one not at all, elsewhere).
#[must_use]
pub fn weighted(value_cents: i64, win_probability_pct: i32, open: bool) -> Option<i64> {
    if !open {
        return None;
    }
    let v = i128::from(value_cents) * i128::from(win_probability_pct);
    i64::try_from((v * 2 + 100).div_euclid(200)).ok()
}

/// The default win-probability ladder over `open_stages` open stages: `round5(10 + 70 i / (n - 1))`
/// from 10 to 80, and 50 for a single open stage.
#[must_use]
pub fn ladder(open_stages: usize) -> Vec<i32> {
    match open_stages {
        0 => vec![],
        1 => vec![50],
        n => {
            let d = i64::try_from(n - 1).unwrap_or(i64::MAX);
            (0..n as i64)
                .map(|i| {
                    // (10 d + 70 i) / d, rounded to the nearest 5, half up.
                    let num = 10 * d + 70 * i;
                    let steps = (2 * num + 5 * d).div_euclid(10 * d);
                    i32::try_from(steps * 5).unwrap_or(80)
                })
                .collect()
        }
    }
}
