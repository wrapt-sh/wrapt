//! Test support: fakes of the core's `CallGate`, `TokenSource` and `Host`, and a world with a
//! fake DigitalOcean on loopback and a connector pointing at it.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_panics_doc
)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::time::{Clock, ManualClock, Timestamp};
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::domain::{CallCtx, CloudServers};
use wrapt_integrations_api::dto::{ConnectionId, ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    AuthRequest, CallGate, CallOutcome, ConnCtx, ConnSelector, ConnectCtx, ConnectionInfo,
    Connector, ConnectorError, Host, TokenSource,
};
use wrapt_integrations_digitalocean::fake::FakeDigitalOcean;
use wrapt_integrations_digitalocean::{DigitalOceanConnector, DigitalOceanSettings};

pub const REDIRECT: &str = "http://localhost:5173/api/v1/integrations/oauth/callback";

/// Two admins and a member, fictional.
pub fn ada() -> UserId {
    UserId::from_uuid(uuid::Uuid::from_u128(
        0x0190_0000_0000_7000_8000_0000_0000_00a1,
    ))
}
pub fn ben() -> UserId {
    UserId::from_uuid(uuid::Uuid::from_u128(
        0x0190_0000_0000_7000_8000_0000_0000_00b2,
    ))
}

/// Records the admitted keys and the outcomes.
#[derive(Default)]
pub struct Gate {
    pub admitted: Mutex<Vec<(String, u32)>>,
    pub outcomes: Mutex<Vec<CallOutcome>>,
}

#[async_trait]
impl CallGate for Gate {
    async fn admit(&self, key: &str, per_minute: u32) -> Result<(), ConnectorError> {
        self.admitted
            .lock()
            .unwrap()
            .push((key.to_owned(), per_minute));
        Ok(())
    }

    async fn record(&self, outcome: CallOutcome) {
        self.outcomes.lock().unwrap().push(outcome);
    }
}

impl Gate {
    pub fn keys(&self) -> Vec<(String, u32)> {
        self.admitted.lock().unwrap().clone()
    }
}

/// Hands out `current`; after `rejected`, the `after_reject` token when one is set, or the
/// refresh error when `reject_error` is set.
pub struct Tokens {
    pub current: Mutex<String>,
    pub after_reject: Mutex<Option<String>>,
    pub reject_error: Mutex<Option<ConnectorError>>,
    pub rejected: Mutex<Vec<String>>,
}

impl Tokens {
    pub fn new(token: &str) -> Self {
        Self {
            current: Mutex::new(token.to_owned()),
            after_reject: Mutex::new(None),
            reject_error: Mutex::new(None),
            rejected: Mutex::new(Vec::new()),
        }
    }

    pub fn rejected(&self) -> Vec<String> {
        self.rejected.lock().unwrap().clone()
    }
}

#[async_trait]
impl TokenSource for Tokens {
    async fn access_token(&self) -> Result<SecretString, ConnectorError> {
        Ok(SecretString::from(self.current.lock().unwrap().clone()))
    }

    async fn rejected(&self, used: &SecretString) {
        let _ = self.rejected_checked(used).await;
    }

    async fn rejected_checked(&self, used: &SecretString) -> Result<(), ConnectorError> {
        self.rejected
            .lock()
            .unwrap()
            .push(used.expose_secret().to_owned());
        if let Some(error) = self.reject_error.lock().unwrap().clone() {
            return Err(error);
        }
        if let Some(next) = self.after_reject.lock().unwrap().take() {
            *self.current.lock().unwrap() = next;
        }
        Ok(())
    }
}

pub fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

/// A stored connection the test host knows.
pub struct Stored {
    pub info: ConnectionInfo,
    pub tokens: Arc<Tokens>,
}

/// The core's `Host`, with a list of connections.
pub struct TestHost {
    pub conns: Mutex<Vec<Stored>>,
    pub gate: Arc<Gate>,
    pub now: Timestamp,
}

#[async_trait]
impl Host for TestHost {
    async fn conn_ctx(
        &self,
        _cx: &Ctx,
        provider: &str,
        selector: ConnSelector,
    ) -> Result<Option<ConnCtx>, IntegrationsError> {
        let conns = self.conns.lock().unwrap();
        let found = conns.iter().find(|s| {
            s.info.provider == provider
                && s.info.status != Status::Revoked
                && match &selector {
                    ConnSelector::Id(id) => s.info.id == *id,
                    _ => false,
                }
        });
        Ok(found.map(|s| ConnCtx {
            connection: s.info.clone(),
            tokens: s.tokens.clone(),
            gate: self.gate.clone(),
            now: self.now,
        }))
    }

    async fn active_connections(
        &self,
        _cx: &Ctx,
        provider: &str,
    ) -> Result<Vec<ConnectionInfo>, IntegrationsError> {
        Ok(self
            .conns
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.info.provider == provider && s.info.status == Status::Active)
            .map(|s| s.info.clone())
            .collect())
    }

    async fn update_metadata(
        &self,
        _cx: &Ctx,
        _id: ConnectionId,
        _metadata: Value,
    ) -> Result<(), IntegrationsError> {
        Ok(())
    }
}

/// A fake DigitalOcean, a connector against it, and the fakes of the core.
pub struct World {
    pub fake: FakeDigitalOcean,
    pub connector: Arc<DigitalOceanConnector>,
    pub gate: Arc<Gate>,
    pub host: Arc<TestHost>,
    pub clock: Arc<ManualClock>,
}

impl World {
    pub async fn new() -> Self {
        Self::with_settings(|_| {}).await
    }

    pub async fn with_settings(tweak: impl FnOnce(&mut DigitalOceanSettings)) -> Self {
        let fake = FakeDigitalOcean::start().await;
        let mut settings = fake.settings();
        tweak(&mut settings);
        let connector = DigitalOceanConnector::new(settings).expect("valid settings");
        let gate = Arc::new(Gate::default());
        let clock = Arc::new(ManualClock::new(ts("2026-12-03T09:00:00Z")));
        let host = Arc::new(TestHost {
            conns: Mutex::new(Vec::new()),
            gate: gate.clone(),
            now: clock.now(),
        });
        connector.bind_host(host.clone());
        Self {
            fake,
            connector,
            gate,
            host,
            clock,
        }
    }

    /// Adds a stored connection (with a valid token of the fake) and returns it.
    pub fn add_connection(
        &self,
        scope: ScopeKind,
        owner: Option<UserId>,
        status: Status,
        label: &str,
    ) -> (ConnectionId, Arc<Tokens>) {
        let id = ConnectionId::new();
        let tokens = Arc::new(Tokens::new(&self.fake.issue_access_token()));
        self.host.conns.lock().unwrap().push(Stored {
            info: ConnectionInfo {
                id,
                provider: "digitalocean".to_owned(),
                scope_kind: scope,
                external_account_id: format!("team-{id}"),
                owner_user_id: owner.map(|o| o.as_uuid()),
                status,
                config: json!({}),
                metadata: json!({"label": label}),
                granted_scopes: vec!["read".to_owned(), "write".to_owned()],
            },
            tokens: tokens.clone(),
        });
        (id, tokens)
    }

    /// An org connection that works, and its tokens.
    pub fn org_connection(&self) -> (ConnectionId, Arc<Tokens>) {
        self.add_connection(
            ScopeKind::Org,
            None,
            Status::Active,
            "Example Team (ops@example.com)",
        )
    }

    pub fn cloud(&self) -> Arc<dyn CloudServers> {
        self.connector.cloud_servers()
    }

    pub fn person(&self, user: UserId) -> CallCtx {
        CallCtx::Person(user)
    }

    pub fn dyn_connector(&self) -> Arc<dyn Connector> {
        self.connector.connector()
    }

    pub fn ctx(&self) -> Ctx {
        Ctx::system("integrations", self.clock.clone())
    }

    pub fn connect_ctx<'a>(&self, cx: &'a Ctx, scope: ScopeKind) -> ConnectCtx<'a> {
        ConnectCtx {
            cx,
            scope_kind: scope,
            gate: self.gate.clone(),
            now: self.clock.now(),
        }
    }

    /// A `ConnCtx` for a connection that holds `token`.
    pub fn conn_ctx(&self, token: &str) -> (ConnCtx, Arc<Tokens>) {
        let tokens = Arc::new(Tokens::new(token));
        let ctx = ConnCtx {
            connection: ConnectionInfo {
                id: ConnectionId::new(),
                provider: "digitalocean".to_owned(),
                scope_kind: ScopeKind::Org,
                external_account_id: "team".to_owned(),
                owner_user_id: None,
                status: Status::Active,
                config: json!({}),
                metadata: json!({}),
                granted_scopes: vec![],
            },
            tokens: tokens.clone(),
            gate: self.gate.clone(),
            now: self.clock.now(),
        };
        (ctx, tokens)
    }

    /// Runs the authorization step on the fake and returns the code and the verifier used.
    pub async fn authorize(&self, state: &str) -> (String, String) {
        let verifier = format!("verifier-{state}-{}", "v".repeat(40));
        let challenge = s256(&verifier);
        let url = self
            .dyn_connector()
            .oauth()
            .expect("oauth")
            .authorize_url(&auth_request(state, &challenge));
        let reply = get(url.as_str(), None).await;
        assert_eq!(reply.status, 302, "authorize answers a redirect");
        let location = Url::parse(reply.header("location").as_deref().unwrap()).unwrap();
        let code = location
            .query_pairs()
            .find(|(k, _)| k == "code")
            .map(|(_, v)| v.into_owned())
            .expect("a code");
        (code, verifier)
    }

    /// The whole connect flow up to the token set.
    pub async fn connect_tokens(&self) -> wrapt_integrations_api::sdk::TokenSet {
        let (code, verifier) = self.authorize("state-1").await;
        let cx = self.ctx();
        self.dyn_connector()
            .oauth()
            .unwrap()
            .exchange(
                &self.connect_ctx(&cx, ScopeKind::Org),
                &code,
                &verifier,
                &Url::parse(REDIRECT).unwrap(),
            )
            .await
            .expect("exchange")
    }
}

pub fn auth_request(state: &str, challenge: &str) -> AuthRequest {
    AuthRequest {
        redirect_uri: Url::parse(REDIRECT).unwrap(),
        state: state.to_owned(),
        pkce_challenge: challenge.to_owned(),
        scopes: vec!["read".to_owned(), "write".to_owned()],
        features: vec![],
    }
}

pub fn s256(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

pub fn input(token: &str) -> wrapt_integrations_api::sdk::ConnectInput {
    let mut secrets = BTreeMap::new();
    secrets.insert("access_token".to_owned(), SecretString::from(token));
    wrapt_integrations_api::sdk::ConnectInput {
        config: serde_json::Map::new(),
        secrets,
    }
}

/// What an HTTP call answered.
pub struct Answer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Answer {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    pub fn header(&self, name: &str) -> Option<String> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    }
}

pub fn client() -> reqwest::Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

async fn answer(request: reqwest::RequestBuilder) -> Answer {
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let headers = response
        .headers()
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or_default().to_owned()))
        .collect();
    let body = response.bytes().await.unwrap().to_vec();
    Answer {
        status,
        headers,
        body,
    }
}

pub async fn get(url: &str, bearer: Option<&str>) -> Answer {
    let mut request = client().get(url);
    if let Some(token) = bearer {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    answer(request).await
}

pub async fn post_form(url: &str, form: &[(&str, &str)]) -> Answer {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(form)
        .finish();
    answer(
        client()
            .post(url)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body),
    )
    .await
}
