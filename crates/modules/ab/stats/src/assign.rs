//! Deterministic assignment of a unit to an experiment arm (ADR-0071 §2).
//!
//! This is ADR-0071's re-implementation of GrowthBook's hashing, used for SDK conformance and for
//! the Wrapt's own recomputation of an assignment (for example to verify an exposure). It
//! matches GrowthBook's JavaScript core (`util.ts`: `hashFnv32a`, `hash`, `getBucketRanges`,
//! `chooseVariation`, `inNamespace`) bit for bit.
//!
//! FNV-1a here runs over UTF-16 code units, like the JS core. GrowthBook's Go core hashes UTF-8
//! bytes, so the two differ for non-ASCII input. The SDKs therefore treat unit ids that are not
//! printable ASCII as missing (plan DT9, D2), and the two cores agree on everything they accept.
//!
//! Pure: no IO, no clock, no randomness.

/// The hash version new experiments use (GrowthBook's unbiased algorithm).
pub const HASH_VERSION: u8 = 2;

const FNV_OFFSET: u32 = 0x811c_9dc5;
const FNV_PRIME: u32 = 0x0100_0193;

/// 32-bit FNV-1a over the UTF-16 code units of `s`.
#[must_use]
pub fn fnv32a(s: &str) -> u32 {
    let mut h = FNV_OFFSET;
    for unit in s.encode_utf16() {
        h ^= u32::from(unit);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

/// Bucket position of `value` for `seed`, in `[0, 1)`. Version 2 hashes twice
/// (`fnv32a(fnv32a(seed + value) as decimal) % 10000 / 10000`); version 1 is the original biased
/// `fnv32a(value + seed) % 1000 / 1000`. Any other version is `None`.
#[must_use]
pub fn hash(seed: &str, value: &str, version: u8) -> Option<f64> {
    match version {
        2 => {
            let first = fnv32a(&format!("{seed}{value}"));
            Some(f64::from(fnv32a(&first.to_string()) % 10_000) / 10_000.0)
        }
        1 => Some(f64::from(fnv32a(&format!("{value}{seed}")) % 1000) / 1000.0),
        _ => None,
    }
}

/// `start <= n < end`.
#[must_use]
pub fn in_range(n: f64, range: (f64, f64)) -> bool {
    n >= range.0 && n < range.1
}

/// `n` equal weights of `1 / n`; empty when `n` is 0.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn equal_weights(n: usize) -> Vec<f64> {
    if n == 0 {
        return Vec::new();
    }
    vec![1.0 / n as f64; n]
}

/// Bucket ranges per variation (GrowthBook's `getBucketRanges`). Coverage is clamped to `[0, 1]`
/// (NaN counts as 0).
/// Weights fall back to equal weights when missing, of the wrong length, or when they do not sum
/// to within `[0.99, 1.01]`. Variation `i` owns `[cumulative, cumulative + coverage * weight)`.
#[must_use]
pub fn bucket_ranges(
    num_variations: usize,
    coverage: f64,
    weights: Option<&[f64]>,
) -> Vec<(f64, f64)> {
    // A NaN coverage enrols no one, as in the JS reference (its ranges end at NaN and match nothing).
    let coverage = if coverage.is_nan() {
        0.0
    } else {
        coverage.clamp(0.0, 1.0)
    };
    let equal = equal_weights(num_variations);
    let weights = match weights {
        Some(w) if w.len() == num_variations => {
            let total: f64 = w.iter().sum();
            if (0.99..=1.01).contains(&total) {
                w
            } else {
                &equal
            }
        }
        _ => &equal,
    };
    let mut cumulative = 0.0;
    weights
        .iter()
        .map(|w| {
            let start = cumulative;
            cumulative += w;
            (start, start + coverage * w)
        })
        .collect()
}

/// Index of the first range containing `n`.
#[must_use]
pub fn choose_variation(n: f64, ranges: &[(f64, f64)]) -> Option<usize> {
    ranges.iter().position(|r| in_range(n, *r))
}

/// A slice `[start, end)` of a namespace (layer): experiments in the same namespace id with
/// disjoint slices never enroll the same unit.
#[derive(Debug, Clone, PartialEq)]
pub struct Namespace {
    pub id: String,
    pub start: f64,
    pub end: f64,
}

/// Whether `unit_id` falls into the namespace slice: `hash("__" + id, unit_id, 1)` in
/// `[start, end)`.
#[must_use]
pub fn in_namespace(unit_id: &str, ns: &Namespace) -> bool {
    hash(&format!("__{}", ns.id), unit_id, 1).is_some_and(|n| n >= ns.start && n < ns.end)
}

/// Everything about an experiment that decides an assignment. The number of variations is
/// `weights.len()`.
#[derive(Debug, Clone, PartialEq)]
pub struct ExperimentShape {
    pub seed: String,
    pub hash_version: u8,
    pub weights: Vec<f64>,
    pub coverage: f64,
    pub namespace: Option<Namespace>,
}

/// The variation index `unit_id` gets, or `None` when it is not enrolled: empty unit id, outside
/// the namespace slice, unknown hash version, or outside the coverage.
#[must_use]
pub fn assign(shape: &ExperimentShape, unit_id: &str) -> Option<usize> {
    if unit_id.is_empty() {
        return None;
    }
    if let Some(ns) = &shape.namespace
        && !in_namespace(unit_id, ns)
    {
        return None;
    }
    let n = hash(&shape.seed, unit_id, shape.hash_version)?;
    let ranges = bucket_ranges(shape.weights.len(), shape.coverage, Some(&shape.weights));
    choose_variation(n, &ranges)
}
