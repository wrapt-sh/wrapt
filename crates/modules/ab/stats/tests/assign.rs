//! Tests of `wrapt_ab_stats::assign` (plan DT9, D2): GrowthBook's shared vectors, properties,
//! hash uniformity and the generated assignment vectors the SDKs are checked against.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::float_cmp,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::fmt::Write as _;
use std::path::PathBuf;

use proptest::prelude::*;
use serde_json::Value;
use sha2::{Digest, Sha256};
use statrs::distribution::{ChiSquared, ContinuousCDF};
use wrapt_ab_stats::assign::{
    ExperimentShape, Namespace, assign, bucket_ranges, choose_variation, equal_weights, hash,
    in_namespace,
};

/// Expected values in GrowthBook's vectors are rounded (for example `0.33333333`), so floats are
/// compared with a 1e-6 absolute tolerance.
const TOL: f64 = 1e-6;

fn repo_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../")
        .join(rel)
}

fn growthbook_cases() -> Value {
    let text = std::fs::read_to_string(repo_path(
        "sdks/conformance/vectors/flags/growthbook/cases.json",
    ))
    .unwrap();
    serde_json::from_str(&text).unwrap()
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap()
}

fn pair(v: &Value) -> (f64, f64) {
    let a = v.as_array().unwrap();
    (f(&a[0]), f(&a[1]))
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() <= TOL
}

#[test]
fn growthbook_hash_cases() {
    let cases = growthbook_cases();
    let list = cases["hash"].as_array().unwrap();
    assert!(!list.is_empty());
    for c in list {
        let (seed, value) = (c[0].as_str().unwrap(), c[1].as_str().unwrap());
        let version = c[2].as_u64().unwrap();
        let got = u8::try_from(version)
            .ok()
            .and_then(|v| hash(seed, value, v));
        match c[3].as_f64() {
            Some(want) => {
                let got = got.unwrap_or_else(|| panic!("hash({seed:?}, {value:?}) is None"));
                assert!(
                    near(got, want),
                    "hash({seed:?}, {value:?}, {version}) = {got}, want {want}"
                );
            }
            None => assert!(got.is_none(), "hash version {version} must be None"),
        }
    }
}

#[test]
fn growthbook_bucket_range_cases() {
    let cases = growthbook_cases();
    for c in cases["getBucketRange"].as_array().unwrap() {
        let name = c[0].as_str().unwrap();
        let args = c[1].as_array().unwrap();
        let n = args[0].as_u64().unwrap() as usize;
        let coverage = f(&args[1]);
        let weights: Option<Vec<f64>> = args[2]
            .as_array()
            .map(|a| a.iter().map(f).collect::<Vec<_>>());
        let got = bucket_ranges(n, coverage, weights.as_deref());
        let want: Vec<(f64, f64)> = c[2].as_array().unwrap().iter().map(pair).collect();
        assert_eq!(got.len(), want.len(), "{name}");
        for (g, w) in got.iter().zip(&want) {
            assert!(
                near(g.0, w.0) && near(g.1, w.1),
                "{name}: got {got:?}, want {want:?}"
            );
        }
    }
}

#[test]
fn growthbook_choose_variation_cases() {
    let cases = growthbook_cases();
    for c in cases["chooseVariation"].as_array().unwrap() {
        let name = c[0].as_str().unwrap();
        let ranges: Vec<(f64, f64)> = c[2].as_array().unwrap().iter().map(pair).collect();
        let got = choose_variation(f(&c[1]), &ranges).map_or(-1, |i| i as i64);
        assert_eq!(got, c[3].as_i64().unwrap(), "{name}");
    }
}

#[test]
fn growthbook_in_namespace_cases() {
    let cases = growthbook_cases();
    let list = cases["inNamespace"].as_array().unwrap();
    assert!(!list.is_empty());
    for c in list {
        let name = c[0].as_str().unwrap();
        let ns = c[2].as_array().unwrap();
        let ns = Namespace {
            id: ns[0].as_str().unwrap().into(),
            start: f(&ns[1]),
            end: f(&ns[2]),
        };
        assert_eq!(
            in_namespace(c[1].as_str().unwrap(), &ns),
            c[3].as_bool().unwrap(),
            "{name}"
        );
    }
}

#[test]
fn growthbook_equal_weights_cases() {
    let cases = growthbook_cases();
    for c in cases["getEqualWeights"].as_array().unwrap() {
        let n = c[0].as_i64().unwrap();
        let got = equal_weights(usize::try_from(n).unwrap_or(0));
        let want: Vec<f64> = c[1].as_array().unwrap().iter().map(f).collect();
        assert_eq!(got.len(), want.len(), "n = {n}");
        assert!(
            got.iter().zip(&want).all(|(g, w)| near(*g, *w)),
            "n = {n}: {got:?} vs {want:?}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Properties
// ---------------------------------------------------------------------------------------------

/// Normalised positive weights for 1..=6 variations.
fn weights_strategy() -> impl Strategy<Value = Vec<f64>> {
    proptest::collection::vec(1u32..100, 1..=6).prop_map(|v| {
        let total = f64::from(v.iter().sum::<u32>());
        v.iter().map(|x| f64::from(*x) / total).collect()
    })
}

proptest! {
    #[test]
    fn ranges_are_ordered_disjoint_and_sized(weights in weights_strategy(), coverage in 0.0f64..=1.0) {
        let ranges = bucket_ranges(weights.len(), coverage, Some(&weights));
        prop_assert_eq!(ranges.len(), weights.len());
        let mut prev_end = 0.0;
        for (r, w) in ranges.iter().zip(&weights) {
            prop_assert!(r.0 <= r.1);
            prop_assert!(r.0 >= prev_end - 1e-9, "overlap: {:?}", ranges);
            prop_assert!(((r.1 - r.0) - coverage * w).abs() < 1e-9);
            prev_end = r.1;
        }
        prop_assert!(prev_end <= 1.0 + 1e-9);
    }

    #[test]
    fn raising_coverage_only_extends_ranges(
        weights in weights_strategy(),
        a in 0.0f64..=1.0,
        b in 0.0f64..=1.0,
    ) {
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        let old = bucket_ranges(weights.len(), lo, Some(&weights));
        let new = bucket_ranges(weights.len(), hi, Some(&weights));
        for (o, n) in old.iter().zip(&new) {
            prop_assert!(n.0 == o.0 && n.1 >= o.1);
        }
    }

    #[test]
    fn assign_is_deterministic_and_respects_coverage(
        seed in "[0-9a-f]{16}",
        id in "[ -~]{1,24}",
        weights in weights_strategy(),
        coverage in 0.0f64..=1.0,
    ) {
        let shape = ExperimentShape {
            seed: seed.clone(), hash_version: 2, weights: weights.clone(), coverage, namespace: None,
        };
        let first = assign(&shape, &id);
        prop_assert_eq!(first, assign(&shape, &id));
        let n = hash(&seed, &id, 2).unwrap();
        let ranges = bucket_ranges(weights.len(), coverage, Some(&weights));
        prop_assert_eq!(first, choose_variation(n, &ranges));
        let zero = ExperimentShape { coverage: 0.0, ..shape };
        prop_assert_eq!(assign(&zero, &id), None);
    }

    #[test]
    fn assign_is_none_outside_the_namespace(
        id in "[ -~]{1,24}",
        start in 0.0f64..1.0,
        width in 0.0f64..1.0,
    ) {
        let ns = Namespace { id: "layer-x".into(), start, end: (start + width).min(1.0) };
        let shape = ExperimentShape {
            seed: "0123456789abcdef".into(), hash_version: 2, weights: vec![0.5, 0.5],
            coverage: 1.0, namespace: Some(ns.clone()),
        };
        let got = assign(&shape, &id);
        if !in_namespace(&id, &ns) {
            prop_assert_eq!(got, None);
        } else {
            let open = ExperimentShape { namespace: None, ..shape };
            prop_assert_eq!(got, assign(&open, &id));
        }
    }
}

#[test]
fn assign_edge_cases() {
    let shape = ExperimentShape {
        seed: "0123456789abcdef".into(),
        hash_version: 2,
        weights: vec![0.5, 0.5],
        coverage: 1.0,
        namespace: None,
    };
    assert_eq!(assign(&shape, ""), None);
    assert!(assign(&shape, "someone").is_some());
    assert_eq!(
        assign(
            &ExperimentShape {
                hash_version: 3,
                ..shape
            },
            "someone"
        ),
        None
    );
}

#[test]
fn nan_coverage_enrols_no_one() {
    // The JS reference's ranges end at NaN and match no hash value.
    let shape = ExperimentShape {
        seed: "0123456789abcdef".into(),
        hash_version: 2,
        weights: vec![0.5, 0.5],
        coverage: f64::NAN,
        namespace: None,
    };
    for i in 0..1_000 {
        assert_eq!(assign(&shape, &format!("user-{i:012}")), None);
    }
}

// ---------------------------------------------------------------------------------------------
// Uniformity (ADR-0071, implementation notes)
// ---------------------------------------------------------------------------------------------

/// SplitMix64 from a fixed state: the deterministic generator of the 100 salts.
fn salts(count: usize) -> Vec<String> {
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    (0..count)
        .map(|_| {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            format!("{:016x}", z ^ (z >> 31))
        })
        .collect()
}

fn chi_square_p(salt: &str, ids: u32) -> f64 {
    let mut counts = [0u64; 100];
    for i in 0..ids {
        let id = format!("018f2b6c-0000-7000-8000-{i:012}");
        let h = hash(salt, &id, 2).unwrap();
        counts[((h * 100.0) as usize).min(99)] += 1;
    }
    let expected = f64::from(ids) / 100.0;
    let stat: f64 = counts
        .iter()
        .map(|c| (*c as f64 - expected).powi(2) / expected)
        .sum();
    1.0 - ChiSquared::new(99.0).unwrap().cdf(stat)
}

/// Ten salts here, a hundred every night (`AB_STATS_HASH_SALTS`, ab-stats-nightly.yml). The hash is
/// a constant of this crate: `growthbook_hash_cases` and the committed vectors fail when it changes.
#[test]
fn hash_is_uniform_across_salts() {
    let count = std::env::var("AB_STATS_HASH_SALTS").map_or(10, |n| n.parse().unwrap());
    let salts = salts(count);
    let ps: Vec<f64> = std::thread::scope(|s| {
        let handles: Vec<_> = salts
            .chunks(count.div_ceil(4))
            .map(|chunk| {
                s.spawn(move || {
                    chunk
                        .iter()
                        .map(|x| chi_square_p(x, 1_000_000))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .collect()
    });
    assert_eq!(ps.len(), count);
    // The inputs are fixed, so this is deterministic. For a uniform hash the p-values are
    // uniform: none below 1e-4, and about one in a hundred below 0.01.
    assert!(
        ps.iter().all(|p| *p > 1e-4),
        "min p = {:?}",
        ps.iter().copied().fold(1.0, f64::min)
    );
    let low = ps.iter().filter(|p| **p < 0.01).count();
    assert!(
        low <= (count / 20).max(1),
        "{low} p-values below 0.01: {ps:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Generated assignment vectors
// ---------------------------------------------------------------------------------------------

const COUNT: usize = 100_000;
const UUID_PREFIX: &str = "018f2b6c-0000-7000-8000-";

struct Case {
    name: &'static str,
    hash_attribute: &'static str,
    id_prefix: &'static str,
    key: &'static str,
    seed: &'static str,
    weights: &'static [f64],
    coverage: f64,
    namespace: Option<(&'static str, f64, f64)>,
}

fn cases() -> Vec<Case> {
    let base = |name, hash_attribute, id_prefix, key, seed, weights, coverage| Case {
        name,
        hash_attribute,
        id_prefix,
        key,
        seed,
        weights,
        coverage,
        namespace: None,
    };
    vec![
        base(
            "two-arm-even",
            "visitor_id",
            UUID_PREFIX,
            "AB-1",
            "3f9c1a7e5b2d4c60",
            &[0.5, 0.5],
            1.0,
        ),
        base(
            "three-arm-uneven",
            "user_id",
            "user-",
            "AB-2",
            "a41d07c9e68b3f52",
            &[0.2, 0.3, 0.5],
            1.0,
        ),
        base(
            "four-arm-equal",
            "account_id",
            "acct-",
            "AB-3",
            "c85e2b9047d1a6f3",
            &[0.25; 4],
            1.0,
        ),
        base(
            "coverage-0.4",
            "visitor_id",
            UUID_PREFIX,
            "AB-4",
            "7b0e94d3a15c8f26",
            &[0.5, 0.5],
            0.4,
        ),
        Case {
            namespace: Some(("layer-pricing", 0.0, 0.5)),
            ..base(
                "layer-low",
                "visitor_id",
                UUID_PREFIX,
                "AB-5",
                "e2736f81b4a9d05c",
                &[0.5, 0.5],
                1.0,
            )
        },
        Case {
            namespace: Some(("layer-pricing", 0.5, 1.0)),
            ..base(
                "layer-high",
                "visitor_id",
                UUID_PREFIX,
                "AB-6",
                "19d8c4a6f0e35b72",
                &[0.5, 0.5],
                1.0,
            )
        },
        base(
            "uneven-coverage",
            "user_id",
            "user-",
            "AB-7",
            "5a6b3e1c90f7d842",
            &[0.1, 0.9],
            0.75,
        ),
    ]
}

fn shape_of(c: &Case) -> ExperimentShape {
    ExperimentShape {
        seed: c.seed.into(),
        hash_version: 2,
        weights: c.weights.to_vec(),
        coverage: c.coverage,
        namespace: c.namespace.map(|(id, start, end)| Namespace {
            id: id.into(),
            start,
            end,
        }),
    }
}

fn num(x: f64) -> String {
    serde_json::to_string(&x).unwrap()
}

fn s(x: &str) -> String {
    serde_json::to_string(x).unwrap()
}

fn result_string(c: &Case) -> String {
    let shape = shape_of(c);
    (0..COUNT)
        .map(
            |i| match assign(&shape, &format!("{}{i:012}", c.id_prefix)) {
                Some(v) => char::from(b'0' + u8::try_from(v).unwrap()),
                None => '-',
            },
        )
        .collect()
}

fn render_vectors() -> String {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str("  \"description\": \"Generated by crates/modules/ab/stats/tests/assign.rs (WRAPT_UPDATE_VECTORS=1). Do not edit.\",\n");
    let _ = writeln!(out, "  \"count\": {COUNT},");
    out.push_str("  \"cases\": [\n");
    let all = cases();
    for (idx, c) in all.iter().enumerate() {
        let result = result_string(c);
        let mut counts = vec![0usize; c.weights.len() + 1];
        for ch in result.chars() {
            let slot = if ch == '-' {
                c.weights.len()
            } else {
                ch as usize - '0' as usize
            };
            counts[slot] += 1;
        }
        let sha = Sha256::digest(result.as_bytes())
            .iter()
            .fold(String::new(), |mut a, b| {
                let _ = write!(a, "{b:02x}");
                a
            });
        let weights = c
            .weights
            .iter()
            .map(|w| num(*w))
            .collect::<Vec<_>>()
            .join(", ");
        let ns = c.namespace.map_or("null".to_string(), |(id, a, b)| {
            format!("[{}, {}, {}]", s(id), num(a), num(b))
        });
        let counts = counts
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str("    {\n");
        let _ = writeln!(out, "      \"name\": {},", s(c.name));
        let _ = writeln!(out, "      \"hash_attribute\": {},", s(c.hash_attribute));
        let _ = writeln!(out, "      \"id_prefix\": {},", s(c.id_prefix));
        let _ = writeln!(
            out,
            "      \"experiment\": {{ \"key\": {}, \"seed\": {}, \"hashVersion\": 2, \"weights\": [{weights}], \"coverage\": {}, \"namespace\": {ns} }},",
            s(c.key),
            s(c.seed),
            num(c.coverage)
        );
        let _ = writeln!(out, "      \"counts\": [{counts}],");
        let _ = writeln!(out, "      \"sha256\": \"{sha}\",");
        let _ = writeln!(out, "      \"sample\": {}", s(&result[..1000]));
        out.push_str(if idx + 1 == all.len() {
            "    }\n"
        } else {
            "    },\n"
        });
    }
    out.push_str("  ]\n}\n");
    out
}

#[test]
fn layers_never_enroll_the_same_unit() {
    let all = cases();
    let low = result_string(all.iter().find(|c| c.name == "layer-low").unwrap());
    let high = result_string(all.iter().find(|c| c.name == "layer-high").unwrap());
    assert!(
        low.bytes()
            .zip(high.bytes())
            .all(|(a, b)| a == b'-' || b == b'-')
    );
    assert!(low.bytes().any(|b| b != b'-') && high.bytes().any(|b| b != b'-'));
}

#[test]
fn assignment_vectors_match_the_committed_file() {
    let rendered = render_vectors();
    let path = repo_path("sdks/conformance/vectors/flags/assignment.json");
    if std::env::var_os("WRAPT_UPDATE_VECTORS").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &rendered).unwrap();
        return;
    }
    let committed = std::fs::read_to_string(&path).expect("run with WRAPT_UPDATE_VECTORS=1");
    assert!(
        committed == rendered,
        "assignment.json is stale; run with WRAPT_UPDATE_VECTORS=1"
    );
    serde_json::from_str::<Value>(&committed).unwrap();
}
