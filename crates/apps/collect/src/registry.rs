//! The registry check at the edge (PRD-07 PA-FR-09 and PA-FR-10, ADR-0061 "As built (DT6b)"):
//! the event registry in the config snapshot decides each event's `schema_status`, whether it is
//! dropped (a blocked event, or an unplanned event or violation in a strict namespace) and which
//! `pii` properties are removed or hashed. Plain synchronous code over the snapshot; the
//! pipeline calls [`check`] once per stored event.

use std::collections::BTreeMap;

use hmac::{Hmac, Mac};
use serde_json::{Map, Value};
use sha2::Sha256;
use wrapt_analytics_api::{
    EventStatus, PiiClass, PiiRule, PropertyType, RegistryEvent, RegistryProperty,
    SnapshotRegistry, is_reserved_event,
};
use wrapt_analytics_ingest::rows::enums;

use crate::consent::DropReason;

/// The rule a violating event broke.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Violation {
    /// A required property is missing or `null`.
    MissingRequired,
    /// A value has the wrong type.
    TypeMismatch,
    /// A value is not among the allowed values.
    ValueNotAllowed,
}

impl Violation {
    /// The stable name used in counters and as the first half of `schema_reason`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingRequired => "missing_required",
            Self::TypeMismatch => "type_mismatch",
            Self::ValueNotAllowed => "value_not_allowed",
        }
    }
}

/// What happened to one `pii` property.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PiiAction {
    /// The event.
    pub event: String,
    /// The property.
    pub property: String,
    /// `removed` or `hashed`.
    pub action: &'static str,
}

/// The verdict on one event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    /// `SCHEMA_PLANNED`, `SCHEMA_UNPLANNED` or `SCHEMA_VIOLATION`.
    pub status: i8,
    /// For a violation, `<rule>:<property>`; empty otherwise.
    pub reason: String,
    /// The violated rule, for the counters.
    pub violation: Option<Violation>,
    /// Why the event is not stored, when it is not.
    pub drop: Option<DropReason>,
    /// The `pii` properties removed or hashed.
    pub pii: Vec<PiiAction>,
}

impl Verdict {
    fn plain(status: i8) -> Self {
        Self {
            status,
            reason: String::new(),
            violation: None,
            drop: None,
            pii: Vec::new(),
        }
    }
}

/// The registry of the property's namespace, when the snapshot has one.
#[must_use]
pub fn registry_of<'a>(
    snapshot: &'a wrapt_analytics_api::CollectSnapshot,
    namespace: &str,
) -> Option<&'a SnapshotRegistry> {
    snapshot.registry.iter().find(|r| r.namespace == namespace)
}

/// Checks one event against the namespace's registry and applies its PII rules to `props`.
///
/// * A namespace without a registry has no plan: every event is `unplanned` (as before the
///   registry existed).
/// * In a namespace with a registry, system events (`$`-prefixed, `experiment_exposure`) are
///   planned and unchecked; an unknown event and a `draft` one are `unplanned`.
/// * A `blocked` event, or a deprecated one past its `block_after`, is dropped.
/// * An active or deprecated event whose properties break the definition is a `violation`
///   with the first broken rule as its reason.
/// * In strict mode an unplanned event and a violation are dropped too.
#[must_use]
pub fn check(
    registry: Option<&SnapshotRegistry>,
    namespace: &str,
    event: &str,
    props: &mut Map<String, Value>,
    now: jiff::Timestamp,
    pepper: Option<&[u8]>,
) -> Verdict {
    let Some(registry) = registry else {
        return Verdict::plain(enums::SCHEMA_UNPLANNED);
    };
    if is_reserved_event(event) {
        return Verdict::plain(enums::SCHEMA_PLANNED);
    }
    let unplanned = |strict: bool| {
        let mut v = Verdict::plain(enums::SCHEMA_UNPLANNED);
        if strict {
            v.drop = Some(DropReason::SchemaUnplanned);
        }
        v
    };
    let Some(def) = registry.events.iter().find(|e| e.name == event) else {
        return unplanned(registry.strict);
    };
    let blocked = def.status == EventStatus::Blocked
        || (def.status == EventStatus::Deprecated
            && def.block_after.is_some_and(|t| t.as_jiff() <= now));
    if blocked {
        let mut v = Verdict::plain(enums::SCHEMA_UNPLANNED);
        v.drop = Some(DropReason::EventBlocked);
        return v;
    }
    let mut verdict = if def.status == EventStatus::Draft {
        unplanned(registry.strict)
    } else {
        validate(def, registry.strict, props)
    };
    if verdict.drop.is_none() {
        verdict.pii = apply_pii(namespace, event, &def.properties, props, pepper);
    }
    verdict
}

fn validate(def: &RegistryEvent, strict: bool, props: &Map<String, Value>) -> Verdict {
    for p in &def.properties {
        let value = props.get(&p.name).filter(|v| !v.is_null());
        let broken = match value {
            None if p.required => Some(Violation::MissingRequired),
            None => None,
            Some(v) if !has_type(p.value_type, v) => Some(Violation::TypeMismatch),
            Some(v) if !allowed(p, v) => Some(Violation::ValueNotAllowed),
            Some(_) => None,
        };
        if let Some(rule) = broken {
            let mut v = Verdict::plain(enums::SCHEMA_VIOLATION);
            v.reason = format!("{}:{}", rule.as_str(), p.name);
            v.violation = Some(rule);
            if strict {
                v.drop = Some(DropReason::SchemaViolation);
            }
            return v;
        }
    }
    Verdict::plain(enums::SCHEMA_PLANNED)
}

fn has_type(kind: PropertyType, value: &Value) -> bool {
    match kind {
        PropertyType::String => value.is_string(),
        PropertyType::Number => value.is_number(),
        PropertyType::Boolean => value.is_boolean(),
        PropertyType::Datetime => value
            .as_str()
            .is_some_and(|s| s.parse::<jiff::Timestamp>().is_ok()),
        PropertyType::StringArray => value
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string)),
    }
}

/// A scalar as the text an allowed-values list is compared with.
fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn allowed(property: &RegistryProperty, value: &Value) -> bool {
    if property.allowed_values.is_empty() {
        return true;
    }
    let listed = |v: &Value| scalar_text(v).is_some_and(|t| property.allowed_values.contains(&t));
    match value {
        Value::Array(items) => items.iter().all(listed),
        other => listed(other),
    }
}

/// Removes or hashes the `pii` properties present in `props`.
fn apply_pii(
    namespace: &str,
    event: &str,
    declared: &[RegistryProperty],
    props: &mut Map<String, Value>,
    pepper: Option<&[u8]>,
) -> Vec<PiiAction> {
    let mut out = Vec::new();
    for p in declared.iter().filter(|p| p.pii_class == PiiClass::Pii) {
        let Some(current) = props.get(&p.name) else {
            continue;
        };
        if current.is_null() {
            continue;
        }
        let action = match (p.pii_rule, hash_value(pepper, namespace, &p.name, current)) {
            (PiiRule::Hash, Some(hashed)) => {
                props.insert(p.name.clone(), Value::String(hashed));
                "hashed"
            }
            // `remove`, and `hash` without a pepper: fail closed, never an unkeyed hash.
            _ => {
                props.remove(&p.name);
                "removed"
            }
        };
        out.push(PiiAction {
            event: event.to_owned(),
            property: p.name.clone(),
            action,
        });
    }
    out
}

/// `h1:` and 32 hex digits of the HMAC-SHA256, keyed with the pepper (ADR-0019), of the
/// namespace, the property name and the value, each followed by a 0 byte: the same value hashes
/// alike in every event of a namespace, so it can be counted and joined, and no value is stored.
/// Without the key nobody can recompute it, so a dictionary of guesses does not reverse it.
/// `None` when the edge has no pepper (or an empty one): the caller then removes the value.
fn hash_value(
    pepper: Option<&[u8]>,
    namespace: &str,
    property: &str,
    value: &Value,
) -> Option<String> {
    use std::fmt::Write as _;
    let key = pepper.filter(|p| !p.is_empty())?;
    let text = scalar_text(value).unwrap_or_else(|| value.to_string());
    let mut mac = Hmac::<Sha256>::new_from_slice(key).ok()?;
    for part in [namespace, property, &text] {
        mac.update(part.as_bytes());
        mac.update(&[0]);
    }
    let digest = mac.finalize().into_bytes();
    let mut out = String::from("h1:");
    for byte in &digest[..16] {
        let _ = write!(out, "{byte:02x}");
    }
    Some(out)
}

/// Registry counters of a request: schema statuses, violations by rule and `pii` actions.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SchemaCounts {
    /// Stored events stamped `planned`.
    pub planned: u64,
    /// Stored events stamped `unplanned`.
    pub unplanned: u64,
    /// Stored events stamped `violation`, by rule.
    pub violations: BTreeMap<&'static str, u64>,
    /// `pii` properties removed or hashed, per event, property and action.
    pub pii: BTreeMap<PiiAction, u64>,
}

impl SchemaCounts {
    /// Counts one checked event. Events dropped in strict mode count too (they were planned,
    /// unplanned or violations before being dropped); blocked events only as drops.
    pub fn record(&mut self, verdict: &Verdict) {
        if verdict.drop == Some(DropReason::EventBlocked) {
            return;
        }
        match (verdict.status, verdict.violation) {
            (enums::SCHEMA_PLANNED, _) => self.planned += 1,
            (enums::SCHEMA_VIOLATION, Some(rule)) => {
                *self.violations.entry(rule.as_str()).or_insert(0) += 1;
            }
            _ => self.unplanned += 1,
        }
        for action in &verdict.pii {
            *self.pii.entry(action.clone()).or_insert(0) += 1;
        }
    }
}
