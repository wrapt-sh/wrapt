//! The marketplace half of the plugins contract (ADR-0115 section 5, PL3b): add a git
//! marketplace after reviewing who signs it, browse it, refresh it, remove it.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::{Ctx, Timestamp};

use crate::error::PluginsError;
use crate::{PendingBuildItem, PluginState};

/// How far the instance trusts a marketplace (`plugins.marketplace.trust`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "kebab-case")]
pub enum MarketplaceTrust {
    /// The official marketplace: its address and its keys are part of Wrapt. The id `first-party`
    /// is something else, the plugins that are linked into a build from source.
    FirstParty,
    /// Added with approved signing keys: the index and the tags are signature-checked.
    Verified,
    /// Added unsigned: versions are pinned by commit and content hash only.
    Unverified,
}

impl MarketplaceTrust {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FirstParty => "first-party",
            Self::Verified => "verified",
            Self::Unverified => "unverified",
        }
    }

    /// Reads the stored value.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "first-party" => Some(Self::FirstParty),
            "verified" => Some(Self::Verified),
            "unverified" => Some(Self::Unverified),
            _ => None,
        }
    }
}

/// A signing key with its fingerprint, for the admin to approve.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MarketplaceKey {
    /// The `SHA256:...` fingerprint, as `ssh-keygen -l` prints it.
    pub fingerprint: String,
    /// The public key line.
    pub key: String,
}

/// Who runs a marketplace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MarketplaceOwner {
    /// The owner's name.
    pub name: String,
    /// The owner's page.
    pub url: Option<String>,
}

/// One version of a plugin in a marketplace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MarketplaceVersion {
    /// Semver.
    pub version: String,
    /// The git tag, absent for entries pinned by commit only.
    pub tag: Option<String>,
    /// The pinned commit.
    pub commit: String,
    /// The pinned content hash.
    pub sha256: String,
    /// The yanked flag: never chosen, never installable.
    pub yanked: bool,
    /// Whether the running core and plugin API fit this version.
    pub compatible: bool,
}

/// One plugin a marketplace lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MarketplacePlugin {
    /// The plugin id.
    pub id: String,
    /// The display name: the plugin catalog's name when the id is known there, else the id
    /// humanized (`skin-pack` is `Skin Pack`).
    pub name: String,
    /// The plugin repository.
    pub repository: String,
    /// The directory in the repository, empty for the root.
    pub subdir: String,
    /// What it does.
    pub description: Option<String>,
    /// `module`, `skin`, `skill-pack`, ...
    pub kind: String,
    /// `native`, `service` or `content`.
    pub tier: String,
    /// The licence.
    pub license: String,
    /// The publisher.
    pub publisher: Option<String>,
    /// Entity key prefixes a native plugin claims.
    pub prefixes: Vec<String>,
    /// The highest installable version, if any.
    pub latest_version: Option<String>,
    /// The installed version when this plugin is installed from this marketplace.
    pub installed_version: Option<String>,
    /// The version to update to: newer than the installed one, and this Wrapt can run it. Empty
    /// for a plugin that was removed.
    pub update: Option<String>,
    /// Where the plugin with this id comes from when it is not from here: another marketplace, or
    /// `first-party` when it is a part of this build. It cannot be installed from here then.
    pub taken_by: Option<String>,
    /// Every version, newest first.
    pub versions: Vec<MarketplaceVersion>,
}

/// Something in an index that needs a newer Wrapt: this one does not know a field or a value of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MarketplaceLeftOut {
    /// The plugin id.
    pub plugin: String,
    /// The version; absent when it is the whole plugin.
    pub version: Option<String>,
}

/// What a marketplace offers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MarketplacePluginList {
    /// The plugins of the stored index.
    pub items: Vec<MarketplacePlugin>,
    /// What is not offered, because it needs a newer Wrapt.
    pub left_out: Vec<MarketplaceLeftOut>,
}

/// A marketplace as the admin sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MarketplaceView {
    /// The marketplace id (from its index).
    pub id: String,
    /// The display name.
    pub name: String,
    /// What it is.
    pub description: Option<String>,
    /// Who runs it.
    pub owner: Option<MarketplaceOwner>,
    /// The git URL.
    pub url: String,
    /// The branch or tag the index is read from; the default branch when empty.
    pub ref_name: Option<String>,
    /// The directory of the index in the repository.
    pub subdir: String,
    /// The trust level.
    pub trust: MarketplaceTrust,
    /// True when the source is a path or `file://` URL on this machine.
    pub local: bool,
    /// Whether the index carries a verified signature.
    pub signed: bool,
    /// The approved signing keys.
    pub keys: Vec<MarketplaceKey>,
    /// How many plugins the index lists.
    pub plugin_count: usize,
    /// The commit the stored index was read at.
    pub index_commit: Option<String>,
    /// The number of the stored index, which only goes up. Absent for an unsigned marketplace.
    pub serial: Option<u64>,
    /// The last successful refresh.
    pub refreshed_at: Option<Timestamp>,
    /// When it was added. Empty for an official marketplace that was never there.
    pub added_at: Option<Timestamp>,
    /// Why nothing can be read or installed from it. Only the official marketplace has this.
    pub unavailable: Option<MarketplaceUnavailable>,
    /// The last time it was read, by hand or by the daily check. Empty when it never was.
    pub last_check: Option<MarketplaceCheck>,
}

/// One read of a marketplace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MarketplaceCheck {
    /// When it was.
    pub at: Timestamp,
    /// Why it did not work; what was known before stays. Only administrators are told.
    pub problem: Option<MarketplaceProblem>,
}

/// Why a marketplace could not be read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MarketplaceProblem {
    /// The code that a refresh by hand is refused with (`fetch_failed`, `index_older`,
    /// `marketplace_keys_changed`, ...).
    pub code: String,
    /// What is wrong, in a sentence.
    pub message: String,
    /// The facts behind it, such as the two numbers of `index_older`.
    #[schema(value_type = Option<Object>)]
    pub details: Option<serde_json::Value>,
}

/// Why the official marketplace cannot be used (`409 marketplace_unavailable`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MarketplaceUnavailable {
    /// This build of Wrapt has no keys for it.
    NoKeys,
    /// Plugins were installed from another marketplace with the same id.
    IdTaken,
}

/// Where a marketplace lives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MarketplaceSource {
    /// A git URL: `https://`, `ssh://` or `git@host:path`; a local path only when the instance
    /// allows it (`plugins.allow_local_sources`).
    pub url: String,
    /// A branch or tag; the default branch when absent.
    #[serde(default)]
    pub ref_name: Option<String>,
    /// The directory of the index in the repository; the root when absent.
    #[serde(default)]
    pub subdir: Option<String>,
}

/// What `marketplace_preview` shows before anything is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MarketplacePreview {
    /// The marketplace id the index proposes.
    pub id: String,
    /// The display name.
    pub name: String,
    /// What it is.
    pub description: Option<String>,
    /// Who runs it.
    pub owner: Option<MarketplaceOwner>,
    /// The git URL.
    pub url: String,
    /// True when the source is on this machine.
    pub local: bool,
    /// The commit the index was read at.
    pub index_commit: String,
    /// Whether the index has a signature file (it is verified at add, with the approved keys).
    pub signed: bool,
    /// The proposed keys with their fingerprints: the admin approves these by fingerprint.
    pub keys: Vec<MarketplaceKey>,
    /// The plugins it lists.
    pub plugins: Vec<MarketplacePlugin>,
}

/// `marketplace_add`: the source and what the admin approved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AddMarketplace {
    /// A git URL (see [`MarketplaceSource::url`]).
    pub url: String,
    /// A branch or tag; the default branch when absent.
    #[serde(default)]
    pub ref_name: Option<String>,
    /// The directory of the index in the repository; the root when absent.
    #[serde(default)]
    pub subdir: Option<String>,
    /// The fingerprints of the keys the admin approved; they must equal the index's key set.
    #[serde(default)]
    pub approved_fingerprints: Vec<String>,
    /// Accept an index that lists no keys (versions are pinned by commit and hash only).
    #[serde(default)]
    pub accept_unsigned: bool,
}

impl AddMarketplace {
    /// The source part.
    #[must_use]
    pub fn source(&self) -> MarketplaceSource {
        MarketplaceSource {
            url: self.url.clone(),
            ref_name: self.ref_name.clone(),
            subdir: self.subdir.clone(),
        }
    }
}

/// `marketplace_refresh`: the fingerprints approved when the index lists a different key set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RefreshMarketplace {
    /// The new key set's fingerprints, after the admin reviewed them.
    #[serde(default)]
    pub approved_fingerprints: Vec<String>,
}

/// One plugin that blocks removing a marketplace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UsagePlugin {
    /// The plugin id.
    pub plugin_id: String,
    /// The display name.
    pub name: String,
    /// The installed version.
    pub version: String,
    /// `enabled`, `disabled` or `maintenance` (a removed plugin; only a purged one stops blocking).
    pub state: PluginState,
}

/// What removing a marketplace would meet (`GET /marketplaces/{id}/usage`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MarketplaceUsage {
    /// The official marketplace or the plugins linked into the build: neither is ever removed.
    pub first_party: bool,
    /// Every plugin of the marketplace that is not purged; each blocks the removal.
    pub plugins: Vec<UsagePlugin>,
    /// Pending builds a removal deletes.
    pub pending_builds: u32,
    /// Not first-party and no blocking plugin.
    pub removable: bool,
}

/// Marketplaces of git sources. Reads (`marketplace_list`, `marketplace_get`,
/// `marketplace_plugins`) need `plugins:read` like the plugin list; everything else is admin only,
/// never an agent. Every change writes `plugins.marketplace_add`, `plugins.marketplace_refresh`
/// or `plugins.marketplace_remove`; a refusal writes `plugins.refused` with its code.
#[wrapt_core::contract]
#[async_trait]
pub trait MarketplacesService: Send + Sync {
    /// Reads a marketplace without storing anything: its keys with fingerprints and its plugins.
    ///
    /// # Errors
    /// `Forbidden`, `Refused` (`source_not_allowed`, `index_missing`, `index_invalid`,
    /// `fetch_failed`, ...).
    async fn marketplace_preview(
        &self,
        cx: &Ctx,
        source: MarketplaceSource,
    ) -> Result<MarketplacePreview, PluginsError>;

    /// Adds a marketplace. The approved fingerprints must equal the index's keys (or
    /// `accept_unsigned` for an index with none); a signed index must verify with them.
    ///
    /// # Errors
    /// `Forbidden`, `Refused` (`marketplace_keys_not_approved`, `index_signature_*`,
    /// `marketplace_id_taken`, and, when it comes back with its keys, `index_older` and
    /// `index_number_reused`).
    async fn marketplace_add(
        &self,
        cx: &Ctx,
        input: AddMarketplace,
    ) -> Result<MarketplaceView, PluginsError>;

    /// Every marketplace that was not removed, the official one first. It is there also in a build
    /// that cannot use it; `first-party` only in a build that has plugins linked in.
    ///
    /// # Errors
    /// `Forbidden`.
    async fn marketplace_list(&self, cx: &Ctx) -> Result<Vec<MarketplaceView>, PluginsError>;

    /// One marketplace.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound`.
    async fn marketplace_get(&self, cx: &Ctx, id: &str) -> Result<MarketplaceView, PluginsError>;

    /// The plugins of a marketplace's stored index, with the installed versions, and what of it
    /// needs a newer Wrapt.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound`.
    async fn marketplace_plugins(
        &self,
        cx: &Ctx,
        id: &str,
    ) -> Result<MarketplacePluginList, PluginsError>;

    /// The native plugins an admin was asked to build from this marketplace, newest request
    /// first, with their steps. Admin only.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound` (unknown or removed marketplace).
    async fn marketplace_pending_builds(
        &self,
        cx: &Ctx,
        id: &str,
    ) -> Result<Vec<PendingBuildItem>, PluginsError>;

    /// What removing the marketplace would meet: the plugins that block it and the pending builds
    /// it deletes. Advisory; `marketplace_remove` enforces the rule itself. Admin only.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound` (unknown or removed marketplace).
    async fn marketplace_usage(&self, cx: &Ctx, id: &str)
    -> Result<MarketplaceUsage, PluginsError>;

    /// Reads the marketplace again and replaces the stored index when it verifies with the
    /// stored keys. A different key set answers `marketplace_keys_changed` (with the new
    /// fingerprints in the refusal's details) and applies only when retried with them approved.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound`, `Refused`.
    async fn marketplace_refresh(
        &self,
        cx: &Ctx,
        id: &str,
        input: RefreshMarketplace,
    ) -> Result<MarketplaceView, PluginsError>;

    /// Removes a marketplace nothing is installed from (D15): its pending builds go, and the row
    /// is kept hidden when only purged plugins still reference it.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound`, `Refused` (`marketplace_in_use`, `first_party_managed`).
    async fn marketplace_remove(&self, cx: &Ctx, id: &str) -> Result<(), PluginsError>;
}
