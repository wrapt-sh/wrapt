//! The install half of the plugins contract (ADR-0115 sections 4 and 5, PL3b D6, D7, D8): plan
//! an install or upgrade from a marketplace, review the permissions, install, upgrade.

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::{Ctx, Timestamp};

use crate::dto::PluginView;
use crate::error::PluginsError;

/// `POST /plugins:plan`: what the admin wants to install (or upgrade to).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PlanRequest {
    /// The marketplace to take the plugin from.
    pub marketplace: String,
    /// The plugin id.
    pub id: String,
    /// The version; the highest compatible one when absent.
    #[serde(default)]
    pub version: Option<String>,
}

/// `POST /plugins:install`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct InstallRequest {
    /// The marketplace to take the plugin from.
    pub marketplace: String,
    /// The plugin id.
    pub id: String,
    /// The version; the highest compatible one when absent.
    #[serde(default)]
    pub version: Option<String>,
    /// The `plan_digest` the admin reviewed. An install always needs it.
    #[serde(default)]
    pub approve: Option<String>,
    /// A service plugin only: the projects its token reaches while project isolation is on. Empty
    /// means none (safe), so the admin names them.
    #[serde(default)]
    pub projects: Vec<uuid::Uuid>,
}

/// `POST /plugins/{id}:upgrade`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UpgradeRequest {
    /// The version; the highest compatible one when absent.
    #[serde(default)]
    pub version: Option<String>,
    /// The `plan_digest` the admin reviewed. Needed when the upgrade widens permissions, and for
    /// every upgrade unless the instance auto-approves unwidened upgrades.
    #[serde(default)]
    pub approve: Option<String>,
}

/// How the version is vouched for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SignatureStatus {
    /// The marketplace has approved signing keys, so a signed tag was required.
    pub marketplace_signed: bool,
    /// The git tag the version is pinned by, if any.
    pub tag: Option<String>,
    /// The tag's SSH signature was verified with an approved key.
    pub tag_signature_verified: bool,
}

/// One `requires` entry of the manifest and where it stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DependencyCheck {
    /// The required plugin id.
    pub id: String,
    /// The display name: the manifest name of a known plugin, else the id humanized.
    pub name: String,
    /// The semver range the manifest requires.
    pub required: String,
    /// The installed version, `None` when the plugin is not installed.
    pub installed: Option<String>,
    /// Installed, enabled and inside the range.
    pub satisfied: bool,
}

/// Entries added to and removed from one permission list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PermissionListDiff {
    /// In the new version only.
    pub added: Vec<String>,
    /// In the installed version only.
    pub removed: Vec<String>,
}

/// What the new version may do that the installed one may not (and the reverse).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PermissionDiffView {
    /// Changed lists by their manifest names (`scopes`, `data_classes`, `egress`, ...).
    pub lists: BTreeMap<String, PermissionListDiff>,
    /// The service endpoint changed (normalized `scheme://host:port/path`); any change widens
    /// (PL8 amendment A6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<EndpointChangeView>,
}

/// An endpoint change in a permission diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EndpointChangeView {
    /// The installed endpoint; `None` on a first install.
    pub from: Option<String>,
    /// The new endpoint.
    pub to: Option<String>,
}

/// One `plugin_data` collection a service plugin asks for and the class its documents carry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DataCollectionView {
    /// The collection name.
    pub name: String,
    /// The data class of its documents.
    pub data_class: String,
}

/// What an approved plan leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlanOutcome {
    /// The server can install it now (content tier).
    Installable,
    /// A native plugin: it is built into the server by an admin; nothing is installed here.
    NeedsAdminBuild,
}

/// The reviewed facts of one install or upgrade (D7). A plan is only produced for a version that
/// passed every verification, so a plan never describes something the server would refuse for
/// its bytes; unmet dependencies are listed and refused when installing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct InstallPlan {
    /// The marketplace.
    pub marketplace: String,
    /// The plugin id.
    pub plugin_id: String,
    /// The display name from the manifest.
    pub name: String,
    /// The version.
    pub version: String,
    /// The pinned commit.
    pub commit: String,
    /// The verified content hash.
    pub sha256: String,
    /// `native`, `service` or `content`.
    pub tier: String,
    /// `module`, `skin`, ...
    pub kind: String,
    /// The signatures that were checked.
    pub signature: SignatureStatus,
    /// The manifest's `permissions` block, as the admin approves it.
    pub permissions: serde_json::Value,
    /// The manifest's `requires`, checked against what is installed.
    pub dependencies: Vec<DependencyCheck>,
    /// The installed version when this is an upgrade.
    pub installed_version: Option<String>,
    /// The permission change against the installed version (upgrade only).
    pub permission_diff: Option<PermissionDiffView>,
    /// Some list gained an entry.
    pub widened: bool,
    /// Whether `approve` must carry `plan_digest` for this to proceed.
    pub requires_approval: bool,
    /// The digest to approve: it covers id, version, commit, hash, permissions and, for a service
    /// plugin, the normalized endpoint.
    pub plan_digest: String,
    /// A service plugin's endpoint, normalized (`scheme://host:port/path`): the one origin core
    /// will call, shown in the permission review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// The `plugin_data` collections a service plugin asks for, with their data classes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub data_collections: Vec<DataCollectionView>,
    /// What approving leads to.
    pub outcome: PlanOutcome,
    /// What an admin does to build a native plugin in: the text the install outcome returns as
    /// `instructions`. Empty unless `outcome` is `needs_admin_build`; not part of `plan_digest`.
    pub build_steps: Vec<String>,
}

/// A native plugin an admin was asked to build in (`plugins.pending_build`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PendingBuild {
    /// The plugin id.
    pub plugin_id: String,
    /// The version.
    pub version: String,
    /// The marketplace.
    pub marketplace: String,
    /// The pinned commit.
    pub commit: String,
    /// The verified content hash.
    pub sha256: String,
    /// When the build was requested.
    pub requested_at: Timestamp,
}

/// A pending build as the marketplace screen lists it: the request plus the steps the admin
/// follows (`GET /marketplaces/{id}/pending-builds`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PendingBuildItem {
    /// The plugin id.
    pub plugin_id: String,
    /// The display name: the manifest name stored with the request, else the id humanized.
    pub name: String,
    /// The version.
    pub version: String,
    /// The marketplace.
    pub marketplace: String,
    /// The pinned commit.
    pub commit: String,
    /// The verified content hash.
    pub sha256: String,
    /// When the build was requested.
    pub requested_at: Timestamp,
    /// What the admin does, step by step (as recorded at request time).
    pub instructions: Vec<String>,
}

/// What an install or upgrade did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum InstallOutcome {
    /// A content plugin is installed (or upgraded) and enabled as before.
    Installed {
        /// The plugin as installed.
        plugin: PluginView,
    },
    /// A native plugin: verified and recorded, to be built in by an admin; nothing is installed.
    NeedsAdminBuild {
        /// What the admin does, step by step.
        instructions: Vec<String>,
        /// The recorded request.
        pending: PendingBuild,
    },
}

/// Plan, install and upgrade plugins from marketplaces. Every method needs `plugins:admin` and
/// never an agent.
#[wrapt_core::contract]
#[async_trait]
pub trait PluginInstallService: Send + Sync {
    /// Fetches and verifies a version and returns what installing it would do. Writes nothing
    /// (not even an audit record, except a refusal).
    ///
    /// # Errors
    /// A typed refusal ([`PluginsError::Refused`]), `NotFound` for an unknown marketplace or
    /// plugin, `Forbidden`.
    async fn plugin_plan(&self, cx: &Ctx, input: PlanRequest) -> Result<InstallPlan, PluginsError>;

    /// Installs a version after the admin approved the plan digest. A missing or stale approval is
    /// refused `permission_review_required` with the plan in the details.
    ///
    /// # Errors
    /// As [`plugin_plan`](Self::plugin_plan), plus the dependency, collision and tier refusals.
    async fn plugin_install(
        &self,
        cx: &Ctx,
        input: InstallRequest,
    ) -> Result<InstallOutcome, PluginsError>;

    /// Upgrades an installed marketplace plugin, keeping the old version's rows and files.
    ///
    /// # Errors
    /// As [`plugin_install`](Self::plugin_install), plus `plugin_dependent_incompatible` and `plugin_dependency_cycle`.
    async fn plugin_upgrade(
        &self,
        cx: &Ctx,
        id: &str,
        input: UpgradeRequest,
    ) -> Result<InstallOutcome, PluginsError>;
}
