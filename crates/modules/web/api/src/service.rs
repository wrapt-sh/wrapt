//! The web service trait.

use async_trait::async_trait;
use wrapt_core::Ctx;

use crate::WebError;

/// The web analytics service. The A1 skeleton carries only the kill-switch check; goals,
/// virtual events, channel rules and rebuilds are added by DT5a groups 2 to 5.
#[wrapt_core::contract]
#[async_trait]
pub trait WebService: Send + Sync {
    /// Succeeds while `web.enabled` is on for the caller.
    ///
    /// # Errors
    /// [`WebError::Disabled`] while the switch is off.
    async fn ensure_enabled(&self, cx: &Ctx) -> Result<(), WebError>;
}
