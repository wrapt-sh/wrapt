//! The event registry (PRD-07 PA-FR-07 to PA-FR-13, plan DT6 I2): event definitions with typed
//! properties per identity namespace, the tracking plan's history and the strict flag, the
//! service trait other crates call, and the naming rules every caller shares.
//!
//! Callers: the REST routes, DT6b's C8 `ApplyHandler` `product.event_definition` (the agent tool
//! `product.propose_event`) and the later `web.define_event` all create and change definitions
//! through [`RegistryService`]; none of them writes the tables.

use async_trait::async_trait;
use garde::Validate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Ctx, FieldError, Timestamp, Version};

use crate::AnalyticsError;
use crate::snapshot::RegistryEvent;

/// The longest event name.
pub const MAX_EVENT_NAME: usize = 64;
/// The most properties one event may declare.
pub const MAX_EVENT_PROPERTIES: usize = 100;
/// The most allowed values one property may list.
pub const MAX_ALLOWED_VALUES: usize = 100;
/// Events with these names need no definition: they are part of the platform's wire contract
/// (ADR-0061, PA-FR-07). Every `$`-prefixed name is reserved as well.
pub const RESERVED_EVENTS: [&str; 1] = ["experiment_exposure"];

/// Whether an event is a system event that no registry entry may be made for.
#[must_use]
pub fn is_reserved_event(name: &str) -> bool {
    name.starts_with('$') || RESERVED_EVENTS.contains(&name)
}

/// Event names are `object_action`: lower snake case with at least two segments (PA-FR-07).
#[must_use]
pub fn valid_event_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_EVENT_NAME {
        return false;
    }
    let mut count = 0;
    for segment in name.split('_') {
        let mut chars = segment.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        let head_ok = if count == 0 {
            first.is_ascii_lowercase()
        } else {
            first.is_ascii_lowercase() || first.is_ascii_digit()
        };
        if !head_ok || !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) {
            return false;
        }
        count += 1;
    }
    count >= 2
}

/// Property names are lower snake case and start with a letter: `$` and `_` prefixes are
/// reserved (PA-FR-07).
#[must_use]
pub fn valid_property_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && name.len() <= 64
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The status of an event definition (PA-FR-08).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EventStatus {
    /// Proposed and not reviewed: its events are stored as `unplanned`.
    Draft,
    /// In use: its events are checked against its properties.
    Active,
    /// Still checked and queryable, with warnings on dependants; may be blocked after a date.
    Deprecated,
    /// Its events are dropped at the edge and counted.
    Blocked,
}

impl EventStatus {
    /// The wire and database text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Active => "active",
            Self::Deprecated => "deprecated",
            Self::Blocked => "blocked",
        }
    }

    /// Parses the wire and database text.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "draft" => Self::Draft,
            "active" => Self::Active,
            "deprecated" => Self::Deprecated,
            "blocked" => Self::Blocked,
            _ => return None,
        })
    }
}

/// Where an event is emitted from (informational; the edge does not enforce it).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum EventSource {
    /// Any source.
    #[default]
    Any,
    /// The browser tracker.
    Web,
    /// A mobile or desktop app SDK.
    App,
    /// A server SDK.
    Server,
    /// The CLI.
    Cli,
    /// An import.
    Import,
}

impl EventSource {
    /// The wire and database text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Web => "web",
            Self::App => "app",
            Self::Server => "server",
            Self::Cli => "cli",
            Self::Import => "import",
        }
    }

    /// Parses the wire and database text.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "any" => Self::Any,
            "web" => Self::Web,
            "app" => Self::App,
            "server" => Self::Server,
            "cli" => Self::Cli,
            "import" => Self::Import,
            _ => return None,
        })
    }
}

/// The type of a property (PA-FR-08).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, JsonSchema)]
pub enum PropertyType {
    /// A string.
    #[serde(rename = "string")]
    String,
    /// A JSON number.
    #[serde(rename = "number")]
    Number,
    /// A boolean.
    #[serde(rename = "boolean")]
    Boolean,
    /// An RFC 3339 timestamp in a string.
    #[serde(rename = "datetime")]
    Datetime,
    /// An array of strings.
    #[serde(rename = "string[]")]
    StringArray,
}

impl PropertyType {
    /// The wire and database text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Datetime => "datetime",
            Self::StringArray => "string[]",
        }
    }

    /// Parses the wire and database text.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "string" => Self::String,
            "number" => Self::Number,
            "boolean" => Self::Boolean,
            "datetime" => Self::Datetime,
            "string[]" => Self::StringArray,
            _ => return None,
        })
    }
}

/// The PII class of a property (PA-FR-08).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PiiClass {
    /// No personal data.
    #[default]
    None,
    /// An identifier that is not personal by itself.
    Pseudonymous,
    /// Personal data: the edge removes or hashes the value ([`PiiRule`], PA-FR-10).
    Pii,
}

impl PiiClass {
    /// The wire and database text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Pseudonymous => "pseudonymous",
            Self::Pii => "pii",
        }
    }

    /// Parses the wire and database text.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "none" => Self::None,
            "pseudonymous" => Self::Pseudonymous,
            "pii" => Self::Pii,
            _ => return None,
        })
    }
}

/// What the edge does with the value of a `pii` property.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PiiRule {
    /// The property is removed from the event.
    #[default]
    Remove,
    /// The value is replaced by a keyed pseudonym: `h1:` and 32 hex digits of an
    /// HMAC-SHA256 over namespace, property and value, keyed with the edge's pepper (ADR-0019).
    /// An edge without a pepper removes the value instead.
    Hash,
}

impl PiiRule {
    /// The wire and database text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Remove => "remove",
            Self::Hash => "hash",
        }
    }

    /// Parses the wire and database text.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "remove" => Self::Remove,
            "hash" => Self::Hash,
            _ => return None,
        })
    }
}

/// One property of an event definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema, Validate)]
#[serde(deny_unknown_fields)]
pub struct EventPropertyDef {
    /// Lower snake case, starting with a letter.
    #[garde(skip)]
    pub name: String,
    /// The type a value must have.
    #[garde(skip)]
    pub value_type: PropertyType,
    /// A missing or `null` value is a violation.
    #[serde(default)]
    #[garde(skip)]
    pub required: bool,
    /// When not empty, the only values allowed (numbers and booleans by their JSON text). At
    /// most 100.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[garde(skip)]
    pub allowed_values: Vec<String>,
    /// The PII class.
    #[serde(default)]
    #[garde(skip)]
    pub pii_class: PiiClass,
    /// What the edge does with a `pii` value.
    #[serde(default)]
    #[garde(skip)]
    pub pii_rule: PiiRule,
    /// What the property holds, at most 1000 characters.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    #[garde(skip)]
    pub description: String,
}

impl EventPropertyDef {
    /// Checks the property and appends field errors with `pointer` as their prefix.
    pub fn check(&self, pointer: &str, errors: &mut Vec<FieldError>) {
        if !valid_property_name(&self.name) {
            errors.push(FieldError::new(
                format!("{pointer}/name"),
                "invalid_property_name",
                "a property name is lower snake case, starts with a letter and has at most 64 characters",
            ));
        }
        if self.allowed_values.len() > MAX_ALLOWED_VALUES {
            errors.push(FieldError::new(
                format!("{pointer}/allowed_values"),
                "too_many",
                "a property lists at most 100 allowed values",
            ));
        }
        if self.description.chars().count() > 1000 {
            errors.push(FieldError::new(
                format!("{pointer}/description"),
                "too_long",
                "a property description is at most 1000 characters",
            ));
        }
    }
}

/// A metric that reads an event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DependentMetric {
    /// `MET-n`.
    pub key: String,
    /// The metric's name.
    pub name: String,
}

/// An event definition as the registry shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct EventDefinitionView {
    /// The definition id.
    pub id: Uuid,
    /// The identity namespace.
    pub namespace: String,
    /// The event name (`object_action`).
    pub name: String,
    /// What the event means.
    pub description: String,
    /// The status.
    pub status: EventStatus,
    /// The owner's user id.
    pub owner_id: Option<Uuid>,
    /// Where it is emitted from.
    pub source: EventSource,
    /// The task that introduced it, `T-n`.
    pub task: Option<String>,
    /// The properties, in the order they were declared.
    pub properties: Vec<EventPropertyDef>,
    /// A deprecated event is blocked from this time on.
    pub block_after: Option<Timestamp>,
    /// Metrics (not deprecated) that read the event; filled by the single-definition read.
    #[serde(default)]
    pub dependent_metrics: Vec<DependentMetric>,
    /// The tracking plan version that holds this state.
    pub plan_version: u32,
    /// The row version, the `ETag` (ADR-0004).
    pub version: Version,
    /// Created.
    pub created_at: Timestamp,
    /// Last changed.
    pub updated_at: Timestamp,
    /// Deprecated.
    pub deprecated_at: Option<Timestamp>,
}

/// `POST /analytics/catalog/events`: a new definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema, Validate)]
#[serde(deny_unknown_fields)]
pub struct NewEventDefinition {
    /// The identity namespace; a property must use it.
    #[garde(skip)]
    pub namespace: String,
    /// The event name (`object_action`).
    #[garde(skip)]
    pub name: String,
    /// What the event means, at most 4000 characters.
    #[serde(default)]
    #[garde(skip)]
    pub description: String,
    /// `draft` (default) or `active`.
    #[serde(default)]
    #[garde(skip)]
    pub status: Option<EventStatus>,
    /// The owner: a user id or `@handle`; the caller by default.
    #[serde(default)]
    #[garde(skip)]
    pub owner: Option<String>,
    /// Where it is emitted from.
    #[serde(default)]
    #[garde(skip)]
    pub source: EventSource,
    /// The task that introduced it, `T-n`.
    #[serde(default)]
    #[garde(skip)]
    pub task: Option<String>,
    /// The properties (at most 100).
    #[serde(default)]
    #[garde(skip)]
    pub properties: Vec<EventPropertyDef>,
}

/// `PATCH /analytics/catalog/events/{namespace}/{name}`: the fields sent replace the stored ones.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, ToSchema, Validate)]
#[serde(deny_unknown_fields)]
pub struct UpdateEventDefinition {
    /// New description.
    #[serde(default)]
    #[garde(skip)]
    pub description: Option<String>,
    /// `active` or `blocked`; use `:deprecate` to deprecate.
    #[serde(default)]
    #[garde(skip)]
    pub status: Option<EventStatus>,
    /// New owner: a user id or `@handle`.
    #[serde(default)]
    #[garde(skip)]
    pub owner: Option<String>,
    /// New source.
    #[serde(default)]
    #[garde(skip)]
    pub source: Option<EventSource>,
    /// The introducing task, `T-n`; an empty string clears it.
    #[serde(default)]
    #[garde(skip)]
    pub task: Option<String>,
    /// The whole property list; omit to keep the stored one.
    #[serde(default)]
    #[garde(skip)]
    pub properties: Option<Vec<EventPropertyDef>>,
}

/// `POST /analytics/catalog/events/{namespace}/{name}:deprecate`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema, Validate)]
#[serde(deny_unknown_fields)]
pub struct DeprecateEvent {
    /// From this time on the event is blocked at the edge (PA-FR-13); omit to keep it flowing.
    #[serde(default)]
    #[garde(skip)]
    pub block_after: Option<Timestamp>,
}

/// `GET /analytics/catalog/events` filters of the registry list.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
pub struct ListEventDefinitions {
    /// One namespace.
    #[serde(default)]
    pub namespace: Option<String>,
    /// One status.
    #[serde(default)]
    pub status: Option<EventStatus>,
}

/// A namespace's tracking plan state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TrackingPlan {
    /// The identity namespace.
    pub namespace: String,
    /// In strict mode the edge drops unplanned events and violations (PA-FR-09).
    pub strict: bool,
    /// The newest plan version; 0 when the namespace has no registry yet.
    pub version: u32,
    /// Events defined in the namespace.
    pub events: u32,
}

/// `PATCH /analytics/catalog/events/{namespace}/plan`: a merge patch whose only member is `strict`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema, Validate)]
#[serde(deny_unknown_fields)]
pub struct SetStrict {
    /// The new strict flag.
    #[garde(skip)]
    pub strict: bool,
}

/// One version of a namespace's tracking plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TrackingPlanVersion {
    /// The identity namespace.
    pub namespace: String,
    /// The version, from 1.
    pub version: u32,
    /// What changed: `event_created:<name>`, `event_updated:<name>`, `event_deprecated:<name>`,
    /// `strict_on` or `strict_off`.
    pub change: String,
    /// Whether the namespace was strict at this version.
    pub strict: bool,
    /// Who changed it.
    pub created_by: Option<Uuid>,
    /// When.
    pub created_at: Timestamp,
    /// The whole plan as it was; only the single-version read fills it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<Vec<RegistryEvent>>,
}

/// The event registry (PA-FR-07 to PA-FR-13).
///
/// Reads need `product:read` or `web:read`; writes need `product:write` or `web:write`. Agents
/// are refused: they propose through C8, whose handler applies the approved change as the
/// approving user. Deprecating needs the event's owner or an administrator; strict mode needs
/// an administrator.
#[wrapt_core::contract]
#[async_trait]
pub trait RegistryService: Send + Sync {
    /// Creates a definition (`draft` unless `status: active`) and a tracking plan version.
    ///
    /// # Errors
    /// Disabled, forbidden, `agent_write_unavailable`, invalid input (names, unknown namespace,
    /// reserved events), a conflict when the event exists, or a store failure.
    async fn create_definition(
        &self,
        cx: &Ctx,
        command: NewEventDefinition,
    ) -> Result<EventDefinitionView, AnalyticsError>;

    /// Changes a definition.
    ///
    /// # Errors
    /// As [`RegistryService::create_definition`], plus not found and a version conflict.
    async fn update_definition(
        &self,
        cx: &Ctx,
        namespace: &str,
        name: &str,
        patch: UpdateEventDefinition,
        expected: Version,
    ) -> Result<EventDefinitionView, AnalyticsError>;

    /// Declares or replaces one property of a definition.
    ///
    /// # Errors
    /// As [`RegistryService::update_definition`].
    async fn put_property(
        &self,
        cx: &Ctx,
        namespace: &str,
        name: &str,
        property: EventPropertyDef,
        expected: Version,
    ) -> Result<EventDefinitionView, AnalyticsError>;

    /// Removes one property of a definition.
    ///
    /// # Errors
    /// As [`RegistryService::update_definition`]; not found when the property is not declared.
    async fn delete_property(
        &self,
        cx: &Ctx,
        namespace: &str,
        name: &str,
        property: &str,
        expected: Version,
    ) -> Result<EventDefinitionView, AnalyticsError>;

    /// Deprecates a definition (its owner or an administrator).
    ///
    /// # Errors
    /// As [`RegistryService::update_definition`].
    async fn deprecate_definition(
        &self,
        cx: &Ctx,
        namespace: &str,
        name: &str,
        command: DeprecateEvent,
        expected: Version,
    ) -> Result<EventDefinitionView, AnalyticsError>;

    /// One definition, with the metrics that read it.
    ///
    /// # Errors
    /// Disabled, forbidden, not found or a store failure.
    async fn get_definition(
        &self,
        cx: &Ctx,
        namespace: &str,
        name: &str,
    ) -> Result<EventDefinitionView, AnalyticsError>;

    /// The definitions of the registry, by namespace and name.
    ///
    /// # Errors
    /// Disabled, forbidden or a store failure.
    async fn list_definitions(
        &self,
        cx: &Ctx,
        filters: ListEventDefinitions,
    ) -> Result<Vec<EventDefinitionView>, AnalyticsError>;

    /// A namespace's plan state.
    ///
    /// # Errors
    /// Disabled, forbidden or a store failure.
    async fn plan(&self, cx: &Ctx, namespace: &str) -> Result<TrackingPlan, AnalyticsError>;

    /// Turns strict mode on or off (administrators).
    ///
    /// # Errors
    /// Forbidden, a conflict when the namespace has no definitions, or a store failure.
    async fn set_strict(
        &self,
        cx: &Ctx,
        namespace: &str,
        command: SetStrict,
    ) -> Result<TrackingPlan, AnalyticsError>;

    /// A namespace's plan versions, newest first, without the plans.
    ///
    /// # Errors
    /// Disabled, forbidden or a store failure.
    async fn plan_versions(
        &self,
        cx: &Ctx,
        namespace: &str,
    ) -> Result<Vec<TrackingPlanVersion>, AnalyticsError>;

    /// One plan version with the whole plan.
    ///
    /// # Errors
    /// Disabled, forbidden, not found or a store failure.
    async fn plan_version(
        &self,
        cx: &Ctx,
        namespace: &str,
        version: u32,
    ) -> Result<TrackingPlanVersion, AnalyticsError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_names_are_object_action_snake_case() {
        for ok in [
            "repo_connected",
            "quality_check_failed",
            "a_b",
            "step2_done",
        ] {
            assert!(valid_event_name(ok), "{ok}");
        }
        for bad in [
            "",
            "pageview",
            "Repo_connected",
            "_repo_connected",
            "repo__connected",
            "repo_connected_",
            "$pageview",
            "repo-connected",
            "2fast_event",
            &format!("a_{}", "b".repeat(70)),
        ] {
            assert!(!valid_event_name(bad), "{bad}");
        }
    }

    #[test]
    fn property_names_start_with_a_letter() {
        assert!(valid_property_name("plan_id"));
        assert!(!valid_property_name("_plan"));
        assert!(!valid_property_name("$plan"));
        assert!(!valid_property_name("Plan"));
        assert!(!valid_property_name(""));
    }

    #[test]
    fn system_events_are_reserved() {
        assert!(is_reserved_event("$pageview"));
        assert!(is_reserved_event("experiment_exposure"));
        assert!(!is_reserved_event("repo_connected"));
    }

    #[test]
    fn the_property_type_uses_its_wire_names() {
        let json = serde_json::to_string(&PropertyType::StringArray).unwrap_or_default();
        assert_eq!(json, "\"string[]\"");
        assert_eq!(
            PropertyType::parse("string[]"),
            Some(PropertyType::StringArray)
        );
    }
}
