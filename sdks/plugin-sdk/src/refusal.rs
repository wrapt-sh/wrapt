//! Typed refusal reasons of the marketplace flow (PL3b plan section 5).
//!
//! A [`Refusal`] is HTTP-agnostic: it has a stable string [`code`](Refusal::code) that the
//! service, the CLI and the audit trail share, and a human message from `Display`. The service
//! maps codes to statuses.

use crate::content::ContentRefusal;
use crate::manifest::ManifestError;

/// Why a marketplace or install step was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// The repository has no `wrapt-marketplace.json`.
    #[error("the repository has no wrapt-marketplace.json")]
    IndexMissing,
    /// The index is not valid. `pointer` is a JSON pointer (empty for the whole document).
    #[error("invalid marketplace index at {pointer:?}: {message}")]
    IndexInvalid {
        /// JSON pointer of the offending value.
        pointer: String,
        /// What is wrong.
        message: String,
    },
    /// The index has the number of the stored one and another content.
    #[error("the marketplace published two different indexes with the number {0}")]
    IndexNumberReused(u64),
    /// The index is older than one that is known already.
    #[error("the index is older than the known one ({found}, here is {known})")]
    IndexOlder {
        /// The number of the index that came.
        found: u64,
        /// The number that is known.
        known: u64,
    },
    /// The marketplace is signed but the index has no signature file.
    #[error("the index has no signature but the marketplace is signed")]
    IndexSignatureMissing,
    /// The index signature does not verify with the approved keys.
    #[error("the index signature does not verify with the approved keys: {0}")]
    IndexSignatureInvalid(String),
    /// The keys were not approved by fingerprint.
    #[error("the marketplace keys are not approved")]
    MarketplaceKeysNotApproved,
    /// The index lists different keys than the stored ones.
    #[error("the marketplace keys changed and need approval")]
    MarketplaceKeysChanged,
    /// A marketplace with this id exists with another source.
    #[error("marketplace id {0:?} is taken")]
    MarketplaceIdTaken(String),
    /// This build cannot use its official marketplace.
    #[error("{0}")]
    MarketplaceUnavailable(&'static str),
    /// Plugins installed from the marketplace still exist.
    #[error("marketplace {0:?} is in use by installed plugins")]
    MarketplaceInUse(String),
    /// An upgrade gives a field or identifier the plugin added to contacts another type.
    #[error("the type of {0:?} changed: stored values have the old type, so it needs a new key")]
    DirectoryKeyTypeChanged(String),
    /// An upgrade drops a field or identifier the plugin added to contacts.
    #[error("{0:?} is gone: its values are still stored, so the plugin keeps declaring it")]
    DirectoryKeyRemoved(String),
    /// The scheme or a local source is not allowed.
    #[error("source not allowed: {0}")]
    SourceNotAllowed(String),
    /// The tag does not exist in the plugin repository.
    #[error("tag {0:?} does not exist")]
    TagMissing(String),
    /// The tag is not an annotated, signed tag.
    #[error("tag {0:?} is not signed")]
    TagUnsigned(String),
    /// The tag signature does not verify with the approved keys.
    #[error("the signature of tag {tag:?} does not verify: {detail}")]
    TagSignatureInvalid {
        /// The tag.
        tag: String,
        /// What git said.
        detail: String,
    },
    /// The tag (or fetched object) is not the commit the index pins.
    #[error("commit mismatch: the index pins {expected}, found {actual}")]
    CommitMismatch {
        /// The pin.
        expected: String,
        /// What the repository has.
        actual: String,
    },
    /// The archive hash differs from the index.
    #[error("hash mismatch: the index says {expected}, the archive is {actual}")]
    HashMismatch {
        /// The pin.
        expected: String,
        /// What was computed.
        actual: String,
    },
    /// The plugin has no `wrapt-plugin.json` at the pinned commit.
    #[error("wrapt-plugin.json is missing")]
    ManifestMissing,
    /// The manifest is invalid.
    #[error("invalid manifest: {0}")]
    ManifestInvalid(String),
    /// The manifest differs from the index entry in the named field.
    #[error("the manifest differs from the index in {0}")]
    ManifestMismatch(String),
    /// The requested version is not in the index.
    #[error("version {0:?} not found")]
    VersionNotFound(String),
    /// The requested version is yanked, or every version is.
    #[error("version {0} is yanked")]
    VersionYanked(String),
    /// There are only test versions, and none was asked for by name.
    #[error("{0} has only test versions: name the one to install")]
    OnlyTestVersions(String),
    /// The index says something about the version, or about the plugin, that this Wrapt does not
    /// know.
    #[error("{0} needs a newer Wrapt")]
    VersionNeedsNewerWrapt(String),
    /// No version is compatible with this core and plugin API. The sentence says what it needs
    /// (see [`does_not_fit`](crate::marketplace::does_not_fit)).
    #[error("{0}")]
    VersionIncompatible(String),
    /// The version has no archive for the platform this server runs on.
    #[error("version {version} has no package for {platform}")]
    PlatformUnsupported {
        /// The version.
        version: String,
        /// The server's platform.
        platform: String,
    },
    /// The package is not what a package must be.
    #[error("invalid package: {0}")]
    PackageInvalid(String),
    /// The program speaks another version of the contract than this Wrapt.
    #[error("the plugin speaks protocol {plugin}, this Wrapt speaks {wrapt}")]
    ProtocolUnsupported {
        /// What the manifest says.
        plugin: u32,
        /// What this Wrapt speaks.
        wrapt: u32,
    },
    /// A public path of the plugin is taken by Wrapt or by another plugin.
    #[error("the path {0:?} is taken")]
    PathTaken(String),
    /// The plugin's pages would begin like those of a project.
    #[error(
        "the project {project:?} has the address /{address}, which this plugin needs: change the \
         project's address first"
    )]
    AddressTaken {
        /// The address, without the slash.
        address: String,
        /// The name of the project.
        project: String,
    },
    /// The plugin's program, its migrations or its place in the database did not work.
    #[error("{0}")]
    ProgramFailed(String),
    /// A recorded version was republished with other bytes.
    #[error("version {0} was republished with different bytes")]
    VersionRepublished(String),
    /// A required plugin is not installed and enabled.
    #[error("required plugins are missing: {0}")]
    PluginDependencyMissing(String),
    /// An installed dependency is outside the required range.
    #[error("installed dependencies are outside the required range: {0}")]
    PluginDependencyIncompatible(String),
    /// An installed plugin requires a range the new version does not satisfy.
    #[error("installed plugins would break: {0}")]
    PluginDependentIncompatible(String),
    /// The candidate dependency graph has a cycle (or a plugin requires itself).
    #[error("the dependencies would form a cycle: {0}")]
    PluginDependencyCycle(String),
    /// The plugin id is taken.
    #[error("plugin id {0:?} is taken")]
    PluginIdTaken(String),
    /// An entity key prefix is taken.
    #[error("key prefix {0:?} is taken")]
    KeyPrefixTaken(String),
    /// Service-tier plugins are not installable yet.
    #[error("the service tier is not supported yet")]
    ServiceTierUnsupported,
    /// A first-party plugin is managed by the platform.
    #[error("first-party plugins are managed by the platform")]
    FirstPartyManaged,
    /// A third-party manifest sets `plugin.foundation`: only first-party plugins can be
    /// foundations (ADR-0126 section 1, `foundation-not-first-party`).
    #[error("only first-party plugins can be foundations")]
    FoundationNotFirstParty,
    /// The admin must review and approve the plan first.
    #[error("the permissions need review and approval")]
    PermissionReviewRequired,
    /// A git or filesystem operation failed (not the content's fault).
    #[error("fetch failed: {0}")]
    FetchFailed(String),
    /// `git` or `ssh-keygen` is not installed where Wrapt runs.
    #[error("{0} is not installed here, and Wrapt reads marketplaces with it")]
    ToolMissing(String),
    /// The archive exceeds the size cap.
    #[error("the archive is larger than {0} bytes")]
    ArchiveTooLarge(u64),
    /// `service.endpoint` is not a usable `http(s)` URL (PL8).
    #[error("invalid service endpoint {0:?}")]
    ServiceEndpointInvalid(String),
    /// A content file is invalid; one entry per problem (PL6).
    #[error("the plugin content is invalid: {}", summary(.0))]
    ContentInvalid(Vec<ContentRefusal>),
    /// A content file or the content as a whole exceeds a limit.
    #[error("the plugin content is too large: {0}")]
    ContentTooLarge(String),
    /// A content path escapes the plugin directory or is a link.
    #[error("the plugin content has an unsafe path: {0}")]
    ContentUnsafePath(String),
    /// `kind = harness` on a tier other than content.
    #[error("a plugin of kind harness must have tier content")]
    HarnessKindTier,
    /// A literal in the harness block looks like a secret; the pointer says where.
    #[error("{0}: a literal that looks like a secret; use a credential reference")]
    HarnessSecretLiteral(String),
    /// An id listed twice in one harness collection.
    #[error("the harness lists {0:?} twice")]
    HarnessDuplicateId(String),
    /// A hook event outside the allowlist.
    #[error("hook event {0:?} is not allowed")]
    HarnessCommandNotAllowed(String),
    /// Semantic validation of the content needs a validator the service was not given.
    #[error("no validator is available for this plugin's content")]
    ValidatorUnavailable,
}

fn summary(items: &[ContentRefusal]) -> String {
    match items.first() {
        None => "no details".to_owned(),
        Some(first) if items.len() == 1 => first.to_string(),
        Some(first) => format!("{first} (and {} more)", items.len() - 1),
    }
}

impl Refusal {
    /// The stable machine code (never changes once released).
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Refusal::IndexMissing => "index_missing",
            Refusal::IndexInvalid { .. } => "index_invalid",
            Refusal::IndexNumberReused(_) => "index_number_reused",
            Refusal::IndexOlder { .. } => "index_older",
            Refusal::IndexSignatureMissing => "index_signature_missing",
            Refusal::IndexSignatureInvalid(_) => "index_signature_invalid",
            Refusal::MarketplaceKeysNotApproved => "marketplace_keys_not_approved",
            Refusal::MarketplaceKeysChanged => "marketplace_keys_changed",
            Refusal::MarketplaceIdTaken(_) => "marketplace_id_taken",
            Refusal::MarketplaceUnavailable(_) => "marketplace_unavailable",
            Refusal::MarketplaceInUse(_) => "marketplace_in_use",
            Refusal::DirectoryKeyTypeChanged(_) => "directory_key_type_changed",
            Refusal::DirectoryKeyRemoved(_) => "directory_key_removed",
            Refusal::SourceNotAllowed(_) => "source_not_allowed",
            Refusal::TagMissing(_) => "tag_missing",
            Refusal::TagUnsigned(_) => "tag_unsigned",
            Refusal::TagSignatureInvalid { .. } => "tag_signature_invalid",
            Refusal::CommitMismatch { .. } => "commit_mismatch",
            Refusal::HashMismatch { .. } => "hash_mismatch",
            Refusal::ManifestMissing => "manifest_missing",
            Refusal::ManifestInvalid(_) => "manifest_invalid",
            Refusal::ManifestMismatch(_) => "manifest_mismatch",
            Refusal::VersionNotFound(_) => "version_not_found",
            Refusal::VersionYanked(_) => "version_yanked",
            Refusal::OnlyTestVersions(_) => "only_test_versions",
            Refusal::VersionNeedsNewerWrapt(_) => "version_needs_newer_wrapt",
            Refusal::VersionIncompatible(_) => "version_incompatible",
            Refusal::PlatformUnsupported { .. } => "platform_unsupported",
            Refusal::PackageInvalid(_) => "package_invalid",
            Refusal::ProtocolUnsupported { .. } => "protocol_unsupported",
            Refusal::PathTaken(_) => "path_taken",
            Refusal::AddressTaken { .. } => "address_taken",
            Refusal::ProgramFailed(_) => "program_failed",
            Refusal::VersionRepublished(_) => "version_republished",
            Refusal::PluginDependencyMissing(_) => "plugin_dependency_missing",
            Refusal::PluginDependencyIncompatible(_) => "plugin_dependency_incompatible",
            Refusal::PluginDependentIncompatible(_) => "plugin_dependent_incompatible",
            Refusal::PluginDependencyCycle(_) => "plugin_dependency_cycle",
            Refusal::PluginIdTaken(_) => "plugin_id_taken",
            Refusal::KeyPrefixTaken(_) => "key_prefix_taken",
            Refusal::ServiceTierUnsupported => "service_tier_unsupported",
            Refusal::FirstPartyManaged => "first_party_managed",
            Refusal::FoundationNotFirstParty => "foundation_not_first_party",
            Refusal::PermissionReviewRequired => "permission_review_required",
            Refusal::FetchFailed(_) => "fetch_failed",
            Refusal::ToolMissing(_) => "tool_missing",
            Refusal::ArchiveTooLarge(_) => "archive_too_large",
            Refusal::ServiceEndpointInvalid(_) => "service_endpoint_invalid",
            Refusal::ContentInvalid(_) => "content_invalid",
            Refusal::ContentTooLarge(_) => "content_too_large",
            Refusal::ContentUnsafePath(_) => "content_unsafe_path",
            Refusal::HarnessKindTier => "harness_kind_tier",
            Refusal::HarnessSecretLiteral(_) => "harness_secret_literal",
            Refusal::HarnessDuplicateId(_) => "harness_duplicate_id",
            Refusal::HarnessCommandNotAllowed(_) => "harness_command_not_allowed",
            Refusal::ValidatorUnavailable => "validator_unavailable",
        }
    }

    /// The `content_invalid` refusal for a failed content validation.
    #[must_use]
    pub fn from_content(items: Vec<ContentRefusal>) -> Refusal {
        Refusal::ContentInvalid(items)
    }

    /// The refusal for a manifest that failed [`ManifestError`]: the typed harness codes where
    /// one applies, `manifest_invalid` otherwise.
    #[must_use]
    pub fn from_manifest_error(e: &ManifestError) -> Refusal {
        match e {
            ManifestError::FoundationNotFirstParty => Refusal::FoundationNotFirstParty,
            ManifestError::HarnessKindTier(_) => Refusal::HarnessKindTier,
            ManifestError::HarnessSecretLiteral { pointer } => {
                Refusal::HarnessSecretLiteral(pointer.clone())
            }
            ManifestError::HarnessDuplicateId { id, .. } => Refusal::HarnessDuplicateId(id.clone()),
            ManifestError::HarnessCommandNotAllowed { event } => {
                Refusal::HarnessCommandNotAllowed(event.clone())
            }
            other => Refusal::ManifestInvalid(other.to_string()),
        }
    }

    pub(crate) fn invalid(pointer: impl Into<String>, message: impl Into<String>) -> Self {
        Refusal::IndexInvalid {
            pointer: pointer.into(),
            message: message.into(),
        }
    }
}
