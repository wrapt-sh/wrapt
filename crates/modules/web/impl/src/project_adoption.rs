//! The `web` module's report to the rollout gate (ADR-0112 "Rollout gate", PJ7 plan scope item 5).
//!
//! Web Analytics has no root table: its rows (goals, virtual events, rules, rebuilds, signals)
//! are scoped by `property_id`, so the module has adopted projects exactly when its properties
//! have. It reports through the analytics module's property report, which the composition root
//! hands in (a module never reads another module's tables, ADR-0002).

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_projects_api::ModuleAdoption;

/// The module id of the manifest.
const WEB: &str = "web";

struct WebAdoption {
    properties: Arc<dyn ModuleAdoption>,
}

#[async_trait]
impl ModuleAdoption for WebAdoption {
    fn module(&self) -> &str {
        WEB
    }

    async fn project_adopted(&self) -> Result<bool, String> {
        self.properties.project_adopted().await
    }

    async fn count_unscoped(&self) -> Result<i64, String> {
        self.properties.count_unscoped().await
    }
}

/// The `web` module's adoption, reporting through the analytics property count.
#[must_use]
pub fn web_adoption(properties: Arc<dyn ModuleAdoption>) -> Arc<dyn ModuleAdoption> {
    Arc::new(WebAdoption { properties })
}
