//! D7 policy evaluation using authoritative current values and independent citations.

use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use url::{Host, Url};
use wrapt_core::agent::PolicyMode;
use wrapt_core::refs::Ref;
use wrapt_shell_api::{PolicyFloor, ProposalClass, ProposalSource};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    ApplyDirect,
    Proposed,
    Recorded,
    Denied,
}

impl Outcome {
    const fn as_str(self) -> &'static str {
        match self {
            Self::ApplyDirect => "apply_direct",
            Self::Proposed => "proposed",
            Self::Recorded => "recorded",
            Self::Denied => "denied",
        }
    }
}

/// The scope's guard configuration comes from the grant. Current values come from `validate`;
/// the SQL intent transaction computes/reserves the remaining run budget atomically.
pub(crate) struct GuardInput<'a> {
    pub class: ProposalClass,
    pub mode: PolicyMode,
    pub guards: &'a Value,
    pub confidence: Option<f64>,
    pub fields: &'a [String],
    pub current: &'a Map<String, Value>,
    pub sources: &'a [ProposalSource],
    pub resolvable_refs: &'a BTreeSet<Ref>,
    pub remaining_budget: u64,
    pub test: bool,
    /// The handler's authoritative floor from `validate`.
    pub floor: Option<PolicyFloor>,
    /// The caller asked for review (`ProposalDraft::review_required`).
    pub review_required: bool,
}

/// The caller's mode tightened by the handler's floor and the caller's own request for review.
/// `Deny` stays `Deny`, `RecordOnly` stays `RecordOnly`, a test draft is decided by the caller's mode.
fn effective_mode(input: &GuardInput<'_>) -> PolicyMode {
    if input.floor == Some(PolicyFloor::Deny) {
        return PolicyMode::Deny;
    }
    let review = input.floor == Some(PolicyFloor::Review) || input.review_required;
    match input.mode {
        PolicyMode::Direct | PolicyMode::DirectAbove { .. } if review && !input.test => {
            PolicyMode::Review
        }
        mode => mode,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Evaluation {
    pub outcome: Outcome,
    pub policy_outcome: Value,
}

/// Evaluate all configured guards without copying any proposer-supplied value into the result.
pub(crate) fn evaluate(input: &GuardInput<'_>) -> Evaluation {
    let mut results = Vec::new();
    let mut valid = true;
    let mut passed = true;
    if let Some(guards) = input.guards.as_object() {
        for (name, value) in guards {
            let result = check(name, value, input);
            valid &= result.is_some();
            let pass = result.unwrap_or(false);
            passed &= pass;
            results.push(json!({"name":name,"passed":pass}));
        }
    } else {
        valid = false;
        passed = false;
        results.push(json!({"name":"guards","passed":false}));
    }
    let mode = effective_mode(input);
    let outcome = match mode {
        PolicyMode::Deny => Outcome::Denied,
        PolicyMode::RecordOnly => Outcome::Recorded,
        _ if input.test => Outcome::Recorded,
        PolicyMode::Review => Outcome::Proposed,
        _ if input.class == ProposalClass::OutboundAction || !valid => Outcome::Proposed,
        PolicyMode::Direct => Outcome::ApplyDirect,
        PolicyMode::DirectAbove { min_confidence } => {
            if passed
                && input.confidence.is_some_and(|c| {
                    c.is_finite() && (0.0..=1.0).contains(&c) && c >= min_confidence.as_f64()
                })
            {
                Outcome::ApplyDirect
            } else {
                Outcome::Proposed
            }
        }
    };
    let mut policy_outcome =
        json!({"mode":mode.as_str(),"guards":results,"outcome":outcome.as_str()});
    if let PolicyMode::DirectAbove { min_confidence } = mode {
        policy_outcome["min_confidence"] = json!(min_confidence.as_f64());
    }
    Evaluation {
        outcome,
        policy_outcome,
    }
}

/// `None` means malformed or unknown configuration, so it can never enable a direct apply.
fn check(name: &str, value: &Value, input: &GuardInput<'_>) -> Option<bool> {
    match name {
        "only_empty_fields" => Some(
            !value.as_bool()?
                || input.fields.iter().all(|field| {
                    input.current.get(field).is_some_and(|v| {
                        v.is_null()
                            || v.as_str() == Some("")
                            || v.as_array().is_some_and(Vec::is_empty)
                    })
                }),
        ),
        "allowed_fields" => {
            let allowed: Option<Vec<_>> = value.as_array()?.iter().map(Value::as_str).collect();
            let allowed = allowed?;
            Some(input.fields.iter().all(|f| allowed.contains(&f.as_str())))
        }
        "min_sources" => {
            let minimum = value.as_u64()?;
            Some(
                u64::try_from(independent_sources(input.sources, input.resolvable_refs)).ok()?
                    >= minimum,
            )
        }
        "max_items_per_run" => Some(value.as_u64()? > 0 && input.remaining_budget > 0),
        _ => None,
    }
}

/// Independent URL citations share an eTLD+1, independent of page, subdomain and credentials.
/// Non-URL citations count only by a canonical reference known to resolve for the proposer.
pub(crate) fn independent_sources(sources: &[ProposalSource], resolvable: &BTreeSet<Ref>) -> usize {
    sources
        .iter()
        .filter_map(|source| {
            if let Some(url) = &source.url {
                let url = Url::parse(url).ok()?;
                let host = url.host_str()?.trim_end_matches('.');
                let key = match Host::parse(host).ok()? {
                    Host::Domain(domain) => {
                        let lower = domain.to_ascii_lowercase();
                        let host = lower.strip_prefix("www.").unwrap_or(&lower);
                        format!("domain:{}", psl::domain_str(host)?)
                    }
                    Host::Ipv4(ip) => format!("ip:{ip}"),
                    Host::Ipv6(ip) => format!("ip:{ip}"),
                };
                Some(key)
            } else {
                let reference = source.reference.as_ref()?;
                resolvable
                    .contains(reference)
                    .then(|| format!("ref:{reference}"))
            }
        })
        .collect::<BTreeSet<_>>()
        .len()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use wrapt_core::agent::Confidence;

    fn source(url: &str) -> ProposalSource {
        ProposalSource {
            label: None,
            url: Some(url.into()),
            reference: None,
            quote: None,
        }
    }

    fn evaluate_case(
        guards: &Value,
        current: &Value,
        confidence: Option<f64>,
        budget: u64,
    ) -> Evaluation {
        let fields = vec!["name".into()];
        let sources = vec![
            source("https://acme.example/a"),
            source("https://other.example/a"),
        ];
        evaluate(&GuardInput {
            class: ProposalClass::EntityPatch,
            mode: PolicyMode::DirectAbove {
                min_confidence: Confidence::from_thousandths(800).unwrap(),
            },
            guards,
            confidence,
            fields: &fields,
            current: current.as_object().unwrap(),
            sources: &sources,
            resolvable_refs: &BTreeSet::new(),
            remaining_budget: budget,
            test: false,
            floor: None,
            review_required: false,
        })
    }

    #[test]
    fn guards_confidence_threshold_and_policy_outcome_contains_no_proposer_values() {
        assert_eq!(
            evaluate_case(&json!({}), &json!({"name":null}), Some(0.8), 1).outcome,
            Outcome::ApplyDirect
        );
        for confidence in [None, Some(0.799), Some(f64::NAN), Some(1.1), Some(-0.1)] {
            assert_eq!(
                evaluate_case(&json!({}), &json!({"name":null}), confidence, 1).outcome,
                Outcome::Proposed
            );
        }
        let result = evaluate_case(
            &json!({"allowed_fields":["name"]}),
            &json!({"name":"private-value"}),
            Some(0.91),
            1,
        );
        assert_eq!(
            result.policy_outcome,
            json!({"mode":"direct_above","min_confidence":0.8,"guards":[{"name":"allowed_fields","passed":true}],"outcome":"apply_direct"})
        );
    }

    #[test]
    fn guards_only_empty_fields_uses_authoritative_values_and_missing_fails() {
        for value in [json!(null), json!(""), json!([])] {
            assert_eq!(
                evaluate_case(
                    &json!({"only_empty_fields":true}),
                    &json!({"name":value}),
                    Some(0.8),
                    1
                )
                .outcome,
                Outcome::ApplyDirect
            );
        }
        for current in [
            json!({"name":"populated"}),
            json!({"name":[1]}),
            json!({"name":0}),
            json!({"name":false}),
            json!({"name":{}}),
            json!({}),
        ] {
            assert_eq!(
                evaluate_case(&json!({"only_empty_fields":true}), &current, Some(0.8), 1).outcome,
                Outcome::Proposed
            );
        }
        assert_eq!(
            evaluate_case(
                &json!({"only_empty_fields":false}),
                &json!({"name":"populated"}),
                Some(0.8),
                1
            )
            .outcome,
            Outcome::ApplyDirect
        );
    }

    #[test]
    fn guards_allowed_fields_sources_and_budget_at_their_boundaries() {
        for (guard, budget, outcome) in [
            (json!({"allowed_fields":["name"]}), 1, Outcome::ApplyDirect),
            (json!({"allowed_fields":[]}), 1, Outcome::Proposed),
            (json!({"allowed_fields":["other"]}), 1, Outcome::Proposed),
            (json!({"min_sources":2}), 1, Outcome::ApplyDirect),
            (json!({"min_sources":3}), 1, Outcome::Proposed),
            (json!({"max_items_per_run":3}), 1, Outcome::ApplyDirect),
            (json!({"max_items_per_run":3}), 0, Outcome::Proposed),
            (json!({"max_items_per_run":0}), 1, Outcome::Proposed),
        ] {
            assert_eq!(
                evaluate_case(&guard, &json!({"name":null}), Some(0.8), budget).outcome,
                outcome
            );
        }
        let result = evaluate_case(
            &json!({"allowed_fields":["other"],"min_sources":3}),
            &json!({"name":null}),
            Some(0.9),
            1,
        );
        assert_eq!(
            result.policy_outcome["guards"],
            json!([{"name":"allowed_fields","passed":false},{"name":"min_sources","passed":false}])
        );
    }

    #[test]
    fn guards_unknown_and_malformed_configuration_fails_closed() {
        for guards in [
            json!({"unknown":true}),
            json!([]),
            json!(null),
            json!(false),
            json!({"only_empty_fields":"yes"}),
            json!({"allowed_fields":"name"}),
            json!({"allowed_fields":["name", 1]}),
            json!({"min_sources":-1}),
            json!({"min_sources":1.5}),
            json!({"max_items_per_run":"3"}),
            json!({"max_items_per_run":-1}),
        ] {
            let result = evaluate_case(&guards, &json!({"name":null}), Some(1.0), 1);
            assert_eq!(result.outcome, Outcome::Proposed, "{guards}");
            assert!(
                result.policy_outcome["guards"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|g| g["passed"] == false)
            );
        }
    }

    #[test]
    fn guards_modes_test_proposals_and_outbound_never_apply_directly() {
        for (mode, test, expected) in [
            (PolicyMode::Direct, false, Outcome::ApplyDirect),
            (
                PolicyMode::DirectAbove {
                    min_confidence: Confidence::from_thousandths(800).unwrap(),
                },
                false,
                Outcome::ApplyDirect,
            ),
            (PolicyMode::Review, false, Outcome::Proposed),
            (PolicyMode::Deny, false, Outcome::Denied),
            (PolicyMode::RecordOnly, false, Outcome::Recorded),
            (PolicyMode::Direct, true, Outcome::Recorded),
            (PolicyMode::Deny, true, Outcome::Denied),
        ] {
            let guards = json!({});
            let current = Map::new();
            let refs = BTreeSet::new();
            let mut input = GuardInput {
                class: ProposalClass::EntityPatch,
                mode,
                guards: &guards,
                confidence: Some(1.0),
                fields: &[],
                current: &current,
                sources: &[],
                resolvable_refs: &refs,
                remaining_budget: 1,
                test,
                floor: None,
                review_required: false,
            };
            assert_eq!(evaluate(&input).outcome, expected);
            input.class = ProposalClass::OutboundAction;
            assert_ne!(evaluate(&input).outcome, Outcome::ApplyDirect);
        }
    }

    #[test]
    fn floor_and_review_required_tighten_the_mode_but_never_loosen_it() {
        let da = PolicyMode::DirectAbove {
            min_confidence: Confidence::from_thousandths(800).unwrap(),
        };
        let table = [
            (
                PolicyMode::Direct,
                Some(PolicyFloor::Review),
                false,
                false,
                Outcome::Proposed,
            ),
            (
                da,
                Some(PolicyFloor::Review),
                false,
                false,
                Outcome::Proposed,
            ),
            (PolicyMode::Direct, None, true, false, Outcome::Proposed),
            (da, None, true, false, Outcome::Proposed),
            (PolicyMode::Direct, None, false, false, Outcome::ApplyDirect),
            (
                PolicyMode::Direct,
                Some(PolicyFloor::Deny),
                false,
                false,
                Outcome::Denied,
            ),
            (
                PolicyMode::Review,
                Some(PolicyFloor::Deny),
                false,
                false,
                Outcome::Denied,
            ),
            (
                PolicyMode::RecordOnly,
                Some(PolicyFloor::Deny),
                true,
                false,
                Outcome::Denied,
            ),
            (
                PolicyMode::RecordOnly,
                Some(PolicyFloor::Review),
                true,
                false,
                Outcome::Recorded,
            ),
            (
                PolicyMode::Deny,
                Some(PolicyFloor::Review),
                true,
                false,
                Outcome::Denied,
            ),
            (
                PolicyMode::Direct,
                Some(PolicyFloor::Review),
                true,
                true,
                Outcome::Recorded,
            ),
        ];
        for (mode, floor, review_required, test, expected) in table {
            let guards = json!({});
            let current = Map::new();
            let refs = BTreeSet::new();
            let input = GuardInput {
                class: ProposalClass::EntityPatch,
                mode,
                guards: &guards,
                confidence: Some(1.0),
                fields: &[],
                current: &current,
                sources: &[],
                resolvable_refs: &refs,
                remaining_budget: 1,
                test,
                floor,
                review_required,
            };
            assert_eq!(
                evaluate(&input).outcome,
                expected,
                "{mode:?} {floor:?} {review_required} {test}"
            );
        }
    }

    #[test]
    fn guards_independent_sources_canonicalize_hosts_and_registrable_domains() {
        for urls in [
            vec!["https://acme.example/a", "https://acme.example/a"],
            vec!["https://acme.example/a", "https://acme.example/b"],
            vec!["https://www.acme.example/a", "https://news.acme.example/b"],
            vec![
                "https://user:password@acme.example:8443/a",
                "https://acme.example/b",
            ],
            vec!["https://ACME.EXAMPLE/a", "https://acme.example./b"],
            vec!["https://a.example.co.uk/a", "https://b.example.co.uk/b"],
            vec![
                "https://bücher.example/a",
                "https://xn--bcher-kva.example/b",
            ],
            vec!["https://192.0.2.1/a", "http://192.0.2.1:8080/b"],
            vec!["https://[2001:db8::1]/a", "http://[2001:0db8:0:0::1]/b"],
        ] {
            let sources: Vec<_> = urls.iter().map(|u| source(u)).collect();
            assert_eq!(
                independent_sources(&sources, &BTreeSet::new()),
                1,
                "{urls:?}"
            );
        }
        for url in [
            "not a URL",
            "https://",
            "https://example",
            "mailto:reader@acme.example",
        ] {
            assert_eq!(
                independent_sources(&[source(url)], &BTreeSet::new()),
                0,
                "{url}"
            );
        }
        assert_eq!(
            independent_sources(
                &[
                    source("https://acme.example/a"),
                    source("https://other.example/b")
                ],
                &BTreeSet::new()
            ),
            2
        );
        assert_eq!(
            independent_sources(
                &[source("https://192.0.2.1/a"), source("https://192.0.2.2/b")],
                &BTreeSet::new()
            ),
            2
        );
    }

    #[test]
    fn guards_independent_sources_count_only_resolvable_canonical_refs_without_urls() {
        let reference: Ref = "C-1".parse().unwrap();
        let mut cited = source("not a URL");
        cited.reference = Some(reference.clone());
        let refs = BTreeSet::from([reference]);
        assert_eq!(independent_sources(&[cited.clone()], &refs), 0);
        cited.url = None;
        let mut unknown = cited.clone();
        unknown.reference = Some("C-2".parse().unwrap());
        assert_eq!(
            independent_sources(&[cited.clone(), cited, unknown], &refs),
            1
        );
    }
}
