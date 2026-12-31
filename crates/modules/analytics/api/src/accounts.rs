//! Product accounts for the Product module (DT6b I3, PRD-07 PA-FR-37/38, ADR-0062): the identity
//! graph's accounts with their CRM company, and the revenue the published Revenue views hold for
//! them. A port, not a C3 kind: the Product module shows workspaces without touching analytics
//! tables (ADR-0002).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};

use crate::AnalyticsError;

/// The most accounts one [`AccountDirectory::accounts`] call returns.
pub const ACCOUNTS_MAX: u32 = 1000;

/// An account of the identity graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountCard {
    /// The identity namespace.
    pub namespace: String,
    /// The account key the product passed to `group`.
    pub account_id: String,
    /// The name, when a trait gave one.
    pub name: Option<String>,
    /// When the account was first seen.
    pub created_at: Timestamp,
    /// The CRM company the account is linked to (`dim.account_company`); `None` without a link or
    /// without a ClickHouse store.
    pub company_id: Option<Uuid>,
}

/// The MRR and plan of an account, from Revenue's published views.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRevenue {
    /// The identity namespace.
    pub namespace: String,
    /// The account key.
    pub account_id: String,
    /// Current MRR in minor units of `currency`.
    pub mrr_cents: i64,
    /// The currency of the last movement.
    pub currency: String,
    /// The plan of the last movement, when it names one.
    pub plan: Option<String>,
    /// `paying`, `past_due` or `churned`.
    pub status: String,
}

/// Reads accounts for the Product module. `accounts` and `account` need product or web read
/// access; `account_revenue` needs `dc:revenue` or the system principal and answers
/// [`AnalyticsError::Forbidden`] otherwise. The `analytics.enabled` gate applies to all three.
#[wrapt_core::contract]
#[async_trait]
pub trait AccountDirectory: Send + Sync {
    /// Accounts by name, then key; `search` matches a part of the name or key, any case. At most
    /// `limit` (clamped to [`ACCOUNTS_MAX`]).
    ///
    /// # Errors
    /// Disabled, forbidden or a store failure.
    async fn accounts(
        &self,
        cx: &Ctx,
        namespace: Option<&str>,
        search: Option<&str>,
        limit: u32,
    ) -> Result<Vec<AccountCard>, AnalyticsError>;

    /// One account.
    ///
    /// # Errors
    /// Disabled, forbidden or a store failure.
    async fn account(
        &self,
        cx: &Ctx,
        namespace: &str,
        account_id: &str,
    ) -> Result<Option<AccountCard>, AnalyticsError>;

    /// The revenue of the given `(namespace, account id)` pairs that Revenue has linked; accounts
    /// without revenue are absent. Empty without a ClickHouse store.
    ///
    /// # Errors
    /// Disabled, forbidden (no `dc:revenue`) or a store failure.
    async fn account_revenue(
        &self,
        cx: &Ctx,
        accounts: &[(String, String)],
    ) -> Result<Vec<AccountRevenue>, AnalyticsError>;
}

/// One account's weekly active users on a day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountUsage {
    /// The identity namespace.
    pub namespace: String,
    /// The account key.
    pub account_id: String,
    /// Distinct users with a core action in the seven days ending on the day.
    pub active_users_7d: u32,
}

/// What [`UsagePublisher::publish_usage`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsagePublished {
    /// How many `product.account.usage_summarized` events were emitted.
    pub emitted: usize,
    /// True when the day was already ledgered and nothing was emitted.
    pub skipped: bool,
}

/// The write side of the daily account usage (ADR-0081): the `product` events are owned by the
/// analytics schema, so the Product module's daily job hands its numbers to this port, which
/// records the day and emits one `product.account.usage_summarized` per account in one
/// transaction. System principal only.
#[wrapt_core::contract]
#[async_trait]
pub trait UsagePublisher: Send + Sync {
    /// Emits the usage of `day` (a UTC day) once: a day that was published before emits nothing.
    ///
    /// # Errors
    /// Disabled, forbidden (not the system principal) or a store failure; a retry is safe.
    async fn publish_usage(
        &self,
        cx: &Ctx,
        day: wrapt_core::Date,
        rows: Vec<AccountUsage>,
    ) -> Result<UsagePublished, AnalyticsError>;
}
