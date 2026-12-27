//! Web Analytics as a removable plugin through the composed app (PL7 plan T1): with the plugin
//! `disabled`, in `maintenance` and `purged` its routes answer 404 `plugin_unavailable` and its
//! MCP tools are absent while Analytics, CRM, the Inbox and the shell keep working; the plugin
//! is `removable`; a purge empties every `web.*` table, cancels its queued jobs, drops its
//! unpublished outbox rows and keeps Analytics' own data; a running job fails the purge while
//! the fence keeps the job's writes out; the previous release's start-up check still passes.
//! Needs `WRAPT_TEST_DATABASE_URL`; no ClickHouse (the dev case `clickhouse = None`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::n1_check;
use crate::support;

use axum::http::StatusCode;
use serde_json::{Value, json};
use support::integrations::Api;
use support::mcp::{list, pat, tool_names};
use support::{MAYA, TestApp, send, session_cx};
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_jobs::JobDraft;
use wrapt_plugins_api::{PluginState, PluginsError, PluginsService};

const HOST: &str = "localhost:5173";
const STATES: [PluginState; 3] = [
    PluginState::Disabled,
    PluginState::Maintenance,
    PluginState::Purged,
];
const PLUGIN: &str = "web-analytics";

/// Every table of the `web` schema (the purge empties them; `purge_fence` and the settings
/// values are not data).
const WEB_TABLES: [&str; 11] = [
    "virtual_event",
    "goal",
    "goal_metric",
    "channel_rule_set",
    "channel_rules_active",
    "session_rebuild",
    "tracking_alert",
    "tool_request",
    "company_signal_state",
    "company_visit_day",
    "handoff_cursor",
];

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

/// An app with the property `shop`, a goal, a virtual event, a saved channel rule set and a row
/// in every other `web` table.
async fn world() -> Api {
    let api = Api::new_relaxed(&[]).await;
    ok(
        &api,
        "POST",
        "/api/v1/analytics/properties",
        Some(
            &json!({"slug": "shop", "name": "Fictional shop", "kind": "web",
            "hosts": [{"host": "www.shop.example"}]}),
        ),
        201,
    )
    .await;
    ok(
        &api,
        "POST",
        "/api/v1/web/properties/shop/goals",
        Some(
            &json!({"slug": "signed_up", "name": "Signed up", "kind": "path",
            "definition": {"pattern": "/welcome"}}),
        ),
        201,
    )
    .await;
    ok(
        &api,
        "POST",
        "/api/v1/web/properties/shop/virtual-events",
        Some(
            &json!({"slug": "billing_toggle", "name": "Billing toggle", "event": "$click",
            "rules": [{"field": "data_track", "op": "eq", "value": "billing-toggle"}]}),
        ),
        201,
    )
    .await;
    ok(
        &api,
        "POST",
        "/api/v1/web/properties/shop/channel-rules/versions",
        Some(&json!({"rules": [{"channel": "Partners", "when": [[
            {"field": "referrer_domain", "op": "domain_in", "values": ["partner.example"]}]]}]})),
        201,
    )
    .await;
    ok(
        &api,
        "POST",
        "/api/v1/web/properties/shop/session-rebuilds",
        Some(&json!({"from": "2026-10-01", "to": "2026-10-02"})),
        202,
    )
    .await;
    let t = &api.t;
    for sql in [
        "INSERT INTO web.tracking_alert (id, property_id, subject_kind, subject_slug, \
           current_count, baseline, opened_at) \
         VALUES (gen_random_uuid(), 1, 'goal', 'signed_up', 0, 10, now())",
        "INSERT INTO web.tool_request (actor_key, idempotency_key, tool, request_hash, result, \
           created_at) VALUES ('agent', 'k1', 'web.define_goal', 'h', '{}', now())",
        "INSERT INTO web.company_signal_state (property_id, company, last_signal_at, rule) \
         VALUES (1, 'acme.example', now(), 'pricing_views')",
        "INSERT INTO web.company_visit_day (day, \"rows\", emitted_at) \
         VALUES (current_date, 3, now())",
        "INSERT INTO web.goal_metric (goal_id, unit, metric_key, metric_version, match_hash, \
           created_at, updated_at) \
         SELECT id, 'visitor', 'MET-9999', 1, repeat('0', 64), now(), now() \
         FROM web.goal WHERE slug = 'signed_up'",
        "INSERT INTO web.handoff_cursor (name, seq, updated_at) VALUES ('identified', 7, now())",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(t.test.admin())
            .await
            .unwrap();
    }
    api
}

#[tokio::test]
async fn web_analytics_is_unavailable_and_the_other_modules_work_in_every_state_but_enabled() {
    let api = world().await;
    ok(&api, "GET", "/api/v1/web/properties/shop/goals", None, 200).await;
    assert!(
        tool_list(&api).await.iter().any(|n| n.starts_with("web")),
        "enabled: the web tools are listed"
    );

    for (i, state) in STATES.into_iter().enumerate() {
        force_state(&api.t, PLUGIN, state).await;
        let at = format!("{state:?}");
        for route in [
            "/api/v1/web/properties",
            "/api/v1/web/properties/shop/goals",
            "/api/v1/web/properties/shop/channel-rules",
        ] {
            let (status, _, body) = api.call(Some(&api.maya), "GET", route, None).await;
            assert_eq!(status, 404, "{at} {route}: {body}");
            assert_eq!(body["module_code"], "plugin_unavailable", "{at}: {body}");
        }
        let names = tool_list(&api).await;
        assert!(
            names.iter().all(|n| !n.starts_with("web")),
            "{at}: {names:?}"
        );

        // Other modules: Analytics, CRM, the Inbox and the shell.
        ok(
            &api,
            "POST",
            "/api/v1/analytics/properties",
            Some(
                &json!({"slug": format!("other-{i}"), "name": "Other", "kind": "web",
                "hosts": [{"host": format!("www.other-{i}.example")}]}),
            ),
            201,
        )
        .await;
        ok(&api, "GET", "/api/v1/analytics/properties/shop", None, 200).await;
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
    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_web::SCHEMA, &cx)
        .await
        .unwrap();
    jobs.enqueue(&mut tx, JobDraft::new(kind, &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_purge_empties_the_web_tables_the_jobs_and_the_outbox_and_keeps_analytics() {
    let api = world().await;
    let t = &api.t;
    enqueue(&api, "web.tracking_health").await;
    for table in WEB_TABLES {
        assert!(
            count(t, &format!("SELECT count(*) FROM web.{table}")).await > 0,
            "web.{table} starts with a row"
        );
    }
    assert!(
        count(
            t,
            "SELECT count(*) FROM events.outbox WHERE module = 'web' AND feed_seq IS NULL"
        )
        .await
            > 0,
        "the goal left unpublished events"
    );
    purge(&api).await;
    for table in WEB_TABLES {
        assert_eq!(
            count(t, &format!("SELECT count(*) FROM web.{table}")).await,
            0,
            "web.{table}"
        );
    }
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM jobs.job WHERE kind LIKE 'web.%' \
             AND state IN ('available', 'retryable')"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM events.outbox WHERE module = 'web' AND feed_seq IS NULL"
        )
        .await,
        0
    );
    // Analytics' own data survives, and its session rules fall back to the built-in set.
    ok(&api, "GET", "/api/v1/analytics/properties/shop", None, 200).await;
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM analytics.property WHERE slug = 'shop'"
        )
        .await,
        1
    );
    n1_check::assert_the_previous_release_starts(&t.test, "web").await;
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

#[tokio::test]
async fn a_running_job_fails_the_purge_the_fence_stops_its_writes_and_enable_clears_it() {
    let api = world().await;
    let t = &api.t;
    make_running(&api, "web.goal_metrics_sync").await;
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
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM web.purge_fence WHERE purging_since IS NOT NULL"
        )
        .await,
        1,
        "the fence stays set"
    );

    // The running job's late write. The fixture's mapping points at a metric that does not
    // exist; without it, a sync demonstrably writes catalog metrics and mappings. The first goal
    // is the unfenced control, the second one meets the fence.
    sqlx::query("DELETE FROM web.goal_metric")
        .execute(t.test.admin())
        .await
        .unwrap();
    let metrics = "SELECT count(*) FROM analytics.metric WHERE slug LIKE 'web_%'";
    let mappings = "SELECT count(*) FROM web.goal_metric";
    // The control runs with the fence cleared, as it was before the purge set it.
    sqlx::query("UPDATE web.purge_fence SET purging_since = NULL")
        .execute(t.test.admin())
        .await
        .unwrap();
    let deps = wrapt_app::modules::web::deps(&t.app.platform);
    let report = wrapt_web::sync_goal_metrics(&deps, t.clock.clone(), None)
        .await
        .unwrap();
    assert_eq!(report.created, 2, "the control sync creates the metrics");
    assert_eq!(count(t, mappings).await, 2, "and their mappings");
    assert_eq!(count(t, metrics).await, 2);
    // The goal routes are closed while the plugin is in maintenance: add the second goal as a row.
    sqlx::query(
        "INSERT INTO web.goal (id, property_id, slug, name, kind, definition, version, \
           created_at, updated_at, created_by, created_via, updated_by, updated_via) \
         SELECT gen_random_uuid(), property_id, 'second_goal', 'Second goal', kind, definition, \
           version, created_at, updated_at, created_by, created_via, updated_by, updated_via \
         FROM web.goal WHERE slug = 'signed_up'",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE web.purge_fence SET purging_since = now()")
        .execute(t.test.admin())
        .await
        .unwrap();
    let outcome = wrapt_web::sync_goal_metrics(&deps, t.clock.clone(), None).await;
    assert!(
        matches!(outcome, Err(wrapt_web_api::WebError::Disabled)),
        "a fenced sync is refused: {outcome:?}"
    );
    assert_eq!(
        count(t, mappings).await,
        2,
        "a fenced sync writes no mapping"
    );
    assert_eq!(count(t, metrics).await, 2, "and creates no catalog metric");

    // The job ends; the admin retries and the purge goes through.
    sqlx::query("UPDATE jobs.job SET state = 'completed' WHERE kind = 'web.goal_metrics_sync'")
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
}

#[tokio::test]
async fn a_failed_purge_then_enable_clears_the_fence() {
    let api = world().await;
    let t = &api.t;
    make_running(&api, "web.goal_metrics_sync").await;
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    t.app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
        .unwrap_err();
    t.app
        .platform
        .plugins
        .enable(&admin(t), PLUGIN)
        .await
        .unwrap();
    // The hook clears the fence on a spawned task and then opens the gate (bounded wait).
    let gate = &t.app.platform.plugin_gate;
    let mut waited = 0;
    while !gate.module_enabled("web") && waited < 100 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        waited += 1;
    }
    assert!(gate.module_enabled("web"), "the gate opened");
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM web.purge_fence WHERE purging_since IS NOT NULL"
        )
        .await,
        0,
        "enable clears the fence"
    );
    ok(&api, "GET", "/api/v1/web/properties/shop/goals", None, 200).await;
}

#[tokio::test]
async fn the_session_rules_fall_back_to_the_defaults_while_web_is_not_enabled() {
    let api = world().await;
    let t = &api.t;
    let p = &t.app.platform;
    let source = wrapt_app::modules::web::session_rules_source(p);
    let cx = Ctx::system("test", t.clock.clone());
    let property = wrapt_app::modules::web::deps(p)
        .properties
        .property(&cx, "shop")
        .await
        .unwrap();
    let id = property.id;
    let live = source.session_rules(id).await.unwrap();
    assert_eq!(live.goals.len(), 1, "enabled: Web's goals");
    assert_eq!(live.channels.version, 2, "enabled: the saved rule set");
    for state in STATES {
        force_state(t, PLUGIN, state).await;
        let rules = source.session_rules(id).await.unwrap();
        assert_eq!(
            rules,
            wrapt_analytics_api::SessionRules::default(),
            "{state:?}"
        );
    }
}

struct Stub(std::sync::atomic::AtomicU32);

#[async_trait::async_trait]
impl wrapt_crm_api::SignalSource for Stub {
    fn name(&self) -> &'static str {
        "web"
    }

    async fn web_days(
        &self,
        _cx: &Ctx,
        _companies: &[wrapt_crm_api::CompanyRange],
    ) -> Result<Vec<wrapt_crm_api::CompanyFact>, wrapt_crm_api::CrmError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Vec::new())
    }

    async fn product_usage(
        &self,
        _cx: &Ctx,
        _accounts: &[wrapt_crm_api::AccountRange],
    ) -> Result<Vec<wrapt_crm_api::CompanyFact>, wrapt_crm_api::CrmError> {
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn the_crm_does_not_read_the_web_source_while_web_is_not_enabled() {
    let api = world().await;
    let t = &api.t;
    let stub = std::sync::Arc::new(Stub(std::sync::atomic::AtomicU32::new(0)));
    let source = wrapt_app::modules::web::gated_signal_source(&t.app.platform, stub.clone());
    let cx = Ctx::system("test", t.clock.clone());
    let reads = || stub.0.load(std::sync::atomic::Ordering::SeqCst);
    source.web_days(&cx, &[]).await.unwrap();
    assert_eq!(reads(), 1, "enabled: the source is read");
    for state in STATES {
        force_state(t, PLUGIN, state).await;
        assert!(source.web_days(&cx, &[]).await.unwrap().is_empty());
        assert_eq!(reads(), 1, "{state:?}: the source is skipped");
    }
}

struct StubAdoption;

#[async_trait::async_trait]
impl wrapt_projects_api::ModuleAdoption for StubAdoption {
    fn module(&self) -> &str {
        "web"
    }

    async fn project_adopted(&self) -> Result<bool, String> {
        Ok(false)
    }

    async fn count_unscoped(&self) -> Result<i64, String> {
        Ok(5)
    }
}

#[tokio::test]
async fn the_rollout_gate_sees_web_as_complete_while_it_is_not_enabled() {
    let api = world().await;
    let t = &api.t;
    let cell = std::sync::Arc::new(std::sync::OnceLock::new());
    let adoption =
        wrapt_app::modules::web::gated_adoption(std::sync::Arc::new(StubAdoption), cell.clone());
    assert!(cell.set(t.app.platform.plugin_gate.clone()).is_ok());
    assert!(!adoption.project_adopted().await.unwrap());
    assert_eq!(adoption.count_unscoped().await.unwrap(), 5);
    force_state(t, PLUGIN, PluginState::Disabled).await;
    assert!(adoption.project_adopted().await.unwrap());
    assert_eq!(adoption.count_unscoped().await.unwrap(), 0);
}

#[tokio::test]
async fn with_the_crm_off_web_keeps_working_and_its_crm_work_is_held() {
    let api = world().await;
    let t = &api.t;
    let deps = wrapt_app::modules::web::deps(&t.app.platform);
    assert!(deps.web_intake.get().is_some() && deps.signal_feed.get().is_some());
    assert!(t.app.platform.plugin_gate.consumer_runs("web.crm_intake"));
    force_state(t, "crm", PluginState::Disabled).await;
    let deps = wrapt_app::modules::web::deps(&t.app.platform);
    assert!(deps.web_intake.get().is_none(), "the intake is unavailable");
    assert!(deps.signal_feed.get().is_none());
    assert!(deps.companies.get().is_none());
    // Since release R2 the intake consumer runs with the CRM off: a form creates its person
    // through the Directory, and the job itself holds a sign-up.
    assert!(t.app.platform.plugin_gate.consumer_runs("web.crm_intake"));
    assert!(t.app.platform.plugin_gate.job_runs("web.crm_intake"));
    assert!(
        !t.app
            .platform
            .plugin_gate
            .consumer_runs("web.company_signals"),
        "web.company_signals is held with its cursor"
    );
    assert!(
        t.app.platform.plugin_gate.consumer_runs("web.goal_metrics"),
        "the goal metrics consumer does not need the CRM"
    );
    // Web itself: goals and reads work.
    ok(
        &api,
        "POST",
        "/api/v1/web/properties/shop/goals",
        Some(
            &json!({"slug": "pricing", "name": "Pricing", "kind": "path",
            "definition": {"pattern": "/pricing"}}),
        ),
        201,
    )
    .await;
    ok(&api, "GET", "/api/v1/web/properties/shop/goals", None, 200).await;
    force_state(t, "crm", PluginState::Enabled).await;
    let deps = wrapt_app::modules::web::deps(&t.app.platform);
    assert!(deps.web_intake.get().is_some());
}

/// A catalog that stops inside `create` until released, so a test can hold a Web write call open
/// inside the purge fence.
struct PausingCatalog {
    inner: std::sync::Arc<dyn wrapt_analytics_api::CatalogService>,
    entered: tokio::sync::mpsc::UnboundedSender<()>,
    release: std::sync::Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl wrapt_analytics_api::CatalogService for PausingCatalog {
    async fn create(
        &self,
        cx: &Ctx,
        command: wrapt_analytics_api::CreateMetric,
    ) -> Result<wrapt_analytics_api::MetricView, wrapt_analytics_api::AnalyticsError> {
        let _ = self.entered.send(());
        self.release.notified().await;
        self.inner.create(cx, command).await
    }

    async fn new_version(
        &self,
        cx: &Ctx,
        key: &str,
        command: wrapt_analytics_api::NewMetricVersion,
        expected: wrapt_core::Version,
    ) -> Result<wrapt_analytics_api::MetricView, wrapt_analytics_api::AnalyticsError> {
        self.inner.new_version(cx, key, command, expected).await
    }

    async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: wrapt_analytics_api::UpdateMetric,
        expected: wrapt_core::Version,
    ) -> Result<wrapt_analytics_api::MetricView, wrapt_analytics_api::AnalyticsError> {
        self.inner.update(cx, key, patch, expected).await
    }

    async fn certify(
        &self,
        cx: &Ctx,
        key: &str,
        expected: wrapt_core::Version,
    ) -> Result<wrapt_analytics_api::MetricView, wrapt_analytics_api::AnalyticsError> {
        self.inner.certify(cx, key, expected).await
    }

    async fn deprecate(
        &self,
        cx: &Ctx,
        key: &str,
        expected: wrapt_core::Version,
    ) -> Result<wrapt_analytics_api::MetricView, wrapt_analytics_api::AnalyticsError> {
        self.inner.deprecate(cx, key, expected).await
    }

    async fn get(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<wrapt_analytics_api::MetricView, wrapt_analytics_api::AnalyticsError> {
        self.inner.get(cx, key).await
    }

    async fn list(
        &self,
        cx: &Ctx,
        filters: wrapt_analytics_api::ListMetrics,
    ) -> Result<wrapt_analytics_api::MetricList, wrapt_analytics_api::AnalyticsError> {
        self.inner.list(cx, filters).await
    }

    async fn versions(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Vec<wrapt_analytics_api::MetricVersionView>, wrapt_analytics_api::AnalyticsError>
    {
        self.inner.versions(cx, key).await
    }

    async fn version(
        &self,
        cx: &Ctx,
        key: &str,
        version: u32,
    ) -> Result<wrapt_analytics_api::MetricVersionView, wrapt_analytics_api::AnalyticsError> {
        self.inner.version(cx, key, version).await
    }
}

#[tokio::test]
async fn a_purge_waits_for_a_goal_metric_write_held_inside_the_fence_and_nothing_is_written_after()
{
    let api = world().await;
    let t = &api.t;
    sqlx::query("DELETE FROM web.goal_metric")
        .execute(t.test.admin())
        .await
        .unwrap();
    let (entered_tx, mut entered) = tokio::sync::mpsc::unbounded_channel();
    let release = std::sync::Arc::new(tokio::sync::Notify::new());
    let mut deps = wrapt_app::modules::web::deps(&t.app.platform);
    deps.catalog = std::sync::Arc::new(PausingCatalog {
        inner: deps.catalog.clone(),
        entered: entered_tx,
        release: release.clone(),
    });
    let clock = t.clock.clone();
    let sync_deps = deps.clone();
    let sync =
        tokio::spawn(async move { wrapt_web::sync_goal_metrics(&sync_deps, clock, None).await });
    tokio::time::timeout(std::time::Duration::from_secs(30), entered.recv())
        .await
        .expect("the sync reached the catalog write")
        .unwrap();

    // The purge sets the fence, which waits for the held call.
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let plugins = t.app.platform.plugins.clone();
    let cx = admin(t);
    let purge = tokio::spawn(async move { plugins.purge(&cx, PLUGIN, PLUGIN).await });
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    assert!(!purge.is_finished(), "the purge waits for the held write");

    release.notify_one();
    // The call that started first completes; the next one starts after the fence was set and is
    // refused without reaching the catalog (a second `create` would wait here for ever).
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(30), sync)
        .await
        .expect("the second write was not fenced")
        .unwrap();
    assert!(
        matches!(outcome, Err(wrapt_web_api::WebError::Disabled)),
        "{outcome:?}"
    );
    let view = purge.await.unwrap().unwrap();
    assert_eq!(view.state, PluginState::Purged);
    assert_eq!(
        count(t, "SELECT count(*) FROM web.goal_metric").await,
        0,
        "the purge ran after the write and emptied the mapping"
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM analytics.metric WHERE slug LIKE 'web_%'"
        )
        .await,
        1,
        "the held call created its metric; nothing after the fence did"
    );

    // Nothing is written after the purge.
    let late = wrapt_web::sync_goal_metrics(&deps, t.clock.clone(), None).await;
    assert!(
        matches!(&late, Ok(r) if *r == wrapt_web::SyncReport::default())
            || matches!(late, Err(wrapt_web_api::WebError::Disabled)),
        "{late:?}"
    );
    assert_eq!(count(t, "SELECT count(*) FROM web.goal_metric").await, 0);
}

async fn fence_time(t: &TestApp) -> wrapt_core::Timestamp {
    sqlx::query_scalar("SELECT purging_since FROM web.purge_fence")
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_second_purge_attempt_restamps_the_fence_and_a_stale_enable_cannot_clear_it() {
    let api = world().await;
    let t = &api.t;
    make_running(&api, "web.goal_metrics_sync").await;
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
    let deps = wrapt_app::modules::web::deps(&t.app.platform);
    let cx = admin(t);
    let between =
        wrapt_core::Timestamp::from_jiff(t1.as_jiff() + jiff::SignedDuration::from_millis(1));
    wrapt_web::clear_purge_fence_before(&deps, &cx, between)
        .await
        .unwrap();
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM web.purge_fence WHERE purging_since IS NOT NULL"
        )
        .await,
        1,
        "a stale enable leaves the restamped fence set"
    );
    let after =
        wrapt_core::Timestamp::from_jiff(t2.as_jiff() + jiff::SignedDuration::from_millis(1));
    wrapt_web::clear_purge_fence_before(&deps, &cx, after)
        .await
        .unwrap();
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM web.purge_fence WHERE purging_since IS NOT NULL"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn the_fence_hold_outlives_the_idle_in_transaction_timeout() {
    let api = world().await;
    let t = &api.t;
    sqlx::query("DELETE FROM web.goal_metric")
        .execute(t.test.admin())
        .await
        .unwrap();
    let (entered_tx, mut entered) = tokio::sync::mpsc::unbounded_channel();
    let release = std::sync::Arc::new(tokio::sync::Notify::new());
    let mut deps = wrapt_app::modules::web::deps(&t.app.platform);
    // A pool whose sessions end after 700 ms idle in a transaction (the deployment default is
    // 30 s while a worker's call into another module may run for a minute).
    let options = t
        .test
        .connect_options()
        .options([("idle_in_transaction_session_timeout", "700")]);
    let pool = wrapt_db::Db::pool_options(4, std::time::Duration::from_secs(10))
        .connect_with(options)
        .await
        .unwrap();
    deps.db = wrapt_db::Db::from_pool(pool, t.test.db().statement_timeout());
    deps.catalog = std::sync::Arc::new(PausingCatalog {
        inner: deps.catalog.clone(),
        entered: entered_tx,
        release: release.clone(),
    });
    let clock = t.clock.clone();
    let sync_deps = deps.clone();
    let sync =
        tokio::spawn(async move { wrapt_web::sync_goal_metrics(&sync_deps, clock, None).await });
    tokio::time::timeout(std::time::Duration::from_secs(30), entered.recv())
        .await
        .expect("the sync reached the catalog write")
        .unwrap();

    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let plugins = t.app.platform.plugins.clone();
    let cx = admin(t);
    let purge = tokio::spawn(async move { plugins.purge(&cx, PLUGIN, PLUGIN).await });
    // Longer than the timeout: the held fence lock must still be there.
    tokio::time::sleep(std::time::Duration::from_millis(2000)).await;
    assert!(
        !purge.is_finished(),
        "the purge still waits for the held write after the idle timeout"
    );
    release.notify_one();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(30), sync)
        .await
        .expect("the sync ended");
    let view = purge.await.unwrap().unwrap();
    assert_eq!(view.state, PluginState::Purged);
}
