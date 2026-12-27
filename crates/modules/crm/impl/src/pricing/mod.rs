//! Pure pricing (ADR-0111): a deal's value from a Stripe price snapshot and a quantity, the
//! weighted value and the default stage ladder. No I/O and no floating point.
//!
//! Money is whole minor units. Decimal strings from Stripe (`unit_amount_decimal`, tier amounts)
//! are parsed into `i128` fixed point with 12 fractional digits; the billed total is rounded half
//! up to a minor unit, normalised to a monthly amount (as Revenue's `cents_to_monthly_mrr`) and
//! rounded half up again.
//!
//! The consumers arrive in later CP1 tasks; until then only the tests call them.
#![allow(dead_code, unused_imports)]

mod decimal;
mod evaluate;
mod snapshot;
#[cfg(test)]
mod tests;

pub use decimal::parse_decimal;
pub use evaluate::{EvalError, Evaluation, evaluate, ladder, weighted};
pub use snapshot::{PriceSnapshot, SnapshotTier, SnapshotTransform};
