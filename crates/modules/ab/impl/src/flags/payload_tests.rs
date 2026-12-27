//! The compiler's snapshots (one per rule kind and experiment shape) and its conformance with
//! `wrapt_ab_stats::assign` over 100,000 synthetic ids.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_ab_stats::assign::{ExperimentShape, Namespace, assign};

use super::*;

const SALT: &str = "0123456789abcdef";

fn id(n: u128) -> Uuid {
    Uuid::from_u128(0x018f_2b6c_1111_7000_8000_0000_0000_0000 + n)
}

fn arm(key: &str, value: Value, weight: f64, is_control: bool) -> ArmInput {
    ArmInput {
        key: key.into(),
        value,
        weight,
        is_control,
    }
}

fn two_arm() -> ExperimentInput {
    ExperimentInput {
        key: "AB-1".into(),
        id: id(1),
        unit_type: "visitor".into(),
        phase: 2,
        salt: SALT.into(),
        arms: vec![
            arm("A", json!(false), 0.5, true),
            arm("B", json!(true), 0.5, false),
        ],
        coverage: 1.0,
        condition: None,
        namespace: None,
        sticky_bucketing: false,
    }
}

fn abcd() -> ExperimentInput {
    ExperimentInput {
        key: "AB-2".into(),
        id: id(2),
        arms: vec![
            arm("A", json!("monthly"), 0.25, true),
            arm("B", json!("annual"), 0.25, false),
            arm("C", json!("quarterly"), 0.25, false),
            arm("D", json!("lifetime"), 0.25, false),
        ],
        ..two_arm()
    }
}

fn coverage_40() -> ExperimentInput {
    ExperimentInput {
        key: "AB-3".into(),
        id: id(3),
        coverage: 0.4,
        ..two_arm()
    }
}

fn conditioned() -> ExperimentInput {
    ExperimentInput {
        key: "AB-4".into(),
        id: id(4),
        condition: Some(json!({"country": {"$in": ["FR", "DE"]}, "returning": false})),
        ..two_arm()
    }
}

fn layered() -> ExperimentInput {
    ExperimentInput {
        key: "AB-5".into(),
        id: id(5),
        namespace: Some(NamespaceInput {
            layer_key: "layer-pricing".into(),
            start: 0.0,
            end: 0.5,
        }),
        ..two_arm()
    }
}

fn sticky() -> ExperimentInput {
    ExperimentInput {
        key: "AB-6".into(),
        id: id(6),
        sticky_bucketing: true,
        unit_type: "user".into(),
        ..two_arm()
    }
}

fn flag(key: &str, rules: Vec<RuleInput>) -> FlagInput {
    FlagInput {
        key: key.into(),
        default_value: json!(false),
        browser_visible: true,
        kill: None,
        rules,
    }
}

fn input(kind: ClientKind, flags: Vec<FlagInput>) -> CompileInput {
    CompileInput {
        client_key: "sdk-0123456789abcdef".into(),
        kind,
        payload_version: 17,
        flags,
    }
}

fn exp(e: ExperimentInput) -> RuleInput {
    RuleInput::Experiment(Box::new(e))
}

#[test]
fn a_flag_without_rules_serves_its_default() {
    let p = compile(&input(
        ClientKind::Browser,
        vec![flag("new-checkout", vec![])],
    ));
    insta::assert_json_snapshot!("no_rules", p);
}

#[test]
fn the_kill_rule_is_first_then_force_and_rollout_rules_in_order() {
    let mut f = flag(
        "new-checkout",
        vec![
            RuleInput::Force {
                condition: Some(json!({"plan": "enterprise"})),
                value: json!(true),
            },
            RuleInput::Rollout {
                condition: None,
                value: json!(true),
                coverage: 0.25,
            },
            exp(two_arm()),
        ],
    );
    f.kill = Some(json!(false));
    let p = compile(&input(ClientKind::Browser, vec![f]));
    let rules = p["features"]["new-checkout"]["rules"].as_array().unwrap();
    assert_eq!(rules[0], json!({"id": "kill", "force": false}));
    assert!(rules[1].get("force").is_some() && rules[1]["condition"].is_object());
    assert_eq!(rules[2]["coverage"], json!(0.25));
    assert_eq!(rules[3]["key"], json!("AB-1"));
    insta::assert_json_snapshot!("kill_force_rollout_experiment", p);
}

#[test]
fn a_server_rollout_hashes_the_user() {
    let p = compile(&input(
        ClientKind::Server,
        vec![flag(
            "limits",
            vec![RuleInput::Rollout {
                condition: None,
                value: json!(true),
                coverage: 1.0,
            }],
        )],
    ));
    insta::assert_json_snapshot!("server_rollout", p);
}

#[test]
fn every_experiment_shape_has_a_snapshot() {
    for (name, e) in [
        ("two_arm", two_arm()),
        ("abcd", abcd()),
        ("coverage_40", coverage_40()),
        ("condition", conditioned()),
        ("namespace", layered()),
        ("sticky", sticky()),
    ] {
        let mut f = flag("shape-flag", vec![exp(e)]);
        f.default_value = json!("ignored-default");
        let p = compile(&input(ClientKind::Browser, vec![f]));
        insta::assert_json_snapshot!(name, p);
    }
}

#[test]
fn the_control_is_the_default_value_while_an_experiment_runs() {
    let mut f = flag("plan-order", vec![exp(abcd())]);
    f.default_value = json!("something-else");
    let p = compile(&input(ClientKind::Server, vec![f]));
    assert_eq!(
        p["features"]["plan-order"]["defaultValue"],
        json!("monthly")
    );
    // Without an experiment rule the flag's own default stays.
    let mut g = flag("plan-order", vec![]);
    g.default_value = json!("something-else");
    let p = compile(&input(ClientKind::Server, vec![g]));
    assert_eq!(
        p["features"]["plan-order"]["defaultValue"],
        json!("something-else")
    );
}

#[test]
fn a_stopped_experiment_is_a_force_rule_with_the_control_value() {
    let p = compile(&input(
        ClientKind::Browser,
        vec![flag(
            "new-checkout",
            vec![RuleInput::Force {
                condition: None,
                value: json!(false),
            }],
        )],
    ));
    insta::assert_json_snapshot!("stopped_force", p);
    assert_eq!(
        p["features"]["new-checkout"]["rules"],
        json!([{"force": false}])
    );
    assert_eq!(p["experiments"], json!({}));
}

#[test]
fn the_experiment_map_names_the_phase_and_unit() {
    let p = compile(&input(
        ClientKind::Browser,
        vec![
            flag("a", vec![exp(two_arm())]),
            flag("b", vec![exp(sticky())]),
        ],
    ));
    assert_eq!(
        p["experiments"]["AB-1"],
        json!({"id": id(1), "unit_type": "visitor", "phase": 2})
    );
    assert_eq!(p["experiments"]["AB-6"]["unit_type"], json!("user"));
}

#[test]
fn bucket_version_is_the_phase_and_sticky_bucketing_is_opt_in() {
    for phase in [1, 2, 5] {
        let p = compile(&input(
            ClientKind::Browser,
            vec![flag("f", vec![exp(ExperimentInput { phase, ..two_arm() })])],
        ));
        let rule = &p["features"]["f"]["rules"][0];
        assert_eq!(rule["bucketVersion"], json!(phase));
        assert_eq!(p["experiments"]["AB-1"]["phase"], json!(phase));
        assert_eq!(rule["disableStickyBucketing"], json!(true));
    }
    let p = compile(&input(
        ClientKind::Browser,
        vec![flag("f", vec![exp(sticky())])],
    ));
    assert_eq!(
        p["features"]["f"]["rules"][0]["disableStickyBucketing"],
        json!(false)
    );
}

#[test]
fn a_browser_payload_has_only_browser_visible_flags_and_their_experiments() {
    let mut hidden = flag("server-only", vec![exp(abcd())]);
    hidden.browser_visible = false;
    let shown = flag("shown", vec![exp(two_arm())]);
    let flags = vec![hidden, shown];
    let browser = compile(&input(ClientKind::Browser, flags.clone()));
    assert!(browser["features"].get("server-only").is_none());
    assert!(browser["features"].get("shown").is_some());
    assert!(browser["experiments"].get("AB-2").is_none());
    assert_eq!(browser["kind"], json!("browser"));
    let server = compile(&input(ClientKind::Server, flags));
    assert!(server["features"].get("server-only").is_some());
    assert!(server["experiments"].get("AB-2").is_some());
    assert_eq!(server["kind"], json!("server"));
}

#[test]
fn an_empty_condition_is_left_out_and_numbers_print_as_integers() {
    let mut e = two_arm();
    e.condition = Some(json!({}));
    let p = compile(&input(ClientKind::Browser, vec![flag("f", vec![exp(e)])]));
    let text = serde_json::to_string(&p).unwrap();
    assert!(!text.contains("condition"));
    assert!(text.contains("\"coverage\":1,"), "{text}");
    assert!(text.contains("\"weights\":[0.5,0.5]"), "{text}");
}

// ---- conformance with the assignment functions ---------------------------------------------------

const N: usize = 100_000;

fn unit_id(i: usize) -> String {
    format!("018f2b6c-{:04x}-7000-8000-{:012x}", i % 65_536, i)
}

/// The shape the SDKs evaluate, read back from the payload's own fields.
fn shape_of(rule: &Value) -> ExperimentShape {
    ExperimentShape {
        seed: rule["seed"].as_str().unwrap().to_owned(),
        hash_version: u8::try_from(rule["hashVersion"].as_u64().unwrap()).unwrap(),
        weights: rule["weights"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w.as_f64().unwrap())
            .collect(),
        coverage: rule["coverage"].as_f64().unwrap(),
        namespace: rule.get("namespace").map(|n| Namespace {
            id: n[0].as_str().unwrap().to_owned(),
            start: n[1].as_f64().unwrap(),
            end: n[2].as_f64().unwrap(),
        }),
    }
}

#[test]
fn bucket_counts_of_the_six_shapes_match_the_expected_shares() {
    #[allow(clippy::cast_precision_loss)]
    let total = N as f64;
    for e in [
        two_arm(),
        abcd(),
        coverage_40(),
        conditioned(),
        layered(),
        sticky(),
    ] {
        let arms = e.arms.len();
        let share = e.coverage * e.namespace.as_ref().map_or(1.0, |n| n.end - n.start);
        let p = compile(&input(
            ClientKind::Server,
            vec![flag("f", vec![exp(e.clone())])],
        ));
        let shape = shape_of(&p["features"]["f"]["rules"][0]);
        assert_eq!(shape.weights.len(), arms);
        let mut counts = vec![0_usize; arms];
        let mut enrolled = 0_usize;
        for i in 0..N {
            if let Some(v) = assign(&shape, &unit_id(i)) {
                counts[v] += 1;
                enrolled += 1;
            }
        }
        #[allow(clippy::cast_precision_loss)]
        for (v, count) in counts.iter().enumerate() {
            let p = share * e.arms[v].weight;
            let expected = total * p;
            // Five standard deviations of a binomial.
            let tolerance = 5.0 * (total * p * (1.0 - p)).sqrt();
            assert!(
                (*count as f64 - expected).abs() <= tolerance,
                "{} arm {v}: {count} of {N}, expected {expected} +- {tolerance}",
                e.key
            );
        }
        #[allow(clippy::cast_precision_loss)]
        {
            let expected = total * share;
            let tolerance = 5.0 * (total * share * (1.0 - share)).sqrt();
            assert!(
                (enrolled as f64 - expected).abs() <= tolerance,
                "{}: {enrolled} enrolled, expected {expected}",
                e.key
            );
        }
    }
}

// ---- DT9 scenario vectors written from compiled payloads ---------------------------------------------

fn vector_path(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../sdks/conformance/vectors/flags/scenarios")
        .join(format!("{name}.json"))
}

/// Compares a built scenario with the committed file; `UPDATE_VECTORS=1` rewrites the file
/// (then run prettier on it).
fn check_vector(name: &str, built: &Value) {
    let path = vector_path(name);
    if std::env::var_os("UPDATE_VECTORS").is_some() {
        let text = serde_json::to_string_pretty(built).unwrap() + "\n";
        std::fs::write(&path, text).unwrap();
    }
    let committed: Value = serde_json::from_str(
        &std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{}: {e} (run with UPDATE_VECTORS=1)", path.display())),
    )
    .unwrap();
    assert_eq!(
        &committed, built,
        "{name}.json drifted from the compiler's output; run with UPDATE_VECTORS=1 and format it"
    );
}

/// The first unit id `i` (from 1) for which `pick` holds. The id keeps letters on both sides of
/// its last group (`a00b`), so no run of digits and dashes reaches 13 digits: a run of 13 to 19
/// digits that passes the Luhn check is a card number to the ingest scrubber (ADR-0019), which
/// would rewrite the `unit_id` of the exposure the vector sends through the pipeline.
fn find_unit(pick: impl Fn(&str) -> bool) -> String {
    (1..)
        .map(|i| format!("018f2b6c-0000-7000-a00b-{i:012x}"))
        .find(|id| pick(id))
        .unwrap()
}

fn rule_shape(payload: &Value) -> ExperimentShape {
    shape_of(&payload["features"]["new-checkout"]["rules"][0])
}

fn checkout(e: ExperimentInput) -> Value {
    let mut f = flag("new-checkout", vec![exp(e)]);
    f.default_value = json!(true);
    compile(&input(ClientKind::Browser, vec![f]))
}

fn exposure(e: &ExperimentInput, unit: &str, arm: usize) -> Value {
    json!({
        "experiment_key": e.key,
        "experiment_id": e.id,
        "phase": e.phase,
        "variation_key": e.arms[arm].key,
        "variation_index": arm,
        "unit_type": e.unit_type,
        "unit_id": unit,
        "flag_key": "new-checkout",
        "hash_version": 2,
        "sdk": "<any>",
        "sdk_version": "<any>",
        "source": "<runtime>",
    })
}

fn dt10_experiment(phase: i64, salt: &str) -> ExperimentInput {
    ExperimentInput {
        key: "AB-14".into(),
        id: id(14),
        phase,
        salt: salt.into(),
        ..two_arm()
    }
}

#[test]
fn the_two_arm_vector_is_the_compiler_output() {
    let e = dt10_experiment(1, "a1b2c3d4e5f60718");
    let payload = checkout(e.clone());
    let shape = rule_shape(&payload);
    let unit = find_unit(|u| assign(&shape, u) == Some(1));
    let vector = json!({
        "name": "dt10-two-arm",
        "comment": "Written by the payload compiler's test (flags/payload_tests.rs): a running \
                    two-arm experiment with the control as the flag default. The unit is in arm B.",
        "targets": ["core", "node", "go", "web"],
        "payload": payload,
        "identity": {"anonymousId": unit},
        "calls": [
            {"method": "isOn", "args": ["new-checkout"], "expect": true},
            {"method": "getVariant", "args": ["AB-14"], "expect": "B"},
            {"method": "getValue", "args": ["new-checkout", false], "expect": true},
        ],
        "expect": {
            "exposures": [exposure(&e, &unit, 1)],
            "stats": {"exposures": 1, "deduped": 2},
        },
    });
    // The flag's own default is `true`; the compiled default is the control's `false`.
    assert_eq!(
        vector["payload"]["features"]["new-checkout"]["defaultValue"],
        json!(false)
    );
    check_vector("dt10-two-arm", &vector);
}

#[test]
fn the_phase_rebucket_vector_is_the_compiler_output() {
    // Phase 1 and phase 2 of the same experiment: a fresh salt and the next bucket version.
    let phase1 = ExperimentInput {
        sticky_bucketing: true,
        ..dt10_experiment(1, "a1b2c3d4e5f60718")
    };
    let phase2 = ExperimentInput {
        sticky_bucketing: true,
        ..dt10_experiment(2, "0f1e2d3c4b5a6978")
    };
    let (p1, p2) = (checkout(phase1.clone()), checkout(phase2.clone()));
    let (s1, s2) = (rule_shape(&p1), rule_shape(&p2));
    // A unit that phase 1 put in B (and so would have saved as a sticky assignment) is in A in
    // phase 2: only a new bucket version stops the saved assignment from winning.
    let unit = find_unit(|u| assign(&s1, u) == Some(1) && assign(&s2, u) == Some(0));
    let (r1, r2) = (
        &p1["features"]["new-checkout"]["rules"][0],
        &p2["features"]["new-checkout"]["rules"][0],
    );
    assert_eq!(r1["bucketVersion"], json!(1));
    assert_eq!(r2["bucketVersion"], json!(2));
    assert_ne!(r1["seed"], r2["seed"]);
    assert_eq!(r2["disableStickyBucketing"], json!(false));
    let vector = json!({
        "name": "dt10-phase-rebucket",
        "comment": "Phase 2 of AB-14 (fresh seed, bucketVersion 2, sticky bucketing opted in). \
                    The unit was in arm B in phase 1 (seed a1b2c3d4e5f60718, bucketVersion 1); a \
                    sticky assignment saved then is keyed by bucketVersion 1 and is not read, so \
                    the unit is re-bucketed into arm A.",
        "targets": ["core", "node", "go", "web"],
        "payload": p2,
        "identity": {"anonymousId": unit},
        "calls": [
            {"method": "getVariant", "args": ["AB-14"], "expect": "A"},
            {"method": "isOn", "args": ["new-checkout"], "expect": false},
        ],
        "expect": {
            "exposures": [exposure(&phase2, &unit, 0)],
            "stats": {"exposures": 1, "deduped": 1},
        },
    });
    check_vector("dt10-phase-rebucket", &vector);
}
