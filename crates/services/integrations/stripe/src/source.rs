//! The settings of the Stripe connector and the per-connection config (plan DT7c D4).

use std::time::Duration;

use serde_json::{Value, json};
use url::Url;

use crate::config::{DEFAULT_API_VERSION, DEFAULT_BASE_URL, RetryPolicy};

pub use wrapt_integrations_api::stripe::{DEFAULT_SOURCE_KEY, DEFAULT_SOURCE_LABEL};

/// Server settings of the connector (`[integrations.stripe]`).
#[derive(Debug, Clone)]
pub struct StripeSettings {
    /// Stripe's API (`https`, or `http` on loopback for the fake).
    pub base_url: Url,
    /// Accept `sk_live_`/`rk_live_` keys. Off by default (PRD REV-FR-01: test-mode sources in
    /// development and staging only).
    pub allow_live: bool,
    /// The client's retries. Tests shorten them.
    pub retry: RetryPolicy,
    /// Events per page of the `stripe_event` stream (1 to 100). Tests shrink it.
    pub page_size: u32,
}

impl StripeSettings {
    /// Settings for the API at `base_url` with the defaults.
    #[must_use]
    pub fn new(base_url: Url) -> Self {
        Self {
            base_url,
            allow_live: false,
            retry: RetryPolicy::default(),
            page_size: 100,
        }
    }
}

impl Default for StripeSettings {
    fn default() -> Self {
        #[allow(clippy::expect_used)]
        Self::new(Url::parse(DEFAULT_BASE_URL).expect("DEFAULT_BASE_URL is a valid URL"))
    }
}

/// The non-secret config of one connection, with its defaults applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceConfig {
    /// The Revenue source key (`^[a-z][a-z0-9_]{1,30}$`).
    pub source_key: String,
    /// The display label.
    pub label: String,
    /// The Stripe account id (`acct_...`).
    pub account_id: String,
    /// The pinned `Stripe-Version`.
    pub api_version: String,
    /// The reporting currency (three lowercase letters), when set.
    pub currency: Option<String>,
    /// The reporting time zone, when set.
    pub reporting_timezone: Option<String>,
    /// The subscription metadata key that holds the seat count, when set.
    pub seat_metadata_key: Option<String>,
    /// The metadata key that holds the workspace id, when set.
    pub workspace_metadata_key: Option<String>,
}

const KEYS: [&str; 8] = [
    "source_key",
    "label",
    "account_id",
    "api_version",
    "currency",
    "reporting_timezone",
    "seat_metadata_key",
    "workspace_metadata_key",
];

fn valid_source_key(s: &str) -> bool {
    let mut chars = s.chars();
    (2..=31).contains(&s.len())
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn valid_account(s: &str) -> bool {
    s.strip_prefix("acct_").is_some_and(|rest| {
        !rest.is_empty() && rest.len() <= 60 && rest.chars().all(|c| c.is_ascii_alphanumeric())
    })
}

fn plain(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.len() <= max && !s.chars().any(char::is_control)
}

impl SourceConfig {
    /// Parses and checks a connection's config.
    ///
    /// # Errors
    /// A short reason that names the field and never a value.
    pub fn parse(config: &Value) -> Result<Self, String> {
        let Some(map) = config.as_object() else {
            return Err("the config must be an object".to_owned());
        };
        if let Some(extra) = map.keys().find(|k| !KEYS.contains(&k.as_str())) {
            return Err(format!("unknown field `{extra}`"));
        }
        let text = |key: &str, max: usize| -> Result<Option<String>, String> {
            match map.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) if plain(s, max) => Ok(Some(s.clone())),
                Some(_) => Err(format!("`{key}` is not a valid text")),
            }
        };
        let source_key = text("source_key", 31)?.unwrap_or_else(|| DEFAULT_SOURCE_KEY.to_owned());
        if !valid_source_key(&source_key) {
            return Err("`source_key` must match ^[a-z][a-z0-9_]{1,30}$".to_owned());
        }
        let account_id = text("account_id", 64)?.ok_or("`account_id` is required")?;
        if !valid_account(&account_id) {
            return Err("`account_id` must be a Stripe account id (acct_...)".to_owned());
        }
        let currency = text("currency", 3)?;
        if currency
            .as_ref()
            .is_some_and(|c| c.len() != 3 || !c.chars().all(|ch| ch.is_ascii_lowercase()))
        {
            return Err("`currency` must be three lowercase letters".to_owned());
        }
        Ok(Self {
            source_key,
            label: text("label", 100)?.unwrap_or_else(|| DEFAULT_SOURCE_LABEL.to_owned()),
            account_id,
            api_version: text("api_version", 40)?.unwrap_or_else(|| DEFAULT_API_VERSION.to_owned()),
            currency,
            reporting_timezone: text("reporting_timezone", 64)?,
            seat_metadata_key: text("seat_metadata_key", 64)?,
            workspace_metadata_key: text("workspace_metadata_key", 64)?,
        })
    }

    /// The limiter key, one bucket per source (`stripe:<source key>`).
    #[must_use]
    pub fn gate_key(&self) -> String {
        format!("stripe:{}", self.source_key)
    }

    /// The provider facts kept with the connection.
    #[must_use]
    pub fn metadata(&self) -> Value {
        json!({
            "source_key": self.source_key,
            "label": self.label,
            "api_version": self.api_version,
            "currency": self.currency,
            "reporting_timezone": self.reporting_timezone,
        })
    }
}

/// The JSON Schema of the connect `config` object.
#[must_use]
pub fn config_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "source_key": {
                "type": "string", "pattern": "^[a-z][a-z0-9_]{1,30}$", "default": DEFAULT_SOURCE_KEY
            },
            "label": {"type": "string", "minLength": 1, "maxLength": 100, "default": DEFAULT_SOURCE_LABEL},
            "account_id": {"type": "string", "pattern": "^acct_[A-Za-z0-9]{1,60}$"},
            "api_version": {"type": "string", "minLength": 1, "maxLength": 40, "default": DEFAULT_API_VERSION},
            "currency": {"type": "string", "pattern": "^[a-z]{3}$"},
            "reporting_timezone": {"type": "string", "minLength": 1, "maxLength": 64},
            "seat_metadata_key": {"type": "string", "minLength": 1, "maxLength": 64},
            "workspace_metadata_key": {"type": "string", "minLength": 1, "maxLength": 64}
        },
        "required": ["account_id"],
        "additionalProperties": false
    })
}

/// Five minutes of overlap: events are listed from the cursor minus this many seconds.
pub(crate) const CURSOR_OVERLAP_SECS: i64 = 300;
/// Stripe keeps events for 30 days.
pub(crate) const EVENT_RETENTION_SECS: i64 = 30 * 24 * 3600;
/// How often the stream is polled.
pub(crate) const POLL_EVERY: Duration = Duration::from_secs(3600);

/// The event types the gap-fill reads (ADR-0074 section 5; `*` matches a family). One call
/// holds at most 20 (Stripe's limit).
/// `customer.*` includes `customer.subscription.*` and `charge.*` includes
/// `charge.refund.updated`.
pub(crate) const EVENT_TYPES: [&str; 9] = [
    "customer.*",
    "product.*",
    "price.*",
    "invoice.*",
    "invoiceitem.*",
    "charge.*",
    "refund.*",
    "credit_note.*",
    "checkout.session.completed",
];
