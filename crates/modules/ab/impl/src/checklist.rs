//! The launch checklist (plan D5, ABT-FR-05): computed from facts about an experiment, never
//! stored. The facts are gathered by the service; this module is pure.

use wrapt_ab_api::{Checklist, ChecklistItem, ChecklistState};
use wrapt_core::Timestamp;

use crate::settings::AaPolicy;

/// Weights sum to one within this tolerance.
const WEIGHT_EPS: f64 = 1e-9;

/// One arm as the checklist sees it.
#[derive(Debug, Clone)]
pub(crate) struct VariantFact {
    pub(crate) key: String,
    pub(crate) weight: f64,
    pub(crate) has_content: bool,
    pub(crate) qa_checked: bool,
}

/// An experiment this one starts after.
#[derive(Debug, Clone)]
pub(crate) struct DependencyFact {
    pub(crate) key: String,
    pub(crate) concluded: bool,
    pub(crate) end_date: Option<Timestamp>,
}

/// The A/A state of the property under the current policy.
#[derive(Debug, Clone)]
pub(crate) struct AaFact {
    pub(crate) policy: AaPolicy,
    pub(crate) property: Option<String>,
    pub(crate) passed: bool,
    pub(crate) waived: bool,
}

/// Everything the checklist reads.
#[derive(Debug, Clone)]
pub(crate) struct Facts {
    pub(crate) hypothesis: String,
    pub(crate) primaries: usize,
    pub(crate) guardrails: usize,
    pub(crate) planned_units: Option<i64>,
    pub(crate) end_at: Option<Timestamp>,
    pub(crate) variants: Vec<VariantFact>,
    pub(crate) flag_bound: bool,
    pub(crate) dependencies: Vec<DependencyFact>,
    pub(crate) start_scheduled: bool,
    pub(crate) overlap_ok: bool,
    pub(crate) in_layer: bool,
    pub(crate) running_overlaps: Vec<String>,
    pub(crate) metric_problems: Vec<String>,
    pub(crate) aa: AaFact,
    pub(crate) price_change: bool,
    pub(crate) price_signed: bool,
}

/// "if ... then|will ... because ...": the three words, case-insensitive, in that order.
pub(crate) fn hypothesis_ok(text: &str) -> bool {
    let lower = text.to_lowercase();
    let mut words = lower.split(|c: char| !c.is_alphanumeric());
    let mut next = |wanted: &[&str]| words.by_ref().any(|w| wanted.contains(&w));
    next(&["if"]) && next(&["then", "will"]) && next(&["because"])
}

fn item(key: &str, label: &str, state: ChecklistState, detail: &str) -> ChecklistItem {
    ChecklistItem {
        key: key.to_owned(),
        label: label.to_owned(),
        state,
        detail: detail.to_owned(),
    }
}

fn pick(ok: bool, bad: ChecklistState) -> ChecklistState {
    if ok { ChecklistState::Done } else { bad }
}

fn date(t: Timestamp) -> String {
    t.to_string().chars().take(10).collect()
}

/// The items in display order.
pub(crate) fn compute(f: &Facts) -> Vec<ChecklistItem> {
    use ChecklistState::{Done, Missing, Warning};
    let mut items = Vec::new();

    items.push(item(
        "hypothesis",
        "Hypothesis written",
        pick(hypothesis_ok(&f.hypothesis), Missing),
        if hypothesis_ok(&f.hypothesis) {
            "Reads as if ... then ... because ..."
        } else {
            "Write it as: if ... then ... because ..."
        },
    ));

    let (state, detail) = if f.primaries != 1 {
        (Missing, "Choose exactly one primary metric.".to_owned())
    } else if f.guardrails > 2 {
        (
            Warning,
            format!(
                "{} guardrails; more than two dilute the decision.",
                f.guardrails
            ),
        )
    } else if f.guardrails == 0 {
        (Warning, "No guardrail chosen.".to_owned())
    } else {
        (Done, "One primary metric and a guardrail.".to_owned())
    };
    items.push(item(
        "metrics",
        "Primary metric and guardrail chosen",
        state,
        &detail,
    ));

    let planned = f.planned_units.is_some_and(|n| n > 0) && f.end_at.is_some();
    items.push(item(
        "plan",
        "Sample size and end date planned",
        pick(planned, Missing),
        match (f.planned_units.is_some_and(|n| n > 0), f.end_at.is_some()) {
            (true, true) => "Planned units per arm and an end date are set.",
            (false, true) => "Plan the units per arm.",
            (true, false) => "Set the planned end date.",
            (false, false) => "Plan the units per arm and set the end date.",
        },
    ));

    let sum: f64 = f.variants.iter().map(|v| v.weight).sum();
    let undescribed: Vec<&str> = f
        .variants
        .iter()
        .filter(|v| !v.has_content)
        .map(|v| v.key.as_str())
        .collect();
    let (state, detail) = if !(2..=4).contains(&f.variants.len()) {
        (Missing, "Use 2 to 4 variants.".to_owned())
    } else if (sum - 1.0).abs() > WEIGHT_EPS {
        (Missing, "The weights must sum to 1.".to_owned())
    } else if !undescribed.is_empty() {
        (
            Missing,
            format!(
                "Describe variant {} or attach an asset.",
                undescribed.join(", ")
            ),
        )
    } else {
        (
            Done,
            format!("{} variants, each described.", f.variants.len()),
        )
    };
    items.push(item("variants", "Variants described", state, &detail));

    items.push(item(
        "flag",
        "Feature flag bound",
        pick(f.flag_bound, Missing),
        if f.flag_bound {
            "A flag delivers the variants."
        } else {
            "Bind the flag that delivers the variants."
        },
    ));

    let unchecked: Vec<&str> = f
        .variants
        .iter()
        .filter(|v| !v.qa_checked)
        .map(|v| v.key.as_str())
        .collect();
    items.push(item(
        "qa",
        "Every variant QA-checked",
        pick(unchecked.is_empty() && !f.variants.is_empty(), Missing),
        &if unchecked.is_empty() {
            "Every variant was checked.".to_owned()
        } else {
            format!(
                "Check variant {} with its preview link.",
                unchecked.join(", ")
            )
        },
    ));

    let waiting: Vec<&DependencyFact> = f.dependencies.iter().filter(|d| !d.concluded).collect();
    let (state, label, detail) = match waiting.first() {
        None => (
            Done,
            "Dependencies satisfied".to_owned(),
            "Nothing to wait for.".to_owned(),
        ),
        Some(d) => {
            let label = match d.end_date {
                Some(end) => format!("Waits until {} concludes on {}", d.key, date(end)),
                None => format!("Waits until {} concludes", d.key),
            };
            if f.start_scheduled {
                (
                    Warning,
                    label,
                    "The start is scheduled after it.".to_owned(),
                )
            } else {
                (
                    Missing,
                    label,
                    "Schedule the start after it concludes.".to_owned(),
                )
            }
        }
    };
    items.push(item("dependencies", &label, state, &detail));

    let (state, detail) = if f.overlap_ok {
        (Done, "Overlap is accepted.".to_owned())
    } else if f.in_layer {
        (Done, "A layer keeps the audiences apart.".to_owned())
    } else if f.running_overlaps.is_empty() {
        (
            Done,
            "No other test runs on this property and surface.".to_owned(),
        )
    } else {
        (
            Missing,
            format!(
                "{} runs on the same property and surface; accept the overlap or use a layer.",
                f.running_overlaps.join(", ")
            ),
        )
    };
    items.push(item("overlap", "No overlapping test", state, &detail));

    items.push(item(
        "metrics_compatible",
        "Metrics match the unit",
        pick(f.metric_problems.is_empty(), Missing),
        &if f.metric_problems.is_empty() {
            "Every metric can be computed for the unit.".to_owned()
        } else {
            f.metric_problems.join(" ")
        },
    ));

    match f.aa.policy {
        AaPolicy::None => {}
        policy => {
            let waived = f.aa.waived && policy == AaPolicy::Recommended;
            let (state, detail) = match &f.aa.property {
                None => (Missing, "Choose the analytics property.".to_owned()),
                Some(_) if f.aa.passed => (Done, "The property passed an A/A test.".to_owned()),
                Some(_) if waived => (Done, "The A/A test was waived with a reason.".to_owned()),
                Some(p) => (
                    Missing,
                    if policy == AaPolicy::Mandatory {
                        format!("Run an A/A test on {p}; waivers are not allowed.")
                    } else {
                        format!("Run an A/A test on {p} or record a waiver.")
                    },
                ),
            };
            items.push(item("aa", "A/A test passed or waived", state, &detail));
        }
    }

    if f.price_change {
        items.push(item(
            "price_signoff",
            "Price change signed off",
            pick(f.price_signed, Missing),
            if f.price_signed {
                "A reviewer signed off the price change."
            } else {
                "A reviewer must sign off the price change."
            },
        ));
    }
    items
}

/// The checklist with its readiness.
pub(crate) fn checklist(f: &Facts) -> Checklist {
    let items = compute(f);
    let ready = items.iter().all(|i| i.state != ChecklistState::Missing);
    Checklist { items, ready }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good() -> Facts {
        Facts {
            hypothesis: "If a then b because c".into(),
            primaries: 1,
            guardrails: 1,
            planned_units: Some(100),
            end_at: Some("2026-11-10T00:00:00Z".parse().unwrap()),
            variants: ["A", "B"]
                .iter()
                .map(|k| VariantFact {
                    key: (*k).into(),
                    weight: 0.5,
                    has_content: true,
                    qa_checked: true,
                })
                .collect(),
            flag_bound: true,
            dependencies: Vec::new(),
            start_scheduled: false,
            overlap_ok: false,
            in_layer: false,
            running_overlaps: Vec::new(),
            metric_problems: Vec::new(),
            aa: AaFact {
                policy: AaPolicy::Recommended,
                property: Some("web-app".into()),
                passed: true,
                waived: false,
            },
            price_change: false,
            price_signed: false,
        }
    }

    fn state(f: &Facts, key: &str) -> Option<ChecklistState> {
        compute(f).iter().find(|i| i.key == key).map(|i| i.state)
    }

    #[test]
    fn hypothesis_words_are_case_insensitive_and_ordered() {
        assert!(hypothesis_ok("If we do x then y because z"));
        assert!(hypothesis_ok("IF x, y WILL happen BECAUSE z"));
        assert!(!hypothesis_ok("Because z, then y, if x"));
        assert!(!hypothesis_ok("If x then y"));
        assert!(!hypothesis_ok("Whiff x thence y because z"));
        assert!(!hypothesis_ok(""));
    }

    #[test]
    fn a_good_set_of_facts_is_ready() {
        assert!(checklist(&good()).ready);
    }

    #[test]
    fn weights_arms_and_content() {
        let mut f = good();
        f.variants[1].weight = 0.4;
        assert_eq!(state(&f, "variants"), Some(ChecklistState::Missing));
        let mut f = good();
        f.variants.truncate(1);
        f.variants[0].weight = 1.0;
        assert_eq!(state(&f, "variants"), Some(ChecklistState::Missing));
        let mut f = good();
        f.variants[0].has_content = false;
        assert_eq!(state(&f, "variants"), Some(ChecklistState::Missing));
        let mut f = good();
        f.variants = (0..5)
            .map(|i| VariantFact {
                key: i.to_string(),
                weight: 0.2,
                has_content: true,
                qa_checked: true,
            })
            .collect();
        assert_eq!(state(&f, "variants"), Some(ChecklistState::Missing));
    }

    #[test]
    fn guardrails_warn_beyond_two_and_when_absent() {
        let mut f = good();
        f.guardrails = 3;
        assert_eq!(state(&f, "metrics"), Some(ChecklistState::Warning));
        assert!(checklist(&f).ready);
        f.guardrails = 0;
        assert_eq!(state(&f, "metrics"), Some(ChecklistState::Warning));
        f.primaries = 2;
        assert_eq!(state(&f, "metrics"), Some(ChecklistState::Missing));
    }

    #[test]
    fn the_aa_item_follows_the_policy() {
        let mut f = good();
        f.aa.passed = false;
        assert_eq!(state(&f, "aa"), Some(ChecklistState::Missing));
        f.aa.waived = true;
        assert_eq!(state(&f, "aa"), Some(ChecklistState::Done));
        f.aa.policy = AaPolicy::Mandatory;
        assert_eq!(state(&f, "aa"), Some(ChecklistState::Missing));
        f.aa.policy = AaPolicy::None;
        assert_eq!(state(&f, "aa"), None);
        f.aa.policy = AaPolicy::Recommended;
        f.aa.property = None;
        assert_eq!(state(&f, "aa"), Some(ChecklistState::Missing));
    }

    #[test]
    fn dependencies_warn_when_scheduled_and_block_otherwise() {
        let mut f = good();
        f.dependencies = vec![DependencyFact {
            key: "AB-13".into(),
            concluded: false,
            end_date: Some("2026-11-02T00:00:00Z".parse().unwrap()),
        }];
        assert_eq!(state(&f, "dependencies"), Some(ChecklistState::Missing));
        let label = compute(&f)
            .into_iter()
            .find(|i| i.key == "dependencies")
            .unwrap()
            .label;
        assert_eq!(label, "Waits until AB-13 concludes on 2026-11-02");
        f.start_scheduled = true;
        assert_eq!(state(&f, "dependencies"), Some(ChecklistState::Warning));
        f.dependencies[0].concluded = true;
        assert_eq!(state(&f, "dependencies"), Some(ChecklistState::Done));
    }

    #[test]
    fn overlap_is_cleared_by_acceptance_or_a_layer() {
        let mut f = good();
        f.running_overlaps = vec!["AB-9".into()];
        assert_eq!(state(&f, "overlap"), Some(ChecklistState::Missing));
        f.in_layer = true;
        assert_eq!(state(&f, "overlap"), Some(ChecklistState::Done));
        f.in_layer = false;
        f.overlap_ok = true;
        assert_eq!(state(&f, "overlap"), Some(ChecklistState::Done));
    }

    #[test]
    fn plan_and_price_items() {
        let mut f = good();
        f.planned_units = None;
        assert_eq!(state(&f, "plan"), Some(ChecklistState::Missing));
        let mut f = good();
        f.end_at = None;
        assert_eq!(state(&f, "plan"), Some(ChecklistState::Missing));
        let mut f = good();
        assert_eq!(state(&f, "price_signoff"), None);
        f.price_change = true;
        assert_eq!(state(&f, "price_signoff"), Some(ChecklistState::Missing));
        f.price_signed = true;
        assert_eq!(state(&f, "price_signoff"), Some(ChecklistState::Done));
    }
}
