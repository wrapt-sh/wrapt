//! A fake connector for tests of this crate and of the connectors' consumers (feature
//! `testing`): scriptable connect, refresh, webhook and sync behaviour, with call counters.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use url::Url;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::dto::{AuthMode, Descriptor, ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    AuthRequest, Budget, CallGate, ConnCtx, ConnectCtx, ConnectHandler, ConnectInput, Connector,
    ConnectorError, CredentialKind, Delivery, Discovered, Handled, HandshakeReply,
    InitialCredential, IssuedToken, OAuthProvider, RawRequest, Rediscovered, RefreshCtx,
    StoredDelivery, SyncMode, SyncPage, SyncSource, TokenRefresher, TokenRevoker, TokenSet,
    TrackedToken, Verified, VerifyError, WebhookSource,
};

use crate::util::plus_secs;

/// What one `sync` call was given.
#[derive(Debug, Clone, PartialEq)]
pub struct SyncCall {
    /// The stream.
    pub stream: String,
    /// The mode of the run.
    pub mode: SyncMode,
    /// The stored cursor handed in.
    pub cursor: Option<Value>,
    /// The budget's `since`.
    pub since: Option<Timestamp>,
    /// The budget's deadline.
    pub deadline: Timestamp,
    /// The budget's page limit.
    pub max_pages: u32,
    /// The connection's granted scopes as the connector saw them.
    pub granted_scopes: Vec<String>,
}

/// The state a test scripts and inspects.
pub struct FakeState {
    handles: AtomicU32,
    connects: AtomicU32,
    refreshes: AtomicU32,
    rediscovers: AtomicU32,
    token_lifetime_secs: AtomicI64,
    /// Fails `connect` with this error once.
    pub reject_connect: Mutex<Option<ConnectorError>>,
    /// Answers for the next refreshes; empty: a fresh `fake-token-<n>`.
    pub refresh_script: Mutex<VecDeque<Result<IssuedToken, ConnectorError>>>,
    /// How long each refresh takes (real time), to make races observable.
    pub refresh_delay: Mutex<Duration>,
    /// Pages for the next `sync` calls; empty: one empty final page.
    pub sync_pages: Mutex<VecDeque<Result<SyncPage, ConnectorError>>>,
    /// Answers for the next `handle` calls; empty: `Ignored("fake")`.
    pub handle_script: Mutex<VecDeque<Result<Handled, ConnectorError>>>,
    /// The answer of `rediscover`; default: active.
    pub rediscover: Mutex<Result<Rediscovered, ConnectorError>>,
    /// Every `sync` call, in order.
    pub sync_calls: Mutex<Vec<SyncCall>>,
    /// How long each `sync` call takes (real time), to make races observable.
    pub sync_delay: Mutex<Duration>,
    /// How long each `handle` call takes (real time), to make races observable.
    pub handle_delay: Mutex<Duration>,
    /// The names of the secrets the last `connect` got, sorted.
    pub last_connect_secrets: Mutex<Vec<String>>,
    /// Runs inside `sync` before it answers (a reconnect that commits while a run's request is
    /// in flight).
    pub on_sync: Mutex<Option<ExchangeHook>>,
    /// Answers for the next `revoke_tracked` calls; empty: `Ok`.
    pub revoke_script: Mutex<VecDeque<Result<(), ConnectorError>>>,
    /// Every token `revoke_tracked` was called with, in order (fictional tokens in tests).
    pub revoke_calls: Mutex<Vec<String>>,
    /// How long each `revoke_tracked` call takes (real time), to make races observable.
    pub revoke_delay: Mutex<Duration>,
    /// What `stale_tracked` answers.
    pub stale_ids: Mutex<Vec<Uuid>>,
    /// Every `stale_tracked` call: the connection and the ids of the live tokens it was given.
    pub stale_calls: Mutex<Vec<(Uuid, Vec<Uuid>)>>,
}

impl FakeState {
    fn new() -> Self {
        Self {
            handles: AtomicU32::new(0),
            sync_calls: Mutex::new(Vec::new()),
            sync_delay: Mutex::new(Duration::ZERO),
            handle_delay: Mutex::new(Duration::ZERO),
            connects: AtomicU32::new(0),
            refreshes: AtomicU32::new(0),
            rediscovers: AtomicU32::new(0),
            token_lifetime_secs: AtomicI64::new(3600),
            reject_connect: Mutex::new(None),
            refresh_script: Mutex::new(VecDeque::new()),
            refresh_delay: Mutex::new(Duration::ZERO),
            sync_pages: Mutex::new(VecDeque::new()),
            handle_script: Mutex::new(VecDeque::new()),
            rediscover: Mutex::new(Ok(Rediscovered {
                status: Status::Active,
                detail: None,
                metadata: json!({"rediscovered": true}),
            })),
            last_connect_secrets: Mutex::new(Vec::new()),
            on_sync: Mutex::new(None),
            revoke_script: Mutex::new(VecDeque::new()),
            revoke_calls: Mutex::new(Vec::new()),
            revoke_delay: Mutex::new(Duration::ZERO),
            stale_ids: Mutex::new(Vec::new()),
            stale_calls: Mutex::new(Vec::new()),
        }
    }

    /// How many times `connect` ran.
    #[must_use]
    pub fn connects(&self) -> u32 {
        self.connects.load(Ordering::SeqCst)
    }

    /// How many times the refresher ran.
    #[must_use]
    pub fn refreshes(&self) -> u32 {
        self.refreshes.load(Ordering::SeqCst)
    }

    /// How many times `handle` ran.
    #[must_use]
    pub fn handles(&self) -> u32 {
        self.handles.load(Ordering::SeqCst)
    }

    /// A copy of the `sync` calls so far.
    #[must_use]
    pub fn sync_calls(&self) -> Vec<SyncCall> {
        self.sync_calls
            .lock()
            .map(|c| c.clone())
            .unwrap_or_default()
    }

    /// How many times `rediscover` ran.
    #[must_use]
    pub fn rediscovers(&self) -> u32 {
        self.rediscovers.load(Ordering::SeqCst)
    }

    /// How long freshly issued tokens live (default one hour).
    pub fn set_token_lifetime_secs(&self, secs: i64) {
        self.token_lifetime_secs.store(secs, Ordering::SeqCst);
    }
}

/// A scriptable connector.
pub struct FakeConnector {
    descriptor: Descriptor,
    state: Arc<FakeState>,
    /// The account id `connect` discovers when the config names none.
    account: &'static str,
    /// Streams the core polls (`SyncSource::poll_every`), with their intervals.
    polled: BTreeMap<String, Duration>,
    /// What `poll_every_for` answers for a resting cursor `{"hot": true}`; `None`: the
    /// stream's `polled` interval.
    hot_poll: Option<Duration>,
}

impl FakeConnector {
    fn build(descriptor: Descriptor) -> Arc<Self> {
        Arc::new(Self {
            descriptor,
            state: Arc::new(FakeState::new()),
            account: "fake-account",
            polled: BTreeMap::new(),
            hot_poll: None,
        })
    }

    /// A plain org connector `id`: API-key auth, secrets `token` (required) and
    /// `webhook_secret`, one stream `items`; webhooks, sync and refresh all work.
    #[must_use]
    pub fn new(id: &str) -> Arc<Self> {
        Self::build(Descriptor {
            id: id.to_owned(),
            name: format!("Fake {id}"),
            auth_mode: AuthMode::ApiKey,
            scope_kinds: vec![ScopeKind::Org],
            config_schema: json!({
                "type": "object",
                "properties": {"account_id": {"type": "string"}},
                "additionalProperties": false
            }),
            secret_names: vec!["token".to_owned(), "webhook_secret".to_owned()],
            required_secrets: vec!["token".to_owned()],
            streams: vec!["items".to_owned()],
            max_body_bytes: 1024 * 1024,
            mark: None,
            logo: None,
        })
    }

    /// As [`new`](Self::new) with the given scopes (add `ScopeKind::User` for user connections).
    #[must_use]
    pub fn with_scopes(id: &str, scopes: &[ScopeKind]) -> Arc<Self> {
        let base = Self::new(id);
        let mut descriptor = base.descriptor.clone();
        descriptor.scope_kinds = scopes.to_vec();
        Self::build(descriptor)
    }

    /// As [`new`](Self::new) with the given display name and streams (for example an ad connector
    /// declaring `meta_ad_report_day`).
    #[must_use]
    pub fn with_streams(id: &str, name: &str, streams: &[&str]) -> Arc<Self> {
        let base = Self::new(id);
        let mut descriptor = base.descriptor.clone();
        name.clone_into(&mut descriptor.name);
        descriptor.streams = streams.iter().map(|s| (*s).to_owned()).collect();
        Self::build(descriptor)
    }

    /// Shaped like the GitHub App connector: id `github`, app-installation auth, config
    /// `{installation_id}`, one optional secret `webhook_secret`, the two GitHub streams.
    #[must_use]
    pub fn github_like() -> Arc<Self> {
        Self::build(Descriptor {
            id: "github".to_owned(),
            name: "GitHub".to_owned(),
            auth_mode: AuthMode::AppInstallation,
            scope_kinds: vec![ScopeKind::Org],
            config_schema: json!({
                "type": "object",
                "properties": {"installation_id": {"type": "string", "minLength": 1}},
                "required": ["installation_id"],
                "additionalProperties": false
            }),
            secret_names: vec!["webhook_secret".to_owned()],
            required_secrets: vec![],
            streams: vec!["github_pull_request".to_owned(), "github_branch".to_owned()],
            max_body_bytes: 5 * 1024 * 1024,
            mark: None,
            logo: None,
        })
    }

    /// Shaped like the Acme connector: id `acme`, service-token auth, org and user scope, config
    /// `{base_url, product_id?, environment_id?}`, required secret `token`, no streams.
    #[must_use]
    pub fn acme_like() -> Arc<Self> {
        Self::build(Descriptor {
            id: "acme".to_owned(),
            name: "Acme".to_owned(),
            auth_mode: AuthMode::ServiceToken,
            scope_kinds: vec![ScopeKind::Org, ScopeKind::User],
            config_schema: json!({
                "type": "object",
                "properties": {
                    "base_url": {"type": "string", "minLength": 1},
                    "product_id": {"type": "string", "minLength": 1},
                    "environment_id": {"type": "string"}
                },
                "required": ["base_url"],
                "additionalProperties": false
            }),
            secret_names: vec!["token".to_owned()],
            required_secrets: vec!["token".to_owned()],
            streams: vec![],
            max_body_bytes: 1024 * 1024,
            mark: None,
            logo: None,
        })
    }

    /// Shaped like the Granola connector: id `granola`, API-key auth, config `{folder_id}`,
    /// required secret `api_key`, account `workspace`, streams `granola_note` (backfilled and
    /// reconciled) and `granola_note_changes` (polled every 120 s).
    #[must_use]
    pub fn granola_like() -> Arc<Self> {
        let descriptor = Descriptor {
            id: "granola".to_owned(),
            name: "Granola".to_owned(),
            auth_mode: AuthMode::ApiKey,
            scope_kinds: vec![ScopeKind::Org],
            config_schema: json!({
                "type": "object",
                "properties": {"folder_id": {"type": "string", "minLength": 1}},
                "required": ["folder_id"],
                "additionalProperties": false
            }),
            secret_names: vec!["api_key".to_owned()],
            required_secrets: vec!["api_key".to_owned()],
            streams: vec!["granola_note".to_owned(), "granola_note_changes".to_owned()],
            max_body_bytes: 1024 * 1024,
            mark: None,
            logo: None,
        };
        Arc::new(Self {
            descriptor,
            state: Arc::new(FakeState::new()),
            account: "workspace",
            polled: BTreeMap::from([("granola_note_changes".to_owned(), Duration::from_secs(120))]),
            // a resting cursor `{"hot": true}` is polled every 30 s (tests of `poll_every_for`)
            hot_poll: Some(Duration::from_secs(30)),
        })
    }

    /// Shaped like the Zoom connector: id `zoom`, app-installation style auth (a token minted
    /// from static app credentials), config `{account_id}`, no secret, stream `zoom_recording`
    /// (polled every 15 minutes).
    #[must_use]
    pub fn zoom_like() -> Arc<Self> {
        let descriptor = Descriptor {
            id: "zoom".to_owned(),
            name: "Zoom".to_owned(),
            auth_mode: AuthMode::AppInstallation,
            scope_kinds: vec![ScopeKind::Org],
            config_schema: json!({
                "type": "object",
                "properties": {"account_id": {"type": "string", "minLength": 1}},
                "required": ["account_id"],
                "additionalProperties": false
            }),
            secret_names: vec![],
            required_secrets: vec![],
            streams: vec!["zoom_recording".to_owned()],
            max_body_bytes: 1024,
            mark: None,
            logo: None,
        };
        Arc::new(Self {
            descriptor,
            state: Arc::new(FakeState::new()),
            account: "zoom-account",
            polled: BTreeMap::from([("zoom_recording".to_owned(), Duration::from_secs(900))]),
            hot_poll: None,
        })
    }

    /// Shaped like the Google connector: id `google`, API-key style auth (tests connect it with a
    /// `token`), streams `google_calendar_event` (polled every 60 s) and `google_meet_recording`
    /// (polled every 300 s).
    #[must_use]
    pub fn google_like() -> Arc<Self> {
        let base = Self::new("google");
        let mut descriptor = base.descriptor.clone();
        descriptor.name = "Google".to_owned();
        descriptor.streams = vec![
            "google_calendar_event".to_owned(),
            "google_meet_recording".to_owned(),
        ];
        Arc::new(Self {
            descriptor,
            state: Arc::new(FakeState::new()),
            account: "google-account",
            polled: BTreeMap::from([
                ("google_calendar_event".to_owned(), Duration::from_secs(60)),
                ("google_meet_recording".to_owned(), Duration::from_secs(300)),
            ]),
            hot_poll: None,
        })
    }

    /// The scripted state and call counters.
    #[must_use]
    pub fn state(&self) -> &Arc<FakeState> {
        &self.state
    }
}

fn account_of(config: &serde_json::Map<String, Value>, default: &str) -> String {
    ["account_id", "installation_id", "product_id"]
        .iter()
        .find_map(|k| config.get(*k).and_then(Value::as_str))
        .unwrap_or(default)
        .to_owned()
}

impl Connector for FakeConnector {
    fn descriptor(&self) -> Descriptor {
        self.descriptor.clone()
    }

    fn webhooks(&self) -> Option<&dyn WebhookSource> {
        Some(self)
    }

    fn sync(&self) -> Option<&dyn SyncSource> {
        Some(self)
    }

    fn refresher(&self) -> Option<&dyn TokenRefresher> {
        Some(self)
    }

    fn token_revoker(&self) -> Option<&dyn TokenRevoker> {
        Some(self)
    }

    fn connect(&self) -> &dyn ConnectHandler {
        self
    }
}

#[async_trait]
impl TokenRevoker for FakeConnector {
    async fn revoke_tracked(
        &self,
        _cx: &ConnCtx,
        token: &SecretString,
    ) -> Result<(), ConnectorError> {
        if let Ok(mut calls) = self.state.revoke_calls.lock() {
            calls.push(token.expose_secret().to_owned());
        }
        let delay = self
            .state
            .revoke_delay
            .lock()
            .map(|d| *d)
            .unwrap_or(Duration::ZERO);
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        self.state
            .revoke_script
            .lock()
            .ok()
            .and_then(|mut s| s.pop_front())
            .unwrap_or(Ok(()))
    }

    async fn stale_tracked(
        &self,
        cx: &ConnCtx,
        live: &[TrackedToken],
    ) -> Result<Vec<Uuid>, ConnectorError> {
        if let Ok(mut calls) = self.state.stale_calls.lock() {
            calls.push((
                cx.connection.id.as_uuid(),
                live.iter().map(|t| t.id).collect(),
            ));
        }
        Ok(self
            .state
            .stale_ids
            .lock()
            .map(|ids| ids.clone())
            .unwrap_or_default())
    }
}

#[async_trait]
impl ConnectHandler for FakeConnector {
    async fn connect(
        &self,
        _cx: &ConnectCtx<'_>,
        req: &ConnectInput,
    ) -> Result<Discovered, ConnectorError> {
        let n = self.state.connects.fetch_add(1, Ordering::SeqCst) + 1;
        if let Ok(mut names) = self.state.last_connect_secrets.lock() {
            *names = req.secrets.keys().cloned().collect();
        }
        if let Some(error) = self
            .state
            .reject_connect
            .lock()
            .ok()
            .and_then(|mut e| e.take())
        {
            return Err(error);
        }
        Ok(Discovered {
            external_account_id: account_of(&req.config, self.account),
            display_name: format!("Fake {}", self.descriptor.id),
            granted_scopes: vec!["read".to_owned()],
            metadata: json!({"connects": n}),
            credentials: vec![],
        })
    }

    async fn rediscover(&self, _cx: &ConnCtx) -> Result<Rediscovered, ConnectorError> {
        self.state.rediscovers.fetch_add(1, Ordering::SeqCst);
        self.state
            .rediscover
            .lock()
            .map_err(|_| ConnectorError::Transient("poisoned".to_owned()))?
            .clone()
    }
}

#[async_trait]
impl TokenRefresher for FakeConnector {
    async fn refresh(
        &self,
        cx: &RefreshCtx<'_>,
        _current: Option<&SecretString>,
    ) -> Result<IssuedToken, ConnectorError> {
        let n = self.state.refreshes.fetch_add(1, Ordering::SeqCst) + 1;
        let delay = self
            .state
            .refresh_delay
            .lock()
            .map(|d| *d)
            .unwrap_or(Duration::ZERO);
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        if let Some(scripted) = self
            .state
            .refresh_script
            .lock()
            .ok()
            .and_then(|mut s| s.pop_front())
        {
            return scripted;
        }
        let lifetime = self.state.token_lifetime_secs.load(Ordering::SeqCst);
        Ok(IssuedToken {
            token: SecretString::from(format!("fake-token-{n}")),
            expires_at: Some(plus_secs(cx.now, lifetime)),
            refresh_token: None,
            refresh_expires_at: None,
            scopes: Vec::new(),
        })
    }
}

fn header(req: &RawRequest, name: &str) -> Option<String> {
    req.headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

#[async_trait]
impl WebhookSource for FakeConnector {
    fn verify(&self, req: &RawRequest, secrets: &[SecretString]) -> Result<Verified, VerifyError> {
        let signature = header(req, "x-fake-signature")
            .ok_or(VerifyError::MissingHeader("x-fake-signature"))?;
        // No early exit: every secret is compared.
        let mut ok = false;
        for secret in secrets {
            ok |= bool::from(
                secret
                    .expose_secret()
                    .as_bytes()
                    .ct_eq(signature.as_bytes()),
            );
        }
        if !ok {
            return Err(VerifyError::BadSignature);
        }
        let event = header(req, "x-fake-event").unwrap_or_else(|| "fake.event".to_owned());
        if event == "ping" {
            return Ok(Verified::Handshake(HandshakeReply {
                status: 200,
                content_type: "text/plain".to_owned(),
                body: Bytes::from_static(b"pong"),
            }));
        }
        let payload: Value =
            serde_json::from_slice(&req.body).map_err(|e| VerifyError::Malformed(e.to_string()))?;
        let dedupe_key =
            header(req, "x-fake-delivery").ok_or(VerifyError::MissingHeader("x-fake-delivery"))?;
        // Like a careless connector: every request header, signature included. The core must
        // not store the signature.
        let headers: BTreeMap<String, String> = req
            .headers
            .iter()
            .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
            .collect();
        Ok(Verified::Delivery(Delivery {
            dedupe_key,
            event_type: event,
            resource_id: header(req, "x-fake-resource").unwrap_or_else(|| "r1".to_owned()),
            account_id: payload
                .get("account")
                .and_then(Value::as_str)
                .map(str::to_owned),
            headers,
            payload,
        }))
    }

    async fn handle(&self, _cx: &ConnCtx, _d: &StoredDelivery) -> Result<Handled, ConnectorError> {
        self.state.handles.fetch_add(1, Ordering::SeqCst);
        let delay = self
            .state
            .handle_delay
            .lock()
            .map(|d| *d)
            .unwrap_or(Duration::ZERO);
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        self.state
            .handle_script
            .lock()
            .ok()
            .and_then(|mut s| s.pop_front())
            .unwrap_or(Ok(Handled::Ignored("fake")))
    }
}

#[async_trait]
impl SyncSource for FakeConnector {
    async fn sync(
        &self,
        cx: &ConnCtx,
        stream: &str,
        mode: SyncMode,
        cursor: Option<Value>,
        budget: Budget,
    ) -> Result<SyncPage, ConnectorError> {
        if let Ok(mut calls) = self.state.sync_calls.lock() {
            calls.push(SyncCall {
                stream: stream.to_owned(),
                mode,
                cursor,
                since: budget.since,
                deadline: budget.deadline,
                max_pages: budget.max_pages,
                granted_scopes: cx.connection.granted_scopes.clone(),
            });
        }
        let delay = self
            .state
            .sync_delay
            .lock()
            .map(|d| *d)
            .unwrap_or(Duration::ZERO);
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let hook = self.state.on_sync.lock().ok().and_then(|h| h.clone());
        if let Some(hook) = hook {
            hook().await;
        }
        self.state
            .sync_pages
            .lock()
            .ok()
            .and_then(|mut s| s.pop_front())
            .unwrap_or_else(|| {
                Ok(SyncPage {
                    items: vec![],
                    cursor: None,
                    done: true,
                })
            })
    }

    fn poll_every(&self, stream: &str) -> Option<Duration> {
        self.polled.get(stream).copied()
    }

    fn poll_every_for(
        &self,
        stream: &str,
        cursor: Option<&Value>,
        _now: Timestamp,
    ) -> Option<Duration> {
        let hot = cursor.is_some_and(|c| c["hot"] == true);
        match self.hot_poll {
            Some(every) if hot => self.poll_every(stream).map(|_| every),
            _ => self.poll_every(stream),
        }
    }
}

/// A no-op handler for `integrations.sync`, so tests that only enqueue backfills can register
/// the kind.
#[must_use]
pub fn noop_sync_job() -> (wrapt_jobs::JobSpec, Arc<dyn wrapt_jobs::JobHandler>) {
    struct Noop;
    impl wrapt_jobs::JobHandler for Noop {
        fn run<'a>(
            &'a self,
            _cx: &'a wrapt_jobs::JobCtx,
        ) -> futures_core::future::BoxFuture<'a, Result<(), wrapt_jobs::JobError>> {
            Box::pin(async { Ok(()) })
        }
    }
    (crate::jobs::sync_job_spec(), Arc::new(Noop))
}

/// `now` plus `secs`, for tests that script expiry times.
#[must_use]
pub fn in_secs(now: Timestamp, secs: i64) -> Timestamp {
    plus_secs(now, secs)
}

// ---------------------------------------------------------------------------------------------
// An OAuth stub

/// What one `exchange` call was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExchangeCall {
    /// The authorization code.
    pub code: String,
    /// The PKCE verifier.
    pub verifier: String,
    /// The redirect URI.
    pub redirect_uri: String,
}

/// Code a test runs inside `exchange`, before it answers (a disconnect that commits while a
/// callback is in flight).
pub type ExchangeHook = Arc<dyn Fn() -> futures_core::future::BoxFuture<'static, ()> + Send + Sync>;

/// The state a test scripts and inspects on an [`OauthStub`].
pub struct OauthState {
    /// Answers for the next `exchange` calls; empty: a token pair for `stub-access` with a
    /// refresh token and the required scope.
    pub exchange_script: Mutex<VecDeque<Result<TokenSet, ConnectorError>>>,
    /// Every `exchange` call.
    pub exchange_calls: Mutex<Vec<ExchangeCall>>,
    /// Every token `revoke` got (tests only; the stub is never used with real tokens).
    pub revoke_calls: Mutex<Vec<String>>,
    /// Makes `revoke` fail.
    pub revoke_fails: std::sync::atomic::AtomicBool,
    /// The account `connect` finds for an access token; unlisted tokens belong to `acct-1`.
    pub accounts: Mutex<BTreeMap<String, String>>,
    /// Every authorization request built.
    pub authorize_calls: Mutex<Vec<AuthRequest>>,
    /// Runs inside `exchange` before it answers.
    pub on_exchange: Mutex<Option<ExchangeHook>>,
    /// The names of the secrets the last `connect` got.
    pub last_connect_secrets: Mutex<Vec<String>>,
    /// What `keeps_tokens` answers (default `true`, like Google). `false` makes the stub behave
    /// like a provider that keeps no token (the GitHub per-user connector): its `connect`
    /// also discovers no credential of its own.
    pub keeps_tokens: std::sync::atomic::AtomicBool,
}

impl OauthState {
    /// The calls `exchange` got so far.
    #[must_use]
    pub fn exchanges(&self) -> Vec<ExchangeCall> {
        self.exchange_calls
            .lock()
            .map(|c| c.clone())
            .unwrap_or_default()
    }

    /// The tokens `revoke` got so far.
    #[must_use]
    pub fn revoked(&self) -> Vec<String> {
        self.revoke_calls
            .lock()
            .map(|c| c.clone())
            .unwrap_or_default()
    }

    /// Queues the next `exchange` answer.
    pub fn script(&self, answer: Result<TokenSet, ConnectorError>) {
        if let Ok(mut q) = self.exchange_script.lock() {
            q.push_back(answer);
        }
    }

    /// Switches the stub between a provider that keeps its tokens and one that does not.
    pub fn set_keeps_tokens(&self, keeps: bool) {
        self.keeps_tokens.store(keeps, Ordering::SeqCst);
    }

    /// Makes `connect` find `account` for `access_token`.
    pub fn set_account(&self, access_token: &str, account: &str) {
        if let Ok(mut m) = self.accounts.lock() {
            m.insert(access_token.to_owned(), account.to_owned());
        }
    }
}

/// The scope an [`OauthStub`] requires.
pub const STUB_REQUIRED_SCOPE: &str = "stub.read";

/// The scope of the `email` feature of an [`OauthStub`].
pub const STUB_FEATURE_SCOPE: &str = "stub.send";

/// A token set for tests: expires in an hour from `now` when `now` is given.
#[must_use]
pub fn stub_tokens(access: &str, refresh: Option<&str>, scopes: &[&str]) -> TokenSet {
    TokenSet {
        access_token: SecretString::from(access.to_owned()),
        expires_at: None,
        refresh_token: refresh.map(|r| SecretString::from(r.to_owned())),
        refresh_expires_at: None,
        scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
    }
}

/// A connector with `auth_mode: oauth2` and a scripted [`OAuthProvider`].
pub struct OauthStub {
    descriptor: Descriptor,
    state: Arc<OauthState>,
}

impl OauthStub {
    /// An OAuth connector `id` for the given scope kinds.
    #[must_use]
    pub fn new(id: &str, scopes: &[ScopeKind]) -> Arc<Self> {
        Arc::new(Self {
            descriptor: Descriptor {
                id: id.to_owned(),
                name: format!("Stub {id}"),
                auth_mode: AuthMode::Oauth2,
                scope_kinds: scopes.to_vec(),
                config_schema: json!({"type": "object", "additionalProperties": false}),
                secret_names: vec![],
                required_secrets: vec![],
                streams: vec!["items".to_owned()],
                max_body_bytes: 1024 * 1024,
                mark: None,
                logo: None,
            },
            state: Arc::new(OauthState {
                exchange_script: Mutex::new(VecDeque::new()),
                exchange_calls: Mutex::new(Vec::new()),
                revoke_calls: Mutex::new(Vec::new()),
                revoke_fails: std::sync::atomic::AtomicBool::new(false),
                accounts: Mutex::new(BTreeMap::new()),
                authorize_calls: Mutex::new(Vec::new()),
                on_exchange: Mutex::new(None),
                last_connect_secrets: Mutex::new(Vec::new()),
                keeps_tokens: std::sync::atomic::AtomicBool::new(true),
            }),
        })
    }

    /// The scripted state.
    #[must_use]
    pub fn state(&self) -> &Arc<OauthState> {
        &self.state
    }
}

impl Connector for OauthStub {
    fn descriptor(&self) -> Descriptor {
        self.descriptor.clone()
    }

    fn oauth(&self) -> Option<&dyn OAuthProvider> {
        Some(self)
    }

    fn connect(&self) -> &dyn ConnectHandler {
        self
    }
}

#[async_trait]
impl ConnectHandler for OauthStub {
    async fn connect(
        &self,
        _cx: &ConnectCtx<'_>,
        req: &ConnectInput,
    ) -> Result<Discovered, ConnectorError> {
        if let Ok(mut names) = self.state.last_connect_secrets.lock() {
            *names = req.secrets.keys().cloned().collect();
        }
        let token = req
            .secrets
            .get("access_token")
            .ok_or_else(|| ConnectorError::InvalidGrant("no access token".to_owned()))?;
        let account = self
            .state
            .accounts
            .lock()
            .ok()
            .and_then(|m| m.get(token.expose_secret()).cloned())
            .unwrap_or_else(|| "acct-1".to_owned());
        Ok(Discovered {
            external_account_id: account.clone(),
            display_name: format!("Stub {account}"),
            granted_scopes: vec![],
            metadata: json!({}),
            credentials: if self.state.keeps_tokens.load(Ordering::SeqCst) {
                vec![InitialCredential {
                    kind: CredentialKind::WebhookSecret,
                    secret: SecretString::from("stub-whs".to_owned()),
                    access_expires_at: None,
                    refresh_expires_at: None,
                }]
            } else {
                vec![]
            },
        })
    }

    async fn rediscover(&self, _cx: &ConnCtx) -> Result<Rediscovered, ConnectorError> {
        Ok(Rediscovered {
            status: Status::Active,
            detail: None,
            metadata: json!({}),
        })
    }
}

#[async_trait]
impl OAuthProvider for OauthStub {
    fn scopes(&self) -> Vec<String> {
        vec!["openid".to_owned(), STUB_REQUIRED_SCOPE.to_owned()]
    }

    fn required_scopes(&self) -> Vec<String> {
        vec![STUB_REQUIRED_SCOPE.to_owned()]
    }

    fn keeps_tokens(&self) -> bool {
        self.state.keeps_tokens.load(Ordering::SeqCst)
    }

    fn feature_scopes(&self, feature: &str) -> Option<Vec<String>> {
        (feature == "email").then(|| vec![STUB_FEATURE_SCOPE.to_owned()])
    }

    fn authorize_url(&self, r: &AuthRequest) -> Url {
        if let Ok(mut calls) = self.state.authorize_calls.lock() {
            calls.push(r.clone());
        }
        let mut url = stub_authorize_base();
        url.query_pairs_mut()
            .append_pair("state", &r.state)
            .append_pair("code_challenge", &r.pkce_challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("redirect_uri", r.redirect_uri.as_str())
            .append_pair("scope", &r.scopes.join(" "));
        url
    }

    async fn exchange(
        &self,
        _cx: &ConnectCtx<'_>,
        code: &str,
        pkce_verifier: &str,
        redirect_uri: &Url,
    ) -> Result<TokenSet, ConnectorError> {
        if let Ok(mut calls) = self.state.exchange_calls.lock() {
            calls.push(ExchangeCall {
                code: code.to_owned(),
                verifier: pkce_verifier.to_owned(),
                redirect_uri: redirect_uri.to_string(),
            });
        }
        let hook = self.state.on_exchange.lock().ok().and_then(|h| h.clone());
        if let Some(hook) = hook {
            hook().await;
        }
        self.state
            .exchange_script
            .lock()
            .ok()
            .and_then(|mut s| s.pop_front())
            .unwrap_or_else(|| {
                Ok(stub_tokens(
                    "stub-access",
                    Some("stub-refresh"),
                    &["openid", STUB_REQUIRED_SCOPE],
                ))
            })
    }

    async fn revoke(
        &self,
        _gate: &dyn CallGate,
        token: &SecretString,
    ) -> Result<(), ConnectorError> {
        if let Ok(mut calls) = self.state.revoke_calls.lock() {
            calls.push(token.expose_secret().to_owned());
        }
        if self.state.revoke_fails.load(Ordering::SeqCst) {
            return Err(ConnectorError::Transient("revoke failed".to_owned()));
        }
        Ok(())
    }
}

#[allow(clippy::expect_used)]
fn stub_authorize_base() -> Url {
    Url::parse("https://oauth.example/authorize").expect("a constant URL parses")
}
