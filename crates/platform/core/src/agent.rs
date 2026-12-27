//! What an agent grant carries (ADR-0009, ADR-0012): toolsets, write policies and the resource
//! limit. Plain data, no IO; `wrapt-identity` fills it, `wrapt-authz` and the MCP gateway read
//! it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::de::{self, Deserializer};
use serde::ser::{SerializeMap, Serializer};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::principal::{Scope, limit_peers};
use crate::refs::Ref;

/// ADR-0012's toolset ids, in registry order. `wrapt-mcp-api` tests that its `Toolset::id()`
/// values equal this list, so identity can validate a grant without a service dependency.
pub const TOOLSET_IDS: &[&str] = &[
    "core",
    "tasks",
    "tasks-write",
    "notes",
    "notes-write",
    "meetings",
    "meetings-write",
    "threads",
    "threads-write",
    "loops",
    "loops-write",
    "web",
    "web-write",
    "product",
    "product-write",
    "product-sql",
    "ab",
    "ab-write",
    "revenue",
    "revenue-write",
    "crm",
    "crm-write",
    "boards",
    "boards-write",
    "campaigns",
    "campaigns-write",
    "campaigns-partners",
    "outreach",
    "outreach-write",
    "inbox",
    "review",
    "comments",
    "internet",
];

/// Why a plugin toolset id was refused by [`register_plugin_toolset`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadToolsetId;

impl fmt::Display for BadToolsetId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a plugin toolset id is `<plugin>.<toolset>`: lowercase letters, digits and `-` in each segment, and the plugin segment is not a built-in toolset id")
    }
}

fn plugin_toolsets() -> &'static std::sync::Mutex<BTreeSet<&'static str>> {
    static REGISTRY: std::sync::OnceLock<std::sync::Mutex<BTreeSet<&'static str>>> =
        std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| std::sync::Mutex::new(BTreeSet::new()))
}

fn is_segment(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Whether `id` has the form of a plugin toolset id, `<plugin>.<toolset>`: two non-empty
/// segments of `[a-z0-9-]`, the plugin segment not equal to a built-in toolset id.
#[must_use]
pub fn is_plugin_toolset_id(id: &str) -> bool {
    id.split_once('.').is_some_and(|(plugin, toolset)| {
        is_segment(plugin) && is_segment(toolset) && !TOOLSET_IDS.contains(&plugin)
    })
}

/// Registers a plugin toolset id at startup and returns its interned `'static` form (leaked once
/// per distinct id). Idempotent.
///
/// # Errors
/// [`BadToolsetId`] when `id` is not of the form `<plugin>.<toolset>` (see
/// [`is_plugin_toolset_id`]).
pub fn register_plugin_toolset(id: &str) -> Result<&'static str, BadToolsetId> {
    if !is_plugin_toolset_id(id) {
        return Err(BadToolsetId);
    }
    let mut set = plugin_toolsets()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(known) = set.get(id) {
        return Ok(known);
    }
    let leaked: &'static str = Box::leak(id.to_owned().into_boxed_str());
    set.insert(leaked);
    Ok(leaked)
}

/// The interned form of a registered plugin toolset id.
#[must_use]
pub fn registered_plugin_toolset(id: &str) -> Option<&'static str> {
    plugin_toolsets()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(id)
        .copied()
}

/// Whether `id` is a built-in toolset ([`TOOLSET_IDS`]) or a registered plugin toolset: the
/// check a grant's toolset list passes.
#[must_use]
pub fn is_known_toolset(id: &str) -> bool {
    TOOLSET_IDS.contains(&id) || registered_plugin_toolset(id).is_some()
}

/// A confidence in `0.0..=1.0`, stored in thousandths so the principal stays `Eq` and `Hash`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Confidence(u16);

impl Confidence {
    /// From thousandths; `None` above 1000.
    #[must_use]
    pub const fn from_thousandths(t: u16) -> Option<Self> {
        if t <= 1000 { Some(Self(t)) } else { None }
    }

    /// From a fraction, rounded to the nearest thousandth; `None` when not finite or outside
    /// `0.0..=1.0`.
    #[must_use]
    pub fn from_f64(v: f64) -> Option<Self> {
        if !v.is_finite() || !(0.0..=1.0).contains(&v) {
            return None;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let t = (v * 1000.0).round() as u16;
        Self::from_thousandths(t)
    }

    /// The value in thousandths.
    #[must_use]
    pub const fn thousandths(self) -> u16 {
        self.0
    }

    /// The value as a fraction.
    #[must_use]
    pub fn as_f64(self) -> f64 {
        f64::from(self.0) / 1000.0
    }
}

/// What happens to an agent's write for a scope (ADR-0009 write policies).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PolicyMode {
    /// Apply at once.
    Direct,
    /// Apply when the reported confidence reaches the bound, else propose.
    DirectAbove {
        /// The lowest confidence that applies directly.
        min_confidence: Confidence,
    },
    /// Propose for human review.
    Review,
    /// Refuse.
    Deny,
    /// Record the intent without changing anything.
    RecordOnly,
}

impl PolicyMode {
    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::DirectAbove { .. } => "direct_above",
            Self::Review => "review",
            Self::Deny => "deny",
            Self::RecordOnly => "record_only",
        }
    }
}

/// The key of a write policy: one scope, or `*` for every other write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PolicyKey {
    /// `*`.
    Any,
    /// A scope such as `crm:write`.
    Scope(Scope),
}

impl fmt::Display for PolicyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Any => f.write_str("*"),
            Self::Scope(s) => write!(f, "{s}"),
        }
    }
}

/// A policy document that cannot be parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PolicyError {
    /// The key is neither `*` nor a scope.
    #[error("invalid policy key `{0}`")]
    BadKey(String),
    /// The mode is not one of `direct`, `direct_above`, `review`, `deny`, `record_only`.
    #[error("unknown policy mode `{0}`")]
    UnknownMode(String),
    /// `direct_above` without a `min_confidence`.
    #[error("direct_above needs min_confidence")]
    MissingConfidence,
    /// `min_confidence` outside `0..=1`, not a number, or given for another mode.
    #[error("invalid min_confidence")]
    BadConfidence,
}

/// An agent's write policies, keyed by scope or `*`.
///
/// JSON shape (ADR-0009): `{"crm:write": {"mode": "direct_above", "min_confidence": 0.8,
/// "guards": {...}}, "*": {"mode": "deny"}}`. `guards` are read and dropped here: identity keeps
/// them in its row for ADR-0090's evaluator.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct WritePolicies(BTreeMap<PolicyKey, PolicyMode>);

impl WritePolicies {
    /// No policies: every write is `review`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the policy for a key.
    #[must_use]
    pub fn with(mut self, key: PolicyKey, mode: PolicyMode) -> Self {
        self.0.insert(key, mode);
        self
    }

    /// The mode for `scope`: its own entry, else `*`, else `Review` (ADR-0012's default).
    #[must_use]
    pub fn get(&self, scope: &Scope) -> PolicyMode {
        self.0
            .get(&PolicyKey::Scope(*scope))
            .or_else(|| self.0.get(&PolicyKey::Any))
            .copied()
            .unwrap_or(PolicyMode::Review)
    }

    /// The entries, in key order.
    pub fn iter(&self) -> impl Iterator<Item = (&PolicyKey, &PolicyMode)> {
        self.0.iter()
    }

    /// How many entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPolicy {
    mode: String,
    #[serde(default)]
    min_confidence: Option<serde_json::Number>,
    #[serde(default)]
    #[allow(dead_code)]
    guards: Option<de::IgnoredAny>,
}

impl RawPolicy {
    fn into_mode(self) -> Result<PolicyMode, PolicyError> {
        let bound = self
            .min_confidence
            .map(|n| {
                n.as_f64()
                    .and_then(Confidence::from_f64)
                    .ok_or(PolicyError::BadConfidence)
            })
            .transpose()?;
        let mode = match (self.mode.as_str(), bound) {
            ("direct_above", Some(min_confidence)) => PolicyMode::DirectAbove { min_confidence },
            ("direct_above", None) => return Err(PolicyError::MissingConfidence),
            (_, Some(_)) => return Err(PolicyError::BadConfidence),
            ("direct", None) => PolicyMode::Direct,
            ("review", None) => PolicyMode::Review,
            ("deny", None) => PolicyMode::Deny,
            ("record_only", None) => PolicyMode::RecordOnly,
            (other, None) => return Err(PolicyError::UnknownMode(other.to_owned())),
        };
        Ok(mode)
    }
}

impl Serialize for WritePolicies {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut map = s.serialize_map(Some(self.0.len()))?;
        for (key, mode) in &self.0 {
            let value = match mode {
                PolicyMode::DirectAbove { min_confidence } => serde_json::json!({
                    "mode": mode.as_str(),
                    "min_confidence": min_confidence.as_f64(),
                }),
                other => serde_json::json!({ "mode": other.as_str() }),
            };
            map.serialize_entry(&key.to_string(), &value)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for WritePolicies {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = BTreeMap::<String, RawPolicy>::deserialize(d)?;
        let mut out = BTreeMap::new();
        for (key, policy) in raw {
            let k = if key == "*" {
                PolicyKey::Any
            } else {
                PolicyKey::Scope(
                    key.parse::<Scope>()
                        .map_err(|_| de::Error::custom(PolicyError::BadKey(key.clone())))?,
                )
            };
            out.insert(k, policy.into_mode().map_err(de::Error::custom)?);
        }
        Ok(Self(out))
    }
}

/// One entity a grant is limited to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LimitedEntity {
    /// The owning module's name.
    pub module: String,
    /// The entity id (the same in the module table and `graph.entity`).
    pub id: Uuid,
    /// The human reference, for display and audit.
    pub reference: Ref,
}

/// The entities a grant may see and act on (ADR-0009 `resource_limit`): in every module that one
/// of them belongs to, only the listed entities; other modules are governed by scopes alone.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct ResourceLimit(BTreeSet<LimitedEntity>);

impl ResourceLimit {
    /// A limit over the entities.
    #[must_use]
    pub fn new(entities: impl IntoIterator<Item = LimitedEntity>) -> Self {
        Self(entities.into_iter().collect())
    }

    /// The entities, in order.
    pub fn entities(&self) -> impl Iterator<Item = &LimitedEntity> {
        self.0.iter()
    }

    /// Whether no entity is listed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether an entry belongs to `module`'s limit group: the module itself or its peer
    /// ([`limit_peers`], ADR-0126 section 9: `crm` and `directory` limit each other).
    fn in_group(entry: &LimitedEntity, module: &str) -> bool {
        entry.module == module || limit_peers(module).contains(&entry.module.as_str())
    }

    /// Whether the limit names `module`, or the module it shares a limit group with.
    #[must_use]
    pub fn limits(&self, module: &str) -> bool {
        self.0.iter().any(|e| Self::in_group(e, module))
    }

    /// Whether the entity may be reached: its module is not limited, or it is listed.
    #[must_use]
    pub fn allows(&self, module: &str, id: Uuid) -> bool {
        !self.limits(module)
            || self
                .0
                .iter()
                .any(|e| Self::in_group(e, module) && e.id == id)
    }

    /// The limited modules, sorted and deduplicated; a limit group counts as all its members.
    #[must_use]
    pub fn modules(&self) -> Vec<String> {
        let mut set: BTreeSet<&str> = BTreeSet::new();
        for e in &self.0 {
            set.insert(e.module.as_str());
            set.extend(limit_peers(&e.module));
        }
        set.into_iter().map(str::to_owned).collect()
    }

    /// Every listed id, sorted and deduplicated.
    #[must_use]
    pub fn ids(&self) -> Vec<Uuid> {
        let set: BTreeSet<Uuid> = self.0.iter().map(|e| e.id).collect();
        set.into_iter().collect()
    }

    /// The ids listed under `module`, sorted.
    #[must_use]
    pub fn ids_for(&self, module: &str) -> Vec<Uuid> {
        let set: BTreeSet<Uuid> = self
            .0
            .iter()
            .filter(|e| Self::in_group(e, module))
            .map(|e| e.id)
            .collect();
        set.into_iter().collect()
    }
}

#[derive(Serialize, Deserialize)]
struct RawEntity {
    #[serde(rename = "ref")]
    reference: String,
    module: String,
    id: Uuid,
}

impl Serialize for ResourceLimit {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.0.iter().map(|e| RawEntity {
            reference: e.reference.to_string(),
            module: e.module.clone(),
            id: e.id,
        }))
    }
}

impl<'de> Deserialize<'de> for ResourceLimit {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = Vec::<RawEntity>::deserialize(d)?;
        raw.into_iter()
            .map(|e| {
                Ok(LimitedEntity {
                    reference: e.reference.parse().map_err(de::Error::custom)?,
                    module: e.module,
                    id: e.id,
                })
            })
            .collect::<Result<BTreeSet<_>, D::Error>>()
            .map(Self)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn scope(s: &str) -> Scope {
        s.parse().unwrap()
    }

    fn entity(module: &str, n: u128, reference: &str) -> LimitedEntity {
        LimitedEntity {
            module: module.to_owned(),
            id: Uuid::from_u128(n),
            reference: reference.parse().unwrap(),
        }
    }

    #[test]
    fn toolset_ids_are_adr_0012s_in_order() {
        assert_eq!(TOOLSET_IDS.len(), 33);
        assert_eq!(TOOLSET_IDS[0], "core");
        assert_eq!(TOOLSET_IDS[15], "product-sql");
        assert_eq!(
            TOOLSET_IDS[24..27],
            ["campaigns", "campaigns-write", "campaigns-partners"]
        );
        assert_eq!(TOOLSET_IDS[27..29], ["outreach", "outreach-write"]);
        assert_eq!(TOOLSET_IDS[32], "internet");
        let unique: BTreeSet<_> = TOOLSET_IDS.iter().collect();
        assert_eq!(unique.len(), TOOLSET_IDS.len());
    }

    #[test]
    fn plugin_toolsets_register_and_validate() {
        assert!(!is_known_toolset("core.x"));
        for bad in [
            "nope",
            "Tasks",
            "demo.",
            ".x",
            "demo.read.extra",
            "Demo.read",
            "demo.Read",
            "tasks-write.x",
            "core.x",
            "demo.re_ad",
            "",
        ] {
            assert!(register_plugin_toolset(bad).is_err(), "{bad}");
            assert!(!is_known_toolset(bad), "{bad}");
        }
        assert!(!is_known_toolset("unit-demo.read"));
        let a = register_plugin_toolset("unit-demo.read").unwrap();
        let b = register_plugin_toolset("unit-demo.read").unwrap();
        assert!(std::ptr::eq(a, b), "interned once");
        assert!(is_known_toolset("unit-demo.read"));
        assert!(is_known_toolset("tasks-write"));
        assert!(!is_known_toolset("unit-demo.write"));
    }

    #[test]
    fn confidence_is_thousandths() {
        assert_eq!(Confidence::from_f64(0.8).unwrap().thousandths(), 800);
        assert_eq!(Confidence::from_f64(0.0).unwrap().thousandths(), 0);
        assert_eq!(Confidence::from_f64(1.0).unwrap().thousandths(), 1000);
        assert_eq!(Confidence::from_f64(0.8004).unwrap().thousandths(), 800);
        assert!(Confidence::from_f64(1.001).is_none());
        assert!(Confidence::from_f64(-0.1).is_none());
        assert!(Confidence::from_f64(f64::NAN).is_none());
        assert!(Confidence::from_thousandths(1001).is_none());
        assert!((Confidence::from_thousandths(250).unwrap().as_f64() - 0.25).abs() < 1e-9);
    }

    #[test]
    fn policies_parse_the_adr_shape_and_round_trip() {
        let doc = json!({
            "crm:write": {"mode": "direct_above", "min_confidence": 0.8, "guards": {"max": 3}},
            "tasks:write": {"mode": "review"},
            "notes:write": {"mode": "direct"},
            "meetings:write": {"mode": "record_only"},
            "*": {"mode": "deny"},
        });
        let p: WritePolicies = serde_json::from_value(doc).unwrap();
        assert_eq!(p.len(), 5);
        assert_eq!(
            p.get(&scope("crm:write")),
            PolicyMode::DirectAbove {
                min_confidence: Confidence::from_thousandths(800).unwrap()
            }
        );
        assert_eq!(p.get(&scope("tasks:write")), PolicyMode::Review);
        assert_eq!(p.get(&scope("notes:write")), PolicyMode::Direct);
        assert_eq!(p.get(&scope("meetings:write")), PolicyMode::RecordOnly);
        assert_eq!(p.get(&scope("loops:write")), PolicyMode::Deny);
        // Guards are dropped; the rest round trips.
        let out = serde_json::to_value(&p).unwrap();
        assert_eq!(
            out["crm:write"],
            json!({"mode": "direct_above", "min_confidence": 0.8})
        );
        assert_eq!(out["*"], json!({"mode": "deny"}));
        let back: WritePolicies = serde_json::from_value(out).unwrap();
        assert_eq!(back, p);
    }

    #[test]
    fn policies_fall_back_to_wildcard_then_review() {
        let none = WritePolicies::new();
        assert!(none.is_empty());
        assert_eq!(none.get(&scope("crm:write")), PolicyMode::Review);
        let some =
            WritePolicies::new().with(PolicyKey::Scope(scope("crm:write")), PolicyMode::Direct);
        assert_eq!(some.get(&scope("crm:write")), PolicyMode::Direct);
        assert_eq!(some.get(&scope("tasks:write")), PolicyMode::Review);
        let star = some.with(PolicyKey::Any, PolicyMode::Deny);
        assert_eq!(star.get(&scope("tasks:write")), PolicyMode::Deny);
        assert_eq!(star.get(&scope("crm:write")), PolicyMode::Direct);
    }

    #[test]
    fn policies_refuse_bad_documents() {
        for bad in [
            json!({"crm:write": {"mode": "yolo"}}),
            json!({"crm:write": {"mode": "direct_above"}}),
            json!({"crm:write": {"mode": "direct_above", "min_confidence": 1.5}}),
            json!({"crm:write": {"mode": "direct_above", "min_confidence": -0.1}}),
            json!({"crm:write": {"mode": "direct_above", "min_confidence": "high"}}),
            json!({"crm:write": {"mode": "direct", "min_confidence": 0.5}}),
            json!({"wiki:write": {"mode": "direct"}}),
            json!({"": {"mode": "direct"}}),
            json!({"**": {"mode": "direct"}}),
            json!({"crm:write": {}}),
            json!({"crm:write": "direct"}),
            json!({"crm:write": {"mode": "direct", "extra": 1}}),
            json!([]),
        ] {
            assert!(
                serde_json::from_value::<WritePolicies>(bad.clone()).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn resource_limit_queries() {
        let limit = ResourceLimit::new([
            entity("threads", 2, "TH-2"),
            entity("threads", 1, "TH-1"),
            entity("tasks", 9, "T-9"),
            entity("tasks", 1, "T-1"),
        ]);
        assert!(!limit.is_empty());
        assert!(limit.limits("threads") && limit.limits("tasks"));
        assert!(!limit.limits("notes"));
        assert_eq!(limit.modules(), ["tasks", "threads"]);
        assert_eq!(limit.ids().len(), 3, "ids are deduplicated");
        assert_eq!(
            limit.ids_for("threads"),
            [Uuid::from_u128(1), Uuid::from_u128(2)]
        );
        assert!(limit.ids_for("notes").is_empty());
        assert!(limit.allows("threads", Uuid::from_u128(2)));
        assert!(!limit.allows("threads", Uuid::from_u128(9)));
        assert!(
            limit.allows("notes", Uuid::from_u128(77)),
            "unlimited module"
        );
        assert!(ResourceLimit::default().allows("threads", Uuid::from_u128(1)));
    }

    #[test]
    fn crm_and_directory_are_one_limit_group() {
        // ADR-0126 section 9, DR5a: a limit on `P-`, `C-` or `D-` (stored as module `crm`) also
        // limits the Directory's view of the same people and organizations, in both directions.
        let (person, company, deal) = (
            Uuid::from_u128(0x10),
            Uuid::from_u128(0x11),
            Uuid::from_u128(0x12),
        );
        for stored in ["crm", "directory"] {
            for (id, key) in [(person, "P-1"), (company, "C-1"), (deal, "D-1")] {
                let limit = ResourceLimit::new([entity(stored, id.as_u128(), key)]);
                assert!(limit.limits("crm") && limit.limits("directory"), "{stored}");
                assert!(!limit.limits("tasks"));
                assert_eq!(limit.modules(), ["crm", "directory"].map(str::to_owned));
                for asked in ["crm", "directory"] {
                    assert_eq!(limit.ids_for(asked), [id], "{stored} {key} {asked}");
                    assert!(limit.allows(asked, id));
                    assert!(
                        !limit.allows(asked, Uuid::from_u128(0x99)),
                        "{stored} {asked}"
                    );
                }
                assert!(
                    limit.allows("tasks", Uuid::from_u128(0x99)),
                    "unrelated module"
                );
            }
        }
    }

    #[test]
    fn the_limit_group_leaves_other_modules_alone() {
        let limit = ResourceLimit::new([
            entity("tasks", 1, "T-1"),
            entity("crm", 2, "P-2"),
            entity("notes", 3, "N-3"),
        ]);
        assert_eq!(
            limit.modules(),
            ["crm", "directory", "notes", "tasks"].map(str::to_owned)
        );
        assert_eq!(limit.ids_for("tasks"), [Uuid::from_u128(1)]);
        assert_eq!(limit.ids_for("directory"), [Uuid::from_u128(2)]);
        assert!(!limit.limits("campaigns"));
        assert!(!limit.allows("tasks", Uuid::from_u128(2)));
        assert!(!limit.allows("directory", Uuid::from_u128(1)));
    }

    #[test]
    fn resource_limit_serde_uses_the_grant_row_shape() {
        let id = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0012);
        let doc = json!([{"ref": "TH-12", "module": "threads", "id": id}]);
        let limit: ResourceLimit = serde_json::from_value(doc.clone()).unwrap();
        assert_eq!(limit.ids(), [id]);
        assert_eq!(serde_json::to_value(&limit).unwrap(), doc);
        assert!(
            serde_json::from_value::<ResourceLimit>(
                json!([{"ref": "!!", "module": "threads", "id": id}])
            )
            .is_err()
        );
    }
}
