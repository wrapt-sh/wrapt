//! The A/B statistics engine of ADR-0072.
//!
//! Inference over per-arm **sufficient statistics** (`n`, sums, sums of squares and cross
//! products), the form the A/B module's ClickHouse snapshot query produces: Welch t intervals,
//! CUPED, the delta method for ratio metrics, sequential confidence sequences, sample ratio
//! mismatch (SRM) tests, multiple-comparison corrections, guardrail verdicts and power planning.
//!
//! The crate is pure: no IO, no clock, no tokio, no sqlx, no database. `xtask arch-check`
//! enforces that for module libraries. Capping of outliers and the ClickHouse queries live in the
//! A/B module's impl crate, not here.
//!
//! Every output is checked against an independent oracle (GrowthBook's `gbstats` at a pinned
//! commit, `ssrm-test`, closed forms evaluated with SciPy) through committed golden vectors, plus
//! property tests and simulations (plan `2026-10-26-dt8-ab-stats`).
//!
//! [`assign`] is ADR-0071's deterministic assignment (GrowthBook's hashing, bucket ranges and
//! namespaces) for SDK conformance and the Wrapt's own recomputation (plan DT9, D2).

pub mod assign;
mod compare;
mod dist;
mod guardrail;
mod moments;
mod multiple;
mod power;
mod sequential;
mod srm;
mod types;

pub use compare::compare;
pub use guardrail::{guardrail_status, verdict};
pub use multiple::{benjamini_hochberg, holm};
pub use power::plan;
pub use sequential::confidence_sequence;
pub use srm::{SRM_DIRICHLET_CONCENTRATION, srm_chi2, srm_sequential};
pub use types::*;

/// Version of the engine, stored with every snapshot so a result can be traced to the code that
/// computed it (ADR-0072, "Snapshots").
pub const ENGINE_VERSION: &str = concat!("wrapt-ab-stats/", env!("CARGO_PKG_VERSION"));
