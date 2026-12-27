//! Product Analytics as a removable plugin through the composed app (PL7 plan T1): with the
//! plugin `disabled`, in `maintenance` and `purged` its routes answer 404 `plugin_unavailable`
//! and its MCP tools are absent while Analytics, the CRM, A/B, Revenue, the Inbox and the shell
//! keep working; the plugin is `removable`; a purge empties the three `product.*` tables, takes
//! the `dashboard:` entities out of the graph, cancels its queued jobs and keeps Analytics' data,
//! the `product` outbox rows (Analytics' account events) and the settings; a running job fails
//! the purge while the fence keeps every write path out; a write held inside the fence (the
//! consumer's CRM call, the usage publish) makes the purge wait; the previous release's start-up
//! check still passes. Needs `WRAPT_TEST_DATABASE_URL`; no ClickHouse (`clickhouse = None`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::n1_check;
use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use axum::http::StatusCode;
use serde_json::{Value, json};
use support::integrations::Api;
use support::mcp::{list, pat, tool_names};
use support::{MAYA, TestApp, send, session_cx};
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_jobs::JobDraft;
use wrapt_plugins_api::{PluginState, PluginsError, PluginsService};
use wrapt_product_api::{CreateDashboard, ProductError, ProductService};

const HOST: &str = "localhost:5173";
const STATES: [PluginState; 3] = [
    PluginState::Disabled,
    PluginState::Maintenance,
    PluginState::Purged,
];
const PLUGIN: &str = "product-analytics";

/// Every table of the `product` schema (the purge empties them; `purge_fence` is not data).
const PRODUCT_TABLES: [&str; 3] = ["dashboard_card", "dashboard", "saved_insight"];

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

async fn count(t: &TestApp, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

async fn ok(api: &Api, verb: &str, uri: &str, body: Option<&Value>, want: u16) -> Value {
    let (status, _, value) = api.call(Some(&api.maya), verb, uri, body).await;
    assert_eq!(status, want, "{verb} {uri}: {value}");
    value
}

async fn tool_list(api: &Api) -> Vec<String> {
    let token = pat(&api.t, MAYA).await;
    let res = send(&api.app, list(HOST, Some(&token)), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    tool_names(&support::body_json(res).await)
}

fn funnel() -> Value {
    json!({
        "kind": "funnel",
        "steps": [{"event": "signed_up"}, {"event": "repo_connected"}],
        "window": "30d", "unit": "account", "order": "ordered",
        "range": {"last": "30d"}, "namespace": "toucan",
    })
}

/// An app with the analytics property `shop` (namespace `toucan`), a catalog metric with
/// `source = product`, a dashboard with a metric and an insight card, a saved insight, and an
/// unpublished Analytics event (`product.event_definition.created`) in the outbox.
async fn world() -> Api {
    let api = Api::new(&[]).await;
    ok(
        &api,
        "POST",
        "/api/v1/analytics/properties",
        Some(
            &json!({"slug": "shop", "name": "Fictional shop", "kind": "web",
            "namespace": "toucan", "hosts": [{"host": "www.shop.example"}]}),
        ),
        201,
    )
    .await;
    let metric = ok(
        &api,
        "POST",
        "/api/v1/analytics/catalog/metrics",
        Some(&json!({"spec": {
            "slug": "weekly_active_workspaces", "name": "Weekly active workspaces",
            "source": "product", "namespace": "toucan", "type": "unique", "unit": "account",
            "event": "workspace_created", "grain": "week"}})),
        201,
    )
    .await;
    let key = metric["key"].as_str().unwrap().to_owned();
    let insight = ok(
        &api,
        "POST",
        "/api/v1/product/insights",
        Some(
            &json!({"name": "Activation funnel", "kind": "funnel", "query": funnel(),
                     "namespace": "toucan"}),
        ),
        201,
    )
    .await;
    let insight_id = insight["id"].as_str().unwrap().to_owned();
    ok(
        &api,
        "POST",
        "/api/v1/product/dashboards",
        Some(&json!({"name": "Product health", "slug": "product-health",
                     "namespace": "toucan", "description": "", "notes_md": "",
                     "cards": [{"kind": "metric", "metric_key": key},
                               {"kind": "insight", "insight_id": insight_id}]})),
        201,
    )
    .await;
    // An event definition by an authorized human emits `product.event_definition.created`,
    // Analytics' event: it must survive a Product purge.
    ok(
        &api,
        "POST",
        "/api/v1/analytics/catalog/events",
        Some(&json!({"namespace": "toucan", "name": "workspace_created",
                     "description": "A fictional event", "status": "active",
                     "task": "T-7", "properties": []})),
        201,
    )
    .await;
    api
}

#[tokio::test]
async fn product_analytics_is_unavailable_and_the_other_modules_work_in_every_state_but_enabled() {
    let api = world().await;
    ok(&api, "GET", "/api/v1/product/dashboards", None, 200).await;
    assert!(
        tool_list(&api)
            .await
            .iter()
            .any(|n| n.starts_with("product")),
        "enabled: the product tools are listed"
    );

    for (i, state) in STATES.into_iter().enumerate() {
        force_state(&api.t, PLUGIN, state).await;
        let at = format!("{state:?}");
        // The analytics routes are rate limited per principal (5 a second, wall clock).
        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
        for route in [
            "/api/v1/product/dashboards",
            "/api/v1/product/insights",
            "/api/v1/product/workspaces",
        ] {
            let (status, _, body) = api.call(Some(&api.maya), "GET", route, None).await;
            assert_eq!(status, 404, "{at} {route}: {body}");
            assert_eq!(body["module_code"], "plugin_unavailable", "{at}: {body}");
        }
        let names = tool_list(&api).await;
        assert!(
            names.iter().all(|n| !n.starts_with("product")),
            "{at}: {names:?}"
        );

        // Analytics keeps its product-source metrics and the human event-definition write.
        let catalog = ok(&api, "GET", "/api/v1/analytics/catalog/metrics", None, 200).await;
        assert!(
            catalog["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["source"] == "product"),
            "{at}: {catalog}"
        );
        ok(
            &api,
            "POST",
            "/api/v1/analytics/catalog/metrics",
            Some(&json!({"spec": {
                "slug": format!("another_{i}"), "name": "Another", "source": "product",
                "namespace": "toucan", "type": "unique", "unit": "account",
                "event": "workspace_created", "grain": "week"}})),
            201,
        )
        .await;
        ok(
            &api,
            "POST",
            "/api/v1/analytics/catalog/events",
            Some(&json!({"namespace": "toucan", "name": format!("event_{i}"),
                         "description": "A fictional event", "status": "active",
                         "task": "T-7", "properties": []})),
            201,
        )
        .await;
        ok(&api, "GET", "/api/v1/analytics/properties/shop", None, 200).await;

        // The other modules: A/B, Revenue, the CRM, the Inbox and the shell.
        ok(&api, "GET", "/api/v1/ab/flags", None, 200).await;
        // Revenue answers for itself (this fixture holds no revenue data class): never as an
        // unavailable plugin.
        let (status, _, body) = api
            .call(Some(&api.maya), "GET", "/api/v1/revenue/sources", None)
            .await;
        assert_ne!(
            body["module_code"], "plugin_unavailable",
            "{at}: {status} {body}"
        );
        assert_ne!(status, 404, "{at}: {body}");
        let company = ok(
            &api,
            "POST",
            "/api/v1/companies",
            Some(&json!({"name": format!("Acme {i} Example")})),
            201,
        )
        .await;
        let key = company["key"].as_str().unwrap().to_owned();
        let timeline = ok(
            &api,
            "GET",
            &format!("/api/v1/companies/{key}/timeline"),
            None,
            200,
        )
        .await;
        assert!(timeline["items"].is_array(), "{at}: {timeline}");
        ok(&api, "GET", "/api/v1/inbox/items", None, 200).await;
        ok(&api, "GET", "/api/v1/inbox/counts", None, 200).await;
        ok(&api, "GET", "/api/v1/bootstrap", None, 200).await;
    }
}

#[tokio::test]
async fn the_tracking_alert_is_still_delivered_to_the_inbox_while_product_analytics_is_off() {
    let api = world().await;
    let t = &api.t;
    force_state(t, PLUGIN, PluginState::Disabled).await;
    let p = &t.app.platform;
    let payload = json!({"namespace": "toucan", "event": "workspace_created", "kind": "volume",
        "observed": 0, "expected": 40.0, "window_start": "2026-10-20T08:00:00Z",
        "window_end": "2026-10-20T10:00:00Z", "recipients": [MAYA.as_uuid()]});
    let cx = Ctx::system("test", t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_analytics::SCHEMA, &cx)
        .await
        .unwrap();
    let draft = wrapt_events::EventDraft::new(
        "product.tracking.health_degraded",
        wrapt_events::Subject {
            reference: wrapt_core::refs::Ref::External(
                wrapt_core::refs::ExternalRef::new("product", "tracking-toucan-x").unwrap(),
            ),
            id: uuid::Uuid::now_v7(),
            version: None,
        },
        &payload,
        wrapt_events::AclSnapshot::org(),
    )
    .unwrap();
    p.events.emit(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
    wrapt_testkit::events::drain(&p.events, t.test.db())
        .await
        .unwrap();
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM shell.inbox_item WHERE type_id = 'product.tracking_degraded'"
        )
        .await,
        1,
        "Analytics' alert reaches the Inbox with Product Analytics off"
    );
    ok(&api, "GET", "/api/v1/inbox/items", None, 200).await;
}

async fn purge(api: &Api) {
    let t = &api.t;
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let view = t
        .app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
        .unwrap_or_else(|e| panic!("the purge failed: {e:?}"));
    assert_eq!(view.state, PluginState::Purged);
}

async fn enqueue(api: &Api, kind: &str) {
    let t = &api.t;
    let jobs = t.app.platform.late_jobs.get().unwrap();
    let cx = Ctx::system("test", t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_product::SCHEMA, &cx)
        .await
        .unwrap();
    jobs.enqueue(&mut tx, JobDraft::new(kind, &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

const DASHBOARD_ENTITIES: &str = "SELECT count(*) FROM graph.entity \
     WHERE external_key LIKE 'dashboard:%' AND state <> 'purged'";

#[tokio::test]
async fn a_purge_empties_the_product_tables_and_the_graph_and_keeps_analytics_and_the_outbox() {
    let api = world().await;
    let t = &api.t;
    enqueue(&api, "product.account_usage_daily").await;
    enqueue(&api, "product.project_backfill").await;
    for table in PRODUCT_TABLES {
        assert!(
            count(t, &format!("SELECT count(*) FROM product.{table}")).await > 0,
            "product.{table} starts with a row"
        );
    }
    assert_eq!(count(t, DASHBOARD_ENTITIES).await, 1);
    let outbox = "SELECT count(*) FROM events.outbox WHERE module = 'product' AND feed_seq IS NULL";
    let before = count(t, outbox).await;
    assert!(before > 0, "the event definition left an unpublished event");
    let metrics = count(
        t,
        "SELECT count(*) FROM analytics.metric WHERE source = 'product'",
    )
    .await;
    assert!(metrics > 0);
    let settings = count(t, "SELECT count(*) FROM settings.value").await;

    purge(&api).await;
    for table in PRODUCT_TABLES {
        assert_eq!(
            count(t, &format!("SELECT count(*) FROM product.{table}")).await,
            0,
            "product.{table}"
        );
    }
    assert_eq!(count(t, DASHBOARD_ENTITIES).await, 0, "the entities left");
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM jobs.job WHERE kind LIKE 'product.%' \
             AND state IN ('available', 'retryable')"
        )
        .await,
        0
    );
    // Analytics' own data, its events in the outbox and the settings survive.
    assert_eq!(
        count(t, outbox).await,
        before,
        "Analytics' outbox rows stay"
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM analytics.metric WHERE source = 'product'"
        )
        .await,
        metrics
    );
    assert_eq!(
        count(t, "SELECT count(*) FROM settings.value").await,
        settings
    );
    ok(&api, "GET", "/api/v1/analytics/catalog/metrics", None, 200).await;
    n1_check::assert_the_previous_release_starts(&t.test, "product").await;
}

#[tokio::test]
async fn a_purge_is_idempotent_and_a_repeat_on_a_purged_plugin_is_refused() {
    let api = world().await;
    let t = &api.t;
    purge(&api).await;
    // Again, from maintenance: the same handler finds nothing to do.
    purge(&api).await;
    let err = t
        .app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
        .unwrap_err();
    assert_eq!(err, PluginsError::NotInMaintenance);
}

/// Marks the queued job of `kind` as running, the way a worker holds it.
async fn make_running(api: &Api, kind: &str) {
    enqueue(api, kind).await;
    sqlx::query("UPDATE jobs.job SET state = 'running' WHERE kind = $1")
        .bind(kind)
        .execute(api.t.test.admin())
        .await
        .unwrap();
}

fn new_dashboard(slug: &str) -> CreateDashboard {
    CreateDashboard {
        slug: Some(slug.to_owned()),
        name: slug.to_owned(),
        description: String::new(),
        notes_md: String::new(),
        namespace: "toucan".to_owned(),
        cards: Vec::new(),
    }
}

/// Counts the usage publishes that reach Analytics, optionally pausing inside the call.
struct Usage {
    inner: Arc<dyn wrapt_analytics_api::UsagePublisher>,
    calls: AtomicU32,
    entered: Option<tokio::sync::mpsc::UnboundedSender<()>>,
    release: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl wrapt_analytics_api::UsagePublisher for Usage {
    async fn publish_usage(
        &self,
        cx: &Ctx,
        day: wrapt_core::Date,
        rows: Vec<wrapt_analytics_api::AccountUsage>,
    ) -> Result<wrapt_analytics_api::UsagePublished, wrapt_analytics_api::AnalyticsError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(entered) = &self.entered {
            let _ = entered.send(());
            self.release.notified().await;
        }
        self.inner.publish_usage(cx, day, rows).await
    }
}

fn counting_usage(deps: &wrapt_product::ProductDeps) -> Arc<Usage> {
    Arc::new(Usage {
        inner: deps.usage.clone(),
        calls: AtomicU32::new(0),
        entered: None,
        release: Arc::default(),
    })
}

const FENCE_SET: &str = "SELECT count(*) FROM product.purge_fence WHERE purging_since IS NOT NULL";
const LEDGER: &str = "SELECT count(*) FROM analytics.usage_summary_day";

#[tokio::test]
async fn a_running_job_fails_the_purge_the_fence_stays_set_and_the_retry_succeeds() {
    let api = world().await;
    let t = &api.t;
    make_running(&api, "product.account_usage_daily").await;
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let err = t
        .app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
        .unwrap_err();
    assert!(
        matches!(err, PluginsError::PurgeFailed),
        "a running job fails the purge: {err:?}"
    );
    let state: String = sqlx::query_scalar("SELECT state FROM plugins.plugin WHERE id = $1")
        .bind(PLUGIN)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "maintenance");
    assert_eq!(count(t, FENCE_SET).await, 1, "the fence stays set");
    assert!(count(t, "SELECT count(*) FROM product.dashboard").await > 0);

    // The job ends; the admin retries and the purge goes through (the handler resumes).
    sqlx::query(
        "UPDATE jobs.job SET state = 'completed' WHERE kind = 'product.account_usage_daily'",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    let view = t
        .app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
    assert_eq!(count(t, "SELECT count(*) FROM product.dashboard").await, 0);
}

/// Sets or clears the purge fence directly (the plugin stays enabled: the fence alone must keep
/// the writes out, across processes and whatever the gate says).
async fn set_fence(t: &TestApp, on: bool) {
    sqlx::query(if on {
        "UPDATE product.purge_fence SET purging_since = now()"
    } else {
        "UPDATE product.purge_fence SET purging_since = NULL"
    })
    .execute(t.test.admin())
    .await
    .unwrap();
}

const DASHBOARDS: &str = "SELECT count(*) FROM product.dashboard";

#[tokio::test]
async fn a_fenced_dashboard_or_insight_write_is_refused_and_changes_nothing() {
    let api = world().await;
    let t = &api.t;
    let service = wrapt_product::service(wrapt_app::modules::product::deps(&t.app.platform));
    let cx = admin(t);
    let insights = "SELECT count(*) FROM product.saved_insight";
    let new_insight = || wrapt_product_api::CreateInsight {
        name: "Another funnel".to_owned(),
        kind: wrapt_product_api::InsightKind::Funnel,
        query: funnel(),
        namespace: "toucan".to_owned(),
    };
    // The control: with the fence open every write goes through.
    service
        .create_dashboard(&cx, new_dashboard("control"))
        .await
        .unwrap();
    service.create_insight(&cx, new_insight()).await.unwrap();
    let (dashboards, saved) = (count(t, DASHBOARDS).await, count(t, insights).await);

    set_fence(t, true).await;
    let late = service.create_dashboard(&cx, new_dashboard("late")).await;
    assert!(matches!(late, Err(ProductError::Disabled)), "{late:?}");
    let late = service
        .update_dashboard(
            &cx,
            "control",
            wrapt_product_api::UpdateDashboard {
                name: Some("Renamed".to_owned()),
                ..wrapt_product_api::UpdateDashboard::default()
            },
            None,
        )
        .await
        .map(|_| ());
    assert!(matches!(late, Err(ProductError::Disabled)), "{late:?}");
    let late = service
        .archive_dashboard(&cx, "control", None)
        .await
        .map(|_| ());
    assert!(matches!(late, Err(ProductError::Disabled)), "{late:?}");
    let late = service.create_insight(&cx, new_insight()).await.map(|_| ());
    assert!(matches!(late, Err(ProductError::Disabled)), "{late:?}");
    assert_eq!(count(t, DASHBOARDS).await, dashboards);
    assert_eq!(count(t, insights).await, saved);
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM product.dashboard WHERE name = 'Renamed'"
        )
        .await,
        0
    );
    // The route answers as for a module that is off, and reads still work.
    let (status, _, _) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/product/dashboards",
            Some(
                &json!({"name": "Via route", "slug": "via-route", "namespace": "toucan",
                         "description": "", "notes_md": "", "cards": []}),
            ),
        )
        .await;
    assert_ne!(status, 201);
    ok(&api, "GET", "/api/v1/product/dashboards", None, 200).await;
    set_fence(t, false).await;
    service
        .create_dashboard(&cx, new_dashboard("after"))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_fenced_usage_run_publishes_nothing() {
    let api = world().await;
    let t = &api.t;
    let deps = wrapt_app::modules::product::deps(&t.app.platform);
    let usage = counting_usage(&deps);
    let mut counted = deps.clone();
    counted.usage = usage.clone();
    let report = wrapt_product::run_account_usage(&counted, t.clock.clone())
        .await
        .unwrap();
    assert!(!report.skipped, "the control publish runs: {report:?}");
    assert_eq!(usage.calls.load(Ordering::SeqCst), 1);
    assert_eq!(count(t, LEDGER).await, 1, "and ledgers the day");
    sqlx::query("DELETE FROM analytics.usage_summary_day")
        .execute(t.test.admin())
        .await
        .unwrap();

    set_fence(t, true).await;
    let late = wrapt_product::run_account_usage(&counted, t.clock.clone()).await;
    assert!(
        matches!(late, Err(wrapt_analytics_api::AnalyticsError::Disabled)),
        "a fenced usage run is refused: {late:?}"
    );
    assert_eq!(usage.calls.load(Ordering::SeqCst), 1, "no second publish");
    assert_eq!(count(t, LEDGER).await, 0, "and no ledgered day");
}

#[tokio::test]
async fn a_fenced_project_backfill_writes_nothing() {
    let api = world().await;
    let t = &api.t;
    let deps = wrapt_app::modules::product::deps(&t.app.platform);
    let system = Ctx::system("test", t.clock.clone());
    wrapt_product::run_project_backfill(&deps, &system)
        .await
        .expect("the control backfill runs");
    set_fence(t, true).await;
    let late = wrapt_product::run_project_backfill(&deps, &system).await;
    assert!(matches!(late, Err(ProductError::Disabled)), "{late:?}");
}

#[tokio::test]
async fn a_failed_purge_then_enable_clears_the_fence() {
    let api = world().await;
    let t = &api.t;
    make_running(&api, "product.account_usage_daily").await;
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    t.app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
        .unwrap_err();
    assert_eq!(count(t, FENCE_SET).await, 1);
    t.app
        .platform
        .plugins
        .enable(&admin(t), PLUGIN)
        .await
        .unwrap();
    // The hook clears the fence on a spawned task and then opens the gate (bounded wait).
    let gate = &t.app.platform.plugin_gate;
    let mut waited = 0;
    while !gate.module_enabled("product") && waited < 100 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        waited += 1;
    }
    assert!(gate.module_enabled("product"), "the gate opened");
    assert_eq!(count(t, FENCE_SET).await, 0, "enable clears the fence");
    ok(&api, "GET", "/api/v1/product/dashboards", None, 200).await;
}

struct Stub(AtomicU32);

#[async_trait::async_trait]
impl wrapt_crm_api::SignalSource for Stub {
    fn name(&self) -> &'static str {
        "product_usage"
    }

    async fn web_days(
        &self,
        _cx: &Ctx,
        _companies: &[wrapt_crm_api::CompanyRange],
    ) -> Result<Vec<wrapt_crm_api::CompanyFact>, wrapt_crm_api::CrmError> {
        Ok(Vec::new())
    }

    async fn product_usage(
        &self,
        _cx: &Ctx,
        _accounts: &[wrapt_crm_api::AccountRange],
    ) -> Result<Vec<wrapt_crm_api::CompanyFact>, wrapt_crm_api::CrmError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn the_crm_does_not_read_the_product_source_while_product_analytics_is_not_enabled() {
    let api = world().await;
    let t = &api.t;
    let stub = Arc::new(Stub(AtomicU32::new(0)));
    let source = wrapt_app::modules::product::gated_signal_source(&t.app.platform, stub.clone());
    let cx = Ctx::system("test", t.clock.clone());
    let reads = || stub.0.load(Ordering::SeqCst);
    source.product_usage(&cx, &[]).await.unwrap();
    assert_eq!(reads(), 1, "enabled: the source is read");
    for state in STATES {
        force_state(t, PLUGIN, state).await;
        assert!(source.product_usage(&cx, &[]).await.unwrap().is_empty());
        assert_eq!(reads(), 1, "{state:?}: the source is skipped");
    }
}

struct StubAdoption;

#[async_trait::async_trait]
impl wrapt_projects_api::ModuleAdoption for StubAdoption {
    fn module(&self) -> &str {
        "product"
    }

    async fn project_adopted(&self) -> Result<bool, String> {
        Ok(false)
    }

    async fn count_unscoped(&self) -> Result<i64, String> {
        Ok(5)
    }
}

#[tokio::test]
async fn the_rollout_gate_sees_product_as_complete_while_it_is_not_enabled() {
    let api = world().await;
    let t = &api.t;
    let cell = Arc::new(std::sync::OnceLock::new());
    let adoption =
        wrapt_app::modules::product::gated_adoption(Arc::new(StubAdoption), cell.clone());
    assert!(cell.set(t.app.platform.plugin_gate.clone()).is_ok());
    assert!(!adoption.project_adopted().await.unwrap());
    assert_eq!(adoption.count_unscoped().await.unwrap(), 5);
    force_state(t, PLUGIN, PluginState::Disabled).await;
    assert!(adoption.project_adopted().await.unwrap());
    assert_eq!(adoption.count_unscoped().await.unwrap(), 0);
}

#[tokio::test]
async fn with_the_crm_off_product_keeps_working_and_its_consumer_is_held_with_its_cursor() {
    let api = world().await;
    let t = &api.t;
    let deps = wrapt_app::modules::product::deps(&t.app.platform);
    assert!(deps.companies.get().is_some());
    assert!(
        t.app
            .platform
            .plugin_gate
            .consumer_runs("product.company_signals")
    );
    force_state(t, "crm", PluginState::Disabled).await;
    let deps = wrapt_app::modules::product::deps(&t.app.platform);
    assert!(deps.companies.get().is_none(), "no company directory");
    assert!(
        !t.app
            .platform
            .plugin_gate
            .consumer_runs("product.company_signals"),
        "the consumer is held with its cursor"
    );
    // Product itself: dashboards, insights and workspaces work without company enrichment, and
    // the daily usage job still runs (it writes to Analytics only).
    ok(&api, "GET", "/api/v1/product/dashboards", None, 200).await;
    ok(&api, "GET", "/api/v1/product/insights", None, 200).await;
    ok(&api, "GET", "/api/v1/product/workspaces", None, 200).await;
    ok(
        &api,
        "POST",
        "/api/v1/product/dashboards",
        Some(
            &json!({"name": "Second", "slug": "second", "namespace": "toucan",
                     "description": "", "notes_md": "", "cards": []}),
        ),
        201,
    )
    .await;
    assert!(
        t.app
            .platform
            .plugin_gate
            .job_runs("product.account_usage_daily")
    );
    wrapt_product::run_account_usage(&deps, t.clock.clone())
        .await
        .unwrap();
    force_state(t, "crm", PluginState::Enabled).await;
    assert!(
        t.app
            .platform
            .plugin_gate
            .consumer_runs("product.company_signals")
    );
    let deps = wrapt_app::modules::product::deps(&t.app.platform);
    assert!(deps.companies.get().is_some());
}

// ------------------------------------------------------------------------- the consumer's call

/// Emits `product.account.created` for a fictional account, as Analytics does.
async fn emit_account_created(t: &TestApp, account: &str) {
    let payload = json!({"namespace": "toucan", "account_id": account, "name": "Acme One",
        "members": [{"email_domain": "acme.example", "is_admin": true}]});
    let cx = Ctx::system("test", t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_analytics::SCHEMA, &cx)
        .await
        .unwrap();
    let draft = wrapt_events::EventDraft::new(
        "product.account.created",
        wrapt_events::Subject {
            reference: wrapt_core::refs::Ref::External(
                wrapt_core::refs::ExternalRef::new("product", &format!("account-{account}"))
                    .unwrap(),
            ),
            id: uuid::Uuid::now_v7(),
            version: None,
        },
        &payload,
        wrapt_events::AclSnapshot::org(),
    )
    .unwrap();
    t.app.platform.events.emit(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
}

/// Publishes the outbox and runs the Product consumer once.
async fn run_consumer(t: &TestApp) -> wrapt_events::RunOutcome {
    let p = &t.app.platform;
    let cx = Ctx::system("test", t.clock.clone());
    let publisher = p.events.publisher(t.test.db().clone(), cx.clone());
    while publisher.publish_batch().await.unwrap().published > 0 {}
    p.events
        .consumer_runner("product.company_signals", t.test.db().clone(), cx)
        .expect("the consumer is registered")
        .run_once()
        .await
        .unwrap()
}

const CRM_ACCOUNTS: &str = "SELECT count(*) FROM crm.product_account";

#[tokio::test]
async fn a_purge_waits_for_the_consumers_crm_call_held_inside_the_fence() {
    let api = world().await;
    let t = &api.t;
    emit_account_created(t, "acme-1").await;
    // Hold the CRM's account table, so the consumer's `SignalFeed::apply` stops inside the call.
    let mut holder = t.test.admin().begin().await.unwrap();
    sqlx::query("LOCK TABLE crm.product_account IN ACCESS EXCLUSIVE MODE")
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
                .consumer_runner("product.company_signals", db, cx)
                .unwrap()
                .run_once()
                .await
        })
    };
    // Wait (bounded) until the call is blocked on the table lock.
    let mut blocked = 0;
    for _ in 0..100 {
        blocked = count(
            t,
            "SELECT count(*) FROM pg_stat_activity \
             WHERE wait_event_type = 'Lock' AND query LIKE '%crm.product_account%' \
               AND query NOT LIKE '%pg_stat_activity%'",
        )
        .await;
        if blocked > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(blocked > 0, "the consumer reached the CRM call");

    // The purge sets the fence, which waits for the held call.
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let plugins = t.app.platform.plugins.clone();
    let cx = admin(t);
    let purge = tokio::spawn(async move { plugins.purge(&cx, PLUGIN, PLUGIN).await });
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    assert!(!purge.is_finished(), "the purge waits for the held call");

    holder.commit().await.unwrap();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(30), consumer)
        .await
        .expect("the consumer finished")
        .unwrap()
        .unwrap();
    assert_eq!(outcome.handled, 1, "the admitted call completed");
    let view = tokio::time::timeout(std::time::Duration::from_secs(60), purge)
        .await
        .expect("the purge finished once the call ended")
        .unwrap()
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
    assert_eq!(count(t, CRM_ACCOUNTS).await, 1, "the CRM row is the CRM's");
}

#[tokio::test]
async fn a_fenced_delivery_is_deferred_without_burning_attempts_and_applies_once_the_fence_is_cleared()
 {
    let api = world().await;
    let t = &api.t;
    // The control: with the fence open the consumer applies the fact.
    emit_account_created(t, "acme-3").await;
    let outcome = run_consumer(t).await;
    assert_eq!(outcome.handled, 1, "{outcome:?}");
    assert_eq!(
        count(t, CRM_ACCOUNTS).await,
        1,
        "the control applies the fact"
    );

    set_fence(t, true).await;
    emit_account_created(t, "acme-4").await;
    // A fenced delivery is deferred: the cursor stays and no attempt is burned, however often it
    // is offered (more often than the consumer's attempts), so the event is never parked.
    for round in 0..8 {
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(10), run_consumer(t))
            .await
            .unwrap_or_else(|_| panic!("round {round}: the delivery was retried, not deferred"));
        assert_eq!(
            (outcome.handled, outcome.parked),
            (0, 0),
            "{round}: {outcome:?}"
        );
    }
    assert_eq!(
        count(t, CRM_ACCOUNTS).await,
        1,
        "nothing was applied under the fence"
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM events.dead_letter WHERE consumer = 'product.company_signals'"
        )
        .await,
        0,
        "nothing was parked"
    );

    set_fence(t, false).await;
    let outcome = run_consumer(t).await;
    assert_eq!(outcome.handled, 1, "the event was not lost: {outcome:?}");
    assert_eq!(count(t, CRM_ACCOUNTS).await, 2);
}

#[tokio::test]
async fn the_fence_hold_outlives_the_idle_in_transaction_timeout() {
    let api = world().await;
    let t = &api.t;
    let mut deps = wrapt_app::modules::product::deps(&t.app.platform);
    // A pool whose sessions end after one idle second in a transaction (the deployment default is
    // 30 s while a worker's call into another module may run for a minute).
    let options = t
        .test
        .connect_options()
        .options([("idle_in_transaction_session_timeout", "1000")]);
    let pool = wrapt_db::Db::pool_options(4, std::time::Duration::from_secs(10))
        .connect_with(options)
        .await
        .unwrap();
    deps.db = wrapt_db::Db::from_pool(pool, t.test.db().statement_timeout());
    let (entered_tx, mut entered) = tokio::sync::mpsc::unbounded_channel();
    let release = Arc::new(tokio::sync::Notify::new());
    deps.usage = Arc::new(Usage {
        inner: deps.usage.clone(),
        calls: AtomicU32::new(0),
        entered: Some(entered_tx),
        release: release.clone(),
    });
    let clock = t.clock.clone();
    let run = tokio::spawn(async move { wrapt_product::run_account_usage(&deps, clock).await });
    tokio::time::timeout(std::time::Duration::from_secs(30), entered.recv())
        .await
        .expect("the run reached the publish")
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(3000)).await;
    let taken = sqlx::query("SELECT 1 FROM product.purge_fence WHERE id FOR UPDATE NOWAIT")
        .execute(t.test.admin())
        .await;
    assert!(
        taken.is_err(),
        "the held call still holds the fence row after the idle timeout"
    );
    release.notify_one();
    let report = tokio::time::timeout(std::time::Duration::from_secs(30), run)
        .await
        .expect("the run finished")
        .unwrap()
        .unwrap();
    assert!(!report.skipped, "{report:?}");
}

#[tokio::test]
async fn a_purge_waits_for_the_usage_publish_held_inside_the_fence() {
    let api = world().await;
    let t = &api.t;
    let deps = wrapt_app::modules::product::deps(&t.app.platform);
    let (entered_tx, mut entered) = tokio::sync::mpsc::unbounded_channel();
    let release = Arc::new(tokio::sync::Notify::new());
    let usage = Arc::new(Usage {
        inner: deps.usage.clone(),
        calls: AtomicU32::new(0),
        entered: Some(entered_tx),
        release: release.clone(),
    });
    let mut held = deps.clone();
    held.usage = usage.clone();
    let clock = t.clock.clone();
    let run_deps = held.clone();
    let run = tokio::spawn(async move { wrapt_product::run_account_usage(&run_deps, clock).await });
    tokio::time::timeout(std::time::Duration::from_secs(30), entered.recv())
        .await
        .expect("the run reached the publish")
        .unwrap();

    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let plugins = t.app.platform.plugins.clone();
    let cx = admin(t);
    let purge = tokio::spawn(async move { plugins.purge(&cx, PLUGIN, PLUGIN).await });
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    assert!(!purge.is_finished(), "the purge waits for the held publish");

    release.notify_one();
    let report = tokio::time::timeout(std::time::Duration::from_secs(30), run)
        .await
        .expect("the run finished")
        .unwrap()
        .unwrap();
    assert!(
        !report.skipped,
        "the admitted publish completed: {report:?}"
    );
    let view = tokio::time::timeout(std::time::Duration::from_secs(60), purge)
        .await
        .expect("the purge finished once the publish ended")
        .unwrap()
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
}

async fn fence_time(t: &TestApp) -> wrapt_core::Timestamp {
    sqlx::query_scalar("SELECT purging_since FROM product.purge_fence")
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_second_purge_attempt_restamps_the_fence_and_a_stale_enable_cannot_clear_it() {
    let api = world().await;
    let t = &api.t;
    make_running(&api, "product.account_usage_daily").await;
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let attempt = || async {
        t.app
            .platform
            .plugins
            .purge(&admin(t), PLUGIN, PLUGIN)
            .await
            .unwrap_err()
    };
    assert!(matches!(attempt().await, PluginsError::PurgeFailed));
    let t1 = fence_time(t).await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert!(matches!(attempt().await, PluginsError::PurgeFailed));
    let t2 = fence_time(t).await;
    assert!(
        t2.as_jiff() > t1.as_jiff(),
        "a retried purge advances the fence time"
    );
    let deps = wrapt_app::modules::product::deps(&t.app.platform);
    let cx = admin(t);
    let between =
        wrapt_core::Timestamp::from_jiff(t1.as_jiff() + jiff::SignedDuration::from_millis(1));
    wrapt_product::clear_purge_fence_before(&deps, &cx, between)
        .await
        .unwrap();
    assert_eq!(
        count(t, FENCE_SET).await,
        1,
        "a stale enable leaves the restamped fence set"
    );
    let after =
        wrapt_core::Timestamp::from_jiff(t2.as_jiff() + jiff::SignedDuration::from_millis(1));
    wrapt_product::clear_purge_fence_before(&deps, &cx, after)
        .await
        .unwrap();
    assert_eq!(count(t, FENCE_SET).await, 0);
}
