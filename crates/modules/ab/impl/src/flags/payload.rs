//! The payload compiler (plan D10, ADR-0071 section 5): a pure function from what the registry
//! holds for one SDK client to the JSON document DT9's SDKs read (payload format v1).
//!
//! Rule order per flag: the kill rule when the flag is killed in the client's environment, then
//! the stored rules in position order (hand `force` and `rollout` rules, then experiment rules
//! of running experiments, or the `force` rules a stopped or shipped experiment left behind).
//! While an experiment runs on a flag, the flag's `defaultValue` is the control arm's value, so
//! units outside the experiment get the control (DT9 contract).

use serde_json::{Map, Number, Value, json};
use uuid::Uuid;

/// Whether the client's payload is public.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClientKind {
    /// Shipped to browsers: only `browser_visible` flags, only evaluation fields.
    Browser,
    /// Read by servers: every active flag.
    Server,
}

impl ClientKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Browser => "browser",
            Self::Server => "server",
        }
    }
}

/// An arm of a running experiment.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ArmInput {
    /// `A` to `D`.
    pub(crate) key: String,
    /// The value the flag serves in this arm.
    pub(crate) value: Value,
    /// The share of the enrolled units.
    pub(crate) weight: f64,
    pub(crate) is_control: bool,
}

/// A layer slice.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NamespaceInput {
    pub(crate) layer_key: String,
    pub(crate) start: f64,
    pub(crate) end: f64,
}

/// A running experiment as the compiler needs it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ExperimentInput {
    /// `AB-n`.
    pub(crate) key: String,
    pub(crate) id: Uuid,
    /// `visitor`, `user` or `account`.
    pub(crate) unit_type: String,
    /// The current phase number (1-based).
    pub(crate) phase: i64,
    /// The current phase's 16-hex salt.
    pub(crate) salt: String,
    pub(crate) arms: Vec<ArmInput>,
    pub(crate) coverage: f64,
    /// The effective targeting condition (audience or inline); `None` for everyone.
    pub(crate) condition: Option<Value>,
    pub(crate) namespace: Option<NamespaceInput>,
    pub(crate) sticky_bucketing: bool,
}

/// One stored rule, in order.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RuleInput {
    /// Everyone (matching the condition) gets `value`.
    Force {
        condition: Option<Value>,
        value: Value,
    },
    /// `coverage` of the matching units get `value`.
    Rollout {
        condition: Option<Value>,
        value: Value,
        coverage: f64,
    },
    /// A running experiment.
    Experiment(Box<ExperimentInput>),
}

/// A flag in the client's environment.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FlagInput {
    pub(crate) key: String,
    pub(crate) default_value: Value,
    pub(crate) browser_visible: bool,
    /// The kill value when the flag is killed in the client's environment.
    pub(crate) kill: Option<Value>,
    pub(crate) rules: Vec<RuleInput>,
}

/// Everything one payload is compiled from.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CompileInput {
    pub(crate) client_key: String,
    pub(crate) kind: ClientKind,
    pub(crate) payload_version: i64,
    /// Active flags only (archived ones are left out by the caller).
    pub(crate) flags: Vec<FlagInput>,
}

/// The attribute an experiment of this unit type hashes.
pub(crate) fn hash_attribute(unit_type: &str) -> &'static str {
    match unit_type {
        "user" => "user_id",
        "account" => "account_id",
        _ => "visitor_id",
    }
}

/// A JSON number that prints as an integer when it is one (`1`, not `1.0`).
#[allow(clippy::cast_possible_truncation)]
fn num(x: f64) -> Value {
    if x.is_finite() && x.fract() == 0.0 && x.abs() < 9_007_199_254_740_992.0 {
        Value::Number(Number::from(x as i64))
    } else {
        Number::from_f64(x).map_or(Value::Null, Value::Number)
    }
}

fn with_condition(mut rule: Map<String, Value>, condition: Option<&Value>) -> Map<String, Value> {
    if let Some(c) = condition.filter(|c| c.as_object().is_none_or(|o| !o.is_empty())) {
        rule.insert("condition".to_owned(), c.clone());
    }
    rule
}

/// The `hashAttribute` of a hand rollout: the visitor in a browser, the user on a server.
const fn rollout_attribute(kind: ClientKind) -> &'static str {
    match kind {
        ClientKind::Browser => "visitor_id",
        ClientKind::Server => "user_id",
    }
}

fn experiment_rule(e: &ExperimentInput) -> Value {
    let mut rule = Map::new();
    rule.insert("key".into(), json!(e.key));
    rule.insert("seed".into(), json!(e.salt));
    rule.insert("hashVersion".into(), json!(2));
    rule.insert("hashAttribute".into(), json!(hash_attribute(&e.unit_type)));
    rule.insert(
        "variations".into(),
        Value::Array(e.arms.iter().map(|a| a.value.clone()).collect()),
    );
    rule.insert(
        "weights".into(),
        Value::Array(e.arms.iter().map(|a| num(a.weight)).collect()),
    );
    rule.insert("coverage".into(), num(e.coverage));
    rule.insert(
        "meta".into(),
        Value::Array(e.arms.iter().map(|a| json!({"key": a.key})).collect()),
    );
    let rule = with_condition(rule, e.condition.as_ref());
    let mut rule = rule;
    if let Some(ns) = &e.namespace {
        rule.insert(
            "namespace".into(),
            json!([ns.layer_key, num(ns.start), num(ns.end)]),
        );
    }
    rule.insert("disableStickyBucketing".into(), json!(!e.sticky_bucketing));
    rule.insert("bucketVersion".into(), json!(e.phase));
    Value::Object(rule)
}

fn control_value(e: &ExperimentInput) -> Option<&Value> {
    e.arms.iter().find(|a| a.is_control).map(|a| &a.value)
}

/// Compiles the payload of one client: DT9's format v1.
pub(crate) fn compile(input: &CompileInput) -> Value {
    let mut features = Map::new();
    let mut experiments = Map::new();
    for flag in &input.flags {
        if input.kind == ClientKind::Browser && !flag.browser_visible {
            continue;
        }
        let mut rules: Vec<Value> = Vec::new();
        if let Some(kill) = &flag.kill {
            rules.push(json!({"id": "kill", "force": kill}));
        }
        let mut default_value = flag.default_value.clone();
        for rule in &flag.rules {
            match rule {
                RuleInput::Force { condition, value } => {
                    let mut r = Map::new();
                    r.insert("force".into(), value.clone());
                    rules.push(Value::Object(with_condition(r, condition.as_ref())));
                }
                RuleInput::Rollout {
                    condition,
                    value,
                    coverage,
                } => {
                    let mut r = Map::new();
                    r.insert("force".into(), value.clone());
                    r.insert("coverage".into(), num(*coverage));
                    r.insert("seed".into(), json!(flag.key));
                    r.insert("hashVersion".into(), json!(2));
                    r.insert("hashAttribute".into(), json!(rollout_attribute(input.kind)));
                    rules.push(Value::Object(with_condition(r, condition.as_ref())));
                }
                RuleInput::Experiment(e) => {
                    if let Some(control) = control_value(e) {
                        default_value = control.clone();
                    }
                    rules.push(experiment_rule(e));
                    experiments.insert(
                        e.key.clone(),
                        json!({"id": e.id, "unit_type": e.unit_type, "phase": e.phase}),
                    );
                }
            }
        }
        features.insert(
            flag.key.clone(),
            json!({"defaultValue": default_value, "rules": rules}),
        );
    }
    json!({
        "format": 1,
        "client_key": input.client_key,
        "kind": input.kind.as_str(),
        "payload_version": input.payload_version.to_string(),
        "features": features,
        "experiments": experiments,
    })
}

#[cfg(test)]
#[path = "payload_tests.rs"]
mod tests;
