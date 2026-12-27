//! The fixture of the target tests (OV4f Group D): a real app on a fresh database with no people
//! (a fresh server with a setup link), a recording restart seam and restore, the protocol client
//! wired to the app's real HTTP stack, a restart of the target (a new app over the same database
//! and store) and the fenced server's router built the way `serve` builds it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::Request;
use bytes::Bytes;
use http_body_util::BodyExt;
use wrapt_app::config::AppConfig;
use wrapt_app::relocation::MoveHooks;
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_core::Ctx;
use wrapt_files::FilesConfig;
use wrapt_files::store::memory::MemoryStore;
use wrapt_http::HttpApp;
use wrapt_http::ratelimit::RateQuota;
use wrapt_relocation::client::{
    ClientError, Connected, HelloParams, MemorySeqStore, ProtocolClient, Retry, Transport,
    WireRequest, WireResponse,
};
use wrapt_relocation::target::{RecordingRestore, Reexec, ReexecReason};
use wrapt_testkit::{TestDb, manual_clock};

use crate::support::{
    TestApp, app_pool, config, grant_platform_roles, http_app_with_extensions, send,
};

pub const PREFIX: &str = "workplace";
pub const SOURCE: &str = "https://old.example";

#[derive(Default, Clone)]
pub struct Restarts(pub Arc<Mutex<Vec<ReexecReason>>>);

impl Reexec for Restarts {
    fn request(&self, why: ReexecReason) {
        self.0.lock().unwrap().push(why);
    }
}

impl Restarts {
    pub fn all(&self) -> Vec<ReexecReason> {
        self.0.lock().unwrap().clone()
    }
}

/// The app's real HTTP stack as the protocol's wire.
#[derive(Clone)]
pub struct AppWire(pub Arc<Mutex<HttpApp>>);

#[async_trait]
impl Transport for AppWire {
    async fn send(&self, request: WireRequest) -> Result<WireResponse, ClientError> {
        let mut builder = Request::builder()
            .method(request.method.as_str())
            .uri(&request.path);
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        let http = builder.body(Body::from(request.body)).unwrap();
        let app = self.0.lock().unwrap().clone();
        let response = send(&app, http, Some("203.0.113.9")).await;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(n, v)| (n.as_str().to_owned(), v.to_str().unwrap().to_owned()))
            .collect();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        Ok(WireResponse {
            status,
            headers,
            body,
        })
    }
}

pub struct Target {
    pub t: TestApp,
    pub wire: AppWire,
    pub restarts: Restarts,
    pub restore: RecordingRestore,
    pub store: Arc<MemoryStore>,
    pub settings: Vec<(String, String)>,
    pub code: String,
    /// The files bucket prefix of this target (`PREFIX` unless a test chose another).
    pub prefix: String,
    /// The target runs the fixture module of the source world (a source world has it; a target
    /// older than its source is refused).
    pub fixtures: bool,
}

impl Target {
    pub async fn new() -> Self {
        Self::with(&[]).await
    }

    pub async fn with(settings: &[(&str, &str)]) -> Self {
        Self::start(settings, true, PREFIX, false).await
    }

    /// A fresh server a move created (OV4g): no random setup link is made; the process start arms
    /// the preset setup code of `settings` (what `wrapt-server serve` does through
    /// `setup_notice`). `code` stays empty: the test holds the code.
    pub async fn preset(settings: &[(&str, &str)]) -> Self {
        Self::start(settings, false, PREFIX, false).await
    }

    /// As [`preset`](Self::preset), for a source whose files bucket prefix is `prefix` (a move
    /// refuses a target with another prefix).
    pub async fn preset_with_prefix(settings: &[(&str, &str)], prefix: &str) -> Self {
        Self::start(settings, false, prefix, true).await
    }

    async fn start(
        settings: &[(&str, &str)],
        random_token: bool,
        prefix: &str,
        fixtures: bool,
    ) -> Self {
        let test = TestDb::new().await.unwrap();
        grant_platform_roles(&test).await;
        let restarts = Restarts::default();
        let restore = RecordingRestore::default();
        let store = Arc::new(MemoryStore::new());
        let settings: Vec<(String, String)> = settings
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        let t = Self::build(
            test,
            manual_clock(),
            &settings,
            &restarts,
            &restore,
            &store,
            prefix,
            fixtures,
        )
        .await;
        let code = if random_token {
            let issued = t
                .app
                .platform
                .identity
                .instance()
                .issue_token(false)
                .await
                .unwrap();
            issued.code().to_owned()
        } else {
            wrapt_app::cli::setup_notice(&t.app).await.unwrap();
            String::new()
        };
        let (http, _tasks) = http_app_with_extensions(&t);
        Self {
            wire: AppWire(Arc::new(Mutex::new(http))),
            t,
            restarts,
            restore,
            store,
            settings,
            code,
            prefix: prefix.to_owned(),
            fixtures,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn build(
        test: TestDb,
        clock: Arc<wrapt_core::time::ManualClock>,
        settings: &[(String, String)],
        restarts: &Restarts,
        restore: &RecordingRestore,
        store: &Arc<MemoryStore>,
        prefix: &str,
        fixtures: bool,
    ) -> TestApp {
        let pairs: Vec<(&str, &str)> = settings
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let mut cfg: AppConfig = config(&test, &pairs);
        cfg.http.rate_limits.session = RateQuota::new(100_000, 1, 100_000);
        cfg.http.rate_limits.anonymous_auth = RateQuota::new(100_000, 1, 100_000);
        let dyn_clock: Arc<dyn wrapt_core::time::Clock> = clock.clone();
        let hooks = MoveHooks {
            reexec: Arc::new(restarts.clone()),
            restore: Arc::new(restore.clone()),
            ..MoveHooks::default()
        };
        let app = Box::pin(build_with(
            cfg,
            ProcessRole::Server,
            Overrides {
                db: Some(app_pool(&test).await),
                clock: Some(dyn_clock),
                files: Some((store.clone(), FilesConfig::new(prefix))),
                move_hooks: Some(Arc::new(hooks)),
                extra: if fixtures {
                    vec![crate::support::widgets()]
                } else {
                    Vec::new()
                },
                ..Overrides::default()
            },
        ))
        .await
        .unwrap();
        TestApp { test, app, clock }
    }

    /// The target process restarts: a new app over the same database and store, nothing in
    /// memory.
    pub async fn restart(self) -> Self {
        let Target {
            t,
            wire,
            restarts,
            restore,
            store,
            settings,
            code,
            prefix,
            fixtures,
        } = self;
        let TestApp { test, app, clock } = t;
        drop(app);
        let t = Self::build(
            test, clock, &settings, &restarts, &restore, &store, &prefix, fixtures,
        )
        .await;
        let (http, _tasks) = http_app_with_extensions(&t);
        *wire.0.lock().unwrap() = http;
        Target {
            t,
            wire,
            restarts,
            restore,
            store,
            settings,
            code,
            prefix,
            fixtures,
        }
    }

    pub fn params(&self) -> HelloParams {
        HelloParams {
            source_origin: SOURCE.to_owned(),
            source_release: "1.0.0".to_owned(),
            migrations_max: wrapt_app::relocation::target::embedded_max(&self.t.app.plan),
            bucket_prefix: self.prefix.clone(),
        }
    }

    pub async fn connect(&self) -> Connected {
        wrapt_relocation::client::connect(&self.wire, &self.code, &self.params())
            .await
            .unwrap()
    }

    pub fn client(&self, connected: &Connected, seq: &MemorySeqStore) -> ProtocolClient {
        ProtocolClient::new(
            Arc::new(self.wire.clone()),
            connected.receive_id,
            connected.keys.clone(),
            Arc::new(seq.clone()),
        )
        .with_retry(Retry {
            attempts: 2,
            backoff: Duration::from_millis(1),
        })
    }

    pub async fn mode(&self) -> String {
        sqlx::query_scalar("SELECT mode FROM relocation.instance")
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    pub async fn receive_state(&self) -> String {
        sqlx::query_scalar("SELECT state FROM relocation.receive ORDER BY claimed_at DESC LIMIT 1")
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    pub fn cx(&self) -> Ctx {
        Ctx::system("relocation.tests", self.t.clock.clone())
    }

    pub fn json<T: serde::Serialize>(value: &T) -> Bytes {
        Bytes::from(serde_json::to_vec(value).unwrap())
    }

    pub fn origin(&self) -> String {
        self.t
            .app
            .platform
            .identity
            .config()
            .public_origin
            .as_str()
            .trim_end_matches('/')
            .to_owned()
    }
}

pub type Hook =
    Box<dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync>;

/// A wire that runs `before` just before the `claim` request reaches the target: whatever
/// happens to the target between the hello and the claim.
pub struct BeforeClaim {
    pub inner: AppWire,
    pub before: Hook,
}

#[async_trait]
impl Transport for BeforeClaim {
    async fn send(&self, request: WireRequest) -> Result<WireResponse, ClientError> {
        if request.path == wrapt_relocation::wire::claim_path() {
            (self.before)().await;
        }
        self.inner.send(request).await
    }
}
