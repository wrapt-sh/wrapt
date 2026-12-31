//! Feature flags, targeting, audiences, layers and SDK clients (PRD-08 ABT-FR-13 and
//! ABT-FR-31 to 35, plan D7, D9, D17, D18).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::page::Page;
use wrapt_core::{Ctx, Timestamp, Version};

use crate::{
    AbError, AttributeSource, AttributeType, AudienceId, FlagId, FlagRuleKind, FlagState, FlagType,
    LayerId, SdkClientId, SdkClientKind,
};

/// One rule of a flag in one environment, in evaluation order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct FlagRule {
    /// The row id, or `kill` for the kill switch's rule.
    pub id: String,
    /// Force, rollout or experiment.
    pub kind: FlagRuleKind,
    /// Who the rule applies to (the targeting language); everyone when absent.
    pub condition: Option<Value>,
    /// The value served, of the flag's type; absent for an experiment rule.
    pub value: Option<Value>,
    /// The share of matching units a rollout serves, 0 to 1.
    pub coverage: Option<f64>,
    /// The experiment (`AB-n`) an experiment rule belongs to.
    pub experiment: Option<String>,
}

/// A rule written by hand: `force` or `rollout` only (experiment rules belong to the registry).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewFlagRule {
    /// `force` or `rollout`.
    pub kind: FlagRuleKind,
    /// Who the rule applies to; everyone when absent.
    #[serde(default)]
    pub condition: Option<Value>,
    /// The value served, of the flag's type.
    pub value: Value,
    /// A rollout's share of matching units, 0 to 1; absent for a force rule.
    #[serde(default)]
    pub coverage: Option<f64>,
}

/// `PATCH /ab/flags/{key}/rules/{environment}`: replaces the hand-written rules, in order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetFlagRules {
    /// The rules, first match wins. Experiment rules are kept after them.
    pub rules: Vec<NewFlagRule>,
    /// Why, for the audit trail.
    #[serde(default)]
    pub reason: Option<String>,
}

/// A flag in one environment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct FlagEnvironmentState {
    /// The environment name.
    pub environment: String,
    /// Whether the kill switch is on here.
    pub killed: bool,
    /// When it was killed.
    pub killed_at: Option<Timestamp>,
    /// Who killed it.
    #[schema(value_type = Option<String>)]
    pub killed_by: Option<UserId>,
    /// The value served to everyone while killed.
    pub kill_value: Option<Value>,
    /// Why it was killed.
    pub kill_reason: Option<String>,
    /// The rules in evaluation order; the kill rule comes first while killed.
    pub rules: Vec<FlagRule>,
}

/// A feature flag.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Flag {
    /// The UUIDv7 id.
    pub id: FlagId,
    /// The human key, `FF-n`.
    pub key: String,
    /// The home project (ADR-0112); absent while project isolation is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<crate::ProjectRef>,
    /// The home project's id for in-process callers; never serialized, so the API does not
    /// change while project isolation is off. `None` for a row with no project.
    #[serde(skip)]
    pub project_id: Option<uuid::Uuid>,
    /// The unique slug SDKs evaluate by, such as `pricing-annual-default`.
    pub slug: String,
    /// Number in the key.
    pub number: i64,
    /// Optimistic-concurrency version.
    pub version: Version,
    /// Canonical application path.
    pub url: String,
    /// What the flag controls.
    pub description: String,
    /// The value type.
    pub flag_type: FlagType,
    /// The value served when no rule matches.
    pub default_value: Value,
    /// `active` or `archived`.
    pub state: FlagState,
    /// Whether any environment has the kill switch on.
    pub killed: bool,
    /// Whether browser payloads carry it.
    pub browser_visible: bool,
    /// The accountable person.
    #[schema(value_type = Option<String>)]
    pub owner_id: Option<UserId>,
    /// The keys of the experiments bound to it.
    pub experiments: Vec<String>,
    /// Every environment with its rules and kill state.
    pub environments: Vec<FlagEnvironmentState>,
    /// Creation instant.
    pub created_at: Timestamp,
    /// Last row change.
    pub updated_at: Timestamp,
    /// The last rule, default or kill change.
    pub last_changed_at: Timestamp,
    /// Archive instant.
    pub archived_at: Option<Timestamp>,
}

/// `POST /ab/flags`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateFlag {
    /// The unique slug, `^[a-z0-9][a-z0-9-]{1,63}$`.
    pub key: String,
    /// What it controls.
    #[serde(default)]
    pub description: String,
    /// `boolean`, `string`, `number` or `json`.
    pub flag_type: FlagType,
    /// The value served when no rule matches; of the flag's type.
    pub default_value: Value,
    /// Whether browser payloads may carry it.
    #[serde(default)]
    pub browser_visible: bool,
    /// The accountable person; the caller when absent.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub owner_id: Option<UserId>,
}

/// `PATCH /ab/flags/{key}`: a merge patch. The type never changes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateFlag {
    /// What it controls.
    #[serde(default)]
    pub description: Option<String>,
    /// The value served when no rule matches.
    #[serde(default)]
    pub default_value: Option<Value>,
    /// Whether browser payloads may carry it.
    #[serde(default)]
    pub browser_visible: Option<bool>,
    /// The accountable person.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub owner_id: Option<UserId>,
}

/// `POST /ab/flags/{key}:kill`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct KillFlag {
    /// The environment to kill.
    pub environment: String,
    /// The safe value for everyone; the flag's default when absent.
    #[serde(default)]
    pub value: Option<Value>,
    /// Why; required.
    pub reason: String,
}

/// `POST /ab/flags/{key}:restore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RestoreFlag {
    /// The environment to restore.
    pub environment: String,
}

/// One audited change of a flag.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct FlagChange {
    /// The row id.
    pub id: Uuid,
    /// The environment, absent for a change of the flag itself.
    pub environment: Option<String>,
    /// The state before.
    pub before: Option<Value>,
    /// The state after.
    pub after: Option<Value>,
    /// Who changed it.
    #[schema(value_type = String)]
    pub changed_by: UserId,
    /// Why.
    pub reason: Option<String>,
    /// When.
    pub at: Timestamp,
}

/// The filter of `GET /ab/flags`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListFlags {
    /// Only this state; every state when absent.
    pub state: Option<FlagState>,
    /// A substring of the slug or description.
    pub q: Option<String>,
}

/// A saved audience: a named targeting condition of one property.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Audience {
    /// The id.
    pub id: AudienceId,
    /// The name, unique per property.
    pub name: String,
    /// The property slug.
    pub property: String,
    /// The condition.
    pub condition: Value,
    /// Creation instant.
    pub created_at: Timestamp,
}

/// `POST /ab/audiences`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateAudience {
    /// 1 to 100 characters, unique per property.
    pub name: String,
    /// The property, by slug or numeric id.
    pub property: String,
    /// The targeting condition.
    pub condition: Value,
}

/// A targeting attribute of a property's catalogue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Attribute {
    /// The row id.
    pub id: Uuid,
    /// The property slug.
    pub property: String,
    /// The name conditions use.
    pub name: String,
    /// The value type.
    pub attribute_type: AttributeType,
    /// Built in or custom.
    pub source: AttributeSource,
    /// Personal data: only server payloads, only `$eq` and `$in` over hashed values.
    pub pii: bool,
}

/// `POST /ab/attributes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateAttribute {
    /// The property, by slug or numeric id.
    pub property: String,
    /// `^[a-z][a-z0-9_]{0,63}$`, unique per property.
    pub name: String,
    /// The value type.
    pub attribute_type: AttributeType,
    /// Whether the attribute is personal data.
    #[serde(default)]
    pub pii: bool,
}

/// A range of a layer's unit space `[start, end)` owned by one experiment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LayerSlot {
    /// The layer key.
    pub layer: String,
    /// Range start, 0 to 1.
    pub start: f64,
    /// Range end, above start, up to 1.
    pub end: f64,
}

/// One experiment's range in a layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LayerAllocation {
    /// The experiment key.
    pub experiment: String,
    /// Range start.
    pub start: f64,
    /// Range end.
    pub end: f64,
}

/// A layer: units are split between experiments by disjoint ranges.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Layer {
    /// The id.
    pub id: LayerId,
    /// The unique key.
    pub key: String,
    /// The home project (ADR-0112); absent while project isolation is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<crate::ProjectRef>,
    /// The home project's id for in-process callers; never serialized, so the API does not
    /// change while project isolation is off. `None` for a row with no project.
    #[serde(skip)]
    pub project_id: Option<uuid::Uuid>,
    /// The property slug.
    pub property: String,
    /// The disjoint allocations.
    pub allocations: Vec<LayerAllocation>,
    /// Creation instant.
    pub created_at: Timestamp,
}

/// `POST /ab/layers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateLayer {
    /// `^[a-z0-9][a-z0-9-]{1,63}$`, unique.
    pub key: String,
    /// The property, by slug or numeric id.
    pub property: String,
}

/// An SDK client: the key a browser or a server SDK fetches its payload with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SdkClient {
    /// The id.
    pub id: SdkClientId,
    /// `sdk-` and 16 hex characters.
    pub client_key: String,
    /// The property slug.
    pub property: String,
    /// The environment.
    pub environment: String,
    /// Browser or server.
    pub kind: SdkClientKind,
    /// When it was revoked; active while absent.
    pub revoked_at: Option<Timestamp>,
    /// Creation instant.
    pub created_at: Timestamp,
}

/// `POST /ab/sdk-clients`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateSdkClient {
    /// The property, by slug or numeric id.
    pub property: String,
    /// A name from `ab.environments`.
    pub environment: String,
    /// Browser or server.
    pub kind: SdkClientKind,
}

/// The filter of `GET /ab/sdk-clients`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSdkClients {
    /// Only this property (slug or id).
    pub property: Option<String>,
    /// Only this environment.
    pub environment: Option<String>,
    /// Include revoked clients.
    pub include_revoked: bool,
}

/// Flags, targeting, layers and SDK clients. Every method authorizes its caller; besides the
/// errors noted, each can return `Disabled` or `Unavailable`.
#[wrapt_core::contract]
#[async_trait]
pub trait FlagsService: Send + Sync {
    /// Creates a flag. # Errors: `Invalid` (key, type, default), `Conflict` for a taken key.
    async fn create_flag(&self, cx: &Ctx, input: CreateFlag) -> Result<Flag, AbError>;
    /// One flag by `FF-n`, slug or id. # Errors: `NotFound`.
    async fn get_flag(&self, cx: &Ctx, key: &str) -> Result<Flag, AbError>;
    /// Flags newest first. # Errors: `Forbidden` for a guest.
    async fn list_flags(&self, cx: &Ctx, filter: ListFlags) -> Result<Page<Flag>, AbError>;
    /// Merge-patches a flag. Changing the default or browser visibility needs the production
    /// flag-write permission. # Errors: `NotFound`, `Forbidden`, `Invalid`, `VersionConflict`.
    async fn update_flag(
        &self,
        cx: &Ctx,
        key: &str,
        patch: UpdateFlag,
        expected: Option<Version>,
    ) -> Result<Flag, AbError>;
    /// Replaces the hand-written rules of one environment.
    ///
    /// # Errors
    /// `Invalid` with pointers under `/rules`, `Forbidden` (production needs the flag-write
    /// permission), `NotFound`.
    async fn set_flag_rules(
        &self,
        cx: &Ctx,
        key: &str,
        environment: &str,
        input: SetFlagRules,
        expected: Option<Version>,
    ) -> Result<Flag, AbError>;
    /// Kills a flag in one environment and stops the experiments bound in that environment.
    /// Reviewers and admins only. # Errors: `Forbidden`, `Invalid`, `Conflict` when killed.
    async fn kill_flag(
        &self,
        cx: &Ctx,
        key: &str,
        input: KillFlag,
        expected: Option<Version>,
    ) -> Result<Flag, AbError>;
    /// Clears the kill switch of one environment. Reviewers and admins only.
    /// # Errors: `Forbidden`, `Conflict` when not killed.
    async fn restore_flag(
        &self,
        cx: &Ctx,
        key: &str,
        input: RestoreFlag,
        expected: Option<Version>,
    ) -> Result<Flag, AbError>;
    /// Archives a flag no running experiment uses. # Errors: `Forbidden`, `Conflict`.
    async fn archive_flag(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Flag, AbError>;
    /// The audited changes of a flag, newest first. # Errors: `NotFound`.
    async fn flag_changes(&self, cx: &Ctx, key: &str) -> Result<Vec<FlagChange>, AbError>;

    /// Saves an audience. # Errors: `Invalid` with pointers under `/condition`, `Conflict`.
    async fn create_audience(&self, cx: &Ctx, input: CreateAudience) -> Result<Audience, AbError>;
    /// Audiences, optionally of one property.
    async fn list_audiences(
        &self,
        cx: &Ctx,
        property: Option<&str>,
    ) -> Result<Page<Audience>, AbError>;
    /// Adds a custom attribute to a property's catalogue. # Errors: `Invalid`, `Conflict`.
    async fn create_attribute(
        &self,
        cx: &Ctx,
        input: CreateAttribute,
    ) -> Result<Attribute, AbError>;
    /// A property's catalogue, built-ins included.
    async fn list_attributes(&self, cx: &Ctx, property: &str) -> Result<Page<Attribute>, AbError>;
    /// Creates a layer. # Errors: `Invalid`, `Conflict` for a taken key.
    async fn create_layer(&self, cx: &Ctx, input: CreateLayer) -> Result<Layer, AbError>;
    /// Layers, optionally of one property.
    async fn list_layers(&self, cx: &Ctx, property: Option<&str>) -> Result<Page<Layer>, AbError>;
    /// Creates an SDK client key. # Errors: `Invalid`, `Forbidden`, `Conflict` while an active
    /// client exists for the property, environment and kind.
    async fn create_sdk_client(
        &self,
        cx: &Ctx,
        input: CreateSdkClient,
    ) -> Result<SdkClient, AbError>;
    /// Revokes a client key. # Errors: `NotFound`, `Forbidden`.
    async fn revoke_sdk_client(&self, cx: &Ctx, client_key: &str) -> Result<SdkClient, AbError>;
    /// SDK clients. # Errors: `Forbidden`.
    async fn list_sdk_clients(
        &self,
        cx: &Ctx,
        filter: ListSdkClients,
    ) -> Result<Page<SdkClient>, AbError>;
}
