//! Helpers shared by the golden-vector tests: fixture loading, the oracle's "inf"/"nan"
//! encoding, tolerance comparison and mismatch collection.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Moments: sums, means, variances, estimates, standard errors, θ, dof.
pub const MOMENT: Tol = Tol {
    rtol: 1e-9,
    atol: 1e-12,
};
/// Anything that goes through a distribution function: intervals, p-values, chance to win.
pub const DIST: Tol = Tol {
    rtol: 1e-6,
    atol: 1e-10,
};

#[derive(Clone, Copy)]
pub struct Tol {
    pub rtol: f64,
    pub atol: f64,
}

/// Directory of the committed fixtures, or `AB_STATS_GOLDEN_DIR` when set.
pub fn golden_dir() -> PathBuf {
    match std::env::var("AB_STATS_GOLDEN_DIR") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden")),
    }
}

/// The parsed fixture file `name`.
pub fn load(name: &str) -> Value {
    let path = golden_dir().join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("cannot parse {}: {e}", path.display()))
}

/// Decode a number that may be the string "inf", "-inf" or "nan".
pub fn num(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap(),
        Value::String(s) => match s.as_str() {
            "inf" => f64::INFINITY,
            "-inf" => f64::NEG_INFINITY,
            "nan" => f64::NAN,
            other => panic!("not a number: {other}"),
        },
        other => panic!("not a number: {other}"),
    }
}

/// `ours` equals `oracle` within `atol + rtol * |oracle|`; equal infinities and two NaNs match.
pub fn close(ours: f64, oracle: f64, tol: Tol) -> bool {
    if ours.is_nan() || oracle.is_nan() {
        return ours.is_nan() && oracle.is_nan();
    }
    if ours.is_infinite() || oracle.is_infinite() {
        return ours == oracle;
    }
    (ours - oracle).abs() <= tol.atol + tol.rtol * oracle.abs()
}

/// Collects every mismatch of a test and the largest relative error per tolerance family, so a
/// failure shows everything at once. Set `AB_STATS_GOLDEN_REPORT=1` to fail on purpose with the
/// largest observed errors in the message (workspace lints deny print macros).
#[derive(Default)]
pub struct Recorder {
    pub mismatches: Vec<String>,
    pub max_rel: BTreeMap<&'static str, (f64, String)>,
    pub checks: usize,
}

impl Recorder {
    pub fn check(
        &mut self,
        family: &'static str,
        tol: Tol,
        case: &str,
        field: &str,
        ours: f64,
        oracle: f64,
    ) {
        self.checks += 1;
        if ours.is_finite() && oracle.is_finite() {
            let rel = (ours - oracle).abs() / oracle.abs().max(1e-12);
            let abs = (ours - oracle).abs();
            // relative error with a 1e-12 floor on the scale, so p-values near 0 do not dominate
            if abs > 0.0 {
                let e = self.max_rel.entry(family).or_insert((0.0, String::new()));
                if rel > e.0 {
                    *e = (rel, format!("{case}.{field}"));
                }
            }
        }
        if !close(ours, oracle, tol) {
            self.mismatches
                .push(format!("{case}: {field}: ours {ours:e}, oracle {oracle:e}"));
        }
    }

    pub fn fail(&mut self, case: &str, msg: &str) {
        self.checks += 1;
        self.mismatches.push(format!("{case}: {msg}"));
    }

    pub fn finish(self, what: &str) {
        let report = std::env::var("AB_STATS_GOLDEN_REPORT").is_ok();
        let summary: Vec<String> = self
            .max_rel
            .iter()
            .map(|(k, (v, w))| format!("{k}: max relative error {v:e} at {w}"))
            .collect();
        assert!(
            !report,
            "{what}: report requested; {} checks; {}",
            self.checks,
            summary.join("; ")
        );
        assert!(
            self.mismatches.is_empty(),
            "{what}: {} of {} checks differ from the oracle\n{}\n({})",
            self.mismatches.len(),
            self.checks,
            self.mismatches.join("\n"),
            summary.join("; ")
        );
    }
}
