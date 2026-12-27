//! The root-owned Meta Ads connector adapter (CM6a, ADR-0108 as amended, ADR-0115 sections 6 and
//! 8, module author guide section 21).
//!
//! The connector is an opt-in native plugin with no schema, jobs, routes, tools or settings: it
//! is the Meta Graph client (`wrapt-integrations-meta-ads`), which the integrations service
//! hosts. What the plugin changes is gated elsewhere: the provider-availability gate and the
//! stream owner map of the integrations service (`services::integrations`), and
//! `PluginGate::passes`, which treats an opt-in plugin with no state row as inactive. The
//! Campaigns adapter binds the request port the connector reads through. This adapter registers
//! the purge handler.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};

use crate::AppBuilder;

/// The plugin id of the connector (its module namespace is `native.legacy_module`, `meta_ads`).
pub(crate) const PLUGIN: &str = "meta-ads-connector";

/// Registers the purge handler once the platform exists.
pub(crate) fn register(app: &mut AppBuilder, _late: &super::lates::Lates) {
    app.on_platform(|p| p.plugin_purges.register(Arc::new(MetaAdsPurge)));
}

/// The purge handler of the connector. The connector owns no tables, files, graph entities or
/// search documents: the connections and stored credentials of the `meta_ads` provider belong to
/// the integrations service and stay (module author guide section 21), and the imported spend,
/// the ad accounts and the staged days are Campaigns data that Campaigns' own purge removes
/// (ADR-0108 as amended, D10). There is nothing to delete and nothing that can fail or be left
/// half done. Idempotent.
pub(crate) struct MetaAdsPurge;

#[async_trait]
impl PluginPurge for MetaAdsPurge {
    fn plugin(&self) -> &str {
        PLUGIN
    }

    async fn purge(&self, _ctx: PurgeCtx<'_>) -> Result<(), PurgeFailure> {
        Ok(())
    }
}
