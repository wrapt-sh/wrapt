//! The types of the Stripe domain traits (DT7c, plan D4): [`StripeApi`](crate::domain::StripeApi)
//! reads Stripe through the connection's key, [`StripeEvents`](crate::domain::StripeEvents) is
//! what the Revenue module implements to receive events. Both are for system callers only.
//!
//! The DTOs live here, not in `wrapt-integrations-stripe`, because a module depends only on
//! this crate. Objects keep their bytes exactly as Stripe sent them ([`StripeRaw::bytes`]); on
//! the wire (serde) they are JSON text.

use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;

use crate::domain::{StripeApi, StripeEvents};
use crate::dto::ConnectionId;
use crate::error::IntegrationsError;
use crate::sdk::ConnectionInfo;

/// The `source_key` of a Stripe connection that sets none. A company names its own source in the
/// connection's config; existing sources keep the key they were created with.
pub const DEFAULT_SOURCE_KEY: &str = "default";
/// The label of a source created with [`DEFAULT_SOURCE_KEY`] and no label of its own.
pub const DEFAULT_SOURCE_LABEL: &str = "Default";

/// A Stripe resource that [`StripeApi`] can retrieve or list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StripeObjectKind {
    /// `customer`.
    Customer,
    /// `product`.
    Product,
    /// `price`.
    Price,
    /// `subscription`.
    Subscription,
    /// `subscription_item`.
    SubscriptionItem,
    /// `invoice`.
    Invoice,
    /// `invoiceitem`.
    InvoiceItem,
    /// `charge`.
    Charge,
    /// `refund`.
    Refund,
    /// `credit_note`.
    CreditNote,
    /// `balance_transaction`.
    BalanceTransaction,
    /// `checkout.session`.
    CheckoutSession,
    /// `event`.
    Event,
}

impl StripeObjectKind {
    /// Every kind.
    pub const ALL: [Self; 13] = [
        Self::Customer,
        Self::Product,
        Self::Price,
        Self::Subscription,
        Self::SubscriptionItem,
        Self::Invoice,
        Self::InvoiceItem,
        Self::Charge,
        Self::Refund,
        Self::CreditNote,
        Self::BalanceTransaction,
        Self::CheckoutSession,
        Self::Event,
    ];

    /// Stripe's `object` value for this kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Customer => "customer",
            Self::Product => "product",
            Self::Price => "price",
            Self::Subscription => "subscription",
            Self::SubscriptionItem => "subscription_item",
            Self::Invoice => "invoice",
            Self::InvoiceItem => "invoiceitem",
            Self::Charge => "charge",
            Self::Refund => "refund",
            Self::CreditNote => "credit_note",
            Self::BalanceTransaction => "balance_transaction",
            Self::CheckoutSession => "checkout.session",
            Self::Event => "event",
        }
    }

    /// The kind whose Stripe `object` value is `s`.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

/// How hard a call may push (ADR-0074 section 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateProfile {
    /// A backfill: 15 calls a second.
    Backfill,
    /// Steady state (fetch on notify, sweeps): 5 calls a second.
    Steady,
}

/// What to list: a page size, a place to resume from, a `created` window and anything else the
/// list endpoint takes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StripeListParams {
    /// Items per page, 1 to 100 (100 when `None`).
    pub limit: Option<u32>,
    /// Resume after this object id.
    pub starting_after: Option<String>,
    /// `created[gte]`, Unix seconds.
    pub created_gte: Option<i64>,
    /// `created[lt]`, Unix seconds.
    pub created_lt: Option<i64>,
    /// Further parameters (`status`, `customer`, `expand[]`, ...), sent as given.
    pub extra: Vec<(String, String)>,
}

mod json_text {
    //! `Bytes` that hold JSON text, on the wire as that text.
    use bytes::Bytes;
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(bytes: &Bytes, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(std::str::from_utf8(bytes).map_err(serde::ser::Error::custom)?)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Bytes, D::Error> {
        let text = String::deserialize(d).map_err(|e| de::Error::custom(e.to_string()))?;
        Ok(Bytes::from(text.into_bytes()))
    }
}

/// One Stripe object as received.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StripeRaw {
    /// The body exactly as Stripe sent it (a list item: the item's exact text).
    #[serde(with = "json_text")]
    pub bytes: Bytes,
    /// Stripe's `id`.
    pub id: String,
    /// Stripe's `object` (empty when the object has none).
    pub object: String,
    /// When the response arrived, from the injected clock.
    pub fetched_at: Timestamp,
    /// The `Stripe-Version` that was sent.
    pub api_version: String,
    /// Stripe's `Request-Id`, when well formed.
    pub request_id: Option<String>,
}

impl std::fmt::Debug for StripeRaw {
    /// Names the object and its size, never its content (ADR-0019).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StripeRaw")
            .field("id", &self.id)
            .field("object", &self.object)
            .field("len", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

/// One page of a list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StripePage {
    /// The items, in Stripe's order.
    pub items: Vec<StripeRaw>,
    /// Whether Stripe has more after this page.
    pub has_more: bool,
}

/// A Stripe event handed to Revenue.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StripeEventEnvelope {
    /// The `evt_...` id.
    pub id: String,
    /// The event type (`invoice.paid`).
    pub event_type: String,
    /// When Stripe created the event.
    pub created: Timestamp,
    /// The `object` of `data.object` (`invoice`).
    pub object_type: String,
    /// The `id` of `data.object`.
    pub object_id: String,
    /// The customer the object belongs to (the object's `customer`, or its own id for a
    /// customer), when it has one.
    pub customer_id: Option<String>,
    /// `data.object`, as JSON text.
    #[serde(with = "json_text")]
    pub data_object: Bytes,
    /// The whole event, as JSON text.
    #[serde(with = "json_text")]
    pub raw: Bytes,
}

impl std::fmt::Debug for StripeEventEnvelope {
    /// Names the event, never its content (ADR-0019).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StripeEventEnvelope")
            .field("id", &self.id)
            .field("event_type", &self.event_type)
            .field("object_type", &self.object_type)
            .field("object_id", &self.object_id)
            .finish_non_exhaustive()
    }
}

/// How an event reached Revenue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "via", rename_all = "snake_case")]
pub enum EventVia {
    /// A signed webhook delivery.
    Webhook {
        /// The stored delivery's id.
        delivery_id: String,
    },
    /// The hourly gap-fill read of `GET /v1/events`.
    GapFill,
}

/// Why a [`StripeApi`] call failed. No variant carries provider text (ADR-0018, ADR-0019).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StripeApiError {
    /// The caller is not a system or service-account context.
    #[error("not allowed")]
    Forbidden,
    /// No such connection, or no Stripe client on this server.
    #[error("stripe is unavailable")]
    Unavailable,
    /// Stripe rejected the key (401, 403): the connection needs a new key.
    #[error("the stripe key was rejected")]
    InvalidGrant,
    /// Stripe has no such resource (a list under a missing parent).
    #[error("not found")]
    NotFound,
    /// The rate limit: try again after the delay.
    #[error("rate limited; retry after {retry_after:?}")]
    RateLimited {
        /// How long to wait.
        retry_after: Duration,
    },
    /// A transient failure (5xx, timeout, connection error, open breaker).
    #[error("transient failure: {0}")]
    Transient(String),
    /// A failure retrying cannot fix; `code` is Stripe's validated code or a local one.
    #[error("permanent failure `{code}`")]
    Permanent {
        /// A short code, for example `resource_missing`.
        code: String,
    },
}

/// The [`StripeApi`] of a server without a Stripe connector: every call is
/// [`StripeApiError::Unavailable`].
#[derive(Debug, Clone, Copy, Default)]
pub struct NoStripeApi;

#[async_trait]
impl StripeApi for NoStripeApi {
    async fn retrieve(
        &self,
        _cx: &Ctx,
        _connection: ConnectionId,
        _kind: StripeObjectKind,
        _id: &str,
        _expand: &[&str],
    ) -> Result<Option<StripeRaw>, StripeApiError> {
        Err(StripeApiError::Unavailable)
    }

    async fn list_page(
        &self,
        _cx: &Ctx,
        _connection: ConnectionId,
        _kind: StripeObjectKind,
        _params: StripeListParams,
        _profile: RateProfile,
    ) -> Result<StripePage, StripeApiError> {
        Err(StripeApiError::Unavailable)
    }

    async fn invoice_lines_page(
        &self,
        _cx: &Ctx,
        _connection: ConnectionId,
        _invoice_id: &str,
        _starting_after: Option<&str>,
    ) -> Result<StripePage, StripeApiError> {
        Err(StripeApiError::Unavailable)
    }

    async fn subscription_items_page(
        &self,
        _cx: &Ctx,
        _connection: ConnectionId,
        _subscription_id: &str,
        _starting_after: Option<&str>,
    ) -> Result<StripePage, StripeApiError> {
        Err(StripeApiError::Unavailable)
    }

    async fn refunds_for_charge_page(
        &self,
        _cx: &Ctx,
        _connection: ConnectionId,
        _charge_id: &str,
        _starting_after: Option<&str>,
    ) -> Result<StripePage, StripeApiError> {
        Err(StripeApiError::Unavailable)
    }
}

/// The [`StripeEvents`] of a server where Revenue is not bound: every call is
/// [`IntegrationsError::Unavailable`], so a delivery is retried until Revenue is.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoStripeEvents;

#[async_trait]
impl StripeEvents for NoStripeEvents {
    async fn event(
        &self,
        _cx: &Ctx,
        _connection: &ConnectionInfo,
        _event: StripeEventEnvelope,
        _via: EventVia,
    ) -> Result<(), IntegrationsError> {
        Err(IntegrationsError::Unavailable)
    }

    async fn gap_exceeded(
        &self,
        _cx: &Ctx,
        _connection: &ConnectionInfo,
        _since: Timestamp,
    ) -> Result<(), IntegrationsError> {
        Err(IntegrationsError::Unavailable)
    }
}
