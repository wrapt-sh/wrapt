//! Test fixtures: a wiremock GitHub, a key generated at run time (never committed), and fakes of
//! the core's `Host`, `CallGate` and `TokenSource`.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_panics_doc
)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use async_trait::async_trait;
use aws_lc_rs::encoding::AsDer;
use aws_lc_rs::rsa::{KeyPair, KeySize};
use aws_lc_rs::signature::KeyPair as _;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use uuid::Uuid;
use wiremock::MockServer;
use wrapt_core::Actor;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::{Clock, ManualClock, Timestamp};
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::domain::RevokeReason;
use wrapt_integrations_api::dto::{ConnectionId, ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    CallGate, CallOutcome, ConnCtx, ConnSelector, ConnectionInfo, Connector as _, ConnectorError,
    Host, NewTrackedToken, RevocationSummary, TokenSource, TrackedToken, TrackedTokenQuery,
    TrackedTokenState,
};
use wrapt_integrations_github::{GithubConfig, GithubConnector, MintAudit, MintRecord};

pub const APP_ID: &str = "424242";
pub const INSTALLATION: &str = "9001";
pub const INSTALL_TOKEN: &str = "ghs_installation_token_example";

/// A 2048-bit RSA key generated now, with its encodings.
pub struct TestKey {
    pair: KeyPair,
}

impl TestKey {
    pub fn generate() -> Self {
        Self {
            pair: KeyPair::generate(KeySize::Rsa2048).expect("generate an RSA key"),
        }
    }

    pub fn pkcs8_der(&self) -> Vec<u8> {
        self.pair.as_der().expect("pkcs8").as_ref().to_vec()
    }

    /// The `RSAPrivateKey` (PKCS#1) inside the PKCS#8 wrapper.
    pub fn pkcs1_der(&self) -> Vec<u8> {
        let der = self.pkcs8_der();
        // SEQUENCE { INTEGER 0, SEQUENCE { OID rsaEncryption, NULL }, OCTET STRING { key } }
        let (_, body) = read_tlv(&der);
        let (_, after_version) = skip_tlv(body);
        let (_, after_alg) = skip_tlv(after_version);
        let (tag, octets) = read_tlv(after_alg);
        assert_eq!(tag, 0x04, "octet string");
        octets.to_vec()
    }

    pub fn public_der(&self) -> Vec<u8> {
        self.pair.public_key().as_ref().to_vec()
    }

    pub fn pkcs8_pem(&self) -> String {
        pem("PRIVATE KEY", &self.pkcs8_der())
    }

    pub fn pkcs1_pem(&self) -> String {
        pem("RSA PRIVATE KEY", &self.pkcs1_der())
    }
}

fn pem(label: &str, der: &[u8]) -> String {
    let b64 = STANDARD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

/// Returns (tag, content) of the first TLV in `input`.
fn read_tlv(input: &[u8]) -> (u8, &[u8]) {
    let (tag, len, header) = header(input);
    (tag, &input[header..header + len])
}

/// Returns (tag, rest after the first TLV).
fn skip_tlv(input: &[u8]) -> (u8, &[u8]) {
    let (tag, len, header) = header(input);
    (tag, &input[header + len..])
}

fn header(input: &[u8]) -> (u8, usize, usize) {
    let tag = input[0];
    let first = input[1];
    if first < 0x80 {
        (tag, usize::from(first), 2)
    } else {
        let n = usize::from(first & 0x7f);
        let len = input[2..2 + n]
            .iter()
            .fold(0usize, |acc, b| (acc << 8) | usize::from(*b));
        (tag, len, 2 + n)
    }
}

/// A fake `CallGate`: records the admitted keys and outcomes.
#[derive(Default)]
pub struct FakeGate {
    pub admitted: Mutex<Vec<(String, u32)>>,
    pub outcomes: Mutex<Vec<CallOutcome>>,
}

#[async_trait]
impl CallGate for FakeGate {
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

impl FakeGate {
    pub fn outcomes(&self) -> Vec<CallOutcome> {
        self.outcomes.lock().unwrap().clone()
    }
}

/// A fake `TokenSource` handing out one installation token.
#[derive(Default)]
pub struct FakeTokens {
    pub rejected: Mutex<Vec<String>>,
}

#[async_trait]
impl TokenSource for FakeTokens {
    async fn access_token(&self) -> Result<SecretString, ConnectorError> {
        Ok(SecretString::from(INSTALL_TOKEN))
    }

    async fn rejected(&self, used: &SecretString) {
        use secrecy::ExposeSecret;
        self.rejected
            .lock()
            .unwrap()
            .push(used.expose_secret().to_owned());
    }
}

/// One tracked token the fake store holds: the row as the core exposes it, and the secret.
pub struct StoredToken {
    pub row: TrackedToken,
    pub token: String,
}

/// The fake core's in-memory issued-token store.
#[derive(Default)]
pub struct TokenStore {
    pub rows: Vec<StoredToken>,
    /// Make `record_tracked_token` fail.
    pub fail_record: bool,
    /// Mark each newly recorded row `revoking` right after recording (a revocation requested
    /// by the thread's end that covers the new token).
    pub revoke_on_record: bool,
}

impl TokenStore {
    /// The state of every row of `holder`.
    pub fn states_of(&self, holder: &str) -> Vec<TrackedTokenState> {
        self.rows
            .iter()
            .filter(|r| r.row.holder == holder)
            .map(|r| r.row.state)
            .collect()
    }

    /// Marks every live row of `holder` as `revoking` (a revocation requested elsewhere).
    pub fn request_revocation(&mut self, holder: &str, now: Timestamp) {
        for r in self.rows.iter_mut().filter(|r| r.row.holder == holder) {
            if r.row.state == TrackedTokenState::Live {
                r.row.state = TrackedTokenState::Revoking;
                r.row.revoke_reason = Some(RevokeReason::ThreadEnded);
                r.row.revoke_requested_at = Some(now);
            }
        }
    }
}

/// A fake `Host`: connections in memory, metadata updates recorded, a tracked-token store.
pub struct FakeHost {
    pub store: Arc<Mutex<TokenStore>>,
    pub connector: OnceLock<Weak<GithubConnector>>,
    pub connections: Mutex<Vec<ConnectionInfo>>,
    pub updates: Mutex<Vec<(ConnectionId, Value)>>,
    pub gate: Arc<FakeGate>,
    pub tokens: Arc<FakeTokens>,
    pub clock: Arc<ManualClock>,
}

impl FakeHost {
    fn ctx_of(&self, connection: ConnectionInfo) -> ConnCtx {
        ConnCtx {
            connection,
            tokens: self.tokens.clone(),
            gate: self.gate.clone(),
            now: self.clock.now(),
        }
    }
}

#[async_trait]
impl Host for FakeHost {
    async fn conn_ctx(
        &self,
        _cx: &Ctx,
        provider: &str,
        selector: ConnSelector,
    ) -> Result<Option<ConnCtx>, IntegrationsError> {
        assert_eq!(provider, "github");
        let found = {
            let all = self.connections.lock().unwrap();
            match selector {
                ConnSelector::Id(id) => all.iter().find(|c| c.id == id).cloned(),
                ConnSelector::ExternalAccount(a) => {
                    all.iter().find(|c| c.external_account_id == a).cloned()
                }
                ConnSelector::FirstActive => all.first().cloned(),
                ConnSelector::UserProvider(user) => {
                    all.iter().find(|c| c.owner_user_id == Some(user)).cloned()
                }
            }
        };
        Ok(found.map(|connection| self.ctx_of(connection)))
    }

    async fn active_connections(
        &self,
        _cx: &Ctx,
        provider: &str,
    ) -> Result<Vec<ConnectionInfo>, IntegrationsError> {
        // Like a loose host: everything it holds, so the connector's own filters are tested.
        assert!(provider == "github" || provider == "github_user");
        Ok(self.connections.lock().unwrap().clone())
    }

    async fn update_metadata(
        &self,
        _cx: &Ctx,
        id: ConnectionId,
        metadata: Value,
    ) -> Result<(), IntegrationsError> {
        let mut all = self.connections.lock().unwrap();
        if let Some(c) = all.iter_mut().find(|c| c.id == id) {
            c.metadata = metadata.clone();
        }
        self.updates.lock().unwrap().push((id, metadata));
        Ok(())
    }

    async fn record_tracked_token(
        &self,
        _cx: &Ctx,
        provider: &str,
        token: NewTrackedToken,
    ) -> Result<Uuid, IntegrationsError> {
        let mut store = self.store.lock().unwrap();
        if store.fail_record {
            return Err(IntegrationsError::Internal);
        }
        let id = Uuid::now_v7();
        let now = self.clock.now();
        let (state, reason, requested_at) = if store.revoke_on_record {
            (
                TrackedTokenState::Revoking,
                Some(RevokeReason::ThreadEnded),
                Some(now),
            )
        } else {
            (TrackedTokenState::Live, None, None)
        };
        store.rows.push(StoredToken {
            token: token.token.expose_secret().to_owned(),
            row: TrackedToken {
                id,
                provider: provider.to_owned(),
                connection: token.connection,
                holder: token.holder,
                account: token.account,
                resources: token.resources,
                permissions: token.permissions,
                restricted: token.restricted,
                issued_at: now,
                expires_at: token.expires_at,
                state,
                revoke_reason: reason,
                revoke_requested_at: requested_at,
                revoked_at: None,
                attempts: 0,
            },
        });
        Ok(id)
    }

    async fn tracked_tokens(
        &self,
        _cx: &Ctx,
        q: &TrackedTokenQuery,
    ) -> Result<Vec<TrackedToken>, IntegrationsError> {
        let now = self.clock.now();
        let store = self.store.lock().unwrap();
        Ok(store
            .rows
            .iter()
            .map(|r| &r.row)
            .filter(|r| r.provider == q.provider)
            .filter(|r| q.holder.as_ref().is_none_or(|h| &r.holder == h))
            .filter(|r| q.connection.is_none_or(|c| r.connection == c))
            .filter(|r| {
                q.resource
                    .as_ref()
                    .is_none_or(|x| r.resources.iter().any(|y| y.eq_ignore_ascii_case(x)))
            })
            .filter(|r| q.restricted.is_none_or(|x| r.restricted == x))
            .filter(|r| q.states.is_empty() || q.states.contains(&r.state))
            .filter(|r| q.include_expired || r.expires_at > now)
            .cloned()
            .collect())
    }

    async fn revoke_tracked_tokens(
        &self,
        _cx: &Ctx,
        ids: &[Uuid],
        reason: RevokeReason,
    ) -> Result<RevocationSummary, IntegrationsError> {
        let now = self.clock.now();
        let mut summary = RevocationSummary::default();
        let attempts: Vec<(Uuid, ConnectionId, String)> = {
            let mut store = self.store.lock().unwrap();
            for r in store.rows.iter_mut().filter(|r| ids.contains(&r.row.id)) {
                if r.row.state == TrackedTokenState::Live {
                    r.row.state = TrackedTokenState::Revoking;
                    r.row.revoke_reason = Some(reason);
                    r.row.revoke_requested_at = Some(now);
                    summary.requested += 1;
                }
            }
            store
                .rows
                .iter()
                .filter(|r| ids.contains(&r.row.id) && r.row.state == TrackedTokenState::Revoking)
                .map(|r| (r.row.id, r.row.connection, r.token.clone()))
                .collect()
        };
        let connector = self.connector.get().and_then(Weak::upgrade).unwrap();
        for (id, connection, token) in attempts {
            let conn = self
                .connections
                .lock()
                .unwrap()
                .iter()
                .find(|c| c.id == connection)
                .cloned()
                .map(|c| self.ctx_of(c))
                .unwrap();
            let revoker = connector.token_revoker().expect("a revoker");
            let outcome = revoker
                .revoke_tracked(&conn, &SecretString::from(token))
                .await;
            let mut store = self.store.lock().unwrap();
            let row = store.rows.iter_mut().find(|r| r.row.id == id).unwrap();
            row.row.attempts += 1;
            if outcome.is_ok() {
                row.row.state = TrackedTokenState::Revoked;
                row.row.revoked_at = Some(now);
                row.token.clear();
                summary.revoked += 1;
            }
        }
        let store = self.store.lock().unwrap();
        summary.pending = store
            .rows
            .iter()
            .filter(|r| ids.contains(&r.row.id) && r.row.state == TrackedTokenState::Revoking)
            .count();
        Ok(summary)
    }
}

/// Collects what would be audited.
#[derive(Default)]
pub struct RecordingAudit {
    pub records: Mutex<Vec<MintRecord>>,
}

#[async_trait]
impl MintAudit for RecordingAudit {
    async fn minted(&self, _cx: &Ctx, record: MintRecord) {
        self.records.lock().unwrap().push(record);
    }
}

pub fn repo(id: u64, full_name: &str) -> Value {
    json!({"id": id, "full_name": full_name, "private": true, "default_branch": "main"})
}

pub fn pr_json(number: u64, state: &str) -> Value {
    pr_json_at(number, state, "2026-10-26T08:30:00Z")
}

pub fn pr_json_at(number: u64, state: &str, updated_at: &str) -> Value {
    json!({
        "number": number,
        "html_url": format!("https://github.example/acme-example/api/pull/{number}"),
        "title": format!("Add widget {number}"),
        "body": "Closes T-1",
        "state": state,
        "draft": false,
        "merged": false,
        "merged_at": null,
        "closed_at": null,
        "head": {"ref": "feature-x", "sha": "abc123", "repo": repo(11, "acme-example/api")},
        "base": {"ref": "main"},
        "user": {"login": "maya-example"},
        "updated_at": updated_at,
    })
}

/// The pull request with its head branch living in another repository (a fork), or, with
/// `None`, in a repository GitHub no longer has (a deleted fork: `head.repo` is `null`).
pub fn with_head_repo(mut pr: Value, head_repo: Option<(u64, &str)>) -> Value {
    pr["head"]["repo"] = head_repo.map_or(Value::Null, |(id, name)| repo(id, name));
    pr
}

/// A check suite as `GET /repos/{r}/commits/{sha}/check-suites` returns it.
pub fn check_suite_json(
    id: u64,
    head_sha: &str,
    status: &str,
    conclusion: Option<&str>,
    runs: u64,
    updated_at: &str,
) -> Value {
    json!({
        "id": id,
        "node_id": format!("CS_kwDOexample{id}"),
        "head_branch": "feature-x",
        "head_sha": head_sha,
        "status": status,
        "conclusion": conclusion,
        "url": format!("https://api.github.example/repos/acme-example/api/check-suites/{id}"),
        "before": "0000000000000000000000000000000000000000",
        "after": head_sha,
        "pull_requests": [],
        "app": {"id": 15368, "slug": "github-actions", "name": "GitHub Actions"},
        "created_at": "2026-10-26T08:00:00Z",
        "updated_at": updated_at,
        "latest_check_runs_count": runs,
    })
}

/// The commit listing's envelope.
#[allow(clippy::needless_pass_by_value)]
pub fn check_suites_json(suites: Vec<Value>) -> Value {
    json!({"total_count": suites.len(), "check_suites": suites})
}

pub fn metadata(repos: &[Value]) -> Value {
    json!({
        "installation_id": INSTALLATION,
        "account": {"login": "acme-example", "type": "Organization"},
        "repositories": repos,
    })
}

pub fn conn_info(id: ConnectionId, installation: &str, repos: &[Value]) -> ConnectionInfo {
    ConnectionInfo {
        id,
        provider: "github".to_owned(),
        scope_kind: ScopeKind::Org,
        external_account_id: installation.to_owned(),
        owner_user_id: None,
        status: Status::Active,
        config: json!({"installation_id": installation}),
        metadata: metadata(repos),
        granted_scopes: vec![],
    }
}

pub struct Fixture {
    pub server: MockServer,
    pub key: TestKey,
    pub connector: Arc<GithubConnector>,
    pub host: Arc<FakeHost>,
    pub audit: Arc<RecordingAudit>,
    pub gate: Arc<FakeGate>,
    pub tokens: Arc<FakeTokens>,
    pub clock: Arc<ManualClock>,
    pub conn_id: ConnectionId,
    _dir: tempfile::TempDir,
}

pub fn start_time() -> Timestamp {
    "2026-10-26T09:00:00Z".parse().unwrap()
}

impl Fixture {
    /// A connector against a fresh mock GitHub, one connection (`INSTALLATION`) that covers
    /// `acme-example/api` (id 11) and `acme-example/web` (id 12).
    pub async fn new() -> Self {
        Self::with_repos(&[repo(11, "acme-example/api"), repo(12, "acme-example/web")]).await
    }

    pub async fn with_repos(repos: &[Value]) -> Self {
        let server = MockServer::start().await;
        let key = TestKey::generate();
        let dir = tempfile::tempdir().unwrap();
        let path: PathBuf = dir.path().join("app.pem");
        std::fs::write(&path, key.pkcs8_pem()).unwrap();
        let audit = Arc::new(RecordingAudit::default());
        let connector = GithubConnector::from_config(
            &GithubConfig {
                app_id: APP_ID.to_owned(),
                private_key_path: path.display().to_string(),
                installation_id: Some(INSTALLATION.to_owned()),
                webhook_secret: None,
                api_base_url: server.uri(),
            },
            audit.clone(),
        )
        .expect("configured");
        let clock = Arc::new(ManualClock::new(start_time()));
        let gate = Arc::new(FakeGate::default());
        let tokens = Arc::new(FakeTokens::default());
        let conn_id = ConnectionId::new();
        let host = Arc::new(FakeHost {
            store: Arc::new(Mutex::new(TokenStore::default())),
            connector: OnceLock::new(),
            connections: Mutex::new(vec![conn_info(conn_id, INSTALLATION, repos)]),
            updates: Mutex::new(Vec::new()),
            gate: gate.clone(),
            tokens: tokens.clone(),
            clock: clock.clone(),
        });
        let _ = host.connector.set(Arc::downgrade(&connector));
        connector.bind_host(host.clone());
        Self {
            server,
            key,
            connector,
            host,
            audit,
            gate,
            tokens,
            clock,
            conn_id,
            _dir: dir,
        }
    }

    pub fn conn_ctx(&self) -> ConnCtx {
        let connection = self.host.connections.lock().unwrap()[0].clone();
        ConnCtx {
            connection,
            tokens: self.tokens.clone(),
            gate: self.gate.clone(),
            now: self.clock.now(),
        }
    }

    pub fn clock_now(&self) -> Timestamp {
        self.clock.now()
    }

    pub fn system_cx(&self) -> Ctx {
        Ctx::system("threads", self.clock.clone())
    }

    pub fn cx_of(&self, kind: PrincipalKind) -> Ctx {
        let user = UserId::new();
        Ctx::builder(
            Actor::User { user_id: user },
            Principal::new(user, Role::Member, kind),
            self.clock.clone(),
        )
        .build()
        .unwrap()
    }
}

pub fn sleep_zero() -> Duration {
    Duration::ZERO
}

/// `THREAD_PERMISSIONS` as the map a tracked token carries.
pub fn thread_permissions() -> std::collections::BTreeMap<String, String> {
    wrapt_integrations_github::THREAD_PERMISSIONS
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}
