//! OV4g G (plan D1 to D3, task 12): creating a server for Wrapt itself from Settings > Move Wrapt.
//! The real DigitalOcean connector against `FakeDigitalOcean` on loopback, a fake resolver and a
//! fake health check for the waiting, and `Target::preset` (a fresh server holding the hash of the
//! setup code) for the connect at the end. Test clock; the job tick is called by the test.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_app::relocation::MoveHooks;
use wrapt_app::relocation::servers::{Probe, Resolver, ServerHooks};
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_core::time::Clock as _;
use wrapt_integrations::CallbackParams;
use wrapt_integrations_api::dto::Connection;
use wrapt_integrations_api::{CallCtx, CreateServer, ScopeKind};
use wrapt_integrations_digitalocean::fake::FakeDigitalOcean;
use wrapt_relocation::client::{ClientError, Transport, TransportFactory};
use wrapt_relocation::servers::store::Servers;
use wrapt_relocation_api::{Via, env_file_text, setup_env, target_env};

use crate::fx::{Browser, World};
use crate::support::integrations::{borrowed, master_key};
use crate::support::{MAYA, TOM, send, session_cx};
use crate::tgt::{AppWire, Target};

const SERVERS: &str = "/api/v1/admin/move/servers";
const TARGETS: &str = "/api/v1/admin/move/targets";
/// The files bucket prefix of the source world (`World::with_hooks`).
const SOURCE_PREFIX: &str = "hns-test";
const HOST: &str = "wrapt.example.com";
const FILES_HOST: &str = "files.wrapt.example.com";
const DOMAIN: &str = "https://wrapt.example.com";

// ------------------------------------------------------------------ the seams

/// What the names resolve to, set by the test.
#[derive(Default)]
pub struct FakeDns(Mutex<HashMap<String, Vec<IpAddr>>>);

impl FakeDns {
    pub fn set(&self, host: &str, ips: &[&str]) {
        self.0.lock().unwrap().insert(
            host.to_owned(),
            ips.iter().map(|ip| ip.parse().unwrap()).collect(),
        );
    }
}

#[async_trait]
impl Resolver for FakeDns {
    async fn resolve(&self, host: &str) -> Vec<IpAddr> {
        self.0
            .lock()
            .unwrap()
            .get(host)
            .cloned()
            .unwrap_or_default()
    }
}

/// Which origins answer the health check, and what certificate rule was asked for.
#[derive(Default)]
pub struct FakeProbe {
    up: Mutex<HashSet<String>>,
    asked: Mutex<Vec<(String, bool)>>,
}

impl FakeProbe {
    pub fn up(&self, origin: &str) {
        self.up.lock().unwrap().insert(origin.to_owned());
    }

    pub fn asked(&self) -> Vec<(String, bool)> {
        self.asked.lock().unwrap().clone()
    }
}

#[async_trait]
impl Probe for FakeProbe {
    async fn answers(&self, origin: &str, any_certificate: bool) -> bool {
        self.asked
            .lock()
            .unwrap()
            .push((origin.to_owned(), any_certificate));
        self.up.lock().unwrap().contains(origin)
    }
}

/// The way to the new server, bound once the test has started it (it needs the hash of the code
/// the source made).
#[derive(Default)]
pub struct Late {
    pub(crate) wire: Mutex<Option<AppWire>>,
    pub(crate) used: Mutex<Vec<(String, Via)>>,
    /// A transport used instead of `wire` when set (one that acts while a request is on its way).
    pub(crate) over: Mutex<Option<Arc<dyn Transport>>>,
}

impl TransportFactory for Late {
    fn transport(&self, address: &str) -> Result<Arc<dyn Transport>, ClientError> {
        self.transport_via(address, Via::Https)
    }

    fn transport_via(&self, address: &str, via: Via) -> Result<Arc<dyn Transport>, ClientError> {
        self.used.lock().unwrap().push((address.to_owned(), via));
        if let Some(over) = self.over.lock().unwrap().clone() {
            return Ok(over);
        }
        match self.wire.lock().unwrap().clone() {
            Some(wire) => Ok(Arc::new(wire)),
            None => Err(ClientError::Transport("no server answers there".into())),
        }
    }
}

// ------------------------------------------------------------------ the world

pub struct Sw {
    pub w: World,
    pub fake: FakeDigitalOcean,
    pub dns: Arc<FakeDns>,
    pub probe: Arc<FakeProbe>,
    pub late: Arc<Late>,
}

fn hex64(c: char) -> String {
    std::iter::repeat_n(c, 64).collect()
}

fn settings(fake: &FakeDigitalOcean, servers: bool, aws: bool) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![
        ("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY".into(), master_key()),
        (
            "WRAPT__INTEGRATIONS__DIGITALOCEAN__CLIENT_ID".into(),
            fake.client_id().to_owned(),
        ),
        (
            "WRAPT__INTEGRATIONS__DIGITALOCEAN__CLIENT_SECRET".into(),
            fake.client_secret().to_owned(),
        ),
        (
            "WRAPT__INTEGRATIONS__DIGITALOCEAN__AUTH_URL".into(),
            fake.auth_url().to_string(),
        ),
        (
            "WRAPT__INTEGRATIONS__DIGITALOCEAN__TOKEN_URL".into(),
            fake.token_url().to_string(),
        ),
        (
            "WRAPT__INTEGRATIONS__DIGITALOCEAN__REVOKE_URL".into(),
            fake.revoke_url().to_string(),
        ),
        (
            "WRAPT__INTEGRATIONS__DIGITALOCEAN__API_BASE_URL".into(),
            fake.api_base_url().to_string(),
        ),
    ];
    if servers {
        out.push((
            "WRAPT__RELOCATION__SERVERS__CLI_URL".into(),
            "https://downloads.example/wrapt".into(),
        ));
        out.push(("WRAPT__RELOCATION__SERVERS__CLI_SHA256".into(), hex64('a')));
    }
    if aws {
        out.push((
            "WRAPT__RELOCATION__SERVERS__AWS_TEMPLATE_URL".into(),
            "https://templates.example.s3.amazonaws.com/aws-wrapt.yaml".into(),
        ));
        out.push((
            "WRAPT__RELOCATION__SERVERS__INSTALLER_URL".into(),
            "https://downloads.example/install-server.sh".into(),
        ));
    }
    out
}

pub async fn sw_with(servers: bool, aws: bool) -> Sw {
    sw_settings(servers, aws, &[]).await
}

/// [`sw_with`] with more settings (`WRAPT__…` pairs) on top of the usual ones.
pub async fn sw_settings(servers: bool, aws: bool, extra: &[(&str, &str)]) -> Sw {
    let fake = FakeDigitalOcean::start().await;
    let dns = Arc::new(FakeDns::default());
    let probe = Arc::new(FakeProbe::default());
    let late = Arc::new(Late::default());
    let hooks = MoveHooks {
        transports: late.clone(),
        servers: ServerHooks {
            resolver: dns.clone(),
            probe: probe.clone(),
        },
        ..MoveHooks::default()
    };
    let mut pairs = settings(&fake, servers, aws);
    pairs.extend(
        extra
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
    );
    let w = World::with_hooks(&borrowed(&pairs), |_| {}, Some(Arc::new(hooks))).await;
    Sw {
        w,
        fake,
        dns,
        probe,
        late,
    }
}

pub async fn sw() -> Sw {
    sw_with(true, true).await
}

/// The test clock's now, `secs` later (earlier when negative).
pub fn at(s: &Sw, secs: i64) -> wrapt_core::time::Timestamp {
    wrapt_core::time::Timestamp::from_microsecond(
        s.w.t.clock.now().as_microsecond() + secs * 1_000_000,
    )
    .unwrap()
}

pub fn admin(s: &Sw) -> Ctx {
    session_cx(&s.w.t, MAYA, Role::Admin, 0)
}

/// Connects DigitalOcean for `cx` through the engine: start, "Authorize" at the fake, callback.
pub async fn connect_do(s: &Sw, cx: &Ctx, scope: ScopeKind) -> Connection {
    let integrations = &s.w.t.app.platform.integrations;
    let started = integrations
        .oauth_start(cx, "digitalocean", scope, None)
        .await
        .expect("started");
    let back = s
        .fake
        .approve_consent(&url::Url::parse(&started.authorize_url).unwrap());
    let query = |name: &str| {
        back.query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
    };
    integrations
        .oauth_complete(
            cx,
            CallbackParams {
                state: query("state"),
                code: query("code"),
                error: None,
            },
        )
        .await
        .expect("connected")
}

impl Sw {
    pub async fn call(
        &self,
        who: &Browser,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let (status, body, _) = self.call_full(who, method, path, body, None).await;
        (status, body)
    }

    pub async fn call_full(
        &self,
        who: &Browser,
        method: &str,
        path: &str,
        body: Option<Value>,
        key: Option<&str>,
    ) -> (StatusCode, Value, axum::http::HeaderMap) {
        let mut request = who.req(method, path, body);
        if let Some(key) = key {
            request
                .headers_mut()
                .insert("idempotency-key", key.parse().unwrap());
        }
        let response = send(&self.w.http, request, None).await;
        let status = response.status();
        let headers = response.headers().clone();
        let text = body_text(response).await;
        let value = serde_json::from_str(&text).unwrap_or(Value::String(text));
        (status, value, headers)
    }

    pub async fn maya(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.call(&self.w.maya, method, path, body).await
    }

    pub fn servers(&self) -> Servers {
        self.w.t.app.platform.move_servers()
    }

    pub async fn state(&self, id: &str) -> String {
        sqlx::query_scalar("SELECT state FROM relocation.server WHERE id = $1")
            .bind(id.parse::<Uuid>().unwrap())
            .fetch_one(self.w.t.test.admin())
            .await
            .unwrap()
    }

    pub async fn row_text(&self, id: &str, column: &str) -> Option<String> {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT {column}::text FROM relocation.server WHERE id = $1"
        )))
        .bind(id.parse::<Uuid>().unwrap())
        .fetch_one(self.w.t.test.admin())
        .await
        .unwrap()
    }

    pub async fn rows(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM relocation.server")
            .fetch_one(self.w.t.test.admin())
            .await
            .unwrap()
    }

    /// One tick of the job.
    pub async fn tick(&self) -> (usize, bool) {
        self.w
            .t
            .app
            .platform
            .move_servers_reconcile()
            .await
            .expect("the job ticks")
    }

    pub fn advance(&self, secs: i64) {
        self.w
            .t
            .clock
            .advance(jiff::SignedDuration::from_secs(secs));
    }
}

async fn body_text(response: axum::http::Response<axum::body::Body>) -> String {
    use http_body_util::BodyExt as _;
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn do_request(connection: Uuid, name: &str) -> Value {
    json!({
        "provider": "digitalocean",
        "connection": connection,
        "name": name,
        "region": "fra1",
        "size": "s-2vcpu-4gb",
        "address": {"kind": "domain", "host": HOST},
    })
}

/// The setup code's hash in the user data the fake recorded: the 64 hex digits of the hash file.
/// The hash a server is armed with for the sealed `code` (the move key's hash).
pub(crate) fn published(code: &str) -> String {
    wrapt_relocation::crypto::hex_encode(
        &wrapt_relocation::crypto::SetupCode::parse(code).published_hash(),
    )
}

fn hash_in(user_data: &str) -> String {
    let marker = "setup-token.sha256";
    let after = &user_data[user_data.find(marker).expect("the hash file")..];
    let content = after.find("content:").expect("its content");
    after[content + "content:".len()..]
        .chars()
        .skip_while(|c| !c.is_ascii_hexdigit())
        .take_while(char::is_ascii_hexdigit)
        .collect()
}

/// A fresh server holding the hash of the source's setup code, at the public address the row names.
pub(crate) async fn start_target(hash: &str) -> Target {
    start_target_with(hash, &[]).await
}

/// [`start_target`] with more settings (a seal key of its own, for one).
pub(crate) async fn start_target_with(hash: &str, extra: &[(&str, &str)]) -> Target {
    let mut pairs: Vec<(String, String)> = env_file_text(&setup_env(hash))
        .lines()
        .chain(env_file_text(&target_env(DOMAIN)).lines())
        .map(|line| {
            let (k, v) = line.split_once('=').unwrap();
            (k.to_owned(), v.to_owned())
        })
        .collect();
    pairs.push(("WRAPT__IDENTITY__PUBLIC_ORIGIN".into(), DOMAIN.into()));
    pairs.push(("WRAPT__HTTP__APP_ORIGIN".into(), DOMAIN.into()));
    {
        use base64::Engine as _;
        pairs.push((
            "WRAPT__THREADS__SEAT_KEY".into(),
            base64::engine::general_purpose::STANDARD.encode(b"fictional-link-seat-key-32-bytes"),
        ));
    }
    pairs.extend(
        extra
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
    );
    let borrowed: Vec<(&str, &str)> = pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    Target::preset_with_prefix(&borrowed, SOURCE_PREFIX).await
}

/// Creates a DigitalOcean server through the route and returns its id.
async fn create_do(s: &Sw, name: &str) -> (String, Value) {
    let org = connect_do(s, &admin(s), ScopeKind::Org).await;
    let (status, body) = s
        .maya("POST", SERVERS, Some(do_request(org.id.as_uuid(), name)))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    (body["id"].as_str().unwrap().to_owned(), body)
}

// ------------------------------------------------------------------ creating

#[tokio::test]
async fn create_records_requested_then_creating_with_the_tag_and_the_user_data() {
    let s = sw().await;
    let org = connect_do(&s, &admin(&s), ScopeKind::Org).await;
    s.fake.slow_create(Duration::from_millis(600));
    let post = s.maya(
        "POST",
        SERVERS,
        Some(do_request(org.id.as_uuid(), "wrapt-home")),
    );
    // While the provider call is in flight the row is already there, `requested`, with its tag.
    let watch = async {
        for _ in 0..200 {
            let found: Option<(String, String)> =
                sqlx::query_as("SELECT state, tag FROM relocation.server")
                    .fetch_optional(s.w.t.test.admin())
                    .await
                    .unwrap();
            if let Some(found) = found {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the row never appeared");
    };
    let ((status, body), (state, tag)) = tokio::join!(post, watch);
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(state, "requested", "recorded before the provider is called");
    let id = body["id"].as_str().unwrap();
    assert_eq!(tag, format!("wrapt-home-{id}"));
    assert_eq!(body["state"], "creating", "{body}");
    assert_eq!(body["provider"], "digitalocean");
    assert_eq!(body["region"], "fra1");
    assert_eq!(body["address"], DOMAIN);
    assert_eq!(body["files_address"], format!("https://{FILES_HOST}"));
    assert_eq!(body["connection"]["scope"], "org");

    // At the provider: one droplet with the tag and a cloud-init block.
    let created = s.fake.created();
    assert_eq!(created.len(), 1);
    assert!(created[0].tags.contains(&tag), "{:?}", created[0].tags);
    // The installer gets the hash of the move key's public key, never the key; the key stays
    // sealed here, and the hash is not even the hash of the key's text.
    let code = s
        .servers()
        .open_token(id.parse().unwrap())
        .await
        .unwrap()
        .expect("the sealed code");
    assert!(code.starts_with("wmovekey_"), "a move key");
    let hash = hash_in(&created[0].user_data);
    assert_eq!(hash, published(&code));
    assert_ne!(
        hash,
        wrapt_relocation::crypto::hex_encode(&wrapt_relocation::crypto::sha256(code.as_bytes()))
    );
    assert!(!created[0].user_data.contains(&code), "T is never sent");
    assert!(created[0].user_data.contains(HOST));
    assert!(created[0].user_data.contains(FILES_HOST));
    // And never in an answer.
    let (_, read) = s.maya("GET", &format!("{SERVERS}/{id}"), None).await;
    let text = read.to_string();
    assert!(!text.contains(&code) && !text.contains(&hash), "{text}");
    assert!(!body.to_string().contains(&hash), "{body}");
}

#[tokio::test]
async fn a_refused_create_leaves_a_failed_row_with_the_providers_words_and_no_droplet() {
    let s = sw().await;
    let org = connect_do(&s, &admin(&s), ScopeKind::Org).await;
    s.fake.fail_create_next(1, 422);
    let (status, body) = s
        .maya(
            "POST",
            SERVERS,
            Some(do_request(org.id.as_uuid(), "wrapt-home")),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["reason"], "cloud_refused", "{body}");
    assert_eq!(body["detail"], s.fake.refusal_message(), "{body}");
    assert_failed(&s, s.fake.refusal_message()).await;
}

#[tokio::test]
async fn a_refused_account_leaves_a_failed_row_asking_to_connect_again() {
    let s = sw().await;
    let org = connect_do(&s, &admin(&s), ScopeKind::Org).await;
    s.fake.revoke_grant();
    let (status, body) = s
        .maya(
            "POST",
            SERVERS,
            Some(do_request(org.id.as_uuid(), "wrapt-home")),
        )
        .await;
    assert!(matches!(status.as_u16(), 409 | 403), "{status}: {body}");
    assert!(
        matches!(
            body["reason"].as_str(),
            Some("cloud_reauth_needed" | "cloud_connection_missing")
        ),
        "{body}"
    );
    assert!(s.fake.created().is_empty());
    // Either refused before anything was recorded, or the row failed with the same words.
    if s.rows().await > 0 {
        let error: String = sqlx::query_scalar("SELECT error FROM relocation.server")
            .fetch_one(s.w.t.test.admin())
            .await
            .unwrap();
        assert_eq!(
            error,
            body["detail"].as_str().unwrap(),
            "the row carries what the admin was told"
        );
    }
}

#[tokio::test]
async fn a_limiting_provider_leaves_a_failed_row_and_nothing_at_the_provider() {
    let s = sw().await;
    let org = connect_do(&s, &admin(&s), ScopeKind::Org).await;
    s.fake.fail_create_next(1, 429);
    let (status, body) = s
        .maya(
            "POST",
            SERVERS,
            Some(do_request(org.id.as_uuid(), "wrapt-home")),
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["reason"], "cloud_rate_limited", "{body}");
    assert_failed(
        &s,
        "The cloud provider is limiting requests; try again in a minute",
    )
    .await;
}

#[tokio::test]
async fn an_unreachable_provider_leaves_a_failed_row_and_nothing_at_the_provider() {
    let s = sw().await;
    let org = connect_do(&s, &admin(&s), ScopeKind::Org).await;
    s.fake.fail_create_next(1, 503);
    let (status, body) = s
        .maya(
            "POST",
            SERVERS,
            Some(do_request(org.id.as_uuid(), "wrapt-home")),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["reason"], "cloud_unreachable", "{body}");
    assert_failed(&s, "The cloud provider could not be reached").await;
}

/// The only row failed with `words`, its sealed code is gone and nothing was created.
async fn assert_failed(s: &Sw, words: &str) {
    assert_eq!(s.rows().await, 1);
    let (state, error, sealed): (String, Option<String>, bool) =
        sqlx::query_as("SELECT state, error, token_sealed IS NOT NULL FROM relocation.server")
            .fetch_one(s.w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(state, "failed");
    assert_eq!(error.as_deref(), Some(words));
    assert!(!sealed, "a failed server holds no code");
    assert!(s.fake.created().is_empty(), "nothing at the provider");
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'move.server_create_failed'",
    )
    .fetch_one(s.w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(audited, 1);
}

#[tokio::test]
async fn a_lost_create_answer_is_found_by_its_tag_at_once() {
    let s = sw().await;
    let org = connect_do(&s, &admin(&s), ScopeKind::Org).await;
    s.fake.lose_next_create_answer();
    let (status, body) = s
        .maya(
            "POST",
            SERVERS,
            Some(do_request(org.id.as_uuid(), "wrapt-home")),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["state"], "creating", "{body}");
    assert_eq!(s.fake.droplets().len(), 1, "one droplet, tracked");
}

#[tokio::test]
async fn a_row_left_requested_is_found_by_its_tag_by_the_job() {
    let s = sw().await;
    let org = connect_do(&s, &admin(&s), ScopeKind::Org).await;
    // A droplet exists at the provider that the row never learned about.
    let id = Uuid::now_v7();
    let tag = format!("wrapt-home-{id}");
    s.w.t
        .app
        .platform
        .cloud_servers()
        .create(
            &CallCtx::Person(wrapt_core::id::UserId::from_uuid(MAYA.as_uuid())),
            org.id,
            CreateServer::new(
                "wrapt-home",
                "fra1",
                "s-2vcpu-4gb",
                "#cloud-config",
                vec![tag.clone()],
            ),
        )
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO relocation.server (id, provider, name, region, size, address, files_address, \
           address_kind, state, connection_id, connection_scope, code_expires_at, tag, created_at, updated_at) \
         VALUES ($1, 'digitalocean', 'wrapt-home', 'fra1', 's-2vcpu-4gb', $2, $3, 'domain', 'requested', \
           $4, 'org', $5, $6, $7, $7)",
    )
    .bind(id)
    .bind(DOMAIN)
    .bind(format!("https://{FILES_HOST}"))
    .bind(org.id.as_uuid())
    .bind(at(&s, 72 * 3600))
    .bind(&tag)
    .bind(at(&s, -(300)))
    .execute(s.w.t.test.admin())
    .await
    .unwrap();
    let (changed, open) = s.tick().await;
    assert_eq!(changed, 1);
    assert!(open);
    assert_eq!(s.state(&id.to_string()).await, "creating");
    assert_eq!(
        s.row_text(&id.to_string(), "provider_ref").await,
        Some(s.fake.droplets()[0].id.clone())
    );
}

#[tokio::test]
async fn a_row_no_provider_knows_fails_after_ten_minutes() {
    let s = sw().await;
    let org = connect_do(&s, &admin(&s), ScopeKind::Org).await;
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO relocation.server (id, provider, name, region, size, address, files_address, \
           address_kind, state, connection_id, connection_scope, code_expires_at, tag, created_at, updated_at) \
         VALUES ($1, 'digitalocean', 'wrapt-home', 'fra1', 's-2vcpu-4gb', $2, $3, 'domain', 'requested', \
           $4, 'org', $5, $6, $7, $7)",
    )
    .bind(id)
    .bind(DOMAIN)
    .bind(format!("https://{FILES_HOST}"))
    .bind(org.id.as_uuid())
    .bind(at(&s, 72 * 3600))
    .bind(format!("wrapt-home-{id}"))
    .bind(at(&s, -(11 * 60)))
    .execute(s.w.t.test.admin())
    .await
    .unwrap();
    s.tick().await;
    assert_eq!(s.state(&id.to_string()).await, "failed");
    assert_eq!(
        s.row_text(&id.to_string(), "error").await.as_deref(),
        Some("DigitalOcean did not create the server.")
    );
}

#[tokio::test]
async fn another_admins_own_account_cannot_create_and_leaves_nothing() {
    let s = sw().await;
    let toms = connect_do(
        &s,
        &session_cx(&s.w.t, TOM, Role::Admin, 0),
        ScopeKind::User,
    )
    .await;
    let (status, body) = s
        .maya(
            "POST",
            SERVERS,
            Some(do_request(toms.id.as_uuid(), "wrapt-home")),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["reason"], "cloud_connection_not_yours", "{body}");
    assert_eq!(s.rows().await, 0);
    assert!(s.fake.created().is_empty());
    // Nor are its regions and sizes shown to her.
    let (status, body) = s
        .maya(
            "GET",
            &format!(
                "{SERVERS}/digitalocean/choices?connection={}",
                toms.id.as_uuid()
            ),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["reason"], "cloud_connection_not_yours");
    let (_, options) = s.maya("GET", TARGETS, None).await;
    let ids: Vec<&str> = options["digitalocean"]["connections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert!(
        !ids.contains(&toms.id.as_uuid().to_string().as_str()),
        "{ids:?}"
    );
}

#[tokio::test]
async fn a_name_a_live_server_holds_cannot_be_used_again() {
    let s = sw().await;
    let (_, _) = create_do(&s, "wrapt-home").await;
    let org = s.servers().list().await.unwrap()[0].connection_id.unwrap();
    let (status, body) = s
        .maya("POST", SERVERS, Some(do_request(org, "wrapt-home")))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(s.fake.created().len(), 1);
}

// ------------------------------------------------------------------ the job

#[tokio::test]
async fn the_job_waits_for_the_names_and_the_certificate_then_connects_the_move() {
    let s = sw().await;
    let (id, _) = create_do(&s, "wrapt-home").await;
    let droplet = s.fake.droplets()[0].clone();
    let ip = droplet.public_ipv4.clone();
    let hash = hash_in(&s.fake.created()[0].user_data);
    let target = start_target(&hash).await;
    *s.late.wire.lock().unwrap() = Some(target.wire.clone());

    // creating -> installing once the droplet is active with an address.
    s.tick().await;
    assert_eq!(s.state(&id).await, "installing");
    assert_eq!(
        s.row_text(&id, "public_ipv4").await.as_deref(),
        Some(ip.as_str())
    );

    // Both names resolve elsewhere: waiting_dns, saying what they resolve to now.
    s.dns.set(HOST, &["198.51.100.99"]);
    s.dns.set(FILES_HOST, &[ip.as_str()]);
    s.tick().await;
    assert_eq!(s.state(&id).await, "waiting_dns");
    let (_, view) = s.maya("GET", &format!("{SERVERS}/{id}"), None).await;
    let waiting = view["waiting_for"].as_str().unwrap();
    assert!(
        waiting.contains(HOST) && waiting.contains("198.51.100.99"),
        "{waiting}"
    );
    assert!(waiting.contains(&ip), "{waiting}");
    assert_eq!(view["dns"]["points_to"], ip);
    assert_eq!(view["dns"]["names"], json!([HOST, FILES_HOST]));
    s.tick().await;
    assert_eq!(s.state(&id).await, "waiting_dns", "still waiting");

    // Both point at the droplet: waiting_tls, until the server answers with a certificate.
    s.dns.set(HOST, &[ip.as_str()]);
    s.tick().await;
    assert_eq!(s.state(&id).await, "waiting_tls");
    s.tick().await;
    assert_eq!(s.state(&id).await, "waiting_tls", "no certificate yet");
    assert!(s.probe.asked().iter().all(|(o, any)| o == DOMAIN && !any));
    s.probe.up(DOMAIN);
    s.tick().await;
    assert_eq!(s.state(&id).await, "answering");

    // answering -> connected: the move is connected over the link the job built.
    s.tick().await;
    assert_eq!(s.state(&id).await, "connected");
    assert!(
        !s.servers().has_token(id.parse().unwrap()).await.unwrap(),
        "the sealed code is deleted once connected"
    );
    let attempt: (String, String, Option<String>, Option<String>, Option<Uuid>) = sqlx::query_as(
        "SELECT state, target_origin, target_address, via, server_id FROM relocation.attempt",
    )
    .fetch_one(s.w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(attempt.0, "draft");
    assert_eq!(attempt.1, DOMAIN);
    assert_eq!(attempt.2.as_deref(), Some(DOMAIN));
    assert_eq!(attempt.3, None, "plain https");
    assert_eq!(attempt.4, Some(id.parse().unwrap()));
    // The move page shows the target with its server.
    let (status, view) = s.maya("GET", "/api/v1/admin/move", None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["attempt"]["target"]["via"], "https");
    assert_eq!(view["attempt"]["target"]["server"]["id"], id);
    assert_eq!(view["attempt"]["target"]["server"]["state"], "connected");
    // The code never reached a log or an audit row: only the host is named.
    let audit: Vec<Value> =
        sqlx::query_scalar("SELECT details FROM audit.entry WHERE action LIKE 'move.%'")
            .fetch_all(s.w.t.test.admin())
            .await
            .unwrap();
    assert!(!audit.is_empty());
    assert!(
        !audit
            .iter()
            .any(|d| d.to_string().contains("wsetup_") || d.to_string().contains("wmovekey_"))
    );
    // The server is settled: the job has nothing left to do.
    assert_eq!(s.tick().await, (0, false));
}

/// What anyone who reads the published hash (the user data, the stack parameters, the command, the
/// Helm file, the droplet's metadata service) can do with it alone: K is the hash, so they say
/// `hello`, check the target's MAC, derive the session keys and send a `claim` with a valid
/// `mac_s`. Returns the claim's status and error code (plan T2).
async fn claim_with_the_hash_only(target: &Target, hash_hex: &str) -> (u16, String) {
    use wrapt_relocation::client::WireRequest;
    use wrapt_relocation::crypto::{
        Ephemeral, SetupKey, b64_decode, b64_encode, hex_decode, hex_encode, random_bytes,
    };
    use wrapt_relocation_api::protocol::{HelloRequestV1, HelloResponseV1};
    let hash: [u8; 32] = hex_decode(hash_hex).unwrap().try_into().unwrap();
    let k = SetupKey::from_hash(hash);
    let eph = Ephemeral::generate().unwrap();
    let params = target.params();
    let hello = serde_json::to_vec(&HelloRequestV1 {
        proto: wrapt_relocation_api::PROTOCOL.to_owned(),
        code_id: k.code_id(),
        source_nonce: b64_encode(&random_bytes::<16>().unwrap()),
        source_eph_pub: b64_encode(&eph.public()),
        source_origin: params.source_origin,
        source_release: params.source_release,
        migrations_max: params.migrations_max,
        bucket_prefix: params.bucket_prefix,
        features: vec!["runner_links".to_owned(), "source_proof".to_owned()],
    })
    .unwrap();
    let response = target
        .wire
        .send(WireRequest {
            method: "POST".into(),
            path: wrapt_relocation::wire::hello_path(),
            headers: vec![("content-type".into(), "application/json".into())],
            body: hello.clone().into(),
        })
        .await
        .unwrap();
    assert_eq!(response.status, 200, "the hash alone is enough for hello");
    let answer: HelloResponseV1 = serde_json::from_slice(&response.body).unwrap();
    let transcript = wrapt_relocation::wire::hello_transcript_hash(&hello, &answer).unwrap();
    k.verify_hello_mac(&transcript, &hex_decode(&answer.mac_t).unwrap())
        .unwrap();
    let keys = eph
        .establish(
            &b64_decode(&answer.target_eph_pub).unwrap(),
            &k,
            &transcript,
        )
        .unwrap();
    let claim = json!({
        "receive_id": answer.receive_id,
        "mac_s": hex_encode(&keys.claim_mac_s(&transcript)),
    });
    let response = target
        .wire
        .send(WireRequest {
            method: "POST".into(),
            path: wrapt_relocation::wire::claim_path(),
            headers: vec![("content-type".into(), "application/json".into())],
            body: serde_json::to_vec(&claim).unwrap().into(),
        })
        .await
        .unwrap();
    let error = serde_json::from_slice::<Value>(&response.body)
        .ok()
        .and_then(|v| v["error"].as_str().map(str::to_owned))
        .unwrap_or_default();
    (response.status, error)
}

#[tokio::test]
async fn the_hash_in_the_user_data_cannot_claim_the_new_server_and_the_job_still_connects() {
    let s = sw().await;
    let (id, _) = create_do(&s, "wrapt-home").await;
    let ip = s.fake.droplets()[0].public_ipv4.clone();
    let hash = hash_in(&s.fake.created()[0].user_data);
    let target = start_target(&hash).await;
    *s.late.wire.lock().unwrap() = Some(target.wire.clone());
    // Whoever read the user data races the job to the fresh server: refused, nothing changed.
    assert_eq!(
        claim_with_the_hash_only(&target, &hash).await,
        (403, "bad_proof".to_owned())
    );
    let receives: i64 = sqlx::query_scalar("SELECT count(*) FROM relocation.receive")
        .fetch_one(target.t.test.admin())
        .await
        .unwrap();
    assert_eq!(receives, 0, "the new server was not claimed");
    // The job, which holds the key, connects the move.
    s.dns.set(HOST, &[ip.as_str()]);
    s.dns.set(FILES_HOST, &[ip.as_str()]);
    s.probe.up(DOMAIN);
    for _ in 0..6 {
        s.tick().await;
    }
    assert_eq!(s.state(&id).await, "connected");
    assert_eq!(target.receive_state().await, "claimed");
}

#[tokio::test]
async fn a_target_that_is_not_fresh_fails_the_server_with_the_reason_the_target_gave() {
    let s = sw().await;
    let (id, _) = create_do(&s, "wrapt-home").await;
    let ip = s.fake.droplets()[0].public_ipv4.clone();
    let hash = hash_in(&s.fake.created()[0].user_data);
    let target = start_target(&hash).await;
    // Somebody set the new server up before the move reached it.
    crate::support::load_fixture_people(&target.t).await;
    *s.late.wire.lock().unwrap() = Some(target.wire.clone());
    s.dns.set(HOST, &[ip.as_str()]);
    s.dns.set(FILES_HOST, &[ip.as_str()]);
    s.probe.up(DOMAIN);
    for _ in 0..5 {
        s.tick().await;
    }
    assert_eq!(s.state(&id).await, "failed");
    let error = s.row_text(&id, "error").await.unwrap();
    assert!(!error.is_empty());
    assert!(
        !error.contains("wsetup_") && !error.contains("wmovekey_"),
        "{error}"
    );
    assert!(
        !s.servers().has_token(id.parse().unwrap()).await.unwrap(),
        "a failed server holds no code"
    );
    let attempts: i64 = sqlx::query_scalar("SELECT count(*) FROM relocation.attempt")
        .fetch_one(s.w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(attempts, 0, "no move was started");
}

/// What is wrong with a plugin of this server says nothing against the new one.
#[tokio::test]
async fn a_server_waits_until_the_plugins_of_this_one_can_move() {
    let s = sw().await;
    let (id, _) = create_do(&s, "wrapt-home").await;
    let ip = s.fake.droplets()[0].public_ipv4.clone();
    let target = start_target(&hash_in(&s.fake.created()[0].user_data)).await;
    *s.late.wire.lock().unwrap() = Some(target.wire.clone());
    let admin = s.w.t.test.admin();
    sqlx::query(
        "INSERT INTO plugins.program (plugin_id, step, oldest_program) \
         VALUES ('counters', 'installing', '1.0.0')",
    )
    .execute(admin)
    .await
    .unwrap();
    s.dns.set(HOST, &[ip.as_str()]);
    s.dns.set(FILES_HOST, &[ip.as_str()]);
    s.probe.up(DOMAIN);
    for _ in 0..6 {
        s.tick().await;
    }
    assert_eq!(s.state(&id).await, "answering");
    let (_, view) = s.maya("GET", &format!("{SERVERS}/{id}"), None).await;
    let waiting = view["waiting_for"].as_str().unwrap();
    assert!(
        waiting.starts_with("counters is being installed"),
        "{waiting}"
    );
    // An audit entry can leave the server, and the sentence may hold what a plugin said.
    let audited: Vec<Value> =
        sqlx::query_scalar("SELECT details FROM audit.entry WHERE action LIKE 'move.%'")
            .fetch_all(admin)
            .await
            .unwrap();
    let told = audited.iter().find(|d| d.to_string().contains("counters"));
    assert_eq!(told, None);

    sqlx::query("DELETE FROM plugins.program")
        .execute(admin)
        .await
        .unwrap();
    s.tick().await;
    assert_eq!(s.state(&id).await, "connected");
    assert_eq!(s.row_text(&id, "error").await, None);
}

#[tokio::test]
async fn a_server_that_stops_answering_is_asked_again() {
    let s = sw().await;
    let (id, _) = create_do(&s, "wrapt-home").await;
    let ip = s.fake.droplets()[0].public_ipv4.clone();
    s.dns.set(HOST, &[ip.as_str()]);
    s.dns.set(FILES_HOST, &[ip.as_str()]);
    s.probe.up(DOMAIN);
    // The probe answers but nobody is behind the wire: the connect cannot reach it.
    for _ in 0..4 {
        s.tick().await;
    }
    assert_eq!(
        s.state(&id).await,
        "waiting_tls",
        "back to waiting, not failed"
    );
}

#[tokio::test]
async fn a_droplet_that_disappears_makes_the_server_gone() {
    let s = sw().await;
    let (id, _) = create_do(&s, "wrapt-home").await;
    s.tick().await;
    assert_eq!(s.state(&id).await, "installing");
    s.fake.delete_outside_wrapt(&s.fake.droplets()[0].id);
    s.advance(120);
    s.tick().await;
    assert_eq!(s.state(&id).await, "gone");
    assert_eq!(
        s.row_text(&id, "error").await.as_deref(),
        Some("The server was deleted at DigitalOcean.")
    );
    assert!(!s.servers().has_token(id.parse().unwrap()).await.unwrap());
}

#[tokio::test]
async fn the_setup_code_expires_after_72_hours() {
    let s = sw().await;
    let (id, _) = create_do(&s, "wrapt-home").await;
    s.tick().await;
    s.advance(71 * 3600);
    s.tick().await;
    assert_ne!(s.state(&id).await, "failed");
    s.advance(2 * 3600);
    s.tick().await;
    assert_eq!(s.state(&id).await, "failed");
    assert_eq!(
        s.row_text(&id, "error").await.as_deref(),
        Some("The server's setup code expired. Destroy it and create another.")
    );
    assert!(!s.servers().has_token(id.parse().unwrap()).await.unwrap());
    // The droplet is still there for the admin to destroy (after signing in again).
    assert_eq!(s.fake.droplets().len(), 1);
    let again = crate::fx::browser(&s.w.t, &s.w.http, MAYA).await;
    let (status, body) = s
        .call(&again, "POST", &format!("{SERVERS}/{id}:destroy"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(s.fake.droplets().is_empty());
}

// ------------------------------------------------------------------ destroy and release

/// Creates a server and connects the move to it, returning the id.
async fn connected(s: &Sw) -> (String, Target) {
    let (id, _) = create_do(s, "wrapt-home").await;
    let ip = s.fake.droplets()[0].public_ipv4.clone();
    let target = start_target(&hash_in(&s.fake.created()[0].user_data)).await;
    *s.late.wire.lock().unwrap() = Some(target.wire.clone());
    s.dns.set(HOST, &[ip.as_str()]);
    s.dns.set(FILES_HOST, &[ip.as_str()]);
    s.probe.up(DOMAIN);
    for _ in 0..6 {
        s.tick().await;
    }
    assert_eq!(s.state(&id).await, "connected");
    (id, target)
}

#[tokio::test]
async fn destroy_works_before_start_and_releases_the_connected_target() {
    let s = sw().await;
    let (id, _target) = connected(&s).await;
    let (status, body) = s
        .maya("POST", &format!("{SERVERS}/{id}:destroy"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "destroyed");
    assert!(s.fake.droplets().is_empty(), "the droplet is deleted");
    // The draft attempt that held the target is cancelled.
    let state: String = sqlx::query_scalar("SELECT state FROM relocation.attempt")
        .fetch_one(s.w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "cancelled");
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'move.server_destroyed'",
    )
    .fetch_one(s.w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(audited, 1);
    // A second destroy is refused: it is already gone.
    let (status, body) = s
        .maya("POST", &format!("{SERVERS}/{id}:destroy"), None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "move_server_state");
}

#[tokio::test]
async fn destroy_works_after_the_move_was_cancelled() {
    let s = sw().await;
    let (id, _target) = connected(&s).await;
    let (status, body) = s
        .maya("POST", "/api/v1/admin/move/target:release", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["attempt"]["state"], "cancelled");
    let (status, body) = s
        .maya("POST", &format!("{SERVERS}/{id}:destroy"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(s.fake.droplets().is_empty());
}

#[tokio::test]
async fn destroy_and_release_are_refused_while_a_move_runs_and_after_the_switch() {
    let s = sw().await;
    let (id, _target) = connected(&s).await;
    for running in ["freezing", "uploading", "ready", "moved"] {
        sqlx::query("UPDATE relocation.attempt SET state = $1")
            .bind(running)
            .execute(s.w.t.test.admin())
            .await
            .unwrap();
        for action in ["destroy", "release"] {
            let (status, body) = s
                .maya("POST", &format!("{SERVERS}/{id}:{action}"), None)
                .await;
            assert_eq!(status, StatusCode::CONFLICT, "{running} {action}: {body}");
            assert_eq!(body["reason"], "move_server_state", "{body}");
        }
    }
    assert_eq!(s.fake.droplets().len(), 1, "nothing was destroyed");
    assert_eq!(s.state(&id).await, "connected");
}

/// Start can advance the draft between destroy reading it and cancelling it. A trigger that
/// refuses the cancel stands in for that race: the draft is still a draft when destroy reads it,
/// and the cancel fails. The server must stay, and the provider must see no delete.
#[tokio::test]
async fn destroy_and_release_stop_when_the_draft_cannot_be_cancelled() {
    let s = sw().await;
    let (id, _target) = connected(&s).await;
    for statement in [
        "CREATE FUNCTION relocation.refuse_cancel() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'a move is starting'; END $$",
        "CREATE TRIGGER refuse_cancel BEFORE UPDATE ON relocation.attempt \
         FOR EACH ROW WHEN (NEW.state = 'cancelled') EXECUTE FUNCTION relocation.refuse_cancel()",
    ] {
        sqlx::query(statement)
            .execute(s.w.t.test.admin())
            .await
            .unwrap();
    }
    for action in ["destroy", "release"] {
        let (status, body) = s
            .maya("POST", &format!("{SERVERS}/{id}:{action}"), None)
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{action}: {body}");
        assert_eq!(body["reason"], "move_server_state", "{body}");
    }
    assert_eq!(s.fake.droplets().len(), 1, "nothing was destroyed");
    assert_eq!(s.state(&id).await, "connected");
}

#[tokio::test]
async fn release_forgets_the_server_without_touching_the_provider() {
    let s = sw().await;
    let (id, _) = create_do(&s, "wrapt-home").await;
    let (status, body) = s
        .maya("POST", &format!("{SERVERS}/{id}:release"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "released");
    assert_eq!(s.fake.droplets().len(), 1, "the droplet stays");
    assert!(!s.servers().has_token(id.parse().unwrap()).await.unwrap());
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'move.server_released'",
    )
    .fetch_one(s.w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(audited, 1);
    // The name is free again.
    assert_eq!(s.tick().await, (0, false));
}

#[tokio::test]
async fn destroy_is_for_digitalocean_servers_only() {
    let s = sw().await;
    let (status, body) = s
        .maya(
            "POST",
            SERVERS,
            Some(json!({
                "provider": "own", "name": "home-box",
                "address": {"kind": "domain", "host": HOST},
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id = body["id"].as_str().unwrap();
    let (status, body) = s
        .maya("POST", &format!("{SERVERS}/{id}:destroy"), None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "move_server_state");
    let (status, _) = s
        .maya("POST", &format!("{SERVERS}/{id}:release"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
}

// ------------------------------------------------------------------ the other providers

#[tokio::test]
async fn aws_answers_the_link_with_the_hash_and_no_key_and_a_replay_creates_nothing() {
    let s = sw().await;
    let body = json!({
        "provider": "aws", "name": "wrapt-aws", "region": "eu-central-1",
        "instance_type": "t3.large",
        "address": {"kind": "domain", "host": HOST},
    });
    let (status, answer, headers) = s
        .call_full(
            &s.w.maya,
            "POST",
            SERVERS,
            Some(body.clone()),
            Some("aws-1"),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    assert_eq!(headers["cache-control"], "no-store");
    let link = answer["aws_link"].as_str().unwrap();
    assert!(
        link.contains("eu-central-1.console.aws.amazon.com/cloudformation"),
        "{link}"
    );
    let id = answer["id"].as_str().unwrap();
    let code = s
        .servers()
        .open_token(id.parse().unwrap())
        .await
        .unwrap()
        .unwrap();
    let hash = published(&code);
    assert!(
        link.contains(&format!("param_SetupTokenSha256={hash}")),
        "{link}"
    );
    assert!(!link.contains(&code), "T is never in the link");
    assert!(link.contains("param_Domain=wrapt.example.com"), "{link}");
    assert!(!link.to_lowercase().contains("accesskey") && !link.to_lowercase().contains("secret"));
    assert_eq!(answer["state"], "requested");
    assert_eq!(answer["size"], "t3.large");
    // A retry with the same key does not create or show another one.
    let (status, again, headers) = s
        .call_full(&s.w.maya, "POST", SERVERS, Some(body), Some("aws-1"))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{again}");
    assert!(!again.to_string().contains(&hash));
    let _ = headers;
    assert_eq!(s.rows().await, 1);
    // Nothing is called at any provider.
    assert!(
        s.fake
            .requests()
            .iter()
            .all(|r| !r.path.contains("droplets"))
    );
}

#[tokio::test]
async fn an_aws_server_waits_for_its_name_without_a_known_address() {
    let s = sw().await;
    let (_, answer) = s
        .maya(
            "POST",
            SERVERS,
            Some(json!({
                "provider": "aws", "name": "wrapt-aws", "region": "eu-central-1",
                "address": {"kind": "domain", "host": HOST},
            })),
        )
        .await;
    let id = answer["id"].as_str().unwrap();
    s.tick().await;
    assert_eq!(
        s.state(id).await,
        "waiting_tls",
        "no address to compare: straight to the wait"
    );
    assert!(s.probe.asked().is_empty());
    s.tick().await;
    assert_eq!(s.probe.asked(), [(DOMAIN.to_owned(), false)]);
    assert_eq!(s.state(id).await, "waiting_tls");
}

#[tokio::test]
async fn kubernetes_answers_the_line_and_the_hash_only_in_the_setup_file() {
    let s = sw().await;
    let (status, answer, _) = s
        .call_full(
            &s.w.maya,
            "POST",
            SERVERS,
            Some(json!({
                "provider": "kubernetes", "name": "wrapt-k8s",
                "address": {"kind": "domain", "host": HOST},
                "database": "external",
            })),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    let id = answer["id"].as_str().unwrap();
    let code = s
        .servers()
        .open_token(id.parse().unwrap())
        .await
        .unwrap()
        .unwrap();
    let hash = published(&code);
    let helm = answer["helm"].as_str().unwrap();
    assert!(helm.starts_with("helm install wrapt "), "{helm}");
    assert!(
        helm.contains("--set address=https://wrapt.example.com"),
        "{helm}"
    );
    assert!(helm.contains("--set-file setupTokenSha256="), "{helm}");
    assert!(helm.contains("--set database.mode=external"), "{helm}");
    assert!(
        helm.contains("--set database.existingSecret=wrapt-database"),
        "{helm}"
    );
    assert!(!answer.to_string().contains(&hash), "no hash in the answer");
    assert_eq!(
        answer["setup_file"],
        format!("/api/v1/admin/move/servers/{id}/setup-file")
    );

    // The file is the hash and a newline, `no-store`, for an admin only.
    let (status, text, headers) = file(&s, &s.w.maya, id).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(text, format!("{hash}\n"));
    assert_eq!(headers["cache-control"], "no-store");
    let tom = crate::fx::browser(&s.w.t, &s.w.http, TOM).await;
    let (status, _, _) = file(&s, &tom, id).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // It is gone once the server is settled.
    s.maya("POST", &format!("{SERVERS}/{id}:release"), None)
        .await;
    let (status, text, _) = file(&s, &s.w.maya, id).await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    assert!(text.contains("move_server_state"));
}

async fn file(s: &Sw, who: &Browser, id: &str) -> (StatusCode, String, axum::http::HeaderMap) {
    let request = who.req("GET", &format!("{SERVERS}/{id}/setup-file"), None);
    let response = send(&s.w.http, request, None).await;
    let status = response.status();
    let headers = response.headers().clone();
    (status, body_text(response).await, headers)
}

#[tokio::test]
async fn an_own_server_answers_the_one_command_with_the_hash_and_home_network_is_kept() {
    let s = sw().await;
    let (status, answer, headers) = s
        .call_full(
            &s.w.maya,
            "POST",
            SERVERS,
            Some(json!({
                "provider": "own", "name": "home-box",
                "address": {"kind": "home_network", "host": "wrapt.local", "files_host": "files.wrapt.local"},
            })),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    assert_eq!(headers["cache-control"], "no-store");
    let id = answer["id"].as_str().unwrap();
    let code = s
        .servers()
        .open_token(id.parse().unwrap())
        .await
        .unwrap()
        .unwrap();
    let hash = published(&code);
    let command = answer["install_command"].as_str().unwrap();
    assert_eq!(
        command.matches(&hash).count(),
        1,
        "the hash is in the one command once"
    );
    assert!(command.contains("--setup-token-sha256"), "{command}");
    assert!(command.contains("--home-network"), "{command}");
    assert!(command.contains("--domain wrapt.local"), "{command}");
    assert!(!command.contains(&code));
    assert_eq!(answer["address_kind"], "home_network");
    let (_, read) = s.maya("GET", &format!("{SERVERS}/{id}"), None).await;
    assert!(
        !read.to_string().contains(&hash),
        "a read never shows the hash"
    );
    // The health check of a home network server accepts any certificate.
    s.tick().await;
    s.tick().await;
    assert_eq!(s.probe.asked(), [("https://wrapt.local".to_owned(), true)]);
}

#[tokio::test]
async fn addresses_that_cannot_be_used_answer_422_move_address_invalid() {
    let s = sw().await;
    for (provider, address) in [
        ("own", json!({"kind": "domain", "host": "localhost"})),
        ("own", json!({"kind": "domain", "host": "192.0.2.10"})),
        (
            "own",
            json!({"kind": "domain", "host": "https://wrapt.example.com"}),
        ),
        ("own", json!({"kind": "domain", "host": "wrapt.local"})),
        (
            "own",
            json!({"kind": "home_network", "host": "wrapt.example.com"}),
        ),
        (
            "own",
            json!({"kind": "home_network", "host": "203.0.113.5", "files_host": "files.x.local"}),
        ),
        (
            "own",
            json!({"kind": "home_network", "host": "192.168.1.20"}),
        ),
        (
            "kubernetes",
            json!({"kind": "home_network", "host": "wrapt.local"}),
        ),
        (
            "aws",
            json!({"kind": "home_network", "host": "wrapt.local"}),
        ),
    ] {
        let (status, body) = s
            .maya(
                "POST",
                SERVERS,
                Some(json!({"provider": provider, "name": "box", "region": "us-east-1", "address": address})),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{provider} {address}: {body}"
        );
        assert_eq!(
            body["reason"], "move_address_invalid",
            "{provider} {address}: {body}"
        );
    }
    assert_eq!(s.rows().await, 0);
}

// ------------------------------------------------------------------ who may, and what is set up

#[tokio::test]
async fn a_member_gets_403_and_a_writer_without_a_recent_sign_in_gets_the_step_up_answer() {
    let s = sw().await;
    let (id, _) = create_do(&s, "wrapt-home").await;
    let tom = crate::fx::browser(&s.w.t, &s.w.http, TOM).await;
    for (method, path, body) in [
        ("GET", TARGETS.to_owned(), None),
        ("GET", format!("{SERVERS}/{id}"), None),
        (
            "GET",
            format!("{SERVERS}/digitalocean/choices?connection={}", Uuid::nil()),
            None,
        ),
        (
            "POST",
            SERVERS.to_owned(),
            Some(
                json!({"provider": "own", "name": "x", "address": {"kind": "domain", "host": HOST}}),
            ),
        ),
        ("POST", format!("{SERVERS}/{id}:destroy"), None),
        ("POST", format!("{SERVERS}/{id}:release"), None),
        (
            "POST",
            format!("{SERVERS}/{id}:connect"),
            Some(json!({"fingerprint": "K7QF-2M9X-HD4P"})),
        ),
    ] {
        let (status, body) = s.call(&tom, method, &path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {body}");
    }
    s.advance(3 * 3600);
    for (path, body) in [
        (
            SERVERS.to_owned(),
            Some(
                json!({"provider": "own", "name": "x", "address": {"kind": "domain", "host": HOST}}),
            ),
        ),
        (format!("{SERVERS}/{id}:destroy"), None),
        (format!("{SERVERS}/{id}:release"), None),
        (
            format!("{SERVERS}/{id}:connect"),
            Some(json!({"fingerprint": "K7QF-2M9X-HD4P"})),
        ),
    ] {
        let (status, body) = s.maya("POST", &path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
        assert_eq!(body["code"], "step_up_required", "{path}: {body}");
    }
    // Reads stay open to the admin.
    let (status, _) = s.maya("GET", &format!("{SERVERS}/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(s.fake.droplets().len(), 1);
}

#[tokio::test]
async fn with_the_server_files_unset_every_server_choice_says_so_and_create_answers_503() {
    let s = sw_with(false, false).await;
    let (status, options) = s.maya("GET", TARGETS, None).await;
    assert_eq!(status, StatusCode::OK, "{options}");
    let choices = options["choices"].as_array().unwrap();
    assert_eq!(choices.len(), 7);
    let find = |name: &str| choices.iter().find(|c| c["choice"] == name).unwrap();
    for name in ["digitalocean", "aws", "kubernetes", "own_server"] {
        let c = find(name);
        assert_eq!(c["available"], false, "{name}: {c}");
        assert_eq!(c["code"], "not_set_up", "{name}: {c}");
        assert_eq!(
            c["reason"],
            "Not set up on this server: the operator still has to say where the Wrapt server files come from.",
            "{name}"
        );
    }
    assert_eq!(find("existing")["available"], true);
    assert_eq!(find("paired_machine")["available"], false);
    // A paired machine needs the pinned images, which this server does not have (OV4g2).
    assert_eq!(find("paired_machine")["code"], "not_set_up");
    for provider in ["digitalocean", "aws", "kubernetes", "own"] {
        let (status, body) = s
            .maya(
                "POST",
                SERVERS,
                Some(json!({
                    "provider": provider, "name": "wrapt-box", "region": "fra1", "size": "s-2vcpu-4gb",
                    "connection": Uuid::nil(),
                    "address": {"kind": "domain", "host": HOST},
                })),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{provider}: {body}"
        );
        assert_eq!(
            body["reason"], "move_server_unavailable",
            "{provider}: {body}"
        );
    }
    assert_eq!(s.rows().await, 0);
}

#[tokio::test]
async fn aws_is_not_set_up_without_an_https_installer_address() {
    // The template is set; the installer address is not, and a server cannot reach this computer.
    let s = {
        let fake = FakeDigitalOcean::start().await;
        let pairs = vec![
            (
                "WRAPT__RELOCATION__SERVERS__CLI_URL".to_owned(),
                "https://downloads.example/wrapt".to_owned(),
            ),
            (
                "WRAPT__RELOCATION__SERVERS__CLI_SHA256".to_owned(),
                hex64('a'),
            ),
            (
                "WRAPT__RELOCATION__SERVERS__AWS_TEMPLATE_URL".to_owned(),
                "https://templates.example.s3.amazonaws.com/aws-wrapt.yaml".to_owned(),
            ),
        ];
        let w = World::with_hooks(&borrowed(&pairs), |_| {}, None).await;
        Sw {
            w,
            fake,
            dns: Arc::default(),
            probe: Arc::default(),
            late: Arc::default(),
        }
    };
    let (_, options) = s.maya("GET", TARGETS, None).await;
    let aws = options["choices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["choice"] == "aws")
        .unwrap()
        .clone();
    assert_eq!(aws["available"], false, "{aws}");
    assert_eq!(aws["code"], "not_set_up", "{aws}");
    assert!(aws["reason"].as_str().unwrap().contains("AWS"), "{aws}");
}

#[tokio::test]
async fn each_choice_has_its_own_reason_when_its_part_is_missing() {
    // The files are set; the AWS template and the DigitalOcean app are not.
    let s = {
        let fake = FakeDigitalOcean::start().await;
        let pairs = vec![
            (
                "WRAPT__RELOCATION__SERVERS__CLI_URL".to_owned(),
                "https://downloads.example/wrapt".to_owned(),
            ),
            (
                "WRAPT__RELOCATION__SERVERS__CLI_SHA256".to_owned(),
                hex64('a'),
            ),
        ];
        let w = World::with_hooks(&borrowed(&pairs), |_| {}, None).await;
        Sw {
            w,
            fake,
            dns: Arc::default(),
            probe: Arc::default(),
            late: Arc::default(),
        }
    };
    let (_, options) = s.maya("GET", TARGETS, None).await;
    let find = |name: &str| {
        options["choices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["choice"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(find("digitalocean")["available"], false);
    assert!(
        find("digitalocean")["reason"]
            .as_str()
            .unwrap()
            .contains("DigitalOcean")
    );
    assert_eq!(find("aws")["available"], false);
    assert!(find("aws")["reason"].as_str().unwrap().contains("AWS"));
    assert_eq!(find("kubernetes")["available"], true);
    assert_eq!(find("own_server")["available"], true);
    assert!(options["digitalocean"].is_null());
    assert_eq!(options["runs_on_server"], false);
    // On a loopback address the way back is not offered.
    assert_eq!(find("computer")["available"], false);
    assert_eq!(find("computer")["code"], "runs_here");
}

// ------------------------------------------------------------------ regions and sizes

#[tokio::test]
async fn the_choices_list_sizes_with_four_gigabytes_and_recommend_the_smallest_that_fits() {
    let s = sw().await;
    let org = connect_do(&s, &admin(&s), ScopeKind::Org).await;
    let (status, body) = s
        .maya(
            "GET",
            &format!(
                "{SERVERS}/digitalocean/choices?connection={}",
                org.id.as_uuid()
            ),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let sizes = body["sizes"].as_array().unwrap();
    assert!(
        sizes
            .iter()
            .all(|z| z["memory_mb"].as_u64().unwrap() >= 4096),
        "{body}"
    );
    assert!(sizes.iter().any(|z| z["slug"] == "s-2vcpu-4gb"));
    let recommended: Vec<&str> = sizes
        .iter()
        .filter(|z| z["recommended"] == true)
        .map(|z| z["slug"].as_str().unwrap())
        .collect();
    // The test instance is nearly empty: the smallest size with 4 GB holds three times its data.
    assert_eq!(recommended, ["s-2vcpu-4gb"], "{body}");
    assert!(body["estimate_bytes"].as_u64().unwrap() > 0);
    assert!(
        body["regions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["slug"] == "fra1")
    );
    // A request without a connection is a field error.
    let (status, _) = s
        .maya("GET", &format!("{SERVERS}/digitalocean/choices"), None)
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn a_size_or_region_the_account_does_not_offer_is_refused_before_anything_is_recorded() {
    let s = sw().await;
    let org = connect_do(&s, &admin(&s), ScopeKind::Org).await;
    for (region, size) in [
        ("mars1", "s-2vcpu-4gb"),
        ("fra1", "s-1vcpu-1gb"),
        ("fra1", "nope"),
    ] {
        let mut request = do_request(org.id.as_uuid(), "wrapt-home");
        request["region"] = json!(region);
        request["size"] = json!(size);
        let (status, body) = s.maya("POST", SERVERS, Some(request)).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{region} {size}: {body}"
        );
    }
    assert_eq!(s.rows().await, 0);
    assert!(s.fake.created().is_empty());
}
