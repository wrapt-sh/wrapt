//! The trait Threads and Loops implement so the core can tell the egress tier and the internet
//! tools who is in which sandbox and what each may reach (AG3 plan D8).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use wrapt_core::Ctx;

use crate::internal::{EgressDenial, SandboxEgress};
use crate::policy::EffectivePolicy;

/// A directory call failed. The egress tier keeps its last snapshot on error.
#[derive(Debug, Clone, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectoryError {
    /// The provider cannot answer right now.
    #[error("egress directory unavailable: {0}")]
    Unavailable(String),
    /// A bug or an unexpected failure in the provider.
    #[error("egress directory failed: {0}")]
    Internal(String),
}

/// Implemented by modules that own sandboxes; registered with `AppBuilder::egress_directory`.
#[wrapt_core::contract]
#[async_trait]
pub trait EgressDirectory: Send + Sync {
    /// Every live sandbox this provider owns, with addresses, policy and integrations.
    ///
    /// # Errors
    ///
    /// [`DirectoryError`]; one provider failing fails the whole directory answer.
    async fn sandboxes(&self, cx: &Ctx) -> Result<Vec<SandboxEgress>, DirectoryError>;

    /// The effective policy of the thread or run `subject`, or `None` when this provider does not
    /// own it. Used by `internet.fetch` and `internet.search`.
    ///
    /// # Errors
    ///
    /// [`DirectoryError`].
    async fn policy_for_subject(
        &self,
        cx: &Ctx,
        subject: &str,
    ) -> Result<Option<EffectivePolicy>, DirectoryError>;

    /// Denials to surface (events, chat card, auto-suspend counting).
    ///
    /// Delivery is **at-least-once**. When another provider fails the same batch the core answers
    /// `503` and the egress tier posts the batch again under the same `Idempotency-Key`, so this
    /// provider receives the same denials again, with the same [`EgressDenial::id`]. Providers
    /// must deduplicate by that id.
    ///
    /// # Errors
    ///
    /// [`DirectoryError`].
    async fn record_denials(
        &self,
        cx: &Ctx,
        denials: &[EgressDenial],
    ) -> Result<(), DirectoryError>;
}
