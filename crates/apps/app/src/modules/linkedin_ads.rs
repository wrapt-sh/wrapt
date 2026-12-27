//! The root-owned LinkedIn Ads connector adapter (CM6c, ADR-0108 as amended, ADR-0115 sections 6 and
//! 8, module author guide section 21).
//!
//! The connector is an opt-in native plugin with no schema, jobs, routes, tools or settings: it
//! is the LinkedIn Marketing API client (`wrapt-integrations-linkedin-ads`), which the integrations service
//! hosts. What the plugin changes is gated elsewhere: the provider-availability gate and the
//! stream owner map of the integrations service (`services::integrations`), and
//! `PluginGate::passes`, which treats an opt-in plugin with no state row as inactive. The
//! Campaigns adapter binds the request port the connector reads through. This adapter registers
//! the purge handler.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};

use crate::AppBuilder;

/// The plugin id of the connector (its module namespace is `native.legacy_module`, `linkedin_ads`).
pub(crate) const PLUGIN: &str = "linkedin-ads-connector";

/// Registers the purge handler once the platform exists.
pub(crate) fn register(app: &mut AppBuilder, _late: &super::lates::Lates) {
    app.on_platform(|p| p.plugin_purges.register(Arc::new(LinkedinAdsPurge)));
}

/// The purge handler of the connector. The connector owns no tables, files, graph entities or
/// search documents: the connections and stored credentials of the `linkedin_ads` provider belong to
/// the integrations service and stay (module author guide section 21), and the imported spend,
/// the ad accounts and the staged days are Campaigns data that Campaigns' own purge removes
/// (ADR-0108 as amended, D10). There is nothing to delete and nothing that can fail or be left
/// half done. Idempotent.
pub(crate) struct LinkedinAdsPurge;

#[async_trait]
impl PluginPurge for LinkedinAdsPurge {
    fn plugin(&self) -> &str {
        PLUGIN
    }

    async fn purge(&self, _ctx: PurgeCtx<'_>) -> Result<(), PurgeFailure> {
        Ok(())
    }
}
