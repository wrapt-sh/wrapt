//! The start-up initialization of the first project's currency (ADR-0112 "Currency", fail
//! closed). Campaigns and the CRM implement the source through their own services; the registry
//! never reads their tables.

use async_trait::async_trait;

/// Where the first project's currency comes from.
#[wrapt_core::contract]
#[async_trait]
pub trait FirstProjectCurrencySource: Send + Sync {
    /// The stored `campaigns.currency`, `None` when Campaigns has no stored value (then `USD`).
    ///
    /// # Errors
    /// A failure to read it.
    async fn campaigns_currency(&self) -> Result<Option<String>, String>;

    /// Whether the CRM stores any deal amount. The CRM keeps no currency of its own (it reads the
    /// project's), so amounts that exist before the first project's currency is initialized
    /// cannot be proven to be in the currency the project would get.
    ///
    /// # Errors
    /// A failure to read it.
    async fn crm_holds_amounts(&self) -> Result<bool, String>;
}
