//! A/B Tests as a removable plugin through the composed app (PL7 A/B Tests plan T1): with the
//! plugin `disabled`, in `maintenance` and `purged` its routes answer 404 `plugin_unavailable`,
//! its MCP tools are absent and search has no `AB-` or `FF-` document, the public `/flags/v1/...`
//! routes answer the gate's 404 with CORS and `Cache-Control: no-store`, its jobs and consumers
//! (`ab.tasks`, `ab.meetings`, `ab.metrics`) are held with their cursors and run after the enable,
//! while Analytics, Tasks, Campaigns (an experiment link is refused 503 `ab_unavailable`), the CRM
//! and the shell keep working. A purge deletes the 23 tables of `experiments`, the `AB` and `FF`
//! graph entities, the published payload objects, the ClickHouse exposures, the search documents,
//! the queued jobs and the unpublished `ab` outbox rows, keeps the settings, and is idempotent; a
//! fence (`experiments.purge_fence`) keeps every write path out while it runs.
//!
//! Written before the implementation (T1, fail first); now green. Needs `WRAPT_TEST_DATABASE_URL`. The
//! ClickHouse cases run against a recording fake HTTP endpoint (`FakeCh`), so they need no
//! ClickHouse server; `real_clickhouse` (skipped without `WRAPT_TEST_CLICKHOUSE_*`, like
//! `clickhouse_ab.rs`) checks the same purge against a real one.
//!
//! # Names the tests rely on
//!
//! * the plugin id `ab-tests`, the gate module name `ab` (`wrapt_ab_api::MODULE`);
//! * `experiments.purge_fence (id bool primary key, purging_since timestamptz null, ...)` created
//!   by an expand-only migration; the tests read and set `purging_since` only;
//! * `wrapt_ab::AbPluginPurge` (registered in `Platform.plugin_purges` for `ab-tests`) and
//!   `wrapt_ab::DELETE_ORDER: &[&str]`, every `experiments` table except `purge_fence`,
//!   children first (`#[doc(hidden)]`, as Product's);
//! * a fenced write path answers `AbError::Disabled` (REST: not 201); fenced consumers return
//!   `HandlerError::defer` (cursor unchanged, no attempt burned, nothing parked); the fenced
//!   `ab.publish_payload` and `ab.project_backfill` jobs write nothing;
//! * `wrapt_app::modules::ab::gated_adoption(inner, Arc<OnceLock<PluginGate>>)`: the rollout
//!   gate sees A/B as adopted with no unscoped rows while the plugin is not enabled;
//! * the Campaigns 503 carries the reason `ab_unavailable` (as Tasks' `tasks_unavailable`);
//! * the ClickHouse purge step issues `DROP VIEW IF EXISTS ...exposures_first_mv` and
//!   `TRUNCATE TABLE IF EXISTS ...exposures_first` and runs before any Postgres row is deleted;
//!   `on_enable` issues `CREATE MATERIALIZED VIEW IF NOT EXISTS ...exposures_first_mv` and no
//!   `INSERT` (no backfill replay); a missing ClickHouse configuration fails the purge unless no
//!   `experiments.experiment` row exists.
//!

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::n1_check;
use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use support::integrations::{Api, session};
use support::mcp::{list, pat, tool_names};
use support::{MAYA, TOM, TestApp, send, session_cx, sync_jobs};
use uuid::Uuid;
use wrapt_ab_api::{AbError, FlagType};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_clickhouse::migrate::Databases;
use wrapt_clickhouse::{ClickHouse, ClickHouseConfig};
use wrapt_config::Secret;
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_files::FilesConfig;
use wrapt_files::store::memory::MemoryStore;
use wrapt_jobs::JobDraft;
use wrapt_plugins_api::{PluginState, PluginsError, PluginsService, PurgeBlocker};
use wrapt_privacy_api::{
    EraseMode, Intake, RequestSource, RequestType, SubjectIdentifiers, SubjectKind,
};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};
use wrapt_testkit::{TestDb, manual_clock};

const HOST: &str = "localhost:5173";
const PLUGIN: &str = "ab-tests";
const STATES: [PluginState; 3] = [
    PluginState::Disabled,
    PluginState::Maintenance,
    PluginState::Purged,
];
/// The payload bucket: `<files bucket prefix>-flags`.
const BUCKET: &str = "hns-test-flags";
const FENCE_SET: &str =
    "SELECT count(*) FROM experiments.purge_fence WHERE purging_since IS NOT NULL";

fn admin(t: &TestApp) -> Ctx {
    session_cx(t, MAYA, Role::Admin, 0)
}

/// An admin context on `clock`, for an app that has no `TestApp` of its own.
fn admin_at(clock: &Arc<wrapt_core::time::ManualClock>) -> Ctx {
    use wrapt_core::Actor;
    use wrapt_core::principal::{Principal, PrincipalKind};
    use wrapt_core::time::Clock;
    let at = clock.now();
    let principal = Principal::new(MAYA, Role::Admin, PrincipalKind::Session).with_auth_time(at);
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    Ctx::builder(Actor::User { user_id: MAYA }, principal, dyn_clock)
        .build()
        .unwrap()
}

/// Writes the state directly and lets the gate read it.
async fn force_state(t: &TestApp, id: &str, state: PluginState) {
    sqlx::query("UPDATE plugins.plugin SET state = $2 WHERE id = $1")
        .bind(id)
        .bind(state.as_str())
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app
        .platform
        .plugin_gate
        .refresh(&t.app.platform.plugins)
        .await
        .unwrap();
}

async fn count(t: &TestApp, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

async fn state_of(t: &TestApp, id: &str) -> String {
    sqlx::query_scalar("SELECT state FROM plugins.plugin WHERE id = $1")
        .bind(id)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

// ------------------------------------------------------------------------------ a fake ClickHouse

/// A ClickHouse HTTP endpoint that records every statement and answers 200 with an empty body, so
/// the purge and the enable step can be observed without a server. `fail_on` makes the next
/// statements containing the text answer 500.
struct FakeCh {
    addr: std::net::SocketAddr,
    statements: Mutex<Vec<String>>,
    fail_on: Mutex<Option<String>>,
}

/// The query text of a request: the percent-decoded URL query and the body.
fn decode(raw: &str) -> String {
    let bytes = raw.replace('+', " ").into_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(v) = u8::from_str_radix(&String::from_utf8_lossy(&bytes[i + 1..i + 3]), 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl FakeCh {
    async fn start() -> Arc<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let fake = Arc::new(Self {
            addr,
            statements: Mutex::new(Vec::new()),
            fail_on: Mutex::new(None),
        });
        let state = fake.clone();
        let router =
            axum::Router::new().fallback(move |uri: axum::http::Uri, body: axum::body::Bytes| {
                let state = state.clone();
                async move {
                    let text = format!(
                        "{} {}",
                        decode(uri.query().unwrap_or("")),
                        String::from_utf8_lossy(&body)
                    );
                    state.statements.lock().unwrap().push(text.clone());
                    let fail = state.fail_on.lock().unwrap().clone();
                    match fail {
                        Some(needle) if text.contains(&needle) => (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            b"Code: 999. injected".to_vec(),
                        ),
                        // A count answers one `UInt64` in RowBinary: zero rows found.
                        _ if text.contains("SELECT count()") => (StatusCode::OK, vec![0; 8]),
                        _ => (StatusCode::OK, Vec::new()),
                    }
                }
            });
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        fake
    }

    fn handle(&self) -> ClickHouse {
        let mut config = ClickHouseConfig::new(format!("http://{}", self.addr), Secret::new("x"));
        config.request_timeout_secs = 10;
        ClickHouse::connect(&config)
            .unwrap()
            .with_databases(Databases::identity(&[
                "analytics",
                "dim",
                "experiments",
                "revenue_raw",
                "revenue_dict",
                "revenue_api",
            ]))
    }

    fn fail_on(&self, needle: Option<&str>) {
        *self.fail_on.lock().unwrap() = needle.map(str::to_owned);
    }

    fn statements(&self) -> Vec<String> {
        self.statements.lock().unwrap().clone()
    }

    /// Statements after the first `from` ones that contain `needle`.
    fn seen(&self, from: usize, needle: &str) -> Vec<String> {
        self.statements()
            .into_iter()
            .skip(from)
            .filter(|s| s.contains(needle))
            .collect()
    }
}

// ------------------------------------------------------------------------------ the world

struct World {
    api: Api,
    store: Arc<MemoryStore>,
    ch: Option<Arc<FakeCh>>,
    /// The client key of the SDK client the world made.
    client_key: String,
    /// `AB-1` when the world holds an experiment.
    experiment: Option<String>,
}

/// Builds the composed app on `test` (the database may already hold another app's data).
async fn build_app(
    test: &TestDb,
    store: Arc<dyn wrapt_files::ObjectStore>,
    ch: Option<ClickHouse>,
) -> (wrapt_app::App, Arc<wrapt_core::time::ManualClock>) {
    let mut cfg = support::config(test, &[("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:8081")]);
    cfg.http.rate_limits.expensive = wrapt_http::ratelimit::RateQuota::new(1000, 1, 1000);
    let clock = manual_clock();
    let dyn_clock: Arc<dyn wrapt_core::time::Clock> = clock.clone();
    let app = Box::pin(build_with(
        cfg,
        ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(test).await),
            clock: Some(dyn_clock),
            files: Some((store, FilesConfig::new("hns-test"))),
            clickhouse: ch,
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    (app, clock)
}

/// An app on `test` with the in-memory object store `store` and ClickHouse `ch` (none: the app
/// runs without it). Jobs and the registry are synced and the dev users seeded.
async fn app_on(
    test: TestDb,
    store: Arc<dyn wrapt_files::ObjectStore>,
    ch: Option<ClickHouse>,
) -> Api {
    let (app, clock) = build_app(&test, store, ch).await;
    let t = TestApp { test, app, clock };
    sync_jobs(&t).await;
    let cx = Ctx::system("test", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    support::load_fixture_people(&t).await;
    let (http, _tasks) = support::http_app_with_extensions(&t);
    let spec = support::spec::Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    let maya = session(&t, &http, MAYA).await;
    let tom = session(&t, &http, TOM).await;
    Api {
        t,
        app: http,
        spec,
        maya,
        tom,
    }
}

async fn rest(api: &Api, verb: &str, uri: &str, body: Option<Value>) -> (u16, Value) {
    let (status, _, body) = api.call(Some(&api.maya), verb, uri, body.as_ref()).await;
    (status, body)
}

async fn ok(api: &Api, verb: &str, uri: &str, body: Option<Value>, want: u16) -> Value {
    let (status, body) = rest(api, verb, uri, body).await;
    assert_eq!(status, want, "{verb} {uri}: {body}");
    body
}

/// As Tom, a member.
async fn ok_tom(api: &Api, verb: &str, uri: &str, body: Option<Value>, want: u16) -> Value {
    let (status, _, value) = api.call(Some(&api.tom), verb, uri, body.as_ref()).await;
    assert_eq!(status, want, "{verb} {uri}: {value}");
    value
}

async fn experiment_call(api: &Api, task: &str) -> (u16, Value) {
    let body = json!({
        "title": "Annual plan first",
        "hypothesis": "If the annual plan is shown first then more teams upgrade because it is cheaper per month.",
        "origin_task": task,
        "surface": "web",
        "results_mode": "manual",
        "variants": [
            {"key": "A", "name": "Monthly first", "description": "Today", "weight": 0.5},
            {"key": "B", "name": "Annual first", "description": "Annual on top", "weight": 0.5}
        ],
        "metrics": [{"name": "Checkout start rate", "role": "primary"}]
    });
    let (status, _, value) = api
        .call(Some(&api.tom), "POST", "/api/v1/ab", Some(&body))
        .await;
    (status, value)
}

/// Runs what is due; with `advance` the clock waits out snoozes and retry delays.
async fn drain_jobs(api: &Api, advance: bool) {
    let options = if advance {
        DrainOptions::new().with_clock(api.t.clock.clone())
    } else {
        DrainOptions::new()
    };
    drain_until_idle(&api.t.app.jobs, api.t.test.db(), options)
        .await
        .unwrap();
}

/// Delivers the retained events to every running consumer; nothing may park or block.
async fn drain_events(api: &Api) -> wrapt_testkit::events::DrainReport {
    let report = wrapt_testkit::events::drain(&api.t.app.platform.events, api.t.test.db())
        .await
        .unwrap();
    assert!(
        report.blocked.is_empty() && report.parked.values().all(|n| *n == 0),
        "{report:?}"
    );
    report
}

async fn settle(api: &Api) {
    drain_jobs(api, false).await;
    drain_events(api).await;
    drain_jobs(api, false).await;
    drain_events(api).await;
}

async fn search_refs(api: &Api, q: &str) -> Vec<String> {
    let (status, body) = rest(api, "GET", &format!("/api/v1/search?q={q}"), None).await;
    assert_eq!(status, 200, "{body}");
    body["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["items"].as_array().unwrap())
        .map(|h| h["ref"].as_str().unwrap().to_owned())
        .collect()
}

async fn tools_of(api: &Api) -> Vec<String> {
    let token = pat(&api.t, MAYA).await;
    let res = send(&api.app, list(HOST, Some(&token)), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    tool_names(&support::body_json(res).await)
}

/// The state `refs:resolve` gives for `key` (a ref is never a 500).
async fn ref_state(api: &Api, key: &str) -> String {
    let body = ok(
        api,
        "GET",
        &format!("/api/v1/refs:resolve?refs={key}"),
        None,
        200,
    )
    .await;
    body["items"][0]["state"].as_str().unwrap().to_owned()
}

/// Turns the `campaigns.enabled` gate on for everyone and reloads the settings.
async fn campaigns_on(api: &Api) {
    let value = json!({"all": true, "groups": [], "users": [], "percentage": 0});
    sqlx::query(
        "INSERT INTO settings.value (key, value, version, updated_by, updated_at) \
         VALUES ('campaigns.enabled', $1, 1, $2, now()) \
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, \
            version = settings.value.version + 1",
    )
    .bind(value)
    .bind(json!({"type": "user", "user_id": MAYA}))
    .execute(api.t.test.admin())
    .await
    .unwrap();
    api.t.app.platform.settings.load().await.unwrap();
}

async fn campaign(api: &Api, name: &str) -> String {
    let body = ok_tom(
        api,
        "POST",
        "/api/v1/campaigns",
        Some(json!({"name": name})),
        201,
    )
    .await;
    body["key"].as_str().unwrap().to_owned()
}

/// Deletes a task (the route wants the version it was last read at).
async fn delete_task(api: &Api, key: &str, version: u32) {
    let request = Request::builder()
        .method("DELETE")
        .uri(format!("/api/v1/tasks/{key}"))
        .header(header::COOKIE, &api.maya.cookie)
        .header(header::ORIGIN, support::APP_ORIGIN)
        .header("x-csrf-token", &api.maya.csrf)
        .header(header::IF_MATCH, format!("\"{version}\""))
        .body(Body::empty())
        .unwrap();
    let res = send(&api.app, request, None).await;
    assert_eq!(res.status(), 204);
}

/// Enqueues `kind` as the A/B module does.
async fn enqueue(t: &TestApp, kind: &'static str, args: &Value) {
    let jobs = t.app.platform.late_jobs.get().unwrap();
    let cx = Ctx::system("test", t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_ab::SCHEMA, &cx)
        .await
        .unwrap();
    jobs.enqueue(&mut tx, JobDraft::new(kind, args))
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// A job of `kind` that has not run: still queued, no attempt used, no error recorded.
async fn untouched(t: &TestApp, kind: &str) {
    let rows: Vec<(String, i64, Value)> =
        sqlx::query_as("SELECT state, attempt, errors FROM jobs.job WHERE kind = $1")
            .bind(kind)
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    assert!(!rows.is_empty(), "{kind} is queued");
    for row in rows {
        assert_eq!(row.0, "available", "{kind}");
        assert_eq!((row.1, row.2), (0, json!([])), "{kind}");
    }
}

/// The world: the analytics property `shop`, the flag `new-checkout` with a rule, a browser SDK
/// client, its published payload (the jobs ran) and, with `with_experiment`, a task of type `ab`
/// (`T-1`) and the experiment `AB-1` started from it.
async fn make_world(with_experiment: bool, ch: Option<Arc<FakeCh>>) -> World {
    let store = Arc::new(MemoryStore::new());
    let test = TestDb::new().await.unwrap();
    support::grant_platform_roles(&test).await;
    let api = app_on(test, store.clone(), ch.as_ref().map(|c| c.handle())).await;
    ok(
        &api,
        "POST",
        "/api/v1/analytics/properties",
        Some(json!({
            "slug": "shop", "name": "Fictional shop", "kind": "web",
            "timezone": "Europe/Berlin", "hosts": [{"host": "www.shop.example"}],
        })),
        201,
    )
    .await;
    ok(
        &api,
        "POST",
        "/api/v1/ab/flags",
        Some(json!({
            "key": "new-checkout", "description": "The new checkout",
            "flag_type": "boolean", "default_value": false, "browser_visible": true,
        })),
        201,
    )
    .await;
    let client = ok(
        &api,
        "POST",
        "/api/v1/ab/sdk-clients",
        Some(json!({"property": "shop", "environment": "production", "kind": "browser"})),
        201,
    )
    .await;
    let client_key = client["client_key"].as_str().unwrap().to_owned();
    ok(
        &api,
        "PATCH",
        "/api/v1/ab/flags/new-checkout/rules/production",
        Some(json!({"rules": [{"kind": "force", "value": true}], "reason": "Roll out"})),
        200,
    )
    .await;
    let mut experiment = None;
    if with_experiment {
        ok(
            &api,
            "POST",
            "/api/v1/tasks",
            Some(json!({"title": "Test the pricing page", "type": "ab"})),
            201,
        )
        .await;
        let (status, made) = experiment_call(&api, "T-1").await;
        assert_eq!(status, 201, "{made}");
        experiment = Some(made["key"].as_str().unwrap().to_owned());
    }
    // The publication jobs write the payload objects.
    drain_jobs(&api, false).await;
    World {
        api,
        store,
        ch,
        client_key,
        experiment,
    }
}

/// A world on the recording fake ClickHouse, with an experiment.
async fn fake_world() -> World {
    make_world(true, Some(FakeCh::start().await)).await
}

/// A world without ClickHouse, with an experiment.
async fn world() -> World {
    make_world(true, None).await
}

fn objects(w: &World) -> Vec<String> {
    w.store.keys(BUCKET)
}

// ------------------------------------------------------------------------------ the states

#[tokio::test]
async fn ab_is_unavailable_and_the_other_modules_work_in_every_state_but_enabled() {
    let w = world().await;
    let api = &w.api;
    let key = w.experiment.clone().unwrap();
    campaigns_on(api).await;
    let campaign_key = campaign(api, "Annual push").await;
    settle(api).await;
    ok(api, "GET", &format!("/api/v1/ab/{key}"), None, 200).await;
    assert!(
        tools_of(api).await.iter().any(|n| n.starts_with("ab")),
        "enabled: the A/B tools are listed"
    );
    assert!(
        search_refs(api, "annual").await.contains(&key),
        "enabled: the experiment is found"
    );
    assert_eq!(ref_state(api, &key).await, "active", "enabled");
    // Enabled, the campaign links the experiment.
    ok_tom(
        api,
        "POST",
        &format!("/api/v1/campaigns/{campaign_key}:setExperiment"),
        Some(json!({"ab_key": key})),
        200,
    )
    .await;

    for (i, state) in STATES.into_iter().enumerate() {
        force_state(&api.t, PLUGIN, state).await;
        let at = format!("{state:?}");
        // The analytics routes are rate limited per principal (5 a second, wall clock).
        tokio::time::sleep(Duration::from_millis(1200)).await;

        // A/B: routes, tools, search, refs.
        for route in [
            "/api/v1/ab".to_owned(),
            "/api/v1/ab/flags".to_owned(),
            "/api/v1/ab/sdk-clients".to_owned(),
            format!("/api/v1/ab/{key}"),
        ] {
            let (status, body) = rest(api, "GET", &route, None).await;
            assert_eq!(status, 404, "{at} {route}: {body}");
            assert_eq!(body["module_code"], "plugin_unavailable", "{at}: {body}");
        }
        let names = tools_of(api).await;
        assert!(
            names.iter().all(|n| !n.starts_with("ab")),
            "{at}: {names:?}"
        );
        for q in ["annual", "checkout"] {
            assert!(
                search_refs(api, q)
                    .await
                    .iter()
                    .all(|r| !r.starts_with("AB-") && !r.starts_with("FF-")),
                "{at} {q}"
            );
        }
        assert_eq!(ref_state(api, &key).await, "unavailable", "{at}");
        assert_eq!(ref_state(api, "FF-1").await, "unavailable", "{at}");

        // Analytics: its own routes and the experiment evaluation it reads from its own table.
        ok(api, "GET", "/api/v1/analytics/properties/shop", None, 200).await;
        let (status, body) = rest(
            api,
            "POST",
            &format!("/api/v1/analytics/experiments/{key}:evaluate"),
            Some(json!({})),
        )
        .await;
        assert_ne!(status, 404, "{at}: {body}");
        assert_ne!(body["module_code"], "plugin_unavailable", "{at}: {body}");

        // Tasks: the task of type `ab` is still there.
        let task = ok(api, "GET", "/api/v1/tasks/T-1", None, 200).await;
        assert_eq!(task["key"], "T-1", "{at}");

        // Campaigns: the experiment link is refused with a typed reason and nothing changes, the
        // rest of the campaign works, and `ab` and `lift` are absent from the experiment.
        let read = ok_tom(
            api,
            "GET",
            &format!("/api/v1/campaigns/{campaign_key}/experiment"),
            None,
            200,
        )
        .await;
        assert!(
            read["ab"].is_null() && read["lift"].is_null(),
            "{at}: {read}"
        );
        let (status, _, body) = api
            .call(
                Some(&api.tom),
                "POST",
                &format!("/api/v1/campaigns/{campaign_key}:setExperiment"),
                Some(&json!({"ab_key": key})),
            )
            .await;
        assert_eq!(status, 503, "{at}: {body}");
        assert!(
            body.to_string().contains("ab_unavailable"),
            "{at}: the typed reason: {body}"
        );
        ok_tom(
            api,
            "GET",
            &format!("/api/v1/campaigns/{campaign_key}"),
            None,
            200,
        )
        .await;
        ok_tom(
            api,
            "POST",
            &format!("/api/v1/campaigns/{campaign_key}:setExperiment"),
            Some(
                json!({"holdout": {"audience": "Accounts in the EMEA mid-market list",
                "size_pct": 10, "duration_days": 30, "note": format!("Holdout {i}")}}),
            ),
            200,
        )
        .await;

        // The CRM, the shell, Projects, Threads, Loops and Meetings.
        ok(
            api,
            "POST",
            "/api/v1/companies",
            Some(json!({"name": format!("Acme {i} Example")})),
            201,
        )
        .await;
        for route in [
            "/api/v1/inbox/counts",
            "/api/v1/bootstrap",
            "/api/v1/review/proposals",
            "/api/v1/projects",
            "/api/v1/threads",
            "/api/v1/loops",
            "/api/v1/meetings",
            "/api/v1/campaigns",
        ] {
            ok(api, "GET", route, None, 200).await;
        }
        let inbox = ok(api, "GET", "/api/v1/inbox/items", None, 200).await;
        assert!(
            inbox["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| !item["type_id"].as_str().unwrap_or("").starts_with("ab.")),
            "{at}: no A/B inbox item: {inbox}"
        );
    }
}

/// An anonymous request to a public route.
async fn public(api: &Api, uri: &str) -> (u16, axum::http::HeaderMap, String) {
    let request = Request::builder()
        .method("GET")
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    let response = send(&api.app, request, None).await;
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    (status, headers, support::body_text(response).await)
}

#[tokio::test]
async fn the_public_flag_routes_answer_the_gate_404_with_cors_and_no_store_while_ab_is_off() {
    let w = world().await;
    let api = &w.api;
    let latest = format!("/flags/v1/{}.json", w.client_key);
    let (status, headers, body) = public(api, &latest).await;
    assert_eq!(status, 200, "enabled: {body}");
    assert_eq!(
        headers.get("access-control-allow-origin").unwrap(),
        "*",
        "enabled"
    );
    let published = objects(&w);
    assert!(!published.is_empty(), "the publication job wrote objects");

    for state in STATES {
        force_state(&api.t, PLUGIN, state).await;
        let (status, headers, body) = public(api, &latest).await;
        assert_eq!(status, 404, "{state:?}: {body}");
        assert!(body.contains("plugin_unavailable"), "{state:?}: {body}");
        // An SDK in a browser sees a plain non-OK response, never an opaque CORS failure.
        assert_eq!(
            headers
                .get("access-control-allow-origin")
                .map(|v| v.to_str().unwrap()),
            Some("*"),
            "{state:?}: CORS"
        );
        let cache = headers
            .get(header::CACHE_CONTROL)
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default();
        assert!(
            cache.contains("no-store"),
            "{state:?}: cache-control {cache:?}"
        );
        let (status, _, _) = public(api, &format!("/flags/v1/{}/1.json", w.client_key)).await;
        assert_eq!(status, 404, "{state:?}: the versioned URL");
        // The objects already published are not touched while A/B is off.
        if state != PluginState::Purged {
            assert_eq!(objects(&w), published, "{state:?}");
        }
    }
}

#[tokio::test]
async fn ab_jobs_and_consumers_are_held_with_their_cursors_and_run_after_the_enable() {
    let w = world().await;
    let api = &w.api;
    let t = &api.t;
    settle(api).await;
    // Both are queued while A/B is enabled; the origin task of the experiment is deleted, so
    // `ab.tasks` has an event to deliver.
    enqueue(t, "ab.archive_due", &json!({})).await;
    delete_task(api, "T-1", 1).await;
    let gate = &t.app.platform.plugin_gate;
    for consumer in ["ab.tasks", "ab.meetings", "ab.metrics"] {
        assert!(gate.consumer_runs(consumer), "enabled: {consumer}");
    }

    for state in STATES {
        force_state(t, PLUGIN, state).await;
        for consumer in ["ab.tasks", "ab.meetings", "ab.metrics"] {
            assert!(
                !gate.consumer_runs(consumer),
                "{state:?}: {consumer} is held"
            );
        }
        for job in ["ab.archive_due", "ab.refresh", "ab.publish_payload"] {
            assert!(!gate.job_runs(job), "{state:?}: {job} is held");
        }
        drain_jobs(api, false).await;
        untouched(t, "ab.archive_due").await;
        let report = drain_events(api).await;
        for consumer in ["ab.tasks", "ab.meetings", "ab.metrics"] {
            assert_eq!(
                report.handled[consumer], 0,
                "{state:?}: held {consumer}: {report:?}"
            );
        }
    }
    assert_eq!(
        count(t, "SELECT count(*) FROM experiments.processed_event").await,
        0,
        "nothing was processed while A/B was off"
    );

    force_state(t, PLUGIN, PluginState::Enabled).await;
    let report = drain_events(api).await;
    assert!(
        report.handled["ab.tasks"] >= 1,
        "after the enable: {report:?}"
    );
    drain_jobs(api, true).await;
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM jobs.job WHERE kind = 'ab.archive_due' AND state = 'completed'"
        )
        .await,
        1,
        "the held job ran after the enable"
    );
}

struct StubAdoption;

#[async_trait::async_trait]
impl wrapt_projects_api::ModuleAdoption for StubAdoption {
    fn module(&self) -> &str {
        "ab"
    }

    async fn project_adopted(&self) -> Result<bool, String> {
        Ok(false)
    }

    async fn count_unscoped(&self) -> Result<i64, String> {
        Ok(5)
    }
}

#[tokio::test]
async fn the_rollout_gate_sees_ab_as_complete_while_it_is_not_enabled() {
    let w = world().await;
    let t = &w.api.t;
    let cell = Arc::new(std::sync::OnceLock::new());
    let adoption = wrapt_app::modules::ab::gated_adoption(Arc::new(StubAdoption), cell.clone());
    assert!(cell.set(t.app.platform.plugin_gate.clone()).is_ok());
    assert!(!adoption.project_adopted().await.unwrap());
    assert_eq!(adoption.count_unscoped().await.unwrap(), 5);
    for state in STATES {
        force_state(t, PLUGIN, state).await;
        assert!(adoption.project_adopted().await.unwrap(), "{state:?}");
        assert_eq!(adoption.count_unscoped().await.unwrap(), 0, "{state:?}");
    }
}

#[tokio::test]
async fn the_delete_order_names_every_table_of_the_experiments_schema() {
    let w = world().await;
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'experiments' AND table_type = 'BASE TABLE' \
           AND table_name NOT LIKE '\\_sqlx%' AND table_name <> 'purge_fence'",
    )
    .fetch_all(w.api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(tables.len(), 24, "{tables:?}");
    let mut listed: Vec<&str> = wrapt_ab::DELETE_ORDER.to_vec();
    listed.sort_unstable();
    let mut actual: Vec<&str> = tables.iter().map(String::as_str).collect();
    actual.sort_unstable();
    assert_eq!(listed, actual, "a new table must be added to DELETE_ORDER");
}

// ------------------------------------------------------------------------------ the purge

async fn purge(t: &TestApp) -> Result<wrapt_plugins_api::PluginView, PluginsError> {
    t.app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
}

/// Purges from `maintenance`; the purge must succeed.
async fn purge_ok(t: &TestApp) {
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let view = purge(t)
        .await
        .unwrap_or_else(|e| panic!("the purge failed (today plugin_purge_unsupported): {e:?}"));
    assert_eq!(view.state, PluginState::Purged);
}

/// Purges from `maintenance`, retrying while it answers `PurgeFailed` (a job that was running has
/// ended by the next try).
async fn purge_retrying(t: &TestApp) -> PluginState {
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    for _ in 0..6 {
        match purge(t).await {
            Ok(view) => return view.state,
            Err(PluginsError::PurgeFailed) => tokio::time::sleep(Duration::from_millis(300)).await,
            Err(other) => panic!("the purge failed: {other:?}"),
        }
    }
    panic!("the purge never finished");
}

async fn ab_tables(t: &TestApp) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'experiments' AND table_type = 'BASE TABLE' \
           AND table_name NOT LIKE '\\_sqlx%' AND table_name <> 'purge_fence' ORDER BY 1",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap()
}

async fn row_total(t: &TestApp) -> i64 {
    let mut total = 0;
    for table in ab_tables(t).await {
        total += count(t, &format!("SELECT count(*) FROM experiments.\"{table}\"")).await;
    }
    total
}

const AB_ENTITIES: &str =
    "SELECT count(*) FROM graph.entity WHERE module = 'ab' AND state <> 'purged'";
const AB_OUTBOX: &str =
    "SELECT count(*) FROM events.outbox WHERE module = 'ab' AND feed_seq IS NULL";
const AB_SEARCH: &str = "SELECT count(*) FROM search.document WHERE module = 'ab'";
const AB_QUEUED: &str = "SELECT count(*) FROM jobs.job WHERE kind LIKE 'ab.%' \
                         AND state IN ('available', 'retryable')";

#[tokio::test]
async fn a_purge_empties_every_table_the_graph_the_bucket_the_jobs_the_outbox_and_clickhouse() {
    let w = fake_world().await;
    let t = &w.api.t;
    let ch = w.ch.as_ref().unwrap();
    w.store.put_object(
        BUCKET,
        "flags/v1/sdk-example0123456789.json",
        b"{}".to_vec(),
    );
    w.store.put_object(
        BUCKET,
        "flags/v1/sdk-example0123456789/1.json",
        b"{}".to_vec(),
    );
    enqueue(t, "ab.refresh", &json!({})).await;
    enqueue(t, "ab.project_backfill", &json!({})).await;
    assert!(row_total(t).await > 0);
    for table in ["experiment", "variant", "flag", "sdk_client", "payload"] {
        assert!(
            count(t, &format!("SELECT count(*) FROM experiments.{table}")).await > 0,
            "experiments.{table} starts with a row"
        );
    }
    assert!(count(t, AB_ENTITIES).await >= 2, "AB and FF entities");
    assert!(count(t, AB_OUTBOX).await > 0, "unpublished ab events");
    assert!(!objects(&w).is_empty());
    let settings = count(t, "SELECT count(*) FROM settings.value").await;
    let tasks = count(t, "SELECT count(*) FROM tasks.task").await;
    let properties = count(t, "SELECT count(*) FROM analytics.property").await;

    purge_ok(t).await;
    for table in ab_tables(t).await {
        assert_eq!(
            count(t, &format!("SELECT count(*) FROM experiments.\"{table}\"")).await,
            0,
            "experiments.{table}"
        );
    }
    assert_eq!(count(t, AB_ENTITIES).await, 0, "only tombstones are left");
    assert!(
        count(
            t,
            "SELECT count(*) FROM graph.entity WHERE module = 'ab' AND state = 'purged'"
        )
        .await
            >= 2,
        "the entities keep their tombstones"
    );
    assert_eq!(count(t, AB_QUEUED).await, 0);
    assert_eq!(
        count(t, "SELECT count(*) FROM events.outbox WHERE module = 'ab'").await,
        0,
        "the ab outbox rows are dropped"
    );
    assert_eq!(count(t, AB_SEARCH).await, 0);
    assert!(objects(&w).is_empty(), "{:?}", objects(&w));
    // The exposure view is dropped and the table truncated.
    assert!(
        !ch.seen(0, "exposures_first_mv").is_empty(),
        "{:?}",
        ch.statements()
    );
    assert!(
        ch.seen(0, "TRUNCATE")
            .iter()
            .any(|s| s.contains("exposures_first")),
        "{:?}",
        ch.statements()
    );
    // Settings and the other modules' data stay.
    assert_eq!(
        count(t, "SELECT count(*) FROM settings.value").await,
        settings
    );
    assert_eq!(count(t, "SELECT count(*) FROM tasks.task").await, tasks);
    assert_eq!(
        count(t, "SELECT count(*) FROM analytics.property").await,
        properties
    );
    ok(
        &w.api,
        "GET",
        "/api/v1/analytics/properties/shop",
        None,
        200,
    )
    .await;
    ok(&w.api, "GET", "/api/v1/tasks/T-1", None, 200).await;
    n1_check::assert_the_previous_release_starts(&t.test, "experiments").await;
}

#[tokio::test]
async fn a_purge_removes_the_search_documents_of_the_ab_provider() {
    let w = fake_world().await;
    let t = &w.api.t;
    settle(&w.api).await;
    assert!(
        count(t, AB_SEARCH).await > 0,
        "the experiment and the flag are indexed"
    );
    purge_ok(t).await;
    assert_eq!(count(t, AB_SEARCH).await, 0);
    assert!(
        search_refs(&w.api, "annual")
            .await
            .iter()
            .all(|r| !r.starts_with("AB-") && !r.starts_with("FF-"))
    );
}

#[tokio::test]
async fn a_repeated_purge_is_idempotent_and_on_a_purged_plugin_is_refused() {
    let w = fake_world().await;
    let t = &w.api.t;
    purge_ok(t).await;
    // Again, from maintenance: the same handler finds nothing to do.
    purge_ok(t).await;
    assert_eq!(purge(t).await.unwrap_err(), PluginsError::NotInMaintenance);
    let (status, body) = rest(
        &w.api,
        "POST",
        "/api/v1/plugins/ab-tests:purge",
        Some(json!({"confirm": "ab-tests"})),
    )
    .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["module_code"], "plugin_not_in_maintenance", "{body}");
}

#[tokio::test]
async fn a_purge_that_fails_in_the_object_store_stays_in_maintenance_and_the_retry_finishes() {
    let w = fake_world().await;
    let t = &w.api.t;
    w.store.put_object(
        BUCKET,
        "flags/v1/sdk-example0123456789.json",
        b"{}".to_vec(),
    );
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    w.store.fail_deletes(true);
    assert_eq!(
        purge(t).await.unwrap_err(),
        PluginsError::PurgeFailed,
        "(today: plugin_purge_unsupported)"
    );
    assert_eq!(state_of(t, PLUGIN).await, "maintenance");
    assert!(!objects(&w).is_empty(), "nothing was claimed deleted");

    w.store.fail_deletes(false);
    assert_eq!(purge(t).await.unwrap().state, PluginState::Purged);
    assert!(objects(&w).is_empty());
    assert_eq!(row_total(t).await, 0);
}

#[tokio::test]
async fn a_clickhouse_failure_runs_first_deletes_no_postgres_row_and_the_retry_finishes() {
    let w = fake_world().await;
    let t = &w.api.t;
    let ch = w.ch.as_ref().unwrap();
    w.store.put_object(
        BUCKET,
        "flags/v1/sdk-example0123456789.json",
        b"{}".to_vec(),
    );
    let rows = row_total(t).await;
    let entities = count(t, AB_ENTITIES).await;
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    // Every statement of the exposure step fails.
    ch.fail_on(Some("exposures_first"));
    assert_eq!(
        purge(t).await.unwrap_err(),
        PluginsError::PurgeFailed,
        "(today: plugin_purge_unsupported)"
    );
    assert_eq!(state_of(t, PLUGIN).await, "maintenance");
    assert_eq!(row_total(t).await, rows, "no Postgres row was deleted");
    assert_eq!(
        count(t, AB_ENTITIES).await,
        entities,
        "no entity was purged"
    );
    assert!(!objects(&w).is_empty(), "no object was deleted");

    ch.fail_on(None);
    assert_eq!(purge(t).await.unwrap().state, PluginState::Purged);
    assert_eq!(row_total(t).await, 0);
}

#[tokio::test]
async fn without_a_clickhouse_configuration_a_purge_of_a_provisioned_store_stays_in_maintenance() {
    let w = world().await;
    let t = &w.api.t;
    assert_eq!(
        count(t, "SELECT count(*) FROM experiments.experiment").await,
        1
    );
    w.store.put_object(
        BUCKET,
        "flags/v1/sdk-example0123456789.json",
        b"{}".to_vec(),
    );
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let rows = row_total(t).await;
    // The test world has no ClickHouse: a missing configuration is not a deletion.
    assert_eq!(
        purge(t).await.unwrap_err(),
        PluginsError::PurgeFailed,
        "(today: plugin_purge_unsupported)"
    );
    assert_eq!(state_of(t, PLUGIN).await, "maintenance");
    assert_eq!(row_total(t).await, rows, "no later step ran");
    assert!(!objects(&w).is_empty());

    // The same database, restarted with ClickHouse configured: the retry succeeds.
    let fake = FakeCh::start().await;
    let (app, clock) = build_app(&t.test, w.store.clone(), Some(fake.handle())).await;
    let cx = admin_at(&clock);
    app.platform
        .plugin_gate
        .refresh(&app.platform.plugins)
        .await
        .unwrap();
    let view = app
        .platform
        .plugins
        .purge(&cx, PLUGIN, PLUGIN)
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
    assert_eq!(row_total(t).await, 0);
    assert!(objects(&w).is_empty());
}

#[tokio::test]
async fn without_clickhouse_a_purge_is_refused_even_with_zero_experiment_rows() {
    // Flags and SDK clients only: no experiment row exists, yet exposures may (the view
    // aggregates Analytics events on its own), so the purge needs ClickHouse.
    let w = make_world(false, None).await;
    let t = &w.api.t;
    assert_eq!(
        count(t, "SELECT count(*) FROM experiments.experiment").await,
        0
    );
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let rows = row_total(t).await;
    assert_eq!(purge(t).await.unwrap_err(), PluginsError::PurgeFailed);
    assert_eq!(state_of(t, PLUGIN).await, "maintenance");
    assert_eq!(row_total(t).await, rows, "no later step ran");

    // Restarted with ClickHouse configured: the exposure step runs and the retry succeeds.
    let fake = FakeCh::start().await;
    let (app, clock) = build_app(&t.test, w.store.clone(), Some(fake.handle())).await;
    app.platform
        .plugin_gate
        .refresh(&app.platform.plugins)
        .await
        .unwrap();
    let view = app
        .platform
        .plugins
        .purge(&admin_at(&clock), PLUGIN, PLUGIN)
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
    assert!(
        fake.statements().iter().any(|s| s.contains("TRUNCATE")),
        "the exposures were truncated: {:?}",
        fake.statements()
    );
    assert_eq!(row_total(t).await, 0);
}

#[tokio::test]
async fn an_unavailable_object_store_refuses_the_purge_until_the_store_is_back() {
    let w = fake_world().await;
    let t = &w.api.t;
    assert!(!objects(&w).is_empty(), "payloads were published");
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let rows = row_total(t).await;
    assert!(rows > 0);

    // The same database, restarted with the object store not configured.
    let fake = FakeCh::start().await;
    let (app, clock) = build_app(
        &t.test,
        Arc::new(wrapt_files::UnavailableStore),
        Some(fake.handle()),
    )
    .await;
    app.platform
        .plugin_gate
        .refresh(&app.platform.plugins)
        .await
        .unwrap();
    assert_eq!(
        app.platform
            .plugins
            .purge(&admin_at(&clock), PLUGIN, PLUGIN)
            .await
            .unwrap_err(),
        PluginsError::PurgeFailed
    );
    assert_eq!(state_of(t, PLUGIN).await, "maintenance");
    assert_eq!(row_total(t).await, rows, "the Postgres rows are intact");
    assert!(!objects(&w).is_empty(), "the payloads remain");

    // The store is back: the retry succeeds.
    let (app, clock) = build_app(&t.test, w.store.clone(), Some(fake.handle())).await;
    app.platform
        .plugin_gate
        .refresh(&app.platform.plugins)
        .await
        .unwrap();
    let view = app
        .platform
        .plugins
        .purge(&admin_at(&clock), PLUGIN, PLUGIN)
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
    assert!(objects(&w).is_empty());
    assert_eq!(row_total(t).await, 0);
}

#[tokio::test]
async fn a_failure_after_the_view_drop_then_enable_restores_the_view_without_a_backfill() {
    let w = fake_world().await;
    let t = &w.api.t;
    let ch = w.ch.as_ref().unwrap();
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    // The view is dropped, then the truncate fails: the purge stops half way.
    ch.fail_on(Some("TRUNCATE"));
    assert_eq!(
        purge(t).await.unwrap_err(),
        PluginsError::PurgeFailed,
        "(today: plugin_purge_unsupported)"
    );
    assert!(
        ch.statements()
            .iter()
            .any(|s| s.contains("DROP") && s.contains("exposures_first_mv")),
        "{:?}",
        ch.statements()
    );
    assert_eq!(count(t, FENCE_SET).await, 1, "the fence stays set");
    ch.fail_on(None);

    let seen = ch.statements().len();
    t.app
        .platform
        .plugins
        .enable(&admin(t), PLUGIN)
        .await
        .unwrap();
    let gate = &t.app.platform.plugin_gate;
    let mut waited = 0;
    while !gate.module_enabled("ab") && waited < 100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        waited += 1;
    }
    assert!(gate.module_enabled("ab"), "the gate opened");
    assert_eq!(count(t, FENCE_SET).await, 0, "enable clears the fence");
    let restored = ch.seen(seen, "CREATE MATERIALIZED VIEW IF NOT EXISTS");
    assert!(
        restored.iter().any(|s| s.contains("exposures_first_mv")),
        "the view is restored before writes resume: {:?}",
        ch.statements()
    );
    assert!(
        ch.seen(seen, "INSERT").is_empty(),
        "no backfill replay: {:?}",
        ch.statements()
    );
    ok(&w.api, "GET", "/api/v1/ab", None, 200).await;
}

#[tokio::test]
async fn a_failed_purge_then_enable_clears_the_fence() {
    let w = fake_world().await;
    let t = &w.api.t;
    w.store.put_object(
        BUCKET,
        "flags/v1/sdk-example0123456789.json",
        b"{}".to_vec(),
    );
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    w.store.fail_deletes(true);
    purge(t).await.unwrap_err();
    assert_eq!(count(t, FENCE_SET).await, 1);
    w.store.fail_deletes(false);
    t.app
        .platform
        .plugins
        .enable(&admin(t), PLUGIN)
        .await
        .unwrap();
    let gate = &t.app.platform.plugin_gate;
    let mut waited = 0;
    while !gate.module_enabled("ab") && waited < 100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        waited += 1;
    }
    assert!(gate.module_enabled("ab"), "the gate opened");
    assert_eq!(count(t, FENCE_SET).await, 0, "enable clears the fence");
    ok(&w.api, "GET", "/api/v1/ab", None, 200).await;
}

#[tokio::test]
async fn a_paused_enable_does_not_reopen_the_gate_or_clear_the_fence_after_a_remove_and_a_purge() {
    use tokio::sync::Notify;
    let w = fake_world().await;
    let t = &w.api.t;
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let gate = &t.app.platform.plugin_gate;
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    {
        let (entered, release) = (entered.clone(), release.clone());
        gate.wrap_enable(PLUGIN, move |inner| {
            Arc::new(move |started| {
                let (inner, entered, release) = (inner.clone(), entered.clone(), release.clone());
                Box::pin(async move {
                    entered.notify_one();
                    release.notified().await;
                    inner(started).await
                })
            })
        });
    }
    let plugins = &t.app.platform.plugins;
    plugins.enable(&admin(t), PLUGIN).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), entered.notified())
        .await
        .expect("the enable step started");
    plugins.disable(&admin(t), PLUGIN).await.unwrap();
    plugins.remove(&admin(t), PLUGIN).await.unwrap();
    let view = plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
        .expect("the real purge handler (today plugin_purge_unsupported)");
    assert_eq!(view.state, PluginState::Purged);
    assert!(!gate.module_enabled("ab"));

    release.notify_one();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!gate.module_enabled("ab"), "the gate stays closed");
    assert_eq!(state_of(t, PLUGIN).await, "purged");
    assert_eq!(
        count(t, FENCE_SET).await,
        1,
        "the stale enable did not clear the purge fence"
    );
}

async fn wait_gate_open(t: &TestApp) {
    let gate = &t.app.platform.plugin_gate;
    let mut waited = 0;
    while !gate.module_enabled("ab") && waited < 100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        waited += 1;
    }
    assert!(gate.module_enabled("ab"), "the gate opened");
}

#[tokio::test]
async fn a_stale_enable_restores_no_view_and_a_new_exposure_stays_unaggregated() {
    use tokio::sync::Notify;
    let w = fake_world().await;
    let t = &w.api.t;
    let ch = w.ch.as_ref().unwrap();
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let gate = &t.app.platform.plugin_gate;
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    {
        let (entered, release) = (entered.clone(), release.clone());
        gate.wrap_enable(PLUGIN, move |inner| {
            Arc::new(move |started| {
                let (inner, entered, release) = (inner.clone(), entered.clone(), release.clone());
                Box::pin(async move {
                    entered.notify_one();
                    release.notified().await;
                    inner(started).await
                })
            })
        });
    }
    let plugins = &t.app.platform.plugins;
    plugins.enable(&admin(t), PLUGIN).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), entered.notified())
        .await
        .expect("the enable step started");
    plugins.disable(&admin(t), PLUGIN).await.unwrap();
    plugins.remove(&admin(t), PLUGIN).await.unwrap();
    plugins.purge(&admin(t), PLUGIN, PLUGIN).await.unwrap();
    let seen = ch.statements().len();

    release.notify_one();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        ch.seen(seen, "CREATE MATERIALIZED VIEW").is_empty(),
        "the stale enable recreated the exposure view after the purge: {:?}",
        ch.statements()
    );
    assert_eq!(count(t, FENCE_SET).await, 1, "the purge fence stays set");
}

#[tokio::test]
async fn a_failed_view_restoration_keeps_the_fence_and_the_writes_refused_until_a_later_enable() {
    let w = fake_world().await;
    let t = &w.api.t;
    let ch = w.ch.as_ref().unwrap();
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    ch.fail_on(Some("TRUNCATE"));
    purge(t).await.unwrap_err();
    assert_eq!(count(t, FENCE_SET).await, 1);

    // The view cannot be restored: the step fails; the gate opens anyway, the fence stays.
    ch.fail_on(Some("CREATE MATERIALIZED VIEW"));
    let plugins = &t.app.platform.plugins;
    plugins.enable(&admin(t), PLUGIN).await.unwrap();
    wait_gate_open(t).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        count(t, FENCE_SET).await,
        1,
        "the fence stays set while the view is missing"
    );
    let flags = count(t, "SELECT count(*) FROM experiments.flag").await;
    let (status, body) = rest(
        &w.api,
        "POST",
        "/api/v1/ab/flags",
        Some(
            json!({"key": "late-flag", "description": "x", "flag_type": "boolean",
                    "default_value": false}),
        ),
    )
    .await;
    assert_ne!(status, 201, "{body}");
    assert_eq!(
        count(t, "SELECT count(*) FROM experiments.flag").await,
        flags
    );

    // Recovery: a later enable restores the view, clears the fence and writes resume.
    ch.fail_on(None);
    plugins.disable(&admin(t), PLUGIN).await.unwrap();
    plugins.enable(&admin(t), PLUGIN).await.unwrap();
    let mut waited = 0;
    while count(t, FENCE_SET).await != 0 && waited < 100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        waited += 1;
    }
    assert_eq!(count(t, FENCE_SET).await, 0, "the later enable clears it");
    wait_gate_open(t).await;
    ok(
        &w.api,
        "POST",
        "/api/v1/ab/flags",
        Some(
            json!({"key": "late-flag", "description": "x", "flag_type": "boolean",
                    "default_value": false}),
        ),
        201,
    )
    .await;
}

/// Sets or clears the purge fence directly (the plugin stays enabled: the fence alone must keep
/// the writes out, across processes and whatever the gate says).
async fn set_fence(t: &TestApp, on: bool) {
    sqlx::query(if on {
        "UPDATE experiments.purge_fence SET purging_since = now()"
    } else {
        "UPDATE experiments.purge_fence SET purging_since = NULL"
    })
    .execute(t.test.admin())
    .await
    .expect("the fence table exists (PL7 A/B T3)");
}

#[tokio::test]
async fn a_running_job_fails_the_purge_the_fence_stays_set_and_the_retry_succeeds_with_no_late_write()
 {
    let w = fake_world().await;
    let t = &w.api.t;
    enqueue(t, "ab.refresh", &json!({})).await;
    sqlx::query("UPDATE jobs.job SET state = 'running', attempt = 1 WHERE kind = 'ab.refresh'")
        .execute(t.test.admin())
        .await
        .unwrap();
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let err = purge(t).await.unwrap_err();
    assert!(
        matches!(err, PluginsError::PurgeFailed),
        "a running job fails the purge: {err:?}"
    );
    assert_eq!(state_of(t, PLUGIN).await, "maintenance");
    assert_eq!(count(t, FENCE_SET).await, 1, "the fence stays set");
    // The fence keeps the writes out meanwhile.
    let flags = count(t, "SELECT count(*) FROM experiments.flag").await;
    let (status, _) = rest(
        &w.api,
        "POST",
        "/api/v1/ab/flags",
        Some(json!({"key": "late-flag", "flag_type": "boolean", "default_value": false})),
    )
    .await;
    assert_ne!(status, 201);
    assert_eq!(
        count(t, "SELECT count(*) FROM experiments.flag").await,
        flags
    );

    // The job ends; the admin retries and the purge goes through.
    sqlx::query("UPDATE jobs.job SET state = 'completed' WHERE kind = 'ab.refresh'")
        .execute(t.test.admin())
        .await
        .unwrap();
    assert_eq!(purge(t).await.unwrap().state, PluginState::Purged);
    assert_eq!(row_total(t).await, 0, "no late write");
}

// ------------------------------------------------------------------------------ the fence

const FLAGS: &str = "SELECT count(*) FROM experiments.flag";
const EXPERIMENTS: &str = "SELECT count(*) FROM experiments.experiment";

fn new_flag(key: &str) -> wrapt_ab_api::CreateFlag {
    wrapt_ab_api::CreateFlag {
        key: key.to_owned(),
        description: String::new(),
        flag_type: FlagType::Boolean,
        default_value: json!(false),
        browser_visible: false,
        owner_id: None,
    }
}

#[tokio::test]
async fn a_fenced_write_is_refused_and_changes_nothing_and_reads_still_work() {
    let w = world().await;
    let api = &w.api;
    let t = &api.t;
    let deps = wrapt_app::modules::ab::deps(&t.app.platform);
    let flags = wrapt_ab::flags_service(deps.clone());
    let cx = admin(t);
    // The control: with the fence open the write goes through.
    flags.create_flag(&cx, new_flag("control")).await.unwrap();
    let (n_flags, n_experiments) = (count(t, FLAGS).await, count(t, EXPERIMENTS).await);
    let outbox = count(t, "SELECT count(*) FROM events.outbox WHERE module = 'ab'").await;

    set_fence(t, true).await;
    let late = flags.create_flag(&cx, new_flag("late")).await;
    assert!(matches!(late, Err(AbError::Disabled)), "{late:?}");
    // The REST write paths answer as for a module that is off.
    let (status, _) = rest(
        api,
        "POST",
        "/api/v1/ab/flags",
        Some(json!({"key": "via-route", "flag_type": "boolean", "default_value": false})),
    )
    .await;
    assert_ne!(status, 201);
    let (status, body) = experiment_call(api, "T-1").await;
    assert_ne!(status, 201, "{body}");
    let (status, _) = rest(
        api,
        "PATCH",
        "/api/v1/ab/flags/new-checkout/rules/production",
        Some(json!({"rules": [{"kind": "force", "value": false}], "reason": "Late"})),
    )
    .await;
    assert_ne!(status, 200);
    assert_eq!(count(t, FLAGS).await, n_flags);
    assert_eq!(count(t, EXPERIMENTS).await, n_experiments);
    assert_eq!(
        count(t, "SELECT count(*) FROM events.outbox WHERE module = 'ab'").await,
        outbox,
        "nothing was emitted"
    );
    ok(api, "GET", "/api/v1/ab/flags", None, 200).await;
    set_fence(t, false).await;
    flags.create_flag(&cx, new_flag("after")).await.unwrap();
}

#[tokio::test]
async fn a_fenced_project_backfill_writes_nothing() {
    let w = world().await;
    let t = &w.api.t;
    let deps = wrapt_app::modules::ab::deps(&t.app.platform);
    let system = Ctx::system("test", t.clock.clone());
    wrapt_ab::run_project_backfill(&deps, &system)
        .await
        .expect("the control backfill runs");
    set_fence(t, true).await;
    let late = wrapt_ab::run_project_backfill(&deps, &system).await;
    assert!(matches!(late, Err(AbError::Disabled)), "{late:?}");
}

#[tokio::test]
async fn a_fenced_payload_publication_writes_no_object_and_runs_after_the_fence_clears() {
    let w = world().await;
    let t = &w.api.t;
    // A payload that is not yet published: the job has a version to write.
    let version: i64 = sqlx::query_scalar("SELECT max(version) FROM experiments.payload")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE experiments.payload SET published_at = NULL WHERE version = $1")
        .bind(version)
        .execute(t.test.admin())
        .await
        .unwrap();
    for key in objects(&w) {
        w.store.delete_object(BUCKET, &key);
    }
    enqueue(
        t,
        "ab.publish_payload",
        &json!({"client_key": w.client_key, "version": version}),
    )
    .await;

    let unpublished = count(
        t,
        "SELECT count(*) FROM experiments.payload WHERE published_at IS NULL",
    )
    .await;
    set_fence(t, true).await;
    // The fenced job snoozes (it writes nothing and burns no attempt), so the clock must not
    // wait it out: that would run it again and again until the fence clears.
    drain_jobs(&w.api, false).await;
    assert!(
        objects(&w).is_empty(),
        "a fenced publication writes no object"
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM experiments.payload WHERE published_at IS NULL"
        )
        .await,
        unpublished,
        "and does not mark the payload published"
    );

    set_fence(t, false).await;
    drain_jobs(&w.api, true).await;
    drain_jobs(&w.api, true).await;
    assert!(
        !objects(&w).is_empty(),
        "the job ran once the fence cleared"
    );
}

/// Publishes the outbox and runs the consumer `name` once.
async fn run_consumer(t: &TestApp, name: &str) -> wrapt_events::RunOutcome {
    let p = &t.app.platform;
    let cx = Ctx::system("test", t.clock.clone());
    let publisher = p.events.publisher(t.test.db().clone(), cx.clone());
    while publisher.publish_batch().await.unwrap().published > 0 {}
    p.events
        .consumer_runner(name, t.test.db().clone(), cx)
        .expect("the consumer is registered")
        .run_once()
        .await
        .unwrap()
}

const PROCESSED: &str = "SELECT count(*) FROM experiments.processed_event";

#[tokio::test]
async fn a_fenced_delivery_is_deferred_without_burning_attempts_and_applies_once_the_fence_clears()
{
    let w = world().await;
    let t = &w.api.t;
    settle(&w.api).await;
    delete_task(&w.api, "T-1", 1).await;
    set_fence(t, true).await;
    // A fenced delivery is deferred: the cursor stays and no attempt is burned, however often it
    // is offered (more often than the consumer's attempts), so the event is never parked.
    for round in 0..8 {
        let outcome = tokio::time::timeout(Duration::from_secs(10), run_consumer(t, "ab.tasks"))
            .await
            .unwrap_or_else(|_| panic!("round {round}: the delivery was retried, not deferred"));
        assert_eq!(
            (outcome.handled, outcome.parked),
            (0, 0),
            "{round}: {outcome:?}"
        );
    }
    assert_eq!(
        count(t, PROCESSED).await,
        0,
        "nothing was applied under the fence"
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM events.dead_letter WHERE consumer = 'ab.tasks'"
        )
        .await,
        0,
        "nothing was parked"
    );
    set_fence(t, false).await;
    let outcome = run_consumer(t, "ab.tasks").await;
    assert_eq!(outcome.handled, 1, "the event was not lost: {outcome:?}");
    assert_eq!(count(t, PROCESSED).await, 1);
}

#[tokio::test]
async fn a_delivery_held_past_the_retry_budget_is_not_parked_and_processes_after_the_enable() {
    let w = world().await;
    let t = &w.api.t;
    settle(&w.api).await;
    delete_task(&w.api, "T-1", 1).await;
    // Admitted while A/B was enabled, offered many times while it is off.
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    set_fence(t, true).await;
    for _ in 0..12 {
        let report = drain_events(&w.api).await;
        assert_eq!(report.handled["ab.tasks"], 0, "{report:?}");
    }
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM events.dead_letter WHERE consumer = 'ab.tasks'"
        )
        .await,
        0
    );
    set_fence(t, false).await;
    force_state(t, PLUGIN, PluginState::Enabled).await;
    let report = drain_events(&w.api).await;
    assert!(report.handled["ab.tasks"] >= 1, "{report:?}");
}

/// Waits (bounded) until some session of this database waits for a lock.
async fn wait_for_a_lock_wait(t: &TestApp) {
    let mut blocked = 0;
    for _ in 0..100 {
        blocked = count(
            t,
            "SELECT count(*) FROM pg_stat_activity \
             WHERE wait_event_type = 'Lock' AND datname = current_database()",
        )
        .await;
        if blocked > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(blocked > 0, "the writer reached its blocking call");
}

#[tokio::test]
async fn a_purge_waits_for_an_admitted_consumer_call_held_inside_the_fence() {
    let w = fake_world().await;
    let t = &w.api.t;
    settle(&w.api).await;
    delete_task(&w.api, "T-1", 1).await;
    // Hold the table the consumer writes next, so its call stops after the fence was taken.
    let mut holder = t.test.admin().begin().await.unwrap();
    sqlx::query("LOCK TABLE experiments.processed_event IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *holder)
        .await
        .unwrap();
    let consumer = {
        let (db, events, clock) = (
            t.test.db().clone(),
            t.app.platform.events.clone(),
            t.clock.clone(),
        );
        tokio::spawn(async move {
            let cx = Ctx::system("test", clock);
            let publisher = events.publisher(db.clone(), cx.clone());
            while publisher.publish_batch().await.unwrap().published > 0 {}
            events
                .consumer_runner("ab.tasks", db, cx)
                .unwrap()
                .run_once()
                .await
        })
    };
    wait_for_a_lock_wait(t).await;

    // The purge sets the fence, which waits for the held call.
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let plugins = t.app.platform.plugins.clone();
    let cx = admin(t);
    let purge = tokio::spawn(async move { plugins.purge(&cx, PLUGIN, PLUGIN).await });
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(!purge.is_finished(), "the purge waits for the held call");

    holder.commit().await.unwrap();
    let outcome = tokio::time::timeout(Duration::from_secs(30), consumer)
        .await
        .expect("the consumer finished")
        .unwrap()
        .unwrap();
    assert_eq!(outcome.handled, 1, "the admitted call completed");
    let view = tokio::time::timeout(Duration::from_secs(60), purge)
        .await
        .expect("the purge finished once the call ended")
        .unwrap()
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
    assert_eq!(row_total(t).await, 0, "and nothing was written after it");
}

#[tokio::test]
async fn a_purge_refuses_a_live_payload_publication_claim_and_no_object_is_left() {
    let w = fake_world().await;
    let t = &w.api.t;
    let version: i64 = sqlx::query_scalar("SELECT max(version) FROM experiments.payload")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE experiments.payload SET published_at = NULL WHERE version = $1")
        .bind(version)
        .execute(t.test.admin())
        .await
        .unwrap();
    enqueue(
        t,
        "ab.publish_payload",
        &json!({"client_key": w.client_key, "version": version}),
    )
    .await;
    // A publication is writing its objects with no transaction open: its claim is live. The
    // purge does not pass it (D5.7).
    sqlx::query(
        "INSERT INTO experiments.publish_claim (client_key, holder, version, claimed_at, lease_until)
         VALUES ($1, gen_random_uuid(), $2, clock_timestamp(), clock_timestamp() + interval '60 seconds')",
    )
    .bind(&w.client_key)
    .bind(version)
    .execute(t.test.admin())
    .await
    .unwrap();
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    assert!(matches!(purge(t).await, Err(PluginsError::PurgeFailed)));
    // The publication ended: the claim is gone and the purge goes through, leaving no object.
    sqlx::query("DELETE FROM experiments.publish_claim")
        .execute(t.test.admin())
        .await
        .unwrap();
    assert_eq!(purge_retrying(t).await, PluginState::Purged);
    assert!(objects(&w).is_empty(), "no late object: {:?}", objects(&w));
    assert_eq!(row_total(t).await, 0);
}

#[tokio::test]
async fn a_fence_held_across_a_second_pool_connection_does_not_deadlock_on_a_pool_of_two() {
    let w = world().await;
    let t = &w.api.t;
    let mut deps = wrapt_app::modules::ab::deps(&t.app.platform);
    let pool = wrapt_db::Db::pool_options(2, Duration::from_secs(20))
        .connect_with(t.test.connect_options())
        .await
        .unwrap();
    deps.db = wrapt_db::Db::from_pool(pool, t.test.db().statement_timeout());
    let flags = wrapt_ab::flags_service(deps);
    let cx = admin(t);
    let writes = (0..6).map(|i| {
        let (flags, cx) = (flags.clone(), cx.clone());
        async move { flags.create_flag(&cx, new_flag(&format!("pool-{i}"))).await }
    });
    let results = tokio::time::timeout(
        Duration::from_secs(60),
        futures_util::future::join_all(writes),
    )
    .await
    .expect("concurrent fenced writes on a pool of two finished (no connection deadlock)");
    for r in results {
        r.unwrap();
    }
}

// ------------------------------------------------------------------------------ search

/// The provider's read ends before the indexer commits, so a first-time indexed entity could
/// commit after a purge. The purge waits for the whole indexing (advisory lock: the indexer holds
/// it shared, the purge exclusive) and leaves no document.
#[tokio::test]
async fn an_index_paused_after_its_provider_read_leaves_no_document_after_a_purge() {
    use tokio::sync::Notify;
    let w = fake_world().await;
    let t = &w.api.t;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM experiments.experiment WHERE number = 1")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    let paused = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let hooks = wrapt_search::IndexHooks {
        after_documents: Some({
            let (paused, release) = (paused.clone(), release.clone());
            Arc::new(move |_| {
                let (paused, release) = (paused.clone(), release.clone());
                Box::pin(async move {
                    paused.notify_one();
                    release.notified().await;
                })
            })
        }),
        ..Default::default()
    };
    let providers = t.app.platform.search_providers.clone();
    let indexer = providers.indexer(t.test.db()).with_hooks(hooks);
    let provider = providers.by_prefix("AB").unwrap().clone();
    let cx = Ctx::system("ab.tests.index", t.app.platform.clock.clone());
    let index = tokio::spawn(async move {
        indexer
            .index_entity(&cx, provider.as_ref(), id)
            .await
            .unwrap();
    });
    tokio::time::timeout(Duration::from_secs(20), paused.notified())
        .await
        .expect("the indexer read the experiment");
    let purge = purge_retrying(t);
    tokio::pin!(purge);
    // Once the purge waits for the whole indexing it is still blocked after this wait (it must
    // stay under the five-second statement timeout of its wait for the fence).
    let mut early = None;
    tokio::select! {
        state = &mut purge => early = Some(state),
        () = tokio::time::sleep(Duration::from_secs(3)) => {}
    }
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(30), index)
        .await
        .expect("the indexer finishes")
        .unwrap();
    let state = match early {
        Some(state) => state,
        None => tokio::time::timeout(Duration::from_secs(60), purge)
            .await
            .expect("the purge finishes"),
    };
    assert_eq!(state, PluginState::Purged);
    assert_eq!(
        count(t, AB_SEARCH).await,
        0,
        "no document survives the purge"
    );
}

// ------------------------------------------------------------------------------ privacy

fn visitor() -> SubjectIdentifiers {
    SubjectIdentifiers {
        kind: SubjectKind::Visitor,
        user_ids: vec![],
        emails: vec![],
        names: vec![],
        handles: vec![],
        person_refs: vec![],
        visitor_ids: vec!["v-pl7-example-1".to_owned()],
        stripe_customer_ids: vec![],
        user_ids_by_namespace: Default::default(),
        anonymous_ids_by_namespace: Default::default(),
    }
}

async fn intake(t: &TestApp) -> Uuid {
    t.app
        .platform
        .privacy
        .intake(
            &admin(t),
            Intake {
                request_type: RequestType::Erasure,
                subject_kind: SubjectKind::Visitor,
                identifiers: visitor(),
                erase_mode: Some(EraseMode::Delete),
                source: RequestSource::Admin,
                received_at: None,
                notes: None,
            },
        )
        .await
        .unwrap()
        .id
}

async fn run_request(api: &Api, id: Uuid) {
    let t = &api.t;
    t.app.platform.privacy.verify(&admin(t), id).await.unwrap();
    drain_jobs(api, false).await;
    drain_events(api).await;
    drain_jobs(api, false).await;
}

async fn blockers(t: &TestApp) -> Vec<PurgeBlocker> {
    match purge(t).await {
        Err(PluginsError::PurgeBlocked(b)) => b,
        other => panic!("expected a blocked purge, got {other:?}"),
    }
}

#[tokio::test]
async fn a_privacy_erasure_runs_while_the_purge_fence_is_set() {
    let w = fake_world().await;
    let t = &w.api.t;
    let ch = w.ch.as_ref().unwrap();
    // The fake ClickHouse answers no rows in the binary format, so the request as a whole cannot
    // complete here (`real_clickhouse` and `privacy_ab` cover completion): what is checked is
    // that A/B's handler reaches its exposure store, that is, the fence does not stop it.
    // The fence is set while the plugin is still enabled for the gate (a purge half way).
    set_fence(t, true).await;
    let id = intake(t).await;
    run_request(&w.api, id).await;
    assert!(
        !ch.seen(0, "exposures_first WHERE").is_empty(),
        "the purge fence does not stop an erasure: {:#?}",
        ch.statements()
    );
}

#[tokio::test]
async fn a_privacy_erasure_runs_after_a_purge() {
    let w = fake_world().await;
    let t = &w.api.t;
    let ch = w.ch.as_ref().unwrap();
    purge_ok(t).await;
    let id = intake(t).await;
    run_request(&w.api, id).await;
    assert!(
        !ch.seen(0, "exposures_first WHERE").is_empty(),
        "the handler still reaches the exposure store: {:#?}",
        ch.statements()
    );
}

#[tokio::test]
async fn a_purge_is_refused_while_a_privacy_request_is_open_or_a_legal_hold_applies() {
    let w = fake_world().await;
    let t = &w.api.t;
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let rows = row_total(t).await;

    let open = intake(t).await;
    assert!(
        blockers(t)
            .await
            .iter()
            .any(|b| matches!(b, PurgeBlocker::OpenPrivacyRequest { count: 1 }))
    );
    t.app
        .platform
        .privacy
        .reject(&admin(t), open, "not a real request")
        .await
        .unwrap();

    let hold = t
        .app
        .platform
        .privacy
        .place_hold(&admin(t), w.experiment.as_deref().unwrap(), "litigation")
        .await
        .unwrap();
    assert!(
        blockers(t)
            .await
            .iter()
            .any(|b| matches!(b, PurgeBlocker::LegalHold { count: 1 }))
    );
    assert_eq!(state_of(t, PLUGIN).await, "maintenance");
    assert_eq!(row_total(t).await, rows, "a refusal deletes nothing");
    t.app
        .platform
        .privacy
        .release_hold(&admin(t), hold.id, "case closed")
        .await
        .unwrap();
    assert_eq!(purge(t).await.unwrap().state, PluginState::Purged);
}

// ------------------------------------------------------------------------------ a real ClickHouse

/// The same purge and the restoration against a real ClickHouse (skipped without
/// `WRAPT_TEST_CLICKHOUSE_*`, failing under `CI`): populated exposures are truncated, the view
/// is dropped, and after a re-enable a new exposure is aggregated again.
#[tokio::test]
async fn real_clickhouse_exposures_are_truncated_and_the_view_returns_after_a_re_enable() {
    use wrapt_clickhouse::migrate::run;
    use wrapt_clickhouse::testing::TestClickHouse;
    let Some(ch) = TestClickHouse::require("ab_plugin_real_clickhouse") else {
        return;
    };
    ch.ensure_dict_user().await;
    let dbs = ch.databases(&[
        "analytics",
        "dim",
        "experiments",
        "revenue_raw",
        "revenue_dict",
        "revenue_api",
    ]);
    let handle = ch.handle(dbs);
    let store = Arc::new(MemoryStore::new());
    let test = TestDb::new().await.unwrap();
    support::grant_platform_roles(&test).await;
    let api = app_on(test, store, Some(handle.clone())).await;
    let t = &api.t;
    for spec in &t.app.clickhouse_schemas {
        run(&handle, spec, handle.databases(), &ch.lock())
            .await
            .unwrap();
    }
    let a = handle.databases().get("analytics").unwrap().to_owned();
    let x = handle.databases().get("experiments").unwrap().to_owned();
    let insert = |n: u64| {
        let (handle, a) = (handle.clone(), a.clone());
        async move {
            handle
                .execute(&format!(
                    "INSERT INTO `{a}`.experiment_exposures (namespace, property_id, experiment_key, \
                     phase, variation_key, unit_type, unit_id, timestamp, uuid, environment, \
                     is_internal) VALUES ('toucan', 7, 'AB-1', 1, 'B', 'visitor', 'unit-{n}', \
                     fromUnixTimestamp64Milli(1790812800000, 'UTC'), generateUUIDv4(), \
                     'production', 0)"
                ))
                .await
                .unwrap();
        }
    };
    let units = || {
        let (handle, x) = (handle.clone(), x.clone());
        async move {
            handle
                .client()
                .query_raw(&format!(
                    "SELECT count() FROM (SELECT unit_id FROM `{x}`.exposures_first GROUP BY unit_id)"
                ))
                .fetch_one::<u64>()
                .await
                .unwrap()
        }
    };
    insert(1).await;
    assert_eq!(units().await, 1, "the view aggregated the exposure");
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    assert_eq!(purge(t).await.unwrap().state, PluginState::Purged);
    assert_eq!(units().await, 0, "the exposures are truncated");
    // The view is gone: a purge that failed after the drop looks the same. Re-enable.
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    t.app.platform.plugins.enable(&admin(t), PLUGIN).await.ok();
    let gate = &t.app.platform.plugin_gate;
    let mut waited = 0;
    while !gate.module_enabled("ab") && waited < 100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        waited += 1;
    }
    insert(2).await;
    assert_eq!(
        units().await,
        1,
        "a new exposure is aggregated after the re-enable"
    );
}

#[tokio::test]
async fn a_second_purge_attempt_restamps_the_fence() {
    let w = fake_world().await;
    let t = &w.api.t;
    w.store.put_object(
        BUCKET,
        "flags/v1/sdk-example0123456789.json",
        b"{}".to_vec(),
    );
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    w.store.fail_deletes(true);
    let stamp = || async {
        let ts: wrapt_core::Timestamp =
            sqlx::query_scalar("SELECT purging_since FROM experiments.purge_fence")
                .fetch_one(t.test.admin())
                .await
                .unwrap();
        ts
    };
    assert_eq!(purge(t).await.unwrap_err(), PluginsError::PurgeFailed);
    let t1 = stamp().await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(purge(t).await.unwrap_err(), PluginsError::PurgeFailed);
    let t2 = stamp().await;
    assert!(
        t2.as_jiff() > t1.as_jiff(),
        "a retried purge advances the fence time"
    );
}
