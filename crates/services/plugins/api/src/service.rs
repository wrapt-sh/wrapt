//! The plugins service contract. Every method authorizes the caller itself.

use async_trait::async_trait;
use wrapt_core::Ctx;

use crate::content::ContentBundle;
use crate::dto::{
    PluginAvailability, PluginChangeRequest, PluginEnableRequest, PluginPref, PluginView,
};
use crate::error::PluginsError;
use crate::purge::PurgePreview;

/// The installed plugins and their state. Reads take a person (not a guest) or an agent with the
/// `plugins:read` scope; changes take a workspace admin session or a token with `plugins:admin`,
/// never an agent. A core plugin never changes state; remove needs the manifest's `removable`.
/// Every change writes an audit event `plugins.<action>`.
#[wrapt_core::contract]
#[async_trait]
pub trait PluginsService: Send + Sync {
    /// Every plugin, by id.
    ///
    /// # Errors
    /// `Forbidden`.
    async fn list(&self, cx: &Ctx) -> Result<Vec<PluginView>, PluginsError>;

    /// One plugin.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound`.
    async fn get(&self, cx: &Ctx, id: &str) -> Result<PluginView, PluginsError>;

    /// Enables a disabled or removed plugin; its whole `requires` closure must be enabled. A
    /// plugin that is already enabled is returned as is.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound`, `CoreImmutable`, `RequiresDisabled`, `InvalidState`.
    async fn enable(&self, cx: &Ctx, id: &str) -> Result<PluginView, PluginsError>;

    /// Disables an enabled plugin; no enabled plugin may require it.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound`, `CoreImmutable`, `RequiredBy`, `InvalidState`.
    async fn disable(&self, cx: &Ctx, id: &str) -> Result<PluginView, PluginsError>;

    /// Removes a plugin to `maintenance` (data kept); the manifest must allow it and no enabled
    /// plugin may require it.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound`, `CoreImmutable`, `NotRemovable`, `RequiredBy`, `InvalidState`.
    async fn remove(&self, cx: &Ctx, id: &str) -> Result<PluginView, PluginsError>;

    /// [`enable`](Self::enable) with the optional parts of a foundation's chain: the target's
    /// requirements that are off (`with_requirements`, which must equal the set the server sees)
    /// and, for a foundation, the plugins to switch back on with it (`restore`). An empty
    /// request is `enable`.
    ///
    /// # Errors
    /// As `enable`, plus `RequirementsChanged`, `Invalid` (`/restore`) and `CascadeUnsupported`.
    async fn enable_with(
        &self,
        cx: &Ctx,
        id: &str,
        request: &PluginEnableRequest,
    ) -> Result<PluginView, PluginsError>;

    /// [`disable`](Self::disable) with an optional cascade: for a foundation, `cascade.expected`
    /// must equal the enabled dependents the server sees, and then they are disabled with it in
    /// one transaction. An empty request is `disable`.
    ///
    /// # Errors
    /// As `disable`, plus `DependentsChanged` and `CascadeUnsupported`.
    async fn disable_with(
        &self,
        cx: &Ctx,
        id: &str,
        request: &PluginChangeRequest,
    ) -> Result<PluginView, PluginsError>;

    /// [`remove`](Self::remove) with an optional cascade (the dependents go to `disabled`).
    ///
    /// # Errors
    /// As `remove`, plus `DependentsChanged` and `CascadeUnsupported`.
    async fn remove_with(
        &self,
        cx: &Ctx,
        id: &str,
        request: &PluginChangeRequest,
    ) -> Result<PluginView, PluginsError>;

    /// Purges a plugin in `maintenance`: `confirm` must equal the id; privacy safeguards must be
    /// clear; the plugin's purge handler deletes its data; then the plugin is `purged`.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound`, `CoreImmutable`, `Invalid` (confirm), `NotInMaintenance`,
    /// `DependentsNotPurged` (a foundation whose dependents still hold data), `PurgeBlocked`, `PurgeUnsupported`, `PurgeFailed`.
    async fn purge(&self, cx: &Ctx, id: &str, confirm: &str) -> Result<PluginView, PluginsError>;

    /// What purging the plugin `id` would do to the Directory, for the purge dialog: the people
    /// and organizations deleted and the ones that stay because another plugin asserts them.
    /// Authorized like `purge`: an admin, never an agent. `directory` is `None` for a plugin that
    /// does not require the Directory and for the Directory itself. Changes nothing.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound`, `Unavailable` (the Directory is not bound or does not answer).
    async fn purge_preview(&self, cx: &Ctx, id: &str) -> Result<PurgePreview, PluginsError>;

    /// The state of every plugin and nothing else, for the shell. Any signed-in person may ask,
    /// guests included; an agent may not use it. A scoped credential needs `plugins:read`.
    ///
    /// # Errors
    /// `Forbidden`.
    async fn availability(&self, cx: &Ctx) -> Result<Vec<PluginAvailability>, PluginsError>;

    /// The caller's own preferences for the plugin `id`, by key. Any signed-in person, guests
    /// included; never an agent.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound` (no such plugin).
    async fn prefs_list(&self, cx: &Ctx, id: &str) -> Result<Vec<PluginPref>, PluginsError>;

    /// Writes the caller's preference `key` for the plugin `id`. The key is `[a-z0-9_.-]{1,64}`
    /// and the value serializes to at most 16 KiB.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound` (no such plugin), `Invalid` (`/key` or `/value`).
    async fn pref_put(
        &self,
        cx: &Ctx,
        id: &str,
        key: &str,
        value: serde_json::Value,
    ) -> Result<PluginPref, PluginsError>;

    /// Deletes the caller's preference `key` for the plugin `id`; deleting a missing key succeeds.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound` (no such plugin).
    async fn pref_delete(&self, cx: &Ctx, id: &str, key: &str) -> Result<(), PluginsError>;

    /// Replaces a service plugin's token and signing secret (PL8): the old token stops working at
    /// once, queued deliveries are cancelled and the new credentials are in the answer
    /// (`credentials`, shown once). Admin only; never an agent or a plugin token.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound`, `InvalidState` (not an enabled service plugin), `Refused`
    /// (`service_tier_unsupported`) and `Internal`.
    async fn rotate_credentials(&self, cx: &Ctx, id: &str) -> Result<PluginView, PluginsError>;

    /// The registered content of one content plugin, for the admin: pieces, `shadowed`, `dropped`
    /// and `unmet`. A person who is an admin (never an agent); a scoped credential needs
    /// `plugins:read`.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound` (not installed, purged or not a content plugin), a typed refusal
    /// (`content_invalid`) when the stored files no longer validate.
    async fn content(&self, cx: &Ctx, id: &str) -> Result<ContentBundle, PluginsError>;

    /// The last `lines` lines that the program of a process plugin wrote. A person who is an
    /// admin (never an agent).
    ///
    /// # Errors
    /// `Forbidden`; `NotFound` when the plugin has no program.
    async fn program_log(
        &self,
        cx: &Ctx,
        id: &str,
        lines: usize,
    ) -> Result<Vec<String>, PluginsError>;
}
