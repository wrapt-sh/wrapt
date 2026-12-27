//! The Stripe connector crate (ADR-0074, DT7a).
//!
//! It is a connector crate in the sense of ADR-0015 "As built (SV3)": it sits beside the GitHub
//! connector under `crates/services/integrations/`, depends only on platform and
//! `-api` crates, and has no database and no events. The Revenue module (DT7c) reaches it through
//! the composition root, never directly.
//!
//! * [`config`]: [`StripeClientConfig`], the pinned API version, the rate profile and the retry
//!   policy, with the validation that keeps the key off clear-text connections.
//! * [`error`]: [`StripeError`], the content-free error type (Stripe's free-text `message` is
//!   never kept, ADR-0018, ADR-0019) and its mapping to the SDK's `ConnectorError`.
//! * [`webhook`]: `Stripe-Signature` verification against every active secret and every `v1`
//!   signature in constant time ([`verify_signature`]), and [`StripeWebhooks`], the SDK's
//!   `WebhookSource` for Stripe events.
//!
//! * [`client`]: [`StripeClient`], raw bytes in and out ([`RawObject`], [`Fetched`]) at a pinned
//!   `Stripe-Version`, retries with full jitter, idempotent `POST`s ([`IdempotencyKey`]).
//! * [`limiter`]: [`Limiter`], the per-source budget shared across workers through the SDK's
//!   `CallGate` (per-second window keys), in-process smoothing, the in-flight cap and the 429
//!   cooldown; [`metrics`]: [`ClientMetrics`].
//!
//! * [`pagination`], [`resources`]: lazy lists ([`ListParams`], [`Pages`]) and the resource
//!   catalogue ([`Resource`]) with the invoice-line and event helpers on [`StripeClient`].
//!
//! Time comes from an injected `Clock`, never from the wall clock.

// `StripeError` carries a content-free `Diagnostic` by value (D6); it is only ever on the error path.
#![allow(clippy::result_large_err)]

pub mod client;
pub mod config;
pub mod connector;
pub mod error;
#[cfg(feature = "fake")]
pub mod fake;
pub mod idempotency;
pub mod late;
pub mod limiter;
pub mod metrics;
pub mod pagination;
pub mod raw;
pub mod resources;
pub mod source;
pub mod webhook;

pub use client::{StripeClient, USER_AGENT};
pub use connector::{STREAM, StripeConnector};
pub use late::LateStripeEvents;
pub use source::{SourceConfig, StripeSettings};

pub use config::{
    ConfigError, DEFAULT_API_VERSION, DEFAULT_BASE_URL, RateProfile, RetryPolicy,
    StripeClientConfig,
};
pub use error::{Diagnostic, StripeError, parse_error_body};
pub use idempotency::IdempotencyKey;
pub use limiter::{Limiter, Permit};
pub use metrics::{ClientMetrics, MetricsSnapshot};
pub use pagination::{DEFAULT_LIMIT, ListParams, ListedPage, MAX_LIMIT, Pages};
pub use raw::{Fetched, RawObject};
pub use resources::{MAX_EVENT_TYPES, Resource};
pub use webhook::{
    DEFAULT_TOLERANCE, IgnoreDeliveries, SignatureError, StripeDeliveryHandler, StripeWebhooks,
    sign, verify_signature,
};
