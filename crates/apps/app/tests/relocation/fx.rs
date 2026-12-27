//! The fixture of the freeze tests: the real app on a fresh database with a capturing mail
//! transport, a blockable job kind and stub routes standing in for the move's own routes
//! (Group E mounts the real ones), a fast freezer and a draft attempt.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, Response, StatusCode, header};
use axum::routing::post;
use futures_core::future::BoxFuture;
use serde_json::Value;
use sqlx::PgPool;
use tokio::sync::Notify;
use uuid::Uuid;
use wrapt_app::supervise::Task;
use wrapt_app::{Overrides, ProcessRole, ServerExtension, build_with};
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_http::HttpApp;
use wrapt_http::ratelimit::RateQuota;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec};
use wrapt_mail::{OutgoingEmail, Transport, TransportError, TransportReceipt};
use wrapt_relocation::freeze::FreezeOptions;
use wrapt_testkit::TestDb;

use crate::support::{
    APP_ORIGIN, MAYA, TestApp, app_pool, authenticate, config, grant_platform_roles,
    http_app_with_extensions, load_fixture_people, send, session_cookie, sign_in,
};

/// A transport that remembers every message.
#[derive(Default)]
pub struct Capture {
    mails: Mutex<Vec<OutgoingEmail>>,
}

impl Transport for Capture {
    fn send<'a>(
        &'a self,
        email: &'a OutgoingEmail,
    ) -> BoxFuture<'a, Result<TransportReceipt, TransportError>> {
        self.mails.lock().unwrap().push(email.clone());
        Box::pin(std::future::ready(Ok(TransportReceipt {
            provider_message_id: None,
        })))
    }
}

impl Capture {
    pub fn count(&self) -> usize {
        self.mails.lock().unwrap().len()
    }

    pub fn texts(&self) -> Vec<String> {
        self.mails
            .lock()
            .unwrap()
            .iter()
            .map(|m| m.text.clone())
            .collect()
    }

    /// Waits for `count` messages (a sign-in mail is sent by a job-free inline path, but give the
    /// app a moment).
    pub async fn wait(&self, count: usize) -> Vec<String> {
        for _ in 0..300 {
            if self.count() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.texts()
    }
}

/// What the stub routes and the blockable job wait on.
#[derive(Default)]
pub struct Gates {
    pub slow_started: Notify,
    pub slow_release: Notify,
    pub job_started: Notify,
    pub job_release: Notify,
    pub job_runs: AtomicUsize,
}

struct Hold(Arc<Gates>);

impl JobHandler for Hold {
    fn run<'a>(&'a self, _cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            self.0.job_runs.fetch_add(1, Ordering::SeqCst);
            self.0.job_started.notify_one();
            self.0.job_release.notified().await;
            Ok(())
        })
    }
}

#[derive(Clone)]
struct StubState {
    gates: Arc<Gates>,
    admin: PgPool,
}

/// Stands in for a write request that is slow.
fn stub_router(state: StubState) -> Router {
    Router::new()
        // A slow write: it writes its row only after it was told to finish.
        .route("/api/v1/fx/slow", post(slow))
        // The same, on the runner control plane.
        .route("/api/internal/fx/slow", post(slow))
        .with_state(state)
}

async fn slow(State(state): State<StubState>) -> StatusCode {
    state.gates.slow_started.notify_one();
    state.gates.slow_release.notified().await;
    sqlx::query("INSERT INTO public.fx_barrier (note) VALUES ('written')")
        .execute(&state.admin)
        .await
        .unwrap();
    StatusCode::OK
}

pub struct Browser {
    pub cookie: String,
    pub csrf: String,
}

impl Browser {
    pub fn req(&self, method: &str, path: &str, body: Option<Value>) -> Request<Body> {
        let mut b = Request::builder()
            .method(method)
            .uri(path)
            .header(header::COOKIE, &self.cookie);
        if method != "GET" {
            b = b
                .header(header::ORIGIN, APP_ORIGIN)
                .header("x-csrf-token", &self.csrf)
                .header("idempotency-key", Uuid::now_v7().to_string());
        }
        match body {
            Some(value) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(value.to_string())),
            None => b.body(Body::empty()),
        }
        .unwrap()
    }
}

pub struct World {
    pub t: TestApp,
    pub http: HttpApp,
    pub capture: Arc<Capture>,
    pub gates: Arc<Gates>,
    pub maya: Browser,
    /// The source's object store, for tests that make it misbehave.
    pub store: Arc<wrapt_files::store::memory::MemoryStore>,
}

pub fn opts() -> FreezeOptions {
    let mut options = FreezeOptions::new(Duration::from_secs(8));
    options.poll = Duration::from_millis(25);
    options
}

impl World {
    pub async fn new() -> Self {
        Self::with(&[]).await
    }

    /// As [`new`](Self::new) with `WRAPT__...` overrides.
    pub async fn with(settings: &[(&str, &str)]) -> Self {
        Self::with_config(settings, |_| {}).await
    }

    /// As [`with`](Self::with), after `tweak` changed the loaded configuration (a key removed, a
    /// section replaced).
    pub async fn with_config(
        settings: &[(&str, &str)],
        tweak: impl FnOnce(&mut wrapt_app::config::AppConfig),
    ) -> Self {
        Self::with_hooks(settings, tweak, None).await
    }

    /// As [`with_config`](Self::with_config) with the move's seams (the source's restart signal,
    /// its way to the target and the pace of its steps).
    pub async fn with_hooks(
        settings: &[(&str, &str)],
        tweak: impl FnOnce(&mut wrapt_app::config::AppConfig),
        hooks: Option<Arc<wrapt_app::relocation::MoveHooks>>,
    ) -> Self {
        let test = TestDb::new().await.unwrap();
        grant_platform_roles(&test).await;
        sqlx::query("CREATE TABLE public.fx_barrier (note text NOT NULL)")
            .execute(test.admin())
            .await
            .unwrap();
        let mut cfg = config(&test, settings);
        tweak(&mut cfg);
        cfg.http.rate_limits.session = RateQuota::new(100_000, 1, 100_000);
        cfg.http.rate_limits.token = RateQuota::new(100_000, 1, 100_000);
        cfg.http.rate_limits.expensive = RateQuota::new(100_000, 1, 100_000);
        cfg.http.rate_limits.agent_write = RateQuota::new(100_000, 1, 100_000);
        cfg.http.rate_limits.agent = RateQuota::new(100_000, 1, 100_000);
        let clock = wrapt_testkit::manual_clock();
        let dyn_clock: Arc<dyn wrapt_core::time::Clock> = clock.clone();
        let store = Arc::new(wrapt_files::store::memory::MemoryStore::new());
        let capture = Arc::new(Capture::default());
        let transport: Arc<dyn Transport> = capture.clone();
        let gates = Arc::new(Gates::default());
        let state = StubState {
            gates: gates.clone(),
            admin: test.admin().clone(),
        };
        let hold = Hold(gates.clone());
        let extra: Vec<crate::support::Adapter> = vec![
            crate::support::widgets(),
            Box::new(move |app: &mut wrapt_app::AppBuilder| {
                app.job_kind(
                    JobSpec {
                        kind: "widgets.hold",
                        queue: "default",
                        max_attempts: 1,
                        timeout: Duration::from_secs(60),
                        critical: false,
                    },
                    Arc::new(hold),
                );
                let state = state.clone();
                app.server_extension_with("fx.relocation", move |_| ServerExtension {
                    router: stub_router(state.clone()),
                    tasks: Vec::<Task>::new(),
                });
            }),
        ];
        let app = Box::pin(build_with(
            cfg,
            ProcessRole::Server,
            Overrides {
                db: Some(app_pool(&test).await),
                clock: Some(dyn_clock),
                mail_transport: Some(transport),
                // The erasure ledger and the files service need an object store.
                files: Some((store.clone(), wrapt_files::FilesConfig::new("hns-test"))),
                move_hooks: hooks,
                extra,
                ..Overrides::default()
            },
        ))
        .await
        .unwrap();
        let t = TestApp { test, app, clock };
        crate::support::create_fixture_sequences(&t.test).await;
        load_fixture_people(&t).await;
        let cx = Ctx::system("relocation.tests", t.clock.clone());
        t.app
            .platform
            .graph
            .sync_registry(&t.app.platform.db, &cx)
            .await
            .unwrap();
        t.app
            .jobs
            .sync(&t.app.platform.db, &cx, wrapt_jobs::Generation(1))
            .await
            .unwrap();
        let (http, _tasks) = http_app_with_extensions(&t);
        let maya = browser(&t, &http, MAYA).await;
        Self {
            t,
            http,
            capture,
            gates,
            maya,
            store,
        }
    }

    /// A new `draft` attempt (the freeze starts from it).
    pub async fn attempt(&self) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO relocation.attempt (id, state, created_at, updated_at) \
             VALUES ($1, 'draft', now(), now())",
        )
        .bind(id)
        .execute(self.t.test.admin())
        .await
        .unwrap();
        id
    }

    /// Tries to open another attempt (the partial unique index refuses it while one is open).
    pub async fn attempt_result(&self) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO relocation.attempt (id, state, created_at, updated_at) \
             VALUES ($1, 'draft', now(), now())",
        )
        .bind(Uuid::now_v7())
        .execute(self.t.test.admin())
        .await
        .map(|_| ())
    }

    /// A `draft` attempt that has a connected target: its origin and what the target said about
    /// its sign-in configuration (what `connect` keeps, Group E).
    pub async fn draft_with_target(&self, origin: &str, facts: Value) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO relocation.attempt (id, state, target_origin, target_facts, created_at, updated_at) \
             VALUES ($1, 'draft', $2, $3, now(), now())",
        )
        .bind(id)
        .bind(origin)
        .bind(facts)
        .execute(self.t.test.admin())
        .await
        .unwrap();
        id
    }

    pub fn freezer(&self) -> wrapt_relocation::freeze::Freezer {
        self.t.app.freezer_with(opts())
    }

    pub async fn freeze(&self, attempt: Uuid) {
        self.freezer().freeze(attempt).await.unwrap();
    }

    pub async fn cancel(&self, attempt: Uuid) {
        self.freezer().unfreeze(attempt).await.unwrap();
    }

    pub async fn send(&self, request: Request<Body>) -> Response<Body> {
        send(&self.http, request, None).await
    }

    pub async fn attempt_state(&self, id: Uuid) -> String {
        sqlx::query_scalar("SELECT state FROM relocation.attempt WHERE id = $1")
            .bind(id)
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    pub async fn mode(&self) -> String {
        sqlx::query_scalar("SELECT mode FROM relocation.instance")
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    /// Runs every job that is due and not held (a paused queue or a gated kind stays queued).
    pub async fn drain(&self) -> wrapt_testkit::jobs::DrainReport {
        wrapt_testkit::jobs::drain_until_idle(
            &self.t.app.jobs,
            self.t.test.db(),
            wrapt_testkit::jobs::DrainOptions::new()
                .with_clock(self.t.clock.clone())
                .with_guard(Arc::new(self.t.app.actor_guard())),
        )
        .await
        .unwrap()
    }
}

/// A signed-in browser of `user` (password sign-in through the real route).
pub async fn browser(t: &TestApp, http: &HttpApp, user: UserId) -> Browser {
    let cookie = sign_in(http, user).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

/// The cookie pair of a response that signs a session in.
pub fn cookie_of(response: &Response<Body>) -> String {
    session_cookie(response)
}
