//! The store port of the caller's plugin preferences (PL2, ADR-0115). The rows live in the identity
//! schema (a person's data); the composition root implements this over identity so the plugins
//! service touches no other module's tables (ADR-0002).

use async_trait::async_trait;
use wrapt_core::Ctx;

use crate::dto::PluginPref;
use crate::error::PluginsError;

/// Reads and writes the caller's own rows: the person is always the context's principal.
#[wrapt_core::contract]
#[async_trait]
pub trait PluginPrefsStore: Send + Sync {
    /// The caller's preferences for `plugin`, by key.
    ///
    /// # Errors
    /// `Internal`, `Unavailable`.
    async fn list(&self, cx: &Ctx, plugin: &str) -> Result<Vec<PluginPref>, PluginsError>;

    /// Writes one preference, replacing any earlier value. The service has validated the key and
    /// the size.
    ///
    /// # Errors
    /// `Invalid`, `Internal`, `Unavailable`.
    async fn put(
        &self,
        cx: &Ctx,
        plugin: &str,
        key: &str,
        value: serde_json::Value,
    ) -> Result<PluginPref, PluginsError>;

    /// Deletes one preference; a missing key is not an error.
    ///
    /// # Errors
    /// `Internal`, `Unavailable`.
    async fn delete(&self, cx: &Ctx, plugin: &str, key: &str) -> Result<(), PluginsError>;
}
