//! The question the peek asks of the plugins service: what a plugin is called and whether it is
//! on, for the plugins that assert a record (ADR-0126 section 13, "an off plugin is labelled as
//! off"). A narrow port, so the Directory does not depend on the plugins implementation.

use serde::{Deserialize, Serialize};

/// What the peek shows of a plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginLabel {
    /// The plugin id (`crm`, `web-analytics`).
    pub id: String,
    /// The display name.
    pub name: String,
    /// `enabled`, `disabled`, `maintenance` or `purged`.
    pub state: String,
}

/// The plugins' names and states.
#[wrapt_core::contract]
#[async_trait::async_trait]
pub trait PluginLabels: Send + Sync {
    /// The labels of the plugins in `ids`. A plugin that is not installed has no label; the
    /// caller shows its id and treats it as gone.
    async fn labels(&self, ids: &[String]) -> Vec<PluginLabel>;
}
