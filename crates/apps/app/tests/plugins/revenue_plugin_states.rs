//! Revenue Analytics as a removable plugin through the composed app (PL7 plan T1, tests first):
//! with Revenue `disabled`, in `maintenance` and `purged` its routes answer 404
//! `plugin_unavailable` and its MCP tools are absent, while the other modules keep working; a
//! Stripe delivery that arrives while Revenue is not enabled is held (not failed, not lost) and
//! is processed exactly once after the enable, also beyond the connector's ten-attempt budget; the
//! `stripe_event` gap-fill keeps its cursor; the real purge handler deletes the Postgres rows
//! (keeping the fence, the erasure ledger and the source rows it needs), the raw archive bucket
//! and the graph content, idempotently and resumably, and refuses to count a missing ClickHouse
//! configuration as a deletion; the three safeguards still apply; the previous release's start-up
//! check passes after a purge.
//!
//! This file needs only `WRAPT_TEST_DATABASE_URL` (the test world has an in-memory object
//! store and no ClickHouse). The cases that need a ClickHouse (what a purge does to the
//! warehouse, disabling deleting nothing there, the Analytics and Product reads over a real
//! store) are in `revenue_plugin_clickhouse.rs`, gated like `clickhouse_revenue.rs`.
//!
//! Written before the implementation: the cases that depend on it fail at run time today (the
//! purge handler does not exist, so `plugins.purge("revenue")` answers `plugin_purge_unsupported`;
//! the webhook receiver is not gated; the fence table does not exist).
//!
//! Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::n1_check;
use crate::support;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use serde_json::{Value, json};
use support::integrations::{Api, borrowed, master_key, session};
use support::mcp::{list, pat, tool_names};
use support::realtime::{free_addr, serving_app};
use support::{MAYA, TOM, TestApp, raw, send, session_cx};
use uuid::Uuid;
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_core::Ctx;
use wrapt_core::principal::{DataClass, Role};
use wrapt_files::FilesConfig;
use wrapt_files::store::memory::MemoryStore;
use wrapt_identity::GrantTarget;
use wrapt_integrations_api::IntegrationsService;
use wrapt_integrations_api::dto::{ConnectRequest, ScopeKind, SecretValue};
use wrapt_integrations_stripe::fake::{FakeConfig, FakeStripe};
use wrapt_integrations_stripe::webhook::sign;
use wrapt_jobs::JobDraft;
use wrapt_plugins_api::{PluginState, PluginsError, PluginsService, PurgeBlocker};
use wrapt_privacy_api::{
    EraseMode, Intake, RequestSource, RequestType, SubjectIdentifiers, SubjectKind,
};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};
use wrapt_testkit::{TestDb, TestKitError, manual_clock};

const HOST: &str = "localhost:5173";
const STATES: [PluginState; 3] = [
    PluginState::Disabled,
    PluginState::Maintenance,
    PluginState::Purged,
];
const ACCOUNT: &str = "acct_PL7Toucan01";
const WEBHOOK_SECRET: &str = "whsec_pl7_example_secret";
/// The raw archive bucket (`<files prefix>-revenue-raw`, ADR-0014).
const BUCKET: &str = "hns-test-revenue-raw";
const ARCHIVE_KEY: &str = "stripe/toucan/2026/10/20/13/customers-0192.ndjson.zst";

/// What a purge keeps: the fence, the erasure ledger of ADR-0019 and (sanitized) the sources the
/// ledger's foreign key needs. Migration history tables start with `_`.
const KEPT: [&str; 3] = ["purge_fence", "privacy_tombstone", "source"];

struct World {
    api: Api,
    store: Arc<MemoryStore>,
    fake: FakeStripe,
    listen: SocketAddr,
    hooks: SocketAddr,
}

/// The composed app with an in-memory object store the test keeps a handle to, the fake Stripe
/// on loopback, the hooks listener address and no ClickHouse. Maya reads Revenue data.
async fn world() -> World {
    let fake = FakeStripe::start(FakeConfig::default()).await;
    let (listen, hooks) = (free_addr(), free_addr());
    let settings = vec![
        ("WRAPT__SERVER__LISTEN".to_owned(), listen.to_string()),
        ("WRAPT__SERVER__HOOKS_LISTEN".to_owned(), hooks.to_string()),
        (
            "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY".to_owned(),
            master_key(),
        ),
        (
            "WRAPT__INTEGRATIONS__STRIPE__BASE_URL".to_owned(),
            fake.base_url(),
        ),
    ];
    let test = TestDb::new().await.unwrap();
    support::grant_platform_roles(&test).await;
    let clock = manual_clock();
    let dyn_clock: Arc<dyn wrapt_core::time::Clock> = clock.clone();
    let store = Arc::new(MemoryStore::new());
    let app = Box::pin(build_with(
        support::config(&test, &borrowed(&settings)),
        ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(&test).await),
            clock: Some(dyn_clock),
            files: Some((store.clone(), FilesConfig::new("hns-test"))),
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    let t = TestApp { test, app, clock };
    let cx = Ctx::system("test", t.clock.clone());
    t.app
        .jobs
        .sync(t.test.db(), &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    support::load_fixture_people(&t).await;
    let http = support::http_app(&t);
    let spec = support::spec::Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    let maya = session(&t, &http, MAYA).await;
    let tom = session(&t, &http, TOM).await;
    let api = Api {
        t,
        app: http,
        spec,
        maya,
        tom,
    };
    let admin = session_cx(&api.t, MAYA, Role::Admin, 60);
    api.t
        .app
        .platform
        .identity
        .grant_data_class(
            &admin,
            GrantTarget::User(MAYA),
            DataClass::Revenue,
            "fixture",
            None,
        )
        .await
        .unwrap();
    World {
        api,
        store,
        fake,
        listen,
        hooks,
    }
}

fn admin(t: &TestApp) -> Ctx {
    session_cx(t, MAYA, Role::Admin, 0)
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

async fn state_of(t: &TestApp, id: &str) -> String {
    sqlx::query_scalar("SELECT state FROM plugins.plugin WHERE id = $1")
        .bind(id)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

async fn count(t: &TestApp, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

/// The row count of every table of the `revenue` schema (migration history excluded).
async fn revenue_counts(t: &TestApp) -> BTreeMap<String, i64> {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'revenue' AND table_type = 'BASE TABLE' \
           AND table_name NOT LIKE '\\_%' ORDER BY 1",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    let mut out = BTreeMap::new();
    for table in tables {
        let n = count(t, &format!("SELECT count(*) FROM revenue.\"{table}\"")).await;
        out.insert(table, n);
    }
    out
}

/// Runs the jobs and the events until nothing is due, moving the manual clock through backoffs and
/// snoozes. A job that keeps snoozing never settles, so the round limit is expected; anything else
/// that goes wrong fails the test.
async fn drain(t: &TestApp, rounds: u32) {
    for _ in 0..2 {
        let jobs = drain_until_idle(
            &t.app.jobs,
            t.test.db(),
            DrainOptions::new()
                .with_clock(t.clock.clone())
                .with_max_rounds(rounds),
        );
        match support::clock::running(&t.clock, jobs).await {
            Ok(_) | Err(TestKitError::NotSettled { .. }) => {}
            Err(error) => panic!("the job drain: {error}"),
        }
        let events = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db());
        support::clock::running(&t.clock, events).await.unwrap();
    }
}

async fn tools_of(w: &World) -> Vec<String> {
    let token = pat(&w.api.t, MAYA).await;
    let res = send(&w.api.app, list(HOST, Some(&token)), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    tool_names(&support::body_json(res).await)
}

async fn ok(w: &World, verb: &str, uri: &str, body: Option<&Value>, want: u16) -> Value {
    let (status, _, value) = w.api.call(Some(&w.api.maya), verb, uri, body).await;
    assert_eq!(status, want, "{verb} {uri}: {value}");
    value
}

async fn purge(t: &TestApp) -> Result<wrapt_plugins_api::PluginView, PluginsError> {
    t.app
        .platform
        .plugins
        .purge(&admin(t), "revenue", "revenue")
        .await
}

async fn purge_ok(t: &TestApp) {
    force_state(t, "revenue", PluginState::Maintenance).await;
    let view = purge(t).await.expect("the real purge handler");
    assert_eq!(view.state, PluginState::Purged);
    assert_eq!(state_of(t, "revenue").await, "purged");
}

/// Connects Stripe the way an admin would; the Revenue source follows from the event. Returns the
/// webhook path.
async fn connect_stripe(w: &World) -> String {
    let t = &w.api.t;
    let cx = Ctx::system("revenue.plugin.test", t.clock.clone());
    let mut config = serde_json::Map::new();
    config.insert("source_key".to_owned(), json!("toucan"));
    config.insert("label".to_owned(), json!("Toucan"));
    config.insert("account_id".to_owned(), json!(ACCOUNT));
    let connection = t
        .app
        .platform
        .integrations
        .connect(
            &cx,
            ConnectRequest {
                provider: "stripe".to_owned(),
                scope_kind: ScopeKind::Org,
                config,
                secrets: [
                    ("api_key".to_owned(), SecretValue::new(w.fake.key())),
                    (
                        "webhook_secret".to_owned(),
                        SecretValue::new(WEBHOOK_SECRET),
                    ),
                ]
                .into(),
            },
        )
        .await
        .unwrap();
    connection.webhook_path.expect("a webhook path")
}

/// Posts a signed `invoice.paid` event to the hooks listener (the app is served for the call) and
/// returns the status.
async fn deliver(w: &World, path: &str, event_id: &str) -> u16 {
    use wrapt_core::time::Clock;
    let now = w.api.t.clock.now().as_jiff().as_second();
    let body = json!({
        "id": event_id, "object": "event", "api_version": "2024-11-20.acacia",
        "created": now,
        "type": "invoice.paid", "livemode": false, "pending_webhooks": 1,
        "request": {"id": null, "idempotency_key": null},
        "data": {"object": {"id": "in_PL7Held01", "object": "invoice",
                            "customer": "cus_PL7Acme01", "created": now}}
    })
    .to_string();
    let header = sign(WEBHOOK_SECRET, body.as_bytes(), now);
    let mut status = 0;
    serving_app(
        &w.api.t.app,
        w.listen,
        false,
        Duration::from_millis(50),
        |_| async {
            let answer = raw(
                w.hooks,
                "POST",
                path,
                &[
                    ("Content-Type", "application/json"),
                    ("Stripe-Signature", &header),
                ],
                &body,
            )
            .await;
            status = answer.status;
        },
    )
    .await;
    status
}

// ------------------------------------------------------------------------------ the states

#[tokio::test]
async fn revenue_is_unavailable_and_the_other_modules_work_in_every_state_but_enabled() {
    let w = world().await;
    let (status, _, body) = w
        .api
        .call(Some(&w.api.maya), "GET", "/api/v1/revenue/status", None)
        .await;
    assert_eq!(status, 200, "enabled: {body}");
    let (status, _, body) = w
        .api
        .call(
            Some(&w.api.maya),
            "GET",
            "/api/v1/revenue/catalog/prices",
            None,
        )
        .await;
    assert_ne!(status, 404, "enabled (no source yet is a 409): {body}");
    // A draft revenue-source metric (the seeder makes them while Revenue is enabled).
    wrapt_app::seed::run(&w.api.t.app, wrapt_app::seed::Dataset::Sample)
        .await
        .unwrap();
    let metric: String = sqlx::query_scalar(
        "SELECT key FROM analytics.metric WHERE source = 'revenue' ORDER BY slug LIMIT 1",
    )
    .fetch_one(w.api.t.test.admin())
    .await
    .unwrap();
    // The seed made more than one project: creates must name one.
    let project: String =
        sqlx::query_scalar("SELECT slug FROM projects.project ORDER BY created_at LIMIT 1")
            .fetch_one(w.api.t.test.admin())
            .await
            .unwrap();
    let company = ok(
        &w,
        "POST",
        "/api/v1/companies",
        Some(&json!({"name": "Alpha Example", "deal": {}, "project": project})),
        201,
    )
    .await;
    let deal = company["deal"]["key"].as_str().unwrap_or("D-1").to_owned();

    for (i, state) in STATES.into_iter().enumerate() {
        force_state(&w.api.t, "revenue", state).await;
        let at = format!("{state:?}");

        // Revenue: routes answer 404 plugin_unavailable and no tool is listed.
        for route in [
            "/api/v1/revenue/status",
            "/api/v1/revenue/catalog",
            "/api/v1/revenue/catalog/prices",
            "/api/v1/revenue/builds",
        ] {
            let (status, _, body) = w.api.call(Some(&w.api.maya), "GET", route, None).await;
            assert_eq!(status, 404, "{at} {route}: {body}");
            assert_eq!(body["module_code"], "plugin_unavailable", "{at}: {body}");
        }
        let names = tools_of(&w).await;
        assert!(
            names.iter().all(|n| !n.starts_with("revenue")),
            "{at}: {names:?}"
        );
        assert_eq!(
            count(
                &w.api.t,
                "SELECT count(*) FROM search.document WHERE module = 'revenue'"
            )
            .await,
            0,
            "{at}: Revenue has no search provider"
        );

        // Other modules.
        ok(
            &w,
            "POST",
            "/api/v1/tasks",
            Some(&json!({"title": format!("Task during {at}"), "project": project})),
            201,
        )
        .await;
        let made = ok(
            &w,
            "POST",
            "/api/v1/companies",
            Some(&json!({"name": format!("Acme {i} Example"), "project": project})),
            201,
        )
        .await;
        let key = made["key"].as_str().unwrap().to_owned();
        ok(&w, "GET", &format!("/api/v1/companies/{key}"), None, 200).await;
        let timeline = ok(
            &w,
            "GET",
            &format!("/api/v1/companies/{key}/timeline"),
            None,
            200,
        )
        .await;
        assert!(timeline["items"].is_array(), "{at}: {timeline}");
        ok(&w, "GET", "/api/v1/inbox/items", None, 200).await;
        ok(&w, "GET", "/api/v1/inbox/counts", None, 200).await;
        ok(&w, "GET", "/api/v1/bootstrap", None, 200).await;
        ok(
            &w,
            "GET",
            &format!("/api/v1/campaigns?project={project}"),
            None,
            200,
        )
        .await;

        // CRM's price picker: the catalog answers the disabled error (503), the deal still works.
        let (status, _, body) = w
            .api
            .call(
                Some(&w.api.maya),
                "PATCH",
                &format!("/api/v1/deals/{deal}"),
                Some(&json!({"price_id": "price_team"})),
            )
            .await;
        assert_eq!(status, 503, "{at}: {body}");
        ok(
            &w,
            "PATCH",
            &format!("/api/v1/deals/{deal}"),
            Some(&json!({"quantity": 3 + i})),
            200,
        )
        .await;

        // Analytics: a revenue-source metric is unavailable (the typed error), never a 500.
        let (status, _, body) = w
            .api
            .call(
                Some(&w.api.maya),
                "POST",
                &format!("/api/v1/analytics/metrics/{metric}:query"),
                Some(&json!({"range": {"from": "2026-08-01T00:00:00Z",
                                       "to": "2026-10-01T00:00:00Z"}, "grain": "month"})),
            )
            .await;
        assert_eq!(status, 503, "{at}: {body}");
        assert_eq!(body["reason"], "revenue_unavailable", "{at}: {body}");
    }
}

// ------------------------------------------------------------------------------ Stripe

async fn delivery_status(t: &TestApp, event_id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM integrations.webhook_delivery WHERE dedupe_key = $1")
        .bind(event_id)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_stripe_delivery_is_held_while_revenue_is_off_and_processed_once_after_the_enable() {
    let w = world().await;
    let t = &w.api.t;
    let path = connect_stripe(&w).await;
    // The connections consumer makes the source (Revenue is enabled).
    let _ = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db()).await;
    assert_eq!(count(t, "SELECT count(*) FROM revenue.source").await, 1);

    for state in [PluginState::Disabled, PluginState::Maintenance] {
        force_state(t, "revenue", state).await;
        let event = format!("evt_PL7Held_{}", state.as_str());
        assert_eq!(deliver(&w, &path, &event).await, 202, "{state:?}");
        // Far beyond the connector's ten attempts: the delivery is held, never failed or lost.
        drain(t, 60).await;
        assert_eq!(delivery_status(t, &event).await, "received", "{state:?}");
        assert_eq!(
            count(t, "SELECT count(*) FROM revenue.stripe_event").await,
            0,
            "{state:?}: nothing was written"
        );
        let job_state: String = sqlx::query_scalar(
            "SELECT state FROM jobs.job WHERE kind = 'integrations.process_delivery' \
             AND args->>'delivery_id' = (SELECT id::text FROM integrations.webhook_delivery \
                                         WHERE dedupe_key = $1)",
        )
        .bind(&event)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
        assert!(
            ["available", "retryable"].contains(&job_state.as_str()),
            "{state:?}: the delivery job waits: {job_state}"
        );
    }

    force_state(t, "revenue", PluginState::Enabled).await;
    drain(t, 60).await;
    for state in ["disabled", "maintenance"] {
        let event = format!("evt_PL7Held_{state}");
        let status = delivery_status(t, &event).await;
        assert_ne!(status, "received", "{state}: processed after the enable");
        assert_ne!(status, "failed", "{state}");
        assert_eq!(
            count(
                t,
                &format!("SELECT count(*) FROM revenue.stripe_event WHERE event_id = '{event}'")
            )
            .await,
            1,
            "{state}: exactly once"
        );
    }
    // Another round changes nothing.
    drain(t, 60).await;
    assert_eq!(
        count(t, "SELECT count(*) FROM revenue.stripe_event").await,
        2
    );
}

#[tokio::test]
async fn the_stripe_event_gap_fill_keeps_its_cursor_while_revenue_is_off_and_resumes_on_enable() {
    let w = world().await;
    let t = &w.api.t;
    force_state(t, "revenue", PluginState::Disabled).await;
    connect_stripe(&w).await;
    drain(t, 30).await;
    let cursor = || async {
        sqlx::query_as::<_, (String, Option<String>, Option<Value>)>(
            "SELECT status, last_error, cursor FROM integrations.sync_cursor \
             WHERE stream = 'stripe_event'",
        )
        .fetch_one(t.test.admin())
        .await
        .unwrap()
    };
    let (status, error, before) = cursor().await;
    assert_eq!(status, "idle", "the stream waits, it is not running");
    assert_eq!(error, None, "and it is not marked failed");
    assert!(
        w.fake
            .requests()
            .iter()
            .all(|r| !r.path.starts_with("/v1/events")),
        "the gap-fill read nothing from Stripe: {:?}",
        w.fake.requests()
    );
    assert_eq!(count(t, "SELECT count(*) FROM revenue.source").await, 0);
    assert_eq!(cursor().await.2, before);

    force_state(t, "revenue", PluginState::Enabled).await;
    drain(t, 60).await;
    assert_eq!(
        count(t, "SELECT count(*) FROM revenue.source").await,
        1,
        "the retained connection event makes the source after the enable"
    );
    // The stream is still healthy after the resume (it ran, or waits for its schedule).
    let (_, error, _) = cursor().await;
    assert_eq!(
        error, None,
        "the gap-fill is not marked failed after the enable"
    );
}

// ------------------------------------------------------------------------------ CRM off

#[tokio::test]
async fn with_crm_off_and_revenue_on_mapping_snoozes_signals_are_held_and_nothing_errors() {
    let w = world().await;
    let t = &w.api.t;
    connect_stripe(&w).await;
    let _ = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db()).await;
    force_state(t, "crm", PluginState::Disabled).await;

    // A customer mapping job with CRM off.
    queue_revenue_job(t, "revenue.map_customers").await;
    let report = tokio::time::timeout(
        Duration::from_secs(20),
        drain_until_idle(&t.app.jobs, t.test.db(), DrainOptions::new()),
    )
    .await
    .expect("the drain returns")
    .unwrap();
    let rows = wrapt_testkit::jobs::jobs_of_kind(&t.app.jobs, t.test.db(), "revenue.map_customers")
        .await
        .unwrap();
    assert!(
        rows.iter().all(|j| format!("{:?}", j.state) != "Discarded"),
        "the mapping did not error: {rows:?}"
    );
    assert!(
        report.snoozed >= 1 || !report.pending.is_empty(),
        "the mapping snoozed: {report:?}"
    );
    let events = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db())
        .await
        .unwrap();
    assert_eq!(
        events.parked.get("revenue.signals").copied().unwrap_or(0),
        0,
        "{events:?}"
    );
    // CRM on again: nothing was lost, the mapping runs.
    force_state(t, "crm", PluginState::Enabled).await;
    drain(t, 30).await;
    let rows = wrapt_testkit::jobs::jobs_of_kind(&t.app.jobs, t.test.db(), "revenue.map_customers")
        .await
        .unwrap();
    assert!(
        rows.iter().all(|j| format!("{:?}", j.state) != "Discarded"),
        "{rows:?}"
    );
}

// ------------------------------------------------------------------ CRM off, the Directory serves

/// A session of `user` holding `dc:revenue` and the CRM's contact data class.
fn revenue_reader(t: &TestApp, user: wrapt_core::id::UserId, role: Role) -> Ctx {
    use wrapt_core::principal::DataClassSet;
    let cx = session_cx(t, user, role, 60);
    Ctx::builder(
        wrapt_core::actor::Actor::User { user_id: user },
        cx.principal()
            .clone()
            .with_data_classes(DataClassSet::from_iter([
                DataClass::Revenue,
                DataClass::CrmPii,
            ])),
        t.clock.clone(),
    )
    .build()
    .unwrap()
}

/// Two companies and one product account linked to `C-1` through the CRM (so the Directory is
/// dual-written), and a Stripe customer whose product trait names the account. `C-2` is restricted
/// to Maya.
async fn crm_fixture(w: &World) {
    let t = &w.api.t;
    let system = Ctx::system("revenue.directory.test", t.clock.clone());
    let crm = wrapt_app::modules::crm::service(&t.app.platform);
    for (name, website) in [
        ("Kestrel Robotics", "kestrel.example"),
        ("Restricted Org", "restricted.example"),
    ] {
        let body: wrapt_crm_api::CreateCompany =
            serde_json::from_value(json!({"name": name, "website": website})).unwrap();
        crm.create_company(&system, body).await.unwrap();
    }
    sqlx::query(
        "UPDATE crm.company SET visibility = 'restricted', acl_principals = ARRAY[$1::uuid] \
         WHERE number = 2",
    )
    .bind(MAYA.as_uuid())
    .execute(t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO crm.product_account (namespace, account_id, name) VALUES ('quince', 'ws-1', 'W1')",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    crm.link_account(
        &admin(t),
        "C-1",
        serde_json::from_value(json!({"account_ref": "quince:ws-1"})).unwrap(),
    )
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO revenue.account_trait (namespace, account_id, stripe_customer_id) \
         VALUES ('quince', 'ws-1', 'cus_dr4')",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
}

/// The CRM back-fill and a full drift run: the Directory serves.
async fn directory_serves(t: &TestApp) {
    let system = Ctx::system("revenue.directory.test", t.clock.clone());
    let job = wrapt_app::modules::crm::directory_backfill(&t.app.platform);
    assert!(job.run(&system, 7, || false).await.unwrap().done);
    let drift = wrapt_app::modules::directory::drift_checker(&t.app.platform);
    assert_eq!(
        drift
            .check(&system, wrapt_directory::DriftMode::Full)
            .await
            .unwrap()
            .drift,
        0
    );
    assert!(
        wrapt_app::modules::directory::gate(&t.app.platform)
            .serves(&system)
            .await
    );
}

/// Runs the mapping job once while the CRM plugin is off and reports whether it snoozed.
async fn map_with_crm_off(t: &TestApp) -> bool {
    force_state(t, "crm", PluginState::Disabled).await;
    queue_revenue_job(t, "revenue.map_customers").await;
    let report = tokio::time::timeout(
        Duration::from_secs(20),
        drain_until_idle(&t.app.jobs, t.test.db(), DrainOptions::new()),
    )
    .await
    .expect("the drain returns")
    .unwrap();
    let rows = wrapt_testkit::jobs::jobs_of_kind(&t.app.jobs, t.test.db(), "revenue.map_customers")
        .await
        .unwrap();
    assert!(
        rows.iter().all(|j| format!("{:?}", j.state) != "Discarded"),
        "the mapping did not error: {rows:?}"
    );
    // Other jobs may be pending; the mapping job itself either completed or waits.
    let _ = report;
    rows.iter().any(|j| format!("{:?}", j.state) != "Completed")
}

async fn company_of_customer(t: &TestApp) -> Option<String> {
    sqlx::query_scalar(
        "SELECT company_key FROM revenue.customer_link \
         WHERE stripe_customer_id = 'cus_dr4' AND valid_to IS NULL",
    )
    .fetch_optional(t.test.admin())
    .await
    .unwrap()
    .flatten()
}

/// DR4: a customer whose account an organization is billed as is mapped while the CRM plugin is
/// off and the Directory serves. Before DR4 the run snoozed. (The domain hints come from the raw
/// Stripe rows, which need ClickHouse; `replay_revenue` proves the domain answers are equal.)
#[tokio::test]
async fn revenue_maps_with_crm_off() {
    let w = world().await;
    let t = &w.api.t;
    connect_stripe(&w).await;
    // The connection event makes the source; the CRM's link events stay unconsumed.
    let _ = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db()).await;
    crm_fixture(&w).await;
    directory_serves(t).await;
    assert_eq!(
        count(t, "SELECT count(*) FROM revenue.account_company").await,
        0,
        "the link events are not consumed: only the Directory knows the link"
    );
    let snoozed = map_with_crm_off(t).await;
    assert!(!snoozed, "the mapping ran");
    assert_eq!(company_of_customer(t).await.as_deref(), Some("C-1"));
}

/// DR4: while the Directory does not serve, everything is as before: the mapping waits for the CRM.
#[tokio::test]
async fn revenue_waits_for_the_directory_with_crm_off() {
    let w = world().await;
    let t = &w.api.t;
    connect_stripe(&w).await;
    // The connection event makes the source; the CRM's link events stay unconsumed.
    let _ = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db()).await;
    crm_fixture(&w).await;
    let system = Ctx::system("revenue.directory.test", t.clock.clone());
    assert!(
        !wrapt_app::modules::directory::gate(&t.app.platform)
            .serves(&system)
            .await,
        "no back-fill yet"
    );
    assert!(map_with_crm_off(t).await, "the mapping snoozed");
    assert_eq!(company_of_customer(t).await, None);
}

/// DR4: a manual company link by key works with the CRM off while the Directory serves, for a
/// reader who can see the company; one who cannot gets the CRM path's answer.
#[tokio::test]
async fn revenue_manual_link_with_crm_off() {
    use wrapt_revenue_api::{LinkCustomer, RevenueMapping};
    let w = world().await;
    let t = &w.api.t;
    connect_stripe(&w).await;
    // The connection event makes the source; the CRM's link events stay unconsumed.
    let _ = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db()).await;
    crm_fixture(&w).await;
    directory_serves(t).await;
    let maya = revenue_reader(t, MAYA, Role::Admin);
    let tom = revenue_reader(t, TOM, Role::Member);
    // The CRM path's answers, with the CRM on.
    let crm = wrapt_app::modules::directory::seam::revenue_companies(
        &t.app.platform,
        wrapt_app::modules::directory::seam::ReadPath::Crm,
    );
    let crm_maya = crm.by_key_strict(&maya, "C-2").await;
    let crm_tom = crm.by_key_strict(&tom, "C-2").await;
    assert!(matches!(crm_maya, Ok(Some(_))), "{crm_maya:?}");
    assert_eq!(crm_tom, Ok(None));

    // Revenue knows the customer (a link without an account or a company).
    sqlx::query(
        "INSERT INTO revenue.customer_link (id, source_id, stripe_customer_id) \
         SELECT $1, id, 'cus_dr4' FROM revenue.source WHERE key = 'toucan'",
    )
    .bind(Uuid::now_v7())
    .execute(t.test.admin())
    .await
    .unwrap();
    force_state(t, "crm", PluginState::Disabled).await;
    let service = wrapt_app::revenue_service(&t.app.platform);
    let linked = service
        .link_customer(
            &maya,
            "toucan",
            "cus_dr4",
            LinkCustomer {
                account_ref: None,
                company_key: Some("C-1".to_owned()),
            },
        )
        .await
        .unwrap();
    assert!(format!("{linked:?}").contains("C-1"), "{linked:?}");
    assert_eq!(company_of_customer(t).await.as_deref(), Some("C-1"));
    // Who cannot see the company: the answer of the CRM path.
    let directory = wrapt_app::modules::directory::seam::revenue_companies(
        &t.app.platform,
        wrapt_app::modules::directory::seam::ReadPath::Directory,
    );
    assert_eq!(directory.by_key_strict(&tom, "C-2").await, crm_tom);
    assert_eq!(
        directory
            .by_key_strict(&maya, "C-2")
            .await
            .map(|c| c.map(|c| c.key)),
        crm_maya.map(|c| c.map(|c| c.key))
    );
}

// ------------------------------------------------------------------------------ disabling

#[tokio::test]
async fn disabling_and_maintenance_delete_nothing_and_a_re_enable_keeps_everything() {
    let w = world().await;
    let t = &w.api.t;
    connect_stripe(&w).await;
    let _ = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db()).await;
    w.store.put_object(BUCKET, ARCHIVE_KEY, b"first".to_vec());
    let before = revenue_counts(t).await;
    assert_eq!(before["source"], 1);
    for state in [
        PluginState::Disabled,
        PluginState::Maintenance,
        PluginState::Enabled,
    ] {
        force_state(t, "revenue", state).await;
        drain(t, 10).await;
        assert_eq!(
            w.store.keys(BUCKET),
            [ARCHIVE_KEY.to_owned()],
            "{state:?}: the archive keeps its object"
        );
    }
    let after = revenue_counts(t).await;
    // Rows may only grow by what the re-enabled module does itself.
    for (table, n) in &before {
        assert!(
            after[table] >= *n,
            "revenue.{table}: {n} -> {}",
            after[table]
        );
    }
    // Through a disabled and a maintenance period exactly the same rows exist.
    force_state(t, "revenue", PluginState::Disabled).await;
    let off = revenue_counts(t).await;
    force_state(t, "revenue", PluginState::Maintenance).await;
    drain(t, 10).await;
    assert_eq!(revenue_counts(t).await, off);
}

// ------------------------------------------------------------------------------ purge

async fn graph_entity(t: &TestApp) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility, \
         data_class) VALUES ($1, 'stripe:toucan:cus_PL7Acme01', 'revenue', 'customer', \
         'toucan cus_PL7Acme01', 'org', 'revenue')",
    )
    .bind(id)
    .execute(t.test.admin())
    .await
    .unwrap();
    id
}

async fn queue_revenue_job(t: &TestApp, kind: &str) {
    let jobs = t.app.platform.late_jobs.get().unwrap();
    let cx = Ctx::system("test", t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_revenue::SCHEMA, &cx)
        .await
        .unwrap();
    jobs.enqueue(&mut tx, JobDraft::new(kind, &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn the_real_purge_handler_deletes_rows_archive_and_graph_content_and_keeps_the_ledger() {
    let w = world().await;
    let t = &w.api.t;
    let entity = graph_entity(t).await;
    w.store.put_object(BUCKET, ARCHIVE_KEY, b"first".to_vec());
    queue_revenue_job(t, "revenue.drift_sweep").await;
    queue_revenue_job(t, "revenue.catalog_refetch").await;
    force_state(t, "revenue", PluginState::Maintenance).await;

    let view = purge(t).await.expect(
        "the real handler (today the plugin has none and answers plugin_purge_unsupported)",
    );
    assert_eq!(view.state, PluginState::Purged);
    assert_eq!(state_of(t, "revenue").await, "purged");

    // Every table is empty except the declared keepers.
    for (table, n) in revenue_counts(t).await {
        if !KEPT.contains(&table.as_str()) {
            assert_eq!(n, 0, "revenue.{table} still has rows");
        }
    }
    // The raw archive bucket has no object.
    assert!(
        w.store.keys(BUCKET).is_empty(),
        "{:?}",
        w.store.keys(BUCKET)
    );
    // Graph content is gone, the tombstone stays.
    let tombstone: (String, String) =
        sqlx::query_as("SELECT state, title FROM graph.entity WHERE id = $1")
            .bind(entity)
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(tombstone, ("purged".to_owned(), String::new()));
    // No queued Revenue job or search document remains, and the gate keeps the rest idle.
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM jobs.job WHERE kind LIKE 'revenue.%' \
             AND state IN ('available', 'retryable', 'running')"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM search.document WHERE module = 'revenue'"
        )
        .await,
        0
    );
    // A job of the kind queued anyway does not run while purged.
    queue_revenue_job(t, "revenue.drift_sweep").await;
    drain(t, 10).await;
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM jobs.job WHERE kind = 'revenue.drift_sweep' \
             AND state = 'completed'"
        )
        .await,
        0,
        "a Revenue job ran in purged"
    );
    n1_check::assert_the_previous_release_starts(&t.test, "revenue").await;
}

#[tokio::test]
async fn a_repeated_purge_is_idempotent_and_the_service_answers_not_in_maintenance_when_purged() {
    let w = world().await;
    let t = &w.api.t;
    w.store.put_object(BUCKET, ARCHIVE_KEY, b"first".to_vec());
    purge_ok(t).await;
    // Maintenance again (an operator retry after a half-finished run): the handler runs again
    // over nothing and succeeds.
    purge_ok(t).await;
    // The service on a purged plugin keeps answering plugin_not_in_maintenance.
    assert_eq!(purge(t).await.unwrap_err(), PluginsError::NotInMaintenance);
    let (status, _, body) = w
        .api
        .call(
            Some(&w.api.maya),
            "POST",
            "/api/v1/plugins/revenue:purge",
            Some(&json!({"confirm": "revenue"})),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["module_code"], "plugin_not_in_maintenance", "{body}");
}

#[tokio::test]
async fn a_purge_that_fails_in_the_object_store_stays_in_maintenance_and_the_retry_finishes() {
    let w = world().await;
    let t = &w.api.t;
    w.store.put_object(BUCKET, ARCHIVE_KEY, b"first".to_vec());
    w.store.put_object(
        BUCKET,
        "stripe/toucan/2026/10/20/14/invoices-0193.ndjson.zst",
        b"x".to_vec(),
    );
    force_state(t, "revenue", PluginState::Maintenance).await;
    w.store.fail_deletes(true);
    assert_eq!(
        purge(t).await.unwrap_err(),
        PluginsError::PurgeFailed,
        "(today: plugin_purge_unsupported)"
    );
    assert_eq!(state_of(t, "revenue").await, "maintenance");
    assert_eq!(w.store.keys(BUCKET).len(), 2, "nothing was claimed deleted");

    w.store.fail_deletes(false);
    let view = purge(t).await.unwrap();
    assert_eq!(view.state, PluginState::Purged);
    assert!(w.store.keys(BUCKET).is_empty());
}

#[tokio::test]
async fn without_a_clickhouse_configuration_a_purge_of_a_provisioned_warehouse_stays_in_maintenance()
 {
    let w = world().await;
    let t = &w.api.t;
    connect_stripe(&w).await;
    let _ = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db()).await;
    assert_eq!(count(t, "SELECT count(*) FROM revenue.source").await, 1);
    w.store.put_object(BUCKET, ARCHIVE_KEY, b"first".to_vec());
    force_state(t, "revenue", PluginState::Maintenance).await;

    // The test world has no `[clickhouse]` section: a missing configuration is not a deletion.
    assert_eq!(
        purge(t).await.unwrap_err(),
        PluginsError::PurgeFailed,
        "(today: plugin_purge_unsupported)"
    );
    assert_eq!(state_of(t, "revenue").await, "maintenance");
    assert_eq!(count(t, "SELECT count(*) FROM revenue.source").await, 1);
    assert_eq!(w.store.keys(BUCKET).len(), 1, "no later step ran");
}

#[tokio::test]
async fn a_revenue_job_still_running_fails_the_purge_until_it_ends() {
    let w = world().await;
    let t = &w.api.t;
    queue_revenue_job(t, "revenue.fetch").await;
    // The fetch is paused in its provider call: claimed and running.
    sqlx::query("UPDATE jobs.job SET state = 'running', attempt = 1 WHERE kind = 'revenue.fetch'")
        .execute(t.test.admin())
        .await
        .unwrap();
    force_state(t, "revenue", PluginState::Maintenance).await;
    assert_eq!(
        purge(t).await.unwrap_err(),
        PluginsError::PurgeFailed,
        "jobs running (today: plugin_purge_unsupported)"
    );
    assert_eq!(state_of(t, "revenue").await, "maintenance");

    sqlx::query("UPDATE jobs.job SET state = 'completed' WHERE kind = 'revenue.fetch'")
        .execute(t.test.admin())
        .await
        .unwrap();
    assert_eq!(purge(t).await.unwrap().state, PluginState::Purged);
}

// ------------------------------------------------------------------------------ refusals

fn identifiers() -> SubjectIdentifiers {
    SubjectIdentifiers {
        kind: SubjectKind::ExternalPerson,
        user_ids: vec![],
        emails: vec!["rowan.vale@wrapt.example".to_owned()],
        names: vec![],
        handles: vec![],
        person_refs: vec![],
        visitor_ids: vec![],
        stripe_customer_ids: vec!["cus_PL7Acme01".to_owned()],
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
                subject_kind: SubjectKind::ExternalPerson,
                identifiers: identifiers(),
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

async fn blockers(t: &TestApp) -> Vec<PurgeBlocker> {
    match purge(t).await {
        Err(PluginsError::PurgeBlocked(b)) => b,
        other => panic!("expected a blocked purge, got {other:?}"),
    }
}

async fn run_request(t: &TestApp, id: Uuid) {
    t.app.platform.privacy.verify(&admin(t), id).await.unwrap();
    drain(t, 30).await;
}

#[tokio::test]
async fn the_three_refusals_apply_on_the_real_handler() {
    let w = world().await;
    let t = &w.api.t;
    w.store.put_object(BUCKET, ARCHIVE_KEY, b"first".to_vec());
    force_state(t, "revenue", PluginState::Maintenance).await;

    // 1. An open privacy request.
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

    // 2. A legal hold on a Stripe customer entity.
    graph_entity(t).await;
    let hold = t
        .app
        .platform
        .privacy
        .place_hold(&admin(t), "stripe:toucan:cus_PL7Acme01", "litigation")
        .await
        .unwrap();
    assert!(
        blockers(t)
            .await
            .iter()
            .any(|b| matches!(b, PurgeBlocker::LegalHold { count: 1 }))
    );
    t.app
        .platform
        .privacy
        .release_hold(&admin(t), hold.id, "case closed")
        .await
        .unwrap();

    // 3. A finished erasure whose Revenue task still waits for an external deletion.
    let done = intake(t).await;
    run_request(t, done).await;
    sqlx::query(
        "UPDATE privacy.request_task SET status = 'waiting' \
         WHERE request_id = $1 AND module = 'revenue'",
    )
    .bind(done)
    .execute(t.test.admin())
    .await
    .unwrap();
    assert!(blockers(t).await.iter().any(|b| matches!(
        b,
        PurgeBlocker::PendingExternalDeletion { store, count: 1 } if store == "revenue"
    )));
    assert_eq!(state_of(t, "revenue").await, "maintenance");
    assert_eq!(w.store.keys(BUCKET).len(), 1, "a refusal deletes nothing");

    sqlx::query(
        "UPDATE privacy.request_task SET status = 'done' \
         WHERE request_id = $1 AND module = 'revenue'",
    )
    .bind(done)
    .execute(t.test.admin())
    .await
    .unwrap();
    assert_eq!(purge(t).await.unwrap().state, PluginState::Purged);
}

#[tokio::test]
async fn a_privacy_erasure_still_runs_and_completes_for_a_purged_revenue() {
    let w = world().await;
    let t = &w.api.t;
    purge_ok(t).await;
    let id = intake(t).await;
    run_request(t, id).await;
    let status: String = sqlx::query_scalar("SELECT status FROM privacy.request WHERE id = $1")
        .bind(id)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(
        status, "completed",
        "the purge fence does not stop an erasure"
    );
    let task: String = sqlx::query_scalar(
        "SELECT status FROM privacy.request_task WHERE request_id = $1 AND module = 'revenue'",
    )
    .bind(id)
    .fetch_one(t.test.admin())
    .await
    .expect("Revenue's privacy handler keeps its task in every state");
    assert_eq!(task, "done");
}

// ------------------------------------------------------------------------------ the fence

#[tokio::test]
async fn enabling_revenue_again_clears_the_purge_fence_before_the_gate_opens() {
    let w = world().await;
    let t = &w.api.t;
    force_state(t, "revenue", PluginState::Maintenance).await;
    // A purge that failed half way leaves the fence set.
    sqlx::query(
        "INSERT INTO revenue.purge_fence (id, purging_since) VALUES (true, now()) \
         ON CONFLICT (id) DO UPDATE SET purging_since = now()",
    )
    .execute(t.test.admin())
    .await
    .expect("the fence table exists (PL7 T3)");
    let view = t
        .app
        .platform
        .plugins
        .enable(&admin(t), "revenue")
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Enabled);
    let gate = &t.app.platform.plugin_gate;
    let mut waited = 0;
    while !gate.module_enabled("revenue") && waited < 100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        waited += 1;
    }
    assert!(gate.module_enabled("revenue"), "the gate opened");
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM revenue.purge_fence WHERE purging_since IS NOT NULL"
        )
        .await,
        0,
        "the fence is clear once the gate is open"
    );
}

#[tokio::test]
async fn a_paused_enable_does_not_reopen_the_gate_or_clear_the_fence_after_a_remove_and_a_purge() {
    use tokio::sync::Notify;
    let w = world().await;
    let t = &w.api.t;
    force_state(t, "revenue", PluginState::Maintenance).await;
    let gate = &t.app.platform.plugin_gate;
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    {
        let (entered, release) = (entered.clone(), release.clone());
        gate.wrap_enable("revenue", move |inner| {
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
    plugins.enable(&admin(t), "revenue").await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), entered.notified())
        .await
        .expect("the enable step started");
    plugins.disable(&admin(t), "revenue").await.unwrap();
    plugins.remove(&admin(t), "revenue").await.unwrap();
    let view = plugins
        .purge(&admin(t), "revenue", "revenue")
        .await
        .expect("the real purge handler");
    assert_eq!(view.state, PluginState::Purged);
    assert!(!gate.module_enabled("revenue"));

    release.notify_one();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!gate.module_enabled("revenue"), "the gate stays closed");
    assert_eq!(state_of(t, "revenue").await, "purged");
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM revenue.purge_fence WHERE purging_since IS NOT NULL"
        )
        .await,
        1,
        "the stale enable did not clear the purge fence"
    );
}

#[tokio::test]
async fn a_set_purge_fence_stops_a_stripe_delivery_and_the_jobs_from_writing() {
    let w = world().await;
    let t = &w.api.t;
    let path = connect_stripe(&w).await;
    let _ = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db()).await;
    // The fence is set as the purge sets it while the plugin is still `enabled` for the gate (the
    // gate's refresh may lag a purge on another process): nothing may be written.
    sqlx::query(
        "INSERT INTO revenue.purge_fence (id, purging_since) VALUES (true, now()) \
         ON CONFLICT (id) DO UPDATE SET purging_since = now()",
    )
    .execute(t.test.admin())
    .await
    .expect("the fence table exists (PL7 T3)");
    let before = revenue_counts(t).await;
    assert_eq!(deliver(&w, &path, "evt_PL7Fenced01").await, 202);
    drain(t, 40).await;
    assert_eq!(
        revenue_counts(t).await,
        before,
        "no Revenue write after the fence (receive, fetch, backfill, mapping)"
    );
}

#[tokio::test]
async fn a_second_purge_attempt_restamps_the_fence() {
    let w = world().await;
    let t = &w.api.t;
    w.store.put_object(BUCKET, ARCHIVE_KEY, b"first".to_vec());
    force_state(t, "revenue", PluginState::Maintenance).await;
    w.store.fail_deletes(true);
    let stamp = || async {
        let ts: wrapt_core::Timestamp =
            sqlx::query_scalar("SELECT purging_since FROM revenue.purge_fence")
                .fetch_one(t.test.admin())
                .await
                .unwrap();
        ts
    };
    assert_eq!(purge(t).await.unwrap_err(), PluginsError::PurgeFailed);
    let t1 = stamp().await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert_eq!(purge(t).await.unwrap_err(), PluginsError::PurgeFailed);
    let t2 = stamp().await;
    assert!(
        t2.as_jiff() > t1.as_jiff(),
        "a retried purge advances the fence time"
    );
}
