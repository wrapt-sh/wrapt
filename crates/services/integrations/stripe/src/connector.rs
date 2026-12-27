//! The Stripe connector (plan DT7c D4): descriptor, connect and rediscover, the webhook handler
//! that forwards events to Revenue, the `stripe_event` gap-fill stream and the
//! [`StripeApi`](wrapt_integrations_api::StripeApi) implementation.
//!
//! One value serves as the [`Connector`] the core registers and, through [`api`](Self::api), as
//! the [`StripeApi`] the Revenue module reads through. Keys arrive through Connect and are read
//! only from the connection's `TokenSource`; nothing about a key is in configuration.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use async_trait::async_trait;
use bytes::Bytes;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use std::time::Duration;
use wrapt_core::Ctx;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::dto::{AuthMode, ConnectionId, Descriptor, ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    Budget, ConnCtx, ConnSelector, ConnectCtx, ConnectHandler, ConnectInput, Connector,
    ConnectorError, Discovered, Handled, Host, Rediscovered, StoredDelivery, SyncMode, SyncPage,
    SyncSource, WebhookSource,
};
use wrapt_integrations_api::stripe::{
    EventVia, RateProfile as ApiProfile, StripeApiError, StripeEventEnvelope, StripeListParams,
    StripeObjectKind, StripePage, StripeRaw,
};
use wrapt_integrations_api::{StripeApi, StripeEvents};

use crate::client::StripeClient;
use crate::config::{RateProfile, StripeClientConfig};
use crate::error::StripeError;
use crate::late::LateStripeEvents;
use crate::limiter::Limiter;
use crate::metrics::ClientMetrics;
use crate::pagination::{ListParams, ListedPage};
use crate::raw::{Fetched, RawObject};
use crate::resources::Resource;
use crate::source::{
    CURSOR_OVERLAP_SECS, EVENT_RETENTION_SECS, EVENT_TYPES, POLL_EVERY, SourceConfig,
    StripeSettings, config_schema,
};
use crate::webhook::{StripeDeliveryHandler, StripeWebhooks};

/// The one sync stream.
pub const STREAM: &str = "stripe_event";
/// The longest the client waits on a limit or a retry within one call.
const MAX_WAIT: Duration = Duration::from_secs(5);
/// The largest webhook body the ingress reads.
const MAX_BODY_BYTES: u64 = 1024 * 1024;

/// The Stripe connector.
pub struct StripeConnector {
    settings: StripeSettings,
    clock: Arc<dyn Clock>,
    metrics: Arc<ClientMetrics>,
    host: OnceLock<Arc<dyn Host>>,
    events: Arc<LateStripeEvents>,
    webhooks: StripeWebhooks,
    limiters: Mutex<HashMap<(ConnectionId, RateProfile), Arc<Limiter>>>,
}

impl std::fmt::Debug for StripeConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StripeConnector")
            .field("base_url", &self.settings.base_url.as_str())
            .field("allow_live", &self.settings.allow_live)
            .finish_non_exhaustive()
    }
}

impl StripeConnector {
    /// The connector for `settings`. `events` is where Revenue's implementation is bound later;
    /// until then webhook deliveries fail transiently and are retried.
    #[must_use]
    pub fn new(
        settings: StripeSettings,
        clock: Arc<dyn Clock>,
        events: Arc<LateStripeEvents>,
    ) -> Arc<Self> {
        let forwarder = Arc::new(Forwarder {
            events: events.clone(),
            clock: clock.clone(),
        });
        Arc::new(Self {
            webhooks: StripeWebhooks::new(clock.clone(), forwarder),
            settings,
            clock,
            metrics: Arc::new(ClientMetrics::default()),
            host: OnceLock::new(),
            events,
            limiters: Mutex::new(HashMap::new()),
        })
    }

    /// Hands the connector the core's [`Host`] (after the core is built with the connector). A
    /// second call keeps the first.
    pub fn bind_host(&self, host: Arc<dyn Host>) {
        let _ = self.host.set(host);
    }

    /// This connector as the core's [`Connector`].
    #[must_use]
    pub fn connector(self: &Arc<Self>) -> Arc<dyn Connector> {
        self.clone()
    }

    /// This connector as the [`StripeApi`] of the Revenue module.
    #[must_use]
    pub fn api(self: &Arc<Self>) -> Arc<dyn StripeApi> {
        self.clone()
    }

    fn system_cx(&self) -> Ctx {
        Ctx::system("integrations.stripe", self.clock.clone())
    }

    /// The limiter of a connection and profile, created on first use and shared by the process.
    fn limiter(
        &self,
        id: ConnectionId,
        gate: Arc<dyn wrapt_integrations_api::sdk::CallGate>,
        gate_key: &str,
        profile: RateProfile,
    ) -> Arc<Limiter> {
        self.limiters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry((id, profile))
            .or_insert_with(|| {
                Arc::new(Limiter::new(
                    gate,
                    self.clock.clone(),
                    gate_key,
                    profile,
                    MAX_WAIT,
                ))
            })
            .clone()
    }

    fn client(
        &self,
        key: SecretString,
        config: &SourceConfig,
        profile: RateProfile,
        limiter: Arc<Limiter>,
    ) -> Result<StripeClient, StripeError> {
        let mut cfg = StripeClientConfig::new(key, config.gate_key());
        cfg.base_url = self.settings.base_url.clone();
        cfg.api_version = config.api_version.clone();
        cfg.profile = profile;
        cfg.retry = self.settings.retry;
        cfg.max_wait = MAX_WAIT;
        StripeClient::new(cfg, limiter, self.clock.clone(), self.metrics.clone())
    }

    /// A client for an existing connection, with its key and its shared limiter.
    async fn client_of(
        &self,
        conn: &ConnCtx,
        profile: RateProfile,
    ) -> Result<StripeClient, ConnectorError> {
        let config = SourceConfig::parse(&conn.connection.config).map_err(bad_config)?;
        let key = conn.tokens.access_token().await?;
        let limiter = self.limiter(
            conn.connection.id,
            conn.gate.clone(),
            &config.gate_key(),
            profile,
        );
        Ok(self.client(key, &config, profile, limiter)?)
    }
}

/// A `Permanent` `bad_config` error.
fn bad_config(message: impl Into<String>) -> ConnectorError {
    ConnectorError::Permanent {
        code: "bad_config".to_owned(),
        message: message.into(),
    }
}

fn is_live(key: &SecretString) -> bool {
    let k = key.expose_secret();
    k.starts_with("sk_live_") || k.starts_with("rk_live_")
}

impl Connector for StripeConnector {
    fn descriptor(&self) -> Descriptor {
        Descriptor {
            id: "stripe".to_owned(),
            name: "Stripe".to_owned(),
            auth_mode: AuthMode::ApiKey,
            scope_kinds: vec![ScopeKind::Org],
            config_schema: config_schema(),
            secret_names: vec!["api_key".to_owned(), "webhook_secret".to_owned()],
            required_secrets: vec!["api_key".to_owned()],
            streams: vec![STREAM.to_owned()],
            max_body_bytes: MAX_BODY_BYTES,
            mark: None,
            logo: None,
        }
    }

    fn webhooks(&self) -> Option<&dyn WebhookSource> {
        Some(&self.webhooks)
    }

    fn sync(&self) -> Option<&dyn SyncSource> {
        Some(self)
    }

    fn connect(&self) -> &dyn ConnectHandler {
        self
    }
}

#[async_trait]
impl ConnectHandler for StripeConnector {
    async fn connect(
        &self,
        cx: &ConnectCtx<'_>,
        req: &ConnectInput,
    ) -> Result<Discovered, ConnectorError> {
        let config = SourceConfig::parse(&Value::Object(req.config.clone())).map_err(bad_config)?;
        let key = req
            .secrets
            .get("api_key")
            .filter(|k| !k.expose_secret().trim().is_empty())
            .ok_or_else(|| ConnectorError::Permanent {
                code: "missing_secret".to_owned(),
                message: "the API key is required".to_owned(),
            })?;
        if is_live(key) && !self.settings.allow_live {
            return Err(ConnectorError::Permanent {
                code: "live_key_refused".to_owned(),
                message: "live-mode keys are not accepted on this server".to_owned(),
            });
        }
        let limiter = Arc::new(Limiter::new(
            cx.gate.clone(),
            self.clock.clone(),
            config.gate_key(),
            RateProfile::Steady,
            MAX_WAIT,
        ));
        let client = self.client(key.clone(), &config, RateProfile::Steady, limiter)?;
        read_one_customer(&client).await?;
        Ok(Discovered {
            external_account_id: config.account_id.clone(),
            display_name: format!("Stripe \u{b7} {}", config.label),
            granted_scopes: Vec::new(),
            metadata: config.metadata(),
            credentials: Vec::new(),
        })
    }

    async fn rediscover(&self, cx: &ConnCtx) -> Result<Rediscovered, ConnectorError> {
        let config = SourceConfig::parse(&cx.connection.config).map_err(bad_config)?;
        let client = self.client_of(cx, RateProfile::Steady).await?;
        read_one_customer(&client).await?;
        Ok(Rediscovered {
            status: Status::Active,
            detail: None,
            metadata: config.metadata(),
        })
    }
}

/// The cheap read that proves the key: `GET /v1/customers?limit=1`. A `401` or `403` is
/// `InvalidGrant` (through [`StripeError`]'s conversion).
async fn read_one_customer(client: &StripeClient) -> Result<(), ConnectorError> {
    client
        .list_resource_page(
            Resource::Customers,
            ListParams {
                limit: Some(1),
                ..ListParams::default()
            },
        )
        .await
        .map(|_| ())
        .map_err(ConnectorError::from)
}

// ---------------------------------------------------------------------------------------------
// Events

#[derive(Deserialize)]
struct WireEvent {
    id: String,
    #[serde(rename = "type")]
    event_type: String,
    created: i64,
    data: WireData,
}

#[derive(Deserialize)]
struct WireData {
    object: Box<RawValue>,
}

fn bad_event(why: &str) -> ConnectorError {
    ConnectorError::Permanent {
        code: "bad_event".to_owned(),
        message: why.to_owned(),
    }
}

/// The envelope of the event whose JSON text is `raw`.
fn envelope(raw: Bytes) -> Result<StripeEventEnvelope, ConnectorError> {
    let wire: WireEvent =
        serde_json::from_slice(&raw).map_err(|_| bad_event("not a Stripe event"))?;
    let object: Value =
        serde_json::from_str(wire.data.object.get()).map_err(|_| bad_event("no data.object"))?;
    let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_owned);
    let object_type = text("object").ok_or_else(|| bad_event("data.object has no object"))?;
    let object_id = text("id").ok_or_else(|| bad_event("data.object has no id"))?;
    let customer_id = if object_type == "customer" {
        Some(object_id.clone())
    } else {
        match object.get("customer") {
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            Some(Value::Object(c)) => c.get("id").and_then(Value::as_str).map(str::to_owned),
            _ => None,
        }
    };
    let created = wire
        .created
        .checked_mul(1_000_000)
        .and_then(|us| Timestamp::from_microsecond(us).ok())
        .ok_or_else(|| bad_event("created is out of range"))?;
    Ok(StripeEventEnvelope {
        id: wire.id,
        event_type: wire.event_type,
        created,
        object_type,
        object_id,
        customer_id,
        data_object: Bytes::copy_from_slice(wire.data.object.get().as_bytes()),
        raw,
    })
}

/// How long a delivery or a gap-fill page waits when Revenue says it is not enabled.
const HELD_FOR: Duration = Duration::from_secs(60);

/// An [`IntegrationsError`] from Revenue as a connector failure: a missing dependency is
/// retried, anything else is permanent. `ProviderUnavailable` is the plugin's "not enabled" answer
/// (PL7 Revenue): the delivery is held with a snooze, which does not use an attempt, instead of
/// a transient failure that parks it after ten tries. Revenue's own failures are `Unavailable`.
fn from_integrations(e: &IntegrationsError, now: Timestamp) -> ConnectorError {
    match e {
        IntegrationsError::ProviderUnavailable => ConnectorError::Unavailable {
            until: Timestamp::from_jiff(
                now.as_jiff()
                    .checked_add(jiff::SignedDuration::from_secs(
                        i64::try_from(HELD_FOR.as_secs()).unwrap_or(60),
                    ))
                    .unwrap_or_else(|_| now.as_jiff()),
            ),
        },
        IntegrationsError::Unavailable | IntegrationsError::Internal => {
            ConnectorError::Transient(e.code().to_owned())
        }
        other => ConnectorError::Permanent {
            code: other.code().to_owned(),
            message: other.code().to_owned(),
        },
    }
}

/// The webhook handler: forwards a stored delivery to Revenue and answers `forwarded`.
struct Forwarder {
    events: Arc<LateStripeEvents>,
    clock: Arc<dyn Clock>,
}

#[async_trait]
impl StripeDeliveryHandler for Forwarder {
    async fn handle(&self, cx: &ConnCtx, d: &StoredDelivery) -> Result<Handled, ConnectorError> {
        let raw = serde_json::to_vec(&d.payload).map_err(|_| bad_event("unreadable payload"))?;
        let event = envelope(Bytes::from(raw))?;
        let ctx = Ctx::system("integrations.stripe", self.clock.clone());
        self.events
            .event(
                &ctx,
                &cx.connection,
                event,
                EventVia::Webhook {
                    delivery_id: d.id.to_string(),
                },
            )
            .await
            .map_err(|e| from_integrations(&e, self.clock.now()))?;
        Ok(Handled::Ignored("forwarded"))
    }
}

// ---------------------------------------------------------------------------------------------
// The stripe_event stream

fn unix(t: Timestamp) -> i64 {
    t.as_jiff().as_second()
}

fn first_event_error(reason: &'static str) -> ConnectorError {
    ConnectorError::Permanent {
        code: "bad_cursor".to_owned(),
        message: reason.to_owned(),
    }
}

#[async_trait]
impl SyncSource for StripeConnector {
    async fn sync(
        &self,
        cx: &ConnCtx,
        stream: &str,
        mode: SyncMode,
        cursor: Option<Value>,
        _budget: Budget,
    ) -> Result<SyncPage, ConnectorError> {
        if stream != STREAM {
            return Err(ConnectorError::Permanent {
                code: "unknown_stream".to_owned(),
                message: "the stream is not offered by Stripe".to_owned(),
            });
        }
        let now = unix(cx.now);
        let seed = || SyncPage {
            items: Vec::new(),
            cursor: Some(json!({"since": now - CURSOR_OVERLAP_SECS})),
            done: true,
        };
        if mode == SyncMode::Backfill {
            // Object backfill is Revenue's; the stream only remembers where to start.
            return Ok(seed());
        }
        let Some(cursor) = cursor else {
            return Ok(seed());
        };
        let run = match (
            cursor.get("run_start").and_then(Value::as_i64),
            cursor.get("since").and_then(Value::as_i64),
        ) {
            (Some(run_start), _) => Run {
                run_start,
                from: cursor
                    .get("from")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| first_event_error("a run cursor without `from`"))?,
                after: cursor
                    .get("after")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            },
            (None, Some(since)) => {
                if since < now - EVENT_RETENTION_SECS {
                    let since_ts = Timestamp::from_microsecond(since.saturating_mul(1_000_000))
                        .map_err(|_| first_event_error("a cursor out of range"))?;
                    self.events
                        .gap_exceeded(&self.system_cx(), &cx.connection, since_ts)
                        .await
                        .map_err(|e| from_integrations(&e, cx.now))?;
                }
                Run {
                    run_start: now,
                    from: (since - CURSOR_OVERLAP_SECS).max(now - EVENT_RETENTION_SECS),
                    after: None,
                }
            }
            (None, None) => return Err(first_event_error("a cursor without `since`")),
        };

        let client = self.client_of(cx, RateProfile::Steady).await?;
        let page = client
            .list_resource_page(
                Resource::Events,
                ListParams {
                    limit: Some(self.settings.page_size.clamp(1, 100)),
                    starting_after: run.after.clone(),
                    created_gte: Some(run.from),
                    extra: EVENT_TYPES
                        .iter()
                        .map(|t| ("types[]".to_owned(), (*t).to_owned()))
                        .collect(),
                    ..ListParams::default()
                },
            )
            .await?;
        let ctx = self.system_cx();
        let mut last_id = None;
        for item in &page.items {
            let event = envelope(item.value.bytes().clone())?;
            last_id = Some(event.id.clone());
            self.events
                .event(&ctx, &cx.connection, event, EventVia::GapFill)
                .await
                .map_err(|e| from_integrations(&e, cx.now))?;
        }
        // The page is forwarded in full: only now does the cursor move.
        Ok(match (page.has_more, last_id) {
            (true, Some(after)) => SyncPage {
                items: Vec::new(),
                cursor: Some(json!({
                    "run_start": run.run_start, "from": run.from, "after": after
                })),
                done: false,
            },
            _ => SyncPage {
                items: Vec::new(),
                cursor: Some(json!({"since": run.run_start})),
                done: true,
            },
        })
    }

    fn poll_every(&self, stream: &str) -> Option<Duration> {
        (stream == STREAM).then_some(POLL_EVERY)
    }
}

/// Where a gap-fill run stands.
struct Run {
    /// When the run began; the resting cursor once it is done.
    run_start: i64,
    /// The `created[gte]` of every page of the run.
    from: i64,
    /// The last event of the previous page.
    after: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// StripeApi

fn resource_of(kind: StripeObjectKind) -> Resource {
    match kind {
        StripeObjectKind::Customer => Resource::Customers,
        StripeObjectKind::Product => Resource::Products,
        StripeObjectKind::Price => Resource::Prices,
        StripeObjectKind::Subscription => Resource::Subscriptions,
        StripeObjectKind::SubscriptionItem => Resource::SubscriptionItems,
        StripeObjectKind::Invoice => Resource::Invoices,
        StripeObjectKind::InvoiceItem => Resource::InvoiceItems,
        StripeObjectKind::Charge => Resource::Charges,
        StripeObjectKind::Refund => Resource::Refunds,
        StripeObjectKind::CreditNote => Resource::CreditNotes,
        StripeObjectKind::BalanceTransaction => Resource::BalanceTransactions,
        StripeObjectKind::CheckoutSession => Resource::CheckoutSessions,
        StripeObjectKind::Event => Resource::Events,
    }
}

const fn profile_of(p: ApiProfile) -> RateProfile {
    match p {
        ApiProfile::Backfill => RateProfile::Backfill,
        ApiProfile::Steady => RateProfile::Steady,
    }
}

/// A [`StripeError`] as the domain error. Only validated codes survive; no provider text.
fn api_error(e: StripeError) -> StripeApiError {
    match e {
        StripeError::Unauthorized(_) | StripeError::Forbidden(_) => StripeApiError::InvalidGrant,
        StripeError::NotFound(_) => StripeApiError::NotFound,
        StripeError::RateLimited { retry_after, .. } => StripeApiError::RateLimited { retry_after },
        StripeError::Transient(kind) => StripeApiError::Transient(kind),
        StripeError::InvalidRequest(d) => StripeApiError::Permanent {
            code: d.code.unwrap_or_else(|| "invalid_request".to_owned()),
        },
        StripeError::BadResponse(_) => StripeApiError::Permanent {
            code: "bad_response".to_owned(),
        },
        StripeError::Gate(g) => connector_api_error(g),
    }
}

fn connector_api_error(e: ConnectorError) -> StripeApiError {
    match e {
        ConnectorError::Unauthorized
        | ConnectorError::InvalidGrant(_)
        | ConnectorError::Revoked(_) => StripeApiError::InvalidGrant,
        ConnectorError::RateLimited { retry_after } => StripeApiError::RateLimited { retry_after },
        ConnectorError::Unavailable { .. } => StripeApiError::Unavailable,
        ConnectorError::Permanent { code, .. } => StripeApiError::Permanent { code },
        ConnectorError::NotFound => StripeApiError::NotFound,
        other => StripeApiError::Transient(match other {
            ConnectorError::Transient(kind) => kind,
            _ => "unknown".to_owned(),
        }),
    }
}

fn to_raw(f: Fetched<RawObject>) -> Result<StripeRaw, StripeApiError> {
    let id = f
        .value
        .id()
        .map(str::to_owned)
        .ok_or_else(|| StripeApiError::Permanent {
            code: "bad_response".to_owned(),
        })?;
    Ok(StripeRaw {
        id,
        object: f.value.object().unwrap_or_default().to_owned(),
        bytes: f.value.bytes().clone(),
        fetched_at: f.fetched_at,
        api_version: f.api_version,
        request_id: f.request_id,
    })
}

fn to_page(p: ListedPage) -> Result<StripePage, StripeApiError> {
    Ok(StripePage {
        items: p.items.into_iter().map(to_raw).collect::<Result<_, _>>()?,
        has_more: p.has_more,
    })
}

impl StripeConnector {
    /// The client of `connection` for a system caller.
    async fn api_client(
        &self,
        cx: &Ctx,
        connection: ConnectionId,
        profile: RateProfile,
    ) -> Result<StripeClient, StripeApiError> {
        if !matches!(
            cx.principal().kind,
            PrincipalKind::System | PrincipalKind::ServiceAccount
        ) {
            return Err(StripeApiError::Forbidden);
        }
        let host = self.host.get().ok_or(StripeApiError::Unavailable)?;
        let conn = host
            .conn_ctx(cx, "stripe", ConnSelector::Id(connection))
            .await
            .map_err(|_| StripeApiError::Unavailable)?
            .ok_or(StripeApiError::Unavailable)?;
        self.client_of(&conn, profile)
            .await
            .map_err(connector_api_error)
    }
}

#[async_trait]
impl StripeApi for StripeConnector {
    async fn retrieve(
        &self,
        cx: &Ctx,
        connection: ConnectionId,
        kind: StripeObjectKind,
        id: &str,
        expand: &[&str],
    ) -> Result<Option<StripeRaw>, StripeApiError> {
        let client = self.api_client(cx, connection, RateProfile::Steady).await?;
        let resource = resource_of(kind);
        let path = resource.retrieve_path(id).map_err(api_error)?;
        // The resource's own expansions always apply; the caller's come on top.
        let mut names: Vec<&str> = resource.retrieve_expand().to_vec();
        for name in expand {
            if !names.contains(name) {
                names.push(name);
            }
        }
        match client.retrieve(&path, &names).await.map_err(api_error)? {
            Some(fetched) => to_raw(fetched).map(Some),
            None => Ok(None),
        }
    }

    async fn list_page(
        &self,
        cx: &Ctx,
        connection: ConnectionId,
        kind: StripeObjectKind,
        params: StripeListParams,
        profile: ApiProfile,
    ) -> Result<StripePage, StripeApiError> {
        let client = self.api_client(cx, connection, profile_of(profile)).await?;
        let page = client
            .list_resource_page(
                resource_of(kind),
                ListParams {
                    limit: params.limit,
                    starting_after: params.starting_after,
                    created_gte: params.created_gte,
                    created_lt: params.created_lt,
                    extra: params.extra,
                },
            )
            .await
            .map_err(api_error)?;
        to_page(page)
    }

    async fn invoice_lines_page(
        &self,
        cx: &Ctx,
        connection: ConnectionId,
        invoice_id: &str,
        starting_after: Option<&str>,
    ) -> Result<StripePage, StripeApiError> {
        let client = self.api_client(cx, connection, RateProfile::Steady).await?;
        let page = client
            .invoice_lines_page(invoice_id, starting_after)
            .await
            .map_err(api_error)?;
        to_page(page)
    }

    async fn subscription_items_page(
        &self,
        cx: &Ctx,
        connection: ConnectionId,
        subscription_id: &str,
        starting_after: Option<&str>,
    ) -> Result<StripePage, StripeApiError> {
        let client = self.api_client(cx, connection, RateProfile::Steady).await?;
        let page = client
            .list_resource_page(
                Resource::SubscriptionItems,
                ListParams {
                    starting_after: starting_after.map(str::to_owned),
                    extra: vec![("subscription".to_owned(), subscription_id.to_owned())],
                    ..ListParams::default()
                },
            )
            .await
            .map_err(api_error)?;
        to_page(page)
    }

    async fn refunds_for_charge_page(
        &self,
        cx: &Ctx,
        connection: ConnectionId,
        charge_id: &str,
        starting_after: Option<&str>,
    ) -> Result<StripePage, StripeApiError> {
        let client = self.api_client(cx, connection, RateProfile::Steady).await?;
        let page = client
            .list_resource_page(
                Resource::Refunds,
                ListParams {
                    starting_after: starting_after.map(str::to_owned),
                    extra: vec![("charge".to_owned(), charge_id.to_owned())],
                    ..ListParams::default()
                },
            )
            .await
            .map_err(api_error)?;
        to_page(page)
    }
}
