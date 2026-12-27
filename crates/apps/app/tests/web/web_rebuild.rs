//! The session rebuild of the web module (DT5a A8, plan D7, D8, D9): the request routes, the job
//! that walks the days (with a stub `SessionRebuild`) and the end-to-end path through ClickHouse.
//!
//! Needs `WRAPT_TEST_DATABASE_URL`; the end-to-end test also needs `WRAPT_TEST_CLICKHOUSE_*`
//! and skips without them (and fails under `CI`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use sqlx::PgPool;
use support::analytics_world::{at, event as base_event, ms};
use support::spec::Spec;
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, authenticate, body_text, config, grant_platform_roles,
    http_app, load_fixture_people, send,
};
use uuid::Uuid;
use wrapt_analytics_api::{AnalyticsError, RebuiltDay, SessionRebuild, WRITER_LOCK_BUSY};
use wrapt_app::ProcessRole;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::principal::Role;
use wrapt_core::time::Clock as _;
use wrapt_core::{Ctx, Date};
use wrapt_jobs::JobError;
use wrapt_testkit::TestDb;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle, jobs_of_kind};
use wrapt_web::{REBUILD_KIND, RebuildDeps, run_session_rebuild};

struct Browser {
    cookie: String,
    csrf: String,
}

struct Reply {
    status: u16,
    body: Value,
}

struct World {
    t: TestApp,
    app: wrapt_http::HttpApp,
    spec: Spec,
    maya: Browser,
    tom: Browser,
    gia: Browser,
    ch: Option<(TestClickHouse, wrapt_clickhouse::ClickHouse, String)>,
}

async fn browser(t: &TestApp, user: wrapt_core::id::UserId) -> Browser {
    let mut start = wrapt_identity::StartSession::new(user, wrapt_identity::SignInMethod::Dev);
    start.auth_time = Some(t.clock.now());
    let session = t.app.platform.identity.start_session(start).await.unwrap();
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

impl World {
    /// An app on a fresh database at 2026-10-27 10:00 UTC; with ClickHouse when `name` is given.
    async fn new(name: Option<&str>) -> Option<Self> {
        let ch = match name {
            Some(name) => Some(TestClickHouse::require(name)?),
            None => None,
        };
        let test = TestDb::new().await.unwrap();
        grant_platform_roles(&test).await;
        let clock = wrapt_testkit::manual_clock();
        clock.set(at("2026-10-27T10:00:00Z"));
        let dyn_clock: Arc<dyn wrapt_core::time::Clock> = clock.clone();
        let mut cfg = config(&test, &[]);
        cfg.http.rate_limits.expensive = wrapt_http::ratelimit::RateQuota::new(1000, 1, 1000);
        let mut overrides = wrapt_app::Overrides {
            db: Some(support::app_pool(&test).await),
            clock: Some(dyn_clock),
            ..wrapt_app::Overrides::default()
        };
        let mut handle = None;
        if let Some(ch) = &ch {
            ch.ensure_dict_user().await;
            let dbs = ch.databases(&[
                "analytics",
                "dim",
                "experiments",
                "revenue_raw",
                "revenue_dict",
                "revenue_api",
            ]);
            let h = ch.handle(dbs.clone());
            overrides.clickhouse = Some(h.clone());
            handle = Some((h, dbs.get("analytics").unwrap().to_owned()));
        }
        let app = Box::pin(wrapt_app::build_with(cfg, ProcessRole::Server, overrides))
            .await
            .unwrap();
        if let Some((h, _)) = &handle {
            for spec in &app.clickhouse_schemas {
                wrapt_clickhouse::migrate::run(
                    h,
                    spec,
                    h.databases(),
                    &ch.as_ref().unwrap().lock(),
                )
                .await
                .unwrap();
            }
        }
        let t = TestApp { test, app, clock };
        // The queues the registry declares are rows of `jobs.queue` after a sync.
        let sync_cx = Ctx::system("web-rebuild-test", t.clock.clone());
        t.app
            .jobs
            .sync(&t.app.platform.db, &sync_cx, wrapt_jobs::Generation(1))
            .await
            .unwrap();
        load_fixture_people(&t).await;
        let guest = wrapt_core::id::UserId::new();
        t.app
            .platform
            .identity
            .seed_users(&[wrapt_identity::SeedUser {
                id: guest,
                email: "gia@wrapt.example",
                handle: "@gia",
                display_name: "Gia Stone",
                role: Role::Guest,
            }])
            .await
            .unwrap();
        let http = http_app(&t);
        let maya = browser(&t, MAYA).await;
        let tom = browser(&t, TOM).await;
        let gia = browser(&t, guest).await;
        let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
        let ch = ch.zip(handle).map(|(c, (h, db))| (c, h, db));
        Some(Self {
            t,
            app: http,
            spec,
            maya,
            tom,
            gia,
            ch,
        })
    }

    async fn call_with(
        &self,
        who: Option<&Browser>,
        bearer: Option<&str>,
        method: &str,
        template: &str,
        uri: &str,
        body: Option<Value>,
    ) -> Reply {
        let mut b = Request::builder().method(method).uri(uri);
        if let Some(br) = who {
            b = b.header(header::COOKIE, &br.cookie);
            if method != "GET" {
                b = b
                    .header(header::ORIGIN, APP_ORIGIN)
                    .header("x-csrf-token", &br.csrf);
            }
        }
        if let Some(token) = bearer {
            b = b.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        if method != "GET" {
            b = b.header("idempotency-key", Uuid::now_v7().to_string());
        }
        let request = match body {
            Some(value) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&value).unwrap())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        let response = send(&self.app, request, None).await;
        let status = response.status().as_u16();
        let kind = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let text = body_text(response).await;
        let body = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap()
        };
        if !body.is_null() {
            self.spec.check(method, template, status, &kind, &body);
        }
        Reply { status, body }
    }

    async fn call(
        &self,
        who: &Browser,
        method: &str,
        template: &str,
        uri: &str,
        body: Option<Value>,
    ) -> Reply {
        self.call_with(Some(who), None, method, template, uri, body)
            .await
    }

    async fn property(&self, slug: &str) -> u16 {
        let r = self
            .call(
                &self.maya,
                "POST",
                "/api/v1/analytics/properties",
                "/api/v1/analytics/properties",
                Some(json!({
                    "slug": slug, "name": format!("Fictional {slug}"), "kind": "web",
                    "hosts": [{"host": format!("www.{slug}.example")}],
                })),
            )
            .await;
        assert_eq!(r.status, 201, "{}", r.body);
        let id: i16 = sqlx::query_scalar("SELECT id FROM analytics.property WHERE slug = $1")
            .bind(slug)
            .fetch_one(self.t.test.admin())
            .await
            .unwrap();
        u16::try_from(id).unwrap()
    }

    async fn token(&self, who: &Browser, scopes: &[&str]) -> String {
        let r = self
            .call(
                who,
                "POST",
                "/api/v1/me/tokens",
                "/api/v1/me/tokens",
                Some(json!({"name": "rebuild-test", "scopes": scopes})),
            )
            .await;
        assert_eq!(r.status, 201, "{}", r.body);
        r.body["token"].as_str().unwrap().to_owned()
    }

    async fn request(&self, who: &Browser, property: &str, from: &str, to: &str) -> Reply {
        self.call(
            who,
            "POST",
            REBUILDS,
            &format!("/api/v1/web/properties/{property}/session-rebuilds"),
            Some(json!({"from": from, "to": to})),
        )
        .await
    }

    async fn list(&self, who: &Browser, property: &str) -> Reply {
        self.call(
            who,
            "GET",
            REBUILDS,
            &format!("/api/v1/web/properties/{property}/session-rebuilds"),
            None,
        )
        .await
    }

    fn pool(&self) -> &PgPool {
        self.t.test.admin()
    }

    fn deps(&self) -> RebuildDeps {
        let p = &self.t.app.platform;
        RebuildDeps {
            db: p.db.clone(),
            settings: p.settings.clone(),
        }
    }

    fn cx(&self) -> Ctx {
        Ctx::system("web-rebuild-test", self.t.clock.clone())
    }

    /// Runs the job body once against `stub`.
    async fn run(&self, stub: &Stub, id: &str, last: bool) -> Result<(), JobError> {
        run_session_rebuild(&self.deps(), stub, &self.cx(), id.parse().unwrap(), last).await
    }

    async fn row(&self, id: &str) -> (String, i32, Option<String>, bool) {
        sqlx::query_as(
            "SELECT status, days_done, error, finished_at IS NOT NULL
               FROM web.session_rebuild WHERE id = $1",
        )
        .bind(Uuid::parse_str(id).unwrap())
        .fetch_one(self.pool())
        .await
        .unwrap()
    }

    async fn set_enabled(&self, on: bool) {
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ($1, $2, 1, $3, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
            .bind("web.enabled")
            .bind(json!({"all": on, "groups": [], "users": [], "percentage": 0}))
            .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
            .execute(self.pool())
            .await
            .unwrap();
        self.t.app.platform.settings.load().await.unwrap();
    }
}

const REBUILDS: &str = "/api/v1/web/properties/{property}/session-rebuilds";

/// A `SessionRebuild` that records the days it is asked for, the `days_done` the row showed at
/// each call, and fails on chosen days.
struct Stub {
    pool: PgPool,
    /// When set, `rebuild_day` reads the property's session rules through Web's source, as the
    /// Analytics rebuilder does.
    rules: Option<Arc<dyn wrapt_analytics_api::SessionRulesSource>>,
    id: Mutex<Option<Uuid>>,
    calls: Mutex<Vec<String>>,
    progress: Mutex<Vec<i32>>,
    fail_on: Option<&'static str>,
    busy_on: Option<&'static str>,
    /// Answers `Disabled` while set (the Analytics plugin is off).
    off: std::sync::atomic::AtomicBool,
}

impl Stub {
    fn new(w: &World) -> Self {
        Self {
            pool: w.pool().clone(),
            rules: None,
            id: Mutex::new(None),
            calls: Mutex::new(Vec::new()),
            progress: Mutex::new(Vec::new()),
            fail_on: None,
            busy_on: None,
            off: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn watching(self, id: &str) -> Self {
        *self.id.lock().unwrap() = Some(id.parse().unwrap());
        self
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl SessionRebuild for Stub {
    async fn rebuild_day(
        &self,
        _cx: &Ctx,
        property_id: u16,
        day: Date,
    ) -> Result<RebuiltDay, AnalyticsError> {
        if let Some(rules) = &self.rules {
            rules.session_rules(property_id).await?;
        }
        if self.off.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(AnalyticsError::Disabled);
        }
        let day = day.to_string();
        self.calls.lock().unwrap().push(day.clone());
        let id = *self.id.lock().unwrap();
        if let Some(id) = id {
            let done: i32 =
                sqlx::query_scalar("SELECT days_done FROM web.session_rebuild WHERE id = $1")
                    .bind(id)
                    .fetch_one(&self.pool)
                    .await
                    .unwrap();
            self.progress.lock().unwrap().push(done);
        }
        if self.busy_on == Some(day.as_str()) {
            return Err(AnalyticsError::Conflict(WRITER_LOCK_BUSY.to_owned()));
        }
        if self.fail_on == Some(day.as_str()) {
            return Err(AnalyticsError::Internal);
        }
        Ok(RebuiltDay {
            sessions_written: 1,
            rollup_days: 1,
        })
    }
}

fn pointers(body: &Value) -> Vec<String> {
    body["errors"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|e| e["pointer"].as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

// -- the request ----------------------------------------------------------------------------------

#[tokio::test]
async fn admins_request_one_rebuild_per_property_and_members_only_read() {
    let w = World::new(None).await.unwrap();
    w.property("shop").await;
    w.property("blog").await;

    // Authorization: a member is refused, a guest sees nothing.
    let denied = w.request(&w.tom, "shop", "2026-10-25", "2026-10-27").await;
    assert_eq!(denied.status, 403, "{}", denied.body);
    assert_eq!(
        w.request(&w.gia, "shop", "2026-10-25", "2026-10-27")
            .await
            .status,
        404
    );
    assert_eq!(w.list(&w.gia, "shop").await.status, 404);

    // Validation: pointers name the field.
    let future = w.request(&w.maya, "shop", "2026-10-27", "2026-10-28").await;
    assert_eq!(future.status, 422, "{}", future.body);
    assert_eq!(pointers(&future.body), ["/to"]);
    let reversed = w.request(&w.maya, "shop", "2026-10-26", "2026-10-25").await;
    assert_eq!(reversed.status, 422);
    assert_eq!(pointers(&reversed.body), ["/from"]);
    // Today is 2026-10-27; 25 months before is 2024-09-27.
    let old = w.request(&w.maya, "shop", "2024-09-26", "2026-10-27").await;
    assert_eq!(old.status, 422, "{}", old.body);
    assert_eq!(pointers(&old.body), ["/from"]);
    assert!(
        jobs_of_kind(&w.t.app.jobs, &w.t.app.platform.db, REBUILD_KIND)
            .await
            .unwrap()
            .is_empty()
    );

    // A good request is accepted, queued, with its job in the same transaction.
    let made = w.request(&w.maya, "shop", "2026-10-25", "2026-10-27").await;
    assert_eq!(made.status, 202, "{}", made.body);
    assert_eq!(made.body["status"], "queued");
    assert_eq!(made.body["days_done"], 0);
    assert_eq!(made.body["days_total"], 3);
    assert_eq!(made.body["from"], "2026-10-25");
    assert_eq!(made.body["to"], "2026-10-27");
    assert_eq!(
        jobs_of_kind(&w.t.app.jobs, &w.t.app.platform.db, REBUILD_KIND)
            .await
            .unwrap()
            .len(),
        1
    );

    // A second one while it is queued: 409 with the reason; no second job.
    let again = w.request(&w.maya, "shop", "2026-10-26", "2026-10-26").await;
    assert_eq!(again.status, 409, "{}", again.body);
    assert_eq!(again.body["reason"], "rebuild_in_progress");
    assert_eq!(
        jobs_of_kind(&w.t.app.jobs, &w.t.app.platform.db, REBUILD_KIND)
            .await
            .unwrap()
            .len(),
        1
    );
    // Another property is independent; the oldest allowed day is accepted.
    let other = w.request(&w.maya, "blog", "2024-09-27", "2026-10-27").await;
    assert_eq!(other.status, 202, "{}", other.body);

    // Members read the list.
    let listed = w.list(&w.tom, "shop").await;
    assert_eq!(listed.status, 200);
    assert_eq!(listed.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(listed.body["items"][0]["id"], made.body["id"]);
    assert_eq!(w.list(&w.tom, "nope").await.status, 404);

    // Tokens: `web:admin` requests (on a property with nothing running), `web:write` and
    // `web:read` do not.
    let admin = w.token(&w.maya, &["web:admin"]).await;
    let write = w.token(&w.maya, &["web:write"]).await;
    let read = w.token(&w.tom, &["web:read"]).await;
    let uri = "/api/v1/web/properties/shop/session-rebuilds";
    let body = Some(json!({"from": "2026-10-26", "to": "2026-10-26"}));
    let by_write = w
        .call_with(None, Some(&write), "POST", REBUILDS, uri, body.clone())
        .await;
    assert_eq!(by_write.status, 403, "{}", by_write.body);
    // Free the property, then the admin token is accepted.
    sqlx::query("UPDATE web.session_rebuild SET status = 'cancelled', finished_at = now() WHERE status = 'queued'")
        .execute(w.pool())
        .await
        .unwrap();
    let by_admin = w
        .call_with(None, Some(&admin), "POST", REBUILDS, uri, body.clone())
        .await;
    assert_eq!(by_admin.status, 202, "{}", by_admin.body);
    let by_read = w
        .call_with(None, Some(&read), "GET", REBUILDS, uri, None)
        .await;
    assert_eq!(by_read.status, 200);
    assert_eq!(by_read.body["items"].as_array().unwrap().len(), 2);
    assert_eq!(by_read.body["items"][0]["status"], "queued", "newest first");

    // Agents cannot request.
    let analytics = Arc::new(wrapt_analytics::service(wrapt_analytics::AnalyticsDeps {
        db: w.t.app.platform.db.clone(),
        graph: w.t.app.platform.graph.clone(),
        events: w.t.app.platform.events.clone(),
        identity: w.t.app.platform.identity.clone(),
        settings: w.t.app.platform.settings.clone(),
        clock: w.t.app.platform.clock.clone(),
        clickhouse: None,
        archive: None,
        jobs: w.t.app.platform.late_jobs.clone(),
    }));
    let svc = wrapt_web::service(wrapt_web::WebDeps {
        db: w.t.app.platform.db.clone(),
        settings: w.t.app.platform.settings.clone(),
        events: w.t.app.platform.events.clone(),
        properties: analytics.clone(),
        query: analytics.clone(),
        catalog: analytics.clone(),
        catalog_reads: analytics,
        jobs: w.t.app.platform.late_jobs.clone(),
        ..wrapt_app::modules::web::deps(&w.t.app.platform)
    });
    let principal = wrapt_core::principal::Principal::new(
        TOM,
        Role::Admin,
        wrapt_core::principal::PrincipalKind::Agent,
    );
    let clock: Arc<dyn wrapt_core::time::Clock> = w.t.clock.clone();
    let agent = Ctx::builder(wrapt_core::Actor::User { user_id: TOM }, principal, clock)
        .build()
        .unwrap();
    let err = svc
        .request_session_rebuild(
            &agent,
            "shop",
            wrapt_web_api::RequestSessionRebuild {
                from: "2026-10-26".parse().unwrap(),
                to: "2026-10-26".parse().unwrap(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err, wrapt_web_api::WebError::AgentWriteUnavailable);
}

// -- the job --------------------------------------------------------------------------------------

async fn queued(w: &World, property: &str, from: &str, to: &str) -> String {
    let r = w.request(&w.maya, property, from, to).await;
    assert_eq!(r.status, 202, "{}", r.body);
    r.body["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn the_job_walks_the_days_oldest_first_and_records_progress_per_day() {
    let w = World::new(None).await.unwrap();
    w.property("shop").await;
    let id = queued(&w, "shop", "2026-10-25", "2026-10-27").await;
    let stub = Stub::new(&w).watching(&id);
    w.run(&stub, &id, false).await.unwrap();
    assert_eq!(stub.calls(), ["2026-10-25", "2026-10-26", "2026-10-27"]);
    // The row showed one more finished day at each call: progress is committed per day.
    assert_eq!(*stub.progress.lock().unwrap(), [0, 1, 2]);
    assert_eq!(w.row(&id).await, ("done".to_owned(), 3, None, true));

    // A finished rebuild is not run again; an unknown id is ignored.
    let again = Stub::new(&w);
    w.run(&again, &id, false).await.unwrap();
    w.run(&again, &Uuid::now_v7().to_string(), false)
        .await
        .unwrap();
    assert!(again.calls().is_empty());

    // Done frees the property for the next request.
    queued(&w, "shop", "2026-10-26", "2026-10-26").await;
}

#[tokio::test]
async fn a_failed_day_records_the_error_keeps_the_earlier_days_and_is_not_retried() {
    let w = World::new(None).await.unwrap();
    w.property("shop").await;
    let id = queued(&w, "shop", "2026-10-25", "2026-10-27").await;
    let mut stub = Stub::new(&w);
    stub.fail_on = Some("2026-10-26");
    w.run(&stub, &id, false).await.unwrap();
    assert_eq!(stub.calls(), ["2026-10-25", "2026-10-26"]);
    let (status, done, error, finished) = w.row(&id).await;
    assert_eq!((status.as_str(), done, finished), ("failed", 1, true));
    let error = error.unwrap();
    assert!(error.starts_with("2026-10-26:"), "{error}");
    assert!(!error.to_lowercase().contains("select"), "{error}");
    // Running the failed row again does nothing; a new request is accepted.
    let none = Stub::new(&w);
    w.run(&none, &id, false).await.unwrap();
    assert!(none.calls().is_empty());
    let listed = w.list(&w.maya, "shop").await;
    assert_eq!(listed.body["items"][0]["status"], "failed");
    assert_eq!(listed.body["items"][0]["days_done"], 1);
    queued(&w, "shop", "2026-10-26", "2026-10-26").await;
}

#[tokio::test]
async fn a_busy_writer_lock_retries_and_the_restart_resumes_at_days_done() {
    let w = World::new(None).await.unwrap();
    w.property("shop").await;
    let id = queued(&w, "shop", "2026-10-25", "2026-10-27").await;
    let mut stub = Stub::new(&w);
    stub.busy_on = Some("2026-10-26");
    let retry = w.run(&stub, &id, false).await.unwrap_err();
    assert!(matches!(retry, JobError::Retryable(_)), "{retry:?}");
    assert_eq!(stub.calls(), ["2026-10-25", "2026-10-26"]);
    let (status, done, _, finished) = w.row(&id).await;
    assert_eq!((status.as_str(), done, finished), ("running", 1, false));
    // A running rebuild still blocks a second request.
    assert_eq!(
        w.request(&w.maya, "shop", "2026-10-26", "2026-10-26")
            .await
            .status,
        409
    );

    // The restart: a fresh handler call starts at the day after the last finished one.
    let resumed = Stub::new(&w);
    w.run(&resumed, &id, false).await.unwrap();
    assert_eq!(resumed.calls(), ["2026-10-26", "2026-10-27"]);
    assert_eq!(w.row(&id).await, ("done".to_owned(), 3, None, true));
}

#[tokio::test]
async fn a_busy_lock_on_the_last_attempt_fails_the_rebuild() {
    let w = World::new(None).await.unwrap();
    w.property("shop").await;
    let id = queued(&w, "shop", "2026-10-26", "2026-10-27").await;
    let mut stub = Stub::new(&w);
    stub.busy_on = Some("2026-10-26");
    w.run(&stub, &id, true).await.unwrap();
    let (status, done, error, _) = w.row(&id).await;
    assert_eq!((status.as_str(), done), ("failed", 0));
    assert!(error.unwrap().contains("busy"));
}

#[tokio::test]
async fn the_job_idles_while_the_module_is_off_and_runs_when_it_is_back() {
    let w = World::new(None).await.unwrap();
    w.property("shop").await;
    let id = queued(&w, "shop", "2026-10-26", "2026-10-26").await;
    w.set_enabled(false).await;
    let stub = Stub::new(&w);
    let idle = w.run(&stub, &id, false).await.unwrap_err();
    assert!(matches!(idle, JobError::Snooze(_)), "{idle:?}");
    assert!(stub.calls().is_empty());
    assert_eq!(w.row(&id).await.0, "queued");
    w.set_enabled(true).await;
    w.run(&stub, &id, false).await.unwrap();
    assert_eq!(stub.calls(), ["2026-10-26"]);
    assert_eq!(w.row(&id).await.0, "done");
}

#[tokio::test]
async fn a_disabled_analytics_snoozes_the_rebuild_and_it_completes_after_the_enable() {
    let w = World::new(None).await.unwrap();
    w.property("shop").await;
    let id = queued(&w, "shop", "2026-10-25", "2026-10-27").await;
    let stub = Stub::new(&w);
    // Day one is rebuilt; then Analytics is turned off.
    stub.off.store(false, std::sync::atomic::Ordering::SeqCst);
    let mut first = Stub::new(&w);
    first.busy_on = Some("2026-10-26");
    let retry = w.run(&first, &id, false).await.unwrap_err();
    assert!(matches!(retry, JobError::Retryable(_)), "{retry:?}");
    assert_eq!(w.row(&id).await.1, 1);
    stub.off.store(true, std::sync::atomic::Ordering::SeqCst);
    let idle = w.run(&stub, &id, false).await.unwrap_err();
    assert!(matches!(idle, JobError::Snooze(_)), "{idle:?}");
    let (status, done, error, finished) = w.row(&id).await;
    assert_eq!(
        (status.as_str(), done, error, finished),
        ("running", 1, None, false),
        "the request waits with its progress"
    );
    // Even the last attempt waits: Analytics being off is not the rebuild's failure.
    let idle = w.run(&stub, &id, true).await.unwrap_err();
    assert!(matches!(idle, JobError::Snooze(_)), "{idle:?}");
    stub.off.store(false, std::sync::atomic::Ordering::SeqCst);
    w.run(&stub, &id, false).await.unwrap();
    assert_eq!(stub.calls(), ["2026-10-26", "2026-10-27"]);
    assert_eq!(w.row(&id).await, ("done".to_owned(), 3, None, true));
}

// -- terminal job outcomes ----------------------------------------------------------

impl World {
    async fn the_job_of(&self) -> wrapt_jobs::JobRow {
        let mut rows = jobs_of_kind(&self.t.app.jobs, &self.t.app.platform.db, REBUILD_KIND)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        rows.remove(0)
    }

    async fn cancel_job(&self, id: wrapt_jobs::JobId) {
        self.t
            .app
            .jobs
            .cancel(&self.t.app.platform.db, &self.cx(), id)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_cancelled_queued_job_frees_the_property() {
    let w = World::new(None).await.unwrap();
    w.property("shop").await;
    let id = queued(&w, "shop", "2026-10-25", "2026-10-27").await;
    let job = w.the_job_of().await;
    w.cancel_job(job.id).await;
    // The request reconciles the stale row first, so it is accepted.
    let again = w.request(&w.maya, "shop", "2026-10-26", "2026-10-26").await;
    assert_eq!(again.status, 202, "{}", again.body);
    let (status, _, error, finished) = w.row(&id).await;
    assert_eq!((status.as_str(), finished), ("cancelled", true));
    assert!(error.is_some_and(|e| e.contains("cancel")));
}

#[tokio::test]
async fn a_cancelled_running_job_reads_cancelled_in_the_list_and_frees_the_property() {
    let w = World::new(None).await.unwrap();
    w.property("shop").await;
    let id = queued(&w, "shop", "2026-10-25", "2026-10-27").await;
    // The worker had started: one day done, the row running.
    sqlx::query("UPDATE web.session_rebuild SET status = 'running', days_done = 1 WHERE id = $1")
        .bind(Uuid::parse_str(&id).unwrap())
        .execute(w.pool())
        .await
        .unwrap();
    let job = w.the_job_of().await;
    w.cancel_job(job.id).await;
    let listed = w.list(&w.maya, "shop").await;
    assert_eq!(listed.status, 200, "{}", listed.body);
    assert_eq!(listed.body["items"][0]["status"], "cancelled");
    assert_eq!(listed.body["items"][0]["days_done"], 1);
    assert_eq!(w.row(&id).await.0, "cancelled");
    let again = w.request(&w.maya, "shop", "2026-10-26", "2026-10-26").await;
    assert_eq!(again.status, 202, "{}", again.body);
}

#[tokio::test]
async fn a_job_that_spent_its_attempts_fails_the_rebuild() {
    let w = World::new(None).await.unwrap();
    w.property("shop").await;
    let id = queued(&w, "shop", "2026-10-25", "2026-10-27").await;
    let job = w.the_job_of().await;
    // The platform's terminal state for spent attempts.
    sqlx::query(
        "UPDATE jobs.job SET state = 'discarded', attempt = max_attempts, finished_at = now() \
         WHERE id = $1",
    )
    .bind(job.id.as_uuid())
    .execute(w.pool())
    .await
    .unwrap();
    let again = w.request(&w.maya, "shop", "2026-10-26", "2026-10-26").await;
    assert_eq!(again.status, 202, "{}", again.body);
    let (status, _, error, finished) = w.row(&id).await;
    assert_eq!((status.as_str(), finished), ("failed", true));
    assert!(error.is_some_and(|e| !e.is_empty()));
}

// -- end to end -----------------------------------------------------------------------------------

#[derive(Debug, clickhouse::Row, serde::Deserialize)]
struct Session {
    channel: String,
    channel_rules_version: u32,
}

#[tokio::test]
async fn changing_the_rules_and_rebuilding_yesterday_rewrites_its_sessions() {
    let Some(w) = World::new(Some("web_rebuild_e2e")).await else {
        return;
    };
    let (_ch, handle, db) = w.ch.as_ref().unwrap();
    let property = w.property("acme-web").await;

    // Two sessions of yesterday (2026-10-26) and one of 2026-10-24.
    let rows = [
        ("2026-10-26T10:00:00Z", 1_u64, "partner"),
        ("2026-10-26T11:00:00Z", 2, ""),
        ("2026-10-24T10:00:00Z", 3, "partner"),
    ];
    let client = handle.insert_client().with_database(db);
    let mut insert = client
        .insert::<wrapt_analytics_ingest::rows::EventRow>("events")
        .await
        .unwrap();
    for (n, (when, session, medium)) in rows.iter().enumerate() {
        let t = u64::try_from(ms(when)).unwrap();
        let mut e = base_event(u128::try_from(n).unwrap() + 1, property, 1, when, 1);
        e.timestamp = ms(when);
        e.received_at = ms(when);
        e.session_id = format!(
            "{:08x}-{:04x}-7000-8000-{session:012x}",
            t >> 16,
            t & 0xffff
        );
        e.utm_medium = (*medium).to_owned();
        insert.write(&e).await.unwrap();
    }
    insert.end().await.unwrap();

    // The first run uses the built-in set (version 1).
    let p = &w.t.app.platform;
    let deps = wrapt_analytics::AnalyticsDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        clickhouse: Some(handle.clone()),
        archive: None,
        jobs: p.late_jobs.clone(),
    };
    let source = wrapt_web::session_rules_source(p.db.clone());
    wrapt_analytics::run_sessions_with(&deps, source.as_ref(), &w.cx())
        .await
        .unwrap();
    let read = |sql: String| async move {
        handle
            .client()
            .query_raw(&sql)
            .fetch_all::<Session>()
            .await
            .unwrap()
    };
    let sql = |day: &str| {
        format!(
            "SELECT channel, channel_rules_version FROM `{db}`.sessions FINAL
              WHERE is_deleted = 0 AND toDate(start) = '{day}' ORDER BY start"
        )
    };
    let before = read(sql("2026-10-26")).await;
    assert_eq!(before.len(), 2);
    assert!(before.iter().all(|s| s.channel_rules_version == 1));

    // The rules change through the API: utm_medium = partner is "Partners".
    let saved = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/web/properties/{property}/channel-rules/versions",
            "/api/v1/web/properties/acme-web/channel-rules/versions",
            Some(json!({"rules": [{"channel": "Partners", "when": [[
                {"field": "utm_medium", "op": "in", "values": ["partner"]}]]}]})),
        )
        .await;
    assert_eq!(saved.status, 201, "{}", saved.body);
    assert_eq!(saved.body["version"], 2);

    // Request a rebuild of yesterday and run the registered job.
    let id = queued(&w, "acme-web", "2026-10-26", "2026-10-26").await;
    let report = drain_until_idle(&w.t.app.jobs, &p.db, DrainOptions::new())
        .await
        .unwrap();
    assert!(report.completed >= 1, "{report:?}");
    assert_eq!(w.row(&id).await, ("done".to_owned(), 1, None, true));

    let after = read(sql("2026-10-26")).await;
    assert_eq!(after.len(), 2);
    assert!(after.iter().all(|s| s.channel_rules_version == 2));
    assert_eq!(
        after.iter().map(|s| s.channel.as_str()).collect::<Vec<_>>(),
        ["Partners", "Other"]
    );
    // Another day keeps the version it was built with.
    let old = read(sql("2026-10-24")).await;
    assert_eq!(old.len(), 1);
    assert_eq!(old[0].channel_rules_version, 1);

    let listed = w.list(&w.tom, "acme-web").await;
    assert_eq!(listed.body["items"][0]["status"], "done");
}

#[tokio::test]
async fn a_rebuild_completes_on_a_web_pool_of_one_connection() {
    let w = World::new(None).await.unwrap();
    w.property("shop").await;
    let id = queued(&w, "shop", "2026-10-25", "2026-10-26").await;
    // The Web pool has a single connection: the fence hold, the rules read and the progress
    // update must all use it.
    let pool = wrapt_db::Db::pool_options(1, std::time::Duration::from_secs(3))
        .connect_with(w.t.test.connect_options())
        .await
        .unwrap();
    let db = wrapt_db::Db::from_pool(pool, w.t.test.db().statement_timeout());
    let mut stub = Stub::new(&w);
    stub.rules = Some(wrapt_web::session_rules_source(db.clone()));
    let deps = RebuildDeps {
        db,
        settings: w.t.app.platform.settings.clone(),
    };
    let run = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        run_session_rebuild(&deps, &stub, &w.cx(), id.parse().unwrap(), false),
    )
    .await
    .expect("the rebuild stalled");
    run.unwrap();
    assert_eq!(w.row(&id).await, ("done".to_owned(), 2, None, true));
}
