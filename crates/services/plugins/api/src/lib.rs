//! Contract of the plugins service (ADR-0115, PL1b): which plugins are installed and in which
//! state, and what the admin may do about it.
//!
//! * [`content`]: the content registry, sinks and the template validator port (PL6);
//! * [`dto`]: [`PluginView`], [`PluginState`] and the typed purge confirmation;
//! * [`error`]: [`PluginsError`] and its mapping to ADR-0004 codes;
//! * [`install`]: [`PluginInstallService`], plan, install and upgrade from a marketplace (PL3b);
//! * [`marketplace`]: [`MarketplacesService`] and its DTOs (git marketplaces, PL3b);
//! * [`service`]: [`PluginsService`], every method authorizes the caller itself;
//! * [`purge`]: the module-owned [`PluginPurge`] handler (delete all of a plugin's data), its
//!   registry, and [`PurgeSafeguards`], the narrow question put to the privacy side (open request,
//!   legal hold, pending external deletions) before a purge.
#![warn(missing_docs)]

pub mod content;
pub mod dto;
pub mod error;
pub mod install;
pub mod marketplace;
mod optional;
mod prefs;
pub mod purge;
mod service;
pub mod service_tier;

pub use content::{
    AgentConfigPiece, ContentBundle, ContentFilter, ContentPieces, ContentRegistry, ContentSink,
    CoreInputs, DroppedPiece, HookPiece, McpServerPiece, SettingsPiece, SkillFilePiece, SkillPiece,
    TemplatePiece, TemplateValidator, TokenDeclaration, TokenPiece, UnmetRequirement,
};
pub use dto::{
    CascadeRequest, PanelRef, PluginAvailability, PluginChangeRequest, PluginEnableRequest,
    PluginPref, PluginProgram, PluginState, PluginView, PurgeRequest,
};
pub use error::PluginsError;
pub use install::{
    DataCollectionView, DependencyCheck, EndpointChangeView, InstallOutcome, InstallPlan,
    InstallRequest, PendingBuild, PendingBuildItem, PermissionDiffView, PermissionListDiff,
    PlanOutcome, PlanRequest, PluginInstallService, SignatureStatus, UpgradeRequest,
};
pub use marketplace::{
    AddMarketplace, MarketplaceCheck, MarketplaceKey, MarketplaceLeftOut, MarketplaceOwner,
    MarketplacePlugin, MarketplacePluginList, MarketplacePreview, MarketplaceProblem,
    MarketplaceSource, MarketplaceTrust, MarketplaceUnavailable, MarketplaceUsage,
    MarketplaceVersion, MarketplaceView, MarketplacesService, RefreshMarketplace, UsagePlugin,
};
pub use optional::{AlwaysOn, ModuleProbe, Optional};
pub use prefs::PluginPrefsStore;
pub use purge::{
    DirectoryPurgePreview, KeptBy, PluginPurge, PluginPurges, PurgeBlocker, PurgeCtx, PurgeFailure,
    PurgePreview, PurgePreviews, PurgeSafeguards,
};
pub use service::PluginsService;
pub use service_tier::{
    DataAccess, DataAddress, DataDoc, DataPage, DataWrite, DataWritten, DeliveryPage, DeliveryView,
    MintedAccount, PluginData, PluginServiceTier, PublishEventRequest, PublishedEvent,
    ServiceAccountSpec, ServiceCredentials, ServiceHealthView, ServiceIdentity, ServiceTierDeps,
    ServiceToolsView, ServiceVault,
};

/// The module name: the schema name, the first segment of audit actions and the scope module.
pub const MODULE: &str = "plugins";
