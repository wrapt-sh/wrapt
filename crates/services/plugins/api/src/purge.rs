//! Purging a plugin's data (ADR-0115 section 8, plan PL1b amendments A1 and A4).
//!
//! A plugin that removes or disables itself keeps its data in `maintenance`. A purge deletes it:
//! the plugins service asks [`PurgeSafeguards`] whether privacy still needs the data, then calls
//! the plugin's own [`PluginPurge`] handler, and only then marks the plugin `purged`. The handler
//! is module-owned (only the module knows which rows, files and search documents are its own,
//! shared records included), registered next to the module's C15 privacy handler, and idempotent.

use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::Ctx;

use crate::error::PluginsError;

/// What stops a purge. Every blocker keeps the plugin in `maintenance`, with its privacy handlers
/// and retention jobs running, until it clears.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PurgeBlocker {
    /// A privacy request that may touch the plugin's data is open.
    OpenPrivacyRequest {
        /// How many.
        count: u64,
    },
    /// A legal hold applies to the plugin's data.
    LegalHold {
        /// How many holds.
        count: u64,
    },
    /// External deletions (files, search documents) of earlier cleanup are still pending.
    PendingExternalDeletion {
        /// The store, such as `files` or `search`.
        store: String,
        /// How many objects.
        count: u64,
    },
    /// The privacy side could not be asked; a purge never proceeds blind.
    SafeguardsUnavailable,
}

impl PurgeBlocker {
    /// The stable module code of the blocker.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::OpenPrivacyRequest { .. } => "privacy_request_open",
            Self::LegalHold { .. } => "plugin_legal_hold",
            Self::PendingExternalDeletion { .. } => "plugin_external_deletion_pending",
            Self::SafeguardsUnavailable => "plugin_purge_safeguards_unavailable",
        }
    }
}

/// The question the plugins service puts to the privacy side before a purge. The privacy service
/// has no query API for it, so the composition root implements this over whatever it has (the
/// request ledger, the legal holds, the handlers' pending cleanups).
#[wrapt_core::contract]
#[async_trait]
pub trait PurgeSafeguards: Send + Sync {
    /// Everything that currently blocks a purge of `plugin`; empty when the purge may proceed.
    ///
    /// # Errors
    /// [`PluginsError::Internal`] or [`PluginsError::Unavailable`] when the privacy side fails.
    async fn blockers(&self, cx: &Ctx, plugin: &str) -> Result<Vec<PurgeBlocker>, PluginsError>;
}

/// What a purge of a plugin does to the Directory (ADR-0126 section 11), as the dialog shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DirectoryPurgePreview {
    /// People the purge deletes: no other plugin asserts them.
    pub people_deleted: i64,
    /// Organizations the purge deletes.
    pub organizations_deleted: i64,
    /// People that stay because another plugin still asserts them.
    pub people_kept: i64,
    /// Organizations that stay because another plugin still asserts them.
    pub organizations_kept: i64,
    /// The plugins that keep them; each kept entity counts under every plugin that asserts it,
    /// so the numbers may add up to more than the kept totals.
    pub kept_by: Vec<KeptBy>,
}

/// One plugin that keeps entities of a purged plugin alive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct KeptBy {
    /// The plugin id.
    pub plugin: String,
    /// The plugin's display name.
    pub name: String,
    /// Kept people it asserts.
    pub people: i64,
    /// Kept organizations it asserts.
    pub organizations: i64,
}

/// The answer of `GET /plugins/{id}/purge-preview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PurgePreview {
    /// The plugin.
    pub plugin: String,
    /// What the purge does to the Directory; `null` for a plugin that does not require the
    /// Directory and for the Directory itself (its purge deletes everything).
    pub directory: Option<DirectoryPurgePreview>,
}

/// The question the plugins service puts to the Directory for a preview. The composition root
/// implements it over the Directory's read side, so the service does not depend on it.
#[wrapt_core::contract]
#[async_trait]
pub trait PurgePreviews: Send + Sync {
    /// What purging `plugin` would delete and keep. `kept_by` carries the plugin id in both
    /// `plugin` and `name`; the service replaces `name` with the display name.
    ///
    /// # Errors
    /// [`PluginsError::Internal`] or [`PluginsError::Unavailable`] when the Directory fails.
    async fn directory(
        &self,
        cx: &Ctx,
        plugin: &str,
    ) -> Result<DirectoryPurgePreview, PluginsError>;
}

/// What a purge handler gets.
#[derive(Debug, Clone, Copy)]
pub struct PurgeCtx<'a> {
    /// The plugin being purged.
    pub plugin: &'a str,
    /// The admin's context (the audit actor of the deletions).
    pub cx: &'a Ctx,
}

/// A purge handler failed; the plugin stays in `maintenance` and the purge may be retried.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[error("purge failed: {0}")]
pub struct PurgeFailure(pub String);

/// Deletes all of one plugin's data: its rows (including rows of several subjects and shared
/// records) and its external objects. Idempotent: a second call after a success, or after a
/// failure half way, finishes the job.
#[wrapt_core::contract]
#[async_trait]
pub trait PluginPurge: Send + Sync {
    /// The plugin this handler belongs to.
    fn plugin(&self) -> &str;

    /// Deletes everything the plugin stored.
    ///
    /// # Errors
    /// [`PurgeFailure`]; nothing is marked purged.
    async fn purge(
        &self,
        #[in_process = "carries the caller"] ctx: PurgeCtx<'_>,
    ) -> Result<(), PurgeFailure>;
}

/// The registered purge handlers. Cloning shares the list, so a handler registered after the
/// service was built is seen.
#[derive(Clone, Default)]
pub struct PluginPurges {
    handlers: Arc<RwLock<Vec<Arc<dyn PluginPurge>>>>,
    service_plugins: Arc<RwLock<Vec<Arc<dyn PluginPurge>>>>,
}

impl std::fmt::Debug for PluginPurges {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginPurges").finish_non_exhaustive()
    }
}

impl PluginPurges {
    /// Registers a handler; replaces an earlier one for the same plugin.
    pub fn register(&self, handler: Arc<dyn PluginPurge>) {
        let mut list = self
            .handlers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        list.retain(|h| h.plugin() != handler.plugin());
        list.push(handler);
    }

    /// Registers a handler for what the plugin [`PluginPurge::plugin`] holds on behalf of
    /// plugins that run as their own service, which have no handler of their own: it is called in
    /// the purge of each of them, whose id is in [`PurgeCtx::plugin`]. Replaces an earlier one of
    /// the same holder.
    pub fn register_for_service_plugins(&self, handler: Arc<dyn PluginPurge>) {
        let mut list = self
            .service_plugins
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        list.retain(|h| h.plugin() != handler.plugin());
        list.push(handler);
    }

    /// The handlers of [`Self::register_for_service_plugins`].
    #[must_use]
    pub fn for_service_plugins(&self) -> Vec<Arc<dyn PluginPurge>> {
        self.service_plugins
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The handler of `plugin`, when it registered one.
    #[must_use]
    pub fn get(&self, plugin: &str) -> Option<Arc<dyn PluginPurge>> {
        self.handlers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|h| h.plugin() == plugin)
            .cloned()
    }
}
