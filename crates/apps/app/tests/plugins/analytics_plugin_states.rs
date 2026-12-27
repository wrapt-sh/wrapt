//! Analytics as a removable plugin through the composed app (PL7 Analytics plan T1): with the
//! plugin `disabled`, in `maintenance` and `purged` its routes answer 404 `plugin_unavailable`,
//! its jobs and consumers are held except the keep-set (erasure, salts), the internal collector
//! snapshot stays served, and Product, Web, Revenue and A/B degrade with the typed reason
//! `analytics_unavailable` while CRM, Tasks, Campaigns, the Inbox, search and the shell keep
//! working; the plugin is `removable`; a purge empties everything Analytics owns in Postgres,
//! keeps the erasure ledgers, resets `identity_state`, takes the `MET`, `annotation:` and
//! `event_definition:` entities and the `analytics` and `product` outbox rows out, and is refused
//! under a legal hold or while a collector still accepts; the purge fence keeps every write path
//! out; salts keep being generated; the previous release's start-up check still passes.
//!
//! Written before the implementation (tests that fail first). Symbols and relations the
//! implementation must provide, used here through raw SQL or HTTP so the file compiles today:
//! - Postgres `analytics.purge_fence` (one row, `id boolean`) with `purging_since timestamptz`
//!   and `quiesce boolean`; `analytics.collector_seen` (instance id, last state, seen at);
//! - the snapshot JSON field `accepting` (bool, default true) and the request headers
//!   `x-collect-state` (`accepting` or `quiesced`) and `x-collect-instance`;
//! - `wrapt_analytics::run_project_backfill`, `usage_publisher` and `ensure_salts` answering
//!   `AnalyticsError::Disabled` under a set fence (the existing signatures);
//! - the typed 503 `analytics_unavailable` of the four dependents.
//!
//! Needs `WRAPT_TEST_DATABASE_URL`; no ClickHouse (`clickhouse = None`). The tests that need
//! ClickHouse or object storage are in `analytics_plugin_clickhouse.rs`. Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::n1_check;
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use support::integrations::Api;
use support::mcp::{list, pat, tool_names};
use support::{
    MAYA, TestApp, body_json, build_on, config, grant_platform_roles, load_fixture_people, send,
    session_cx,
};
use uuid::Uuid;
use wrapt_analytics::AnalyticsDeps;
use wrapt_app::{ProcessRole, http};
use wrapt_core::principal::Role;
use wrapt_core::{Ctx, Timestamp};
use wrapt_identity::{CreateServiceAccount, CreatedServiceAccount};
use wrapt_jobs::JobDraft;
use wrapt_plugins_api::{PluginState, PluginsError, PluginsService, PurgeBlocker};
use wrapt_testkit::TestDb;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const HOST: &str = "localhost:5173";
const STATES: [PluginState; 3] = [
    PluginState::Disabled,
    PluginState::Maintenance,
    PluginState::Purged,
];
const PLUGIN: &str = "analytics";

/// Analytics tables the purge keeps: the erasure ledgers (legal obligation, ADR-0019), the
/// `identity_state` row (reset, not deleted), the fence and the collector bookkeeping.
const KEPT: [&str; 5] = [
    "erasure_tombstone",
    "erasure_request",
    "identity_state",
    "purge_fence",
    "collector_seen",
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

fn deps(t: &TestApp) -> AnalyticsDeps {
    let p = &t.app.platform;
    AnalyticsDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        clickhouse: None,
        archive: None,
        jobs: p.late_jobs.clone(),
    }
}

/// An app with the analytics property `shop`, a catalog metric (a `MET-n` graph entity), a
/// release annotation, an event definition (an unpublished `product.event_definition.created`
/// event in the outbox), a web goal, a Product dashboard and an erasure ledger row.
async fn world() -> (Api, String) {
    // Relaxed rate limits: these tests make many search and expensive-class calls in a row and
    // hit 429 on busy CI runners (2026-11-24, PRs 356 and 359).
    let api = Api::new_relaxed(&[]).await;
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
    ok(
        &api,
        "POST",
        "/api/v1/analytics/annotations",
        Some(&json!({"kind": "release", "at": "2026-10-01T10:00:00Z",
                     "label": "Fictional release", "namespace": "toucan"})),
        201,
    )
    .await;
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
        "/api/v1/product/dashboards",
        Some(&json!({"name": "Product health", "slug": "product-health",
                     "namespace": "toucan", "description": "", "notes_md": "",
                     "cards": [{"kind": "metric", "metric_key": key}]})),
        201,
    )
    .await;
    // The ledgers a purge keeps and the state it resets.
    let t = &api.t;
    sqlx::query(
        "INSERT INTO analytics.erasure_tombstone (kind, namespace, id_hash, erased_at) \
         VALUES ('user_id', 'toucan', decode(repeat('ab', 32), 'hex'), now())",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO analytics.erasure_request (request_id, person_ids, created_at) \
         VALUES ($1, '{}', now())",
    )
    .bind(Uuid::now_v7())
    .execute(t.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE analytics.identity_state SET pushed_seq = 7")
        .execute(t.test.admin())
        .await
        .unwrap();
    (api, key)
}

// ------------------------------------------------------------------------------ states

#[tokio::test]
async fn analytics_is_unavailable_and_the_other_modules_work_in_every_state_but_enabled() {
    let (api, _) = world().await;
    ok(&api, "GET", "/api/v1/analytics/properties/shop", None, 200).await;
    ok(&api, "GET", "/api/v1/product/workspaces", None, 200).await;

    for (i, state) in STATES.into_iter().enumerate() {
        force_state(&api.t, PLUGIN, state).await;
        let at = format!("{state:?}");
        // The analytics routes are rate limited per principal (5 a second, wall clock).
        tokio::time::sleep(Duration::from_millis(1200)).await;
        for route in [
            "/api/v1/analytics/properties",
            "/api/v1/analytics/properties/shop",
            "/api/v1/analytics/catalog/metrics",
            "/api/v1/analytics/annotations",
        ] {
            let (status, _, body) = api.call(Some(&api.maya), "GET", route, None).await;
            assert_eq!(status, 404, "{at} {route}: {body}");
            assert_eq!(body["module_code"], "plugin_unavailable", "{at}: {body}");
        }
        let (status, _, _) = api
            .call(
                Some(&api.maya),
                "POST",
                "/api/v1/analytics/catalog/metrics",
                Some(&json!({"spec": {
                    "slug": format!("late_{i}"), "name": "Late", "source": "product",
                    "namespace": "toucan", "type": "unique", "unit": "account",
                    "event": "workspace_created", "grain": "week"}})),
            )
            .await;
        assert_eq!(status, 404, "{at}: a write changes nothing");
        assert_eq!(
            count(&api.t, "SELECT count(*) FROM analytics.metric").await,
            1,
            "{at}"
        );

        // The dependents degrade with the typed reason: reads that need Analytics answer 503,
        // writes that need it change nothing. The five analytics calls above used the bucket of
        // the expensive class (5/s), which the report routes of Web also charge: let it refill.
        tokio::time::sleep(Duration::from_millis(1200)).await;
        for route in [
            "/api/v1/product/workspaces",
            "/api/v1/web/properties",
            "/api/v1/web/properties/shop/overview",
        ] {
            let (status, _, body) = api.call(Some(&api.maya), "GET", route, None).await;
            assert_eq!(status, 503, "{at} {route}: {body}");
            assert_eq!(body["module_code"], "analytics_unavailable", "{at}: {body}");
        }
        let (status, _, body) = api
            .call(
                Some(&api.maya),
                "POST",
                "/api/v1/web/properties/shop/session-rebuilds",
                Some(&json!({"from": "2026-10-01", "to": "2026-10-02"})),
            )
            .await;
        assert_eq!(status, 503, "{at}: {body}");
        assert_eq!(
            count(&api.t, "SELECT count(*) FROM web.session_rebuild").await,
            0,
            "{at}: the refused write changed nothing"
        );
        // Their own data stays readable (Product dashboards, A/B flags).
        ok(&api, "GET", "/api/v1/product/dashboards", None, 200).await;
        // Web resolves the property slug through Analytics, so its reads answer the typed 503
        // while Analytics is off (the goal rows themselves are kept).
        let goals = ok(&api, "GET", "/api/v1/web/properties/shop/goals", None, 503).await;
        assert_eq!(
            goals["module_code"], "analytics_unavailable",
            "{at}: {goals}"
        );
        ok(&api, "GET", "/api/v1/ab/flags", None, 200).await;
        let (status, _, body) = api
            .call(Some(&api.maya), "GET", "/api/v1/revenue/sources", None)
            .await;
        assert_ne!(
            body["module_code"], "plugin_unavailable",
            "{at}: {status} {body}"
        );
        assert_ne!(status, 404, "{at}: {body}");

        // CRM, Tasks, Campaigns, the Inbox, search and the shell.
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
        ok(&api, "GET", "/api/v1/tasks", None, 200).await;
        ok(&api, "GET", "/api/v1/inbox/items", None, 200).await;
        ok(&api, "GET", "/api/v1/inbox/counts", None, 200).await;
        ok(&api, "GET", "/api/v1/bootstrap", None, 200).await;
        ok(&api, "GET", "/api/v1/search?q=Acme", None, 200).await;
        let (status, _, body) = api
            .call(Some(&api.maya), "GET", "/api/v1/campaigns", None)
            .await;
        assert_ne!(status, 404, "{at}: {body}");
    }
}

#[tokio::test]
async fn analytics_jobs_and_consumers_are_held_except_the_keep_set() {
    let (api, _) = world().await;
    let gate = &api.t.app.platform.plugin_gate;
    let held = [
        "analytics.reconcile",
        "analytics.crm_sync",
        "analytics.compaction",
        "analytics.identity",
        "analytics.sessions",
        "analytics.tracking_health",
        "analytics.project_backfill",
    ];
    // The keep-set: erasure finishes its ClickHouse deletions and the salts keep being generated
    // (the collector keeps collecting until a purge quiesces it).
    let kept = [
        "analytics.erasure_delete",
        "analytics.erasure_purge",
        "analytics.salts",
    ];
    for kind in held.iter().chain(kept.iter()) {
        assert!(gate.job_runs(kind), "enabled: {kind}");
    }
    for state in [PluginState::Disabled, PluginState::Maintenance] {
        force_state(&api.t, PLUGIN, state).await;
        for kind in held {
            assert!(!gate.job_runs(kind), "{state:?}: {kind} is held");
        }
        for kind in kept {
            assert!(gate.job_runs(kind), "{state:?}: {kind} keeps running");
        }
        for consumer in [
            "analytics.annotations_tasks",
            "web.goal_metrics",
            "web.company_signals",
        ] {
            assert!(
                !gate.consumer_runs(consumer),
                "{state:?}: {consumer} is held with its cursor"
            );
        }
    }
    force_state(&api.t, PLUGIN, PluginState::Enabled).await;
    assert!(gate.consumer_runs("web.goal_metrics"));
}

// ------------------------------------------------------------------------------ the purge

async fn purge_result(t: &TestApp) -> Result<wrapt_plugins_api::PluginView, PluginsError> {
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    t.app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
}

async fn purge(t: &TestApp) {
    let view = purge_result(t)
        .await
        .unwrap_or_else(|e| panic!("the purge failed: {e:?}"));
    assert_eq!(view.state, PluginState::Purged);
}

async fn blockers(t: &TestApp) -> Vec<PurgeBlocker> {
    match purge_result(t).await {
        Err(PluginsError::PurgeBlocked(b)) => b,
        other => panic!("expected a blocked purge, got {other:?}"),
    }
}

async fn enqueue(t: &TestApp, kind: &str) {
    let jobs = t.app.platform.late_jobs.get().unwrap();
    let cx = Ctx::system("test", t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_analytics::SCHEMA, &cx)
        .await
        .unwrap();
    jobs.enqueue(&mut tx, JobDraft::new(kind, &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// The tables of the `analytics` schema a purge empties (schema-driven, so a new table that the
/// handler forgets is caught).
async fn data_tables(t: &TestApp) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'analytics' AND table_type = 'BASE TABLE' \
           AND table_name <> '_sqlx_migrations' AND table_name <> ALL($1) ORDER BY 1",
    )
    .bind(KEPT.map(str::to_owned).to_vec())
    .fetch_all(t.test.admin())
    .await
    .unwrap()
}

const OWNED_ENTITIES: &str = "SELECT count(*) FROM graph.entity WHERE state <> 'purged' \
     AND (external_key LIKE 'annotation:%' OR external_key LIKE 'event_definition:%' \
          OR (prefix = 'MET'))";
const OUTBOX: &str = "SELECT count(*) FROM events.outbox \
     WHERE module IN ('analytics', 'product') AND feed_seq IS NULL";

#[tokio::test]
async fn a_purge_empties_everything_analytics_owns_and_keeps_the_ledgers_and_the_other_modules() {
    let (api, _) = world().await;
    let t = &api.t;
    enqueue(t, "analytics.crm_sync").await;
    enqueue(t, "analytics.reconcile").await;
    let tables = data_tables(t).await;
    assert!(tables.len() > 20, "{tables:?}");
    assert!(count(t, "SELECT count(*) FROM analytics.property").await > 0);
    assert!(
        count(t, OWNED_ENTITIES).await >= 3,
        "metric, annotation, definition"
    );
    assert!(count(t, OUTBOX).await > 0);
    let dashboards = count(t, "SELECT count(*) FROM product.dashboard").await;
    let goals = count(t, "SELECT count(*) FROM web.goal").await;
    let settings = count(t, "SELECT count(*) FROM settings.value").await;

    purge(t).await;

    for table in &tables {
        assert_eq!(
            count(t, &format!("SELECT count(*) FROM analytics.\"{table}\"")).await,
            0,
            "analytics.{table}"
        );
    }
    // The ledgers (ADR-0019) and the migration history survive; identity_state is reset.
    assert_eq!(
        count(t, "SELECT count(*) FROM analytics.erasure_tombstone").await,
        1
    );
    assert_eq!(
        count(t, "SELECT count(*) FROM analytics.erasure_request").await,
        1
    );
    assert_eq!(
        count(t, "SELECT pushed_seq FROM analytics.identity_state").await,
        0
    );
    assert!(count(t, "SELECT count(*) FROM analytics._sqlx_migrations").await > 0);
    assert_eq!(
        count(t, OWNED_ENTITIES).await,
        0,
        "the entities left the graph"
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM jobs.job WHERE kind LIKE 'analytics.%' \
             AND state IN ('available', 'retryable')"
        )
        .await,
        0,
        "no queued analytics job"
    );
    assert_eq!(
        count(t, OUTBOX).await,
        0,
        "no analytics or product outbox row"
    );
    let (status, _, body) = api
        .call(Some(&api.maya), "GET", "/api/v1/search?q=Weekly", None)
        .await;
    assert_eq!(status, 200, "{body}");
    assert!(
        !body.to_string().contains("MET-"),
        "search has no metric documents: {body}"
    );
    // The other modules' rows are theirs.
    assert_eq!(
        count(t, "SELECT count(*) FROM product.dashboard").await,
        dashboards
    );
    assert_eq!(count(t, "SELECT count(*) FROM web.goal").await, goals);
    assert_eq!(
        count(t, "SELECT count(*) FROM settings.value").await,
        settings
    );
    ok(&api, "GET", "/api/v1/product/dashboards", None, 200).await;
    // Web resolves the property slug through Analytics, whose property is deleted and which is
    // not enabled after the purge: the goals read answers the typed 503 (the rows are kept).
    let (status, _, body) = api
        .call(
            Some(&api.maya),
            "GET",
            "/api/v1/web/properties/shop/goals",
            None,
        )
        .await;
    assert_eq!(status, 503, "{body}");
    assert_eq!(body["module_code"], "analytics_unavailable", "{body}");
    n1_check::assert_the_previous_release_starts(&t.test, "analytics").await;
}

#[tokio::test]
async fn a_purge_is_idempotent_and_a_repeat_on_a_purged_plugin_is_refused() {
    let (api, _) = world().await;
    let t = &api.t;
    purge(t).await;
    // Again, from maintenance: the same handler finds nothing to do.
    purge(t).await;
    for table in data_tables(t).await {
        assert_eq!(
            count(t, &format!("SELECT count(*) FROM analytics.\"{table}\"")).await,
            0,
            "{table}"
        );
    }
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
async fn make_running(t: &TestApp, kind: &str) {
    enqueue(t, kind).await;
    sqlx::query("UPDATE jobs.job SET state = 'running' WHERE kind = $1")
        .bind(kind)
        .execute(t.test.admin())
        .await
        .unwrap();
}

const FENCE_SET: &str =
    "SELECT count(*) FROM analytics.purge_fence WHERE purging_since IS NOT NULL";

#[tokio::test]
async fn a_running_job_fails_the_purge_and_the_retry_after_it_ends_succeeds() {
    let (api, _) = world().await;
    let t = &api.t;
    make_running(t, "analytics.compaction").await;
    let err = purge_result(t).await.unwrap_err();
    assert!(matches!(err, PluginsError::PurgeFailed), "{err:?}");
    let state: String = sqlx::query_scalar("SELECT state FROM plugins.plugin WHERE id = $1")
        .bind(PLUGIN)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "maintenance");
    assert_eq!(count(t, FENCE_SET).await, 1, "the fence stays set");
    assert!(count(t, "SELECT count(*) FROM analytics.property").await > 0);

    sqlx::query("UPDATE jobs.job SET state = 'completed' WHERE kind = 'analytics.compaction'")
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
    assert_eq!(count(t, "SELECT count(*) FROM analytics.property").await, 0);
    assert_eq!(
        count(t, "SELECT count(*) FROM analytics.metric").await,
        0,
        "no late writes"
    );
}

#[tokio::test]
async fn a_failed_purge_then_enable_clears_the_fence() {
    let (api, _) = world().await;
    let t = &api.t;
    make_running(t, "analytics.compaction").await;
    purge_result(t).await.unwrap_err();
    assert_eq!(count(t, FENCE_SET).await, 1);
    t.app
        .platform
        .plugins
        .enable(&admin(t), PLUGIN)
        .await
        .unwrap();
    let gate = &t.app.platform.plugin_gate;
    let mut waited = 0;
    while !gate.module_enabled("analytics") && waited < 100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        waited += 1;
    }
    assert!(gate.module_enabled("analytics"), "the gate opened");
    assert_eq!(count(t, FENCE_SET).await, 0, "enable clears the fence");
    ok(&api, "GET", "/api/v1/analytics/properties/shop", None, 200).await;
}

#[tokio::test]
async fn a_stale_enable_does_not_clear_a_later_purges_fence() {
    let (api, _) = world().await;
    let t = &api.t;
    // The purge fails and leaves the fence; the enable that would clear it was admitted before
    // a second purge attempt set it again (the per-plugin change counter, ADR-0115).
    make_running(t, "analytics.compaction").await;
    purge_result(t).await.unwrap_err();
    let counter_before: i64 =
        sqlx::query_scalar("SELECT change_counter FROM analytics.purge_fence")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    // A second attempt bumps the counter; a clear that read the earlier one must not apply.
    purge_result(t).await.unwrap_err();
    let counter_after: i64 = sqlx::query_scalar("SELECT change_counter FROM analytics.purge_fence")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert!(
        counter_after > counter_before,
        "{counter_before} {counter_after}"
    );
    let cleared = sqlx::query(
        "UPDATE analytics.purge_fence SET purging_since = NULL WHERE change_counter = $1",
    )
    .bind(counter_before)
    .execute(t.test.admin())
    .await
    .unwrap()
    .rows_affected();
    assert_eq!(cleared, 0, "a stale clear changes nothing");
    assert_eq!(count(t, FENCE_SET).await, 1);
}

async fn fence_time(t: &TestApp) -> Timestamp {
    sqlx::query_scalar("SELECT purging_since FROM analytics.purge_fence")
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_second_purge_attempt_restamps_the_fence_and_a_stale_enable_cannot_clear_it() {
    let (api, _) = world().await;
    let t = &api.t;
    make_running(t, "analytics.compaction").await;
    purge_result(t).await.unwrap_err();
    let t1 = fence_time(t).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    purge_result(t).await.unwrap_err();
    let t2 = fence_time(t).await;
    assert!(
        t2.as_jiff() > t1.as_jiff(),
        "a retried purge advances the fence time"
    );
    let deps = wrapt_app::modules::analytics::deps(&t.app.platform);
    let cx = admin(t);
    let between = Timestamp::from_jiff(t1.as_jiff() + jiff::SignedDuration::from_millis(1));
    wrapt_analytics::clear_purge_fence_before(&deps, &cx, between)
        .await
        .unwrap();
    assert_eq!(
        count(t, FENCE_SET).await,
        1,
        "a stale enable leaves the restamped fence set"
    );
    let after = Timestamp::from_jiff(t2.as_jiff() + jiff::SignedDuration::from_millis(1));
    wrapt_analytics::clear_purge_fence_before(&deps, &cx, after)
        .await
        .unwrap();
    assert_eq!(count(t, FENCE_SET).await, 0);
}

// ------------------------------------------------------------------------------ the fence

/// Sets or clears the purge fence directly (the plugin stays enabled: the fence alone must keep
/// the writes out, across processes and whatever the gate says).
async fn set_fence(t: &TestApp, on: bool) {
    sqlx::query(if on {
        "UPDATE analytics.purge_fence SET purging_since = now()"
    } else {
        "UPDATE analytics.purge_fence SET purging_since = NULL"
    })
    .execute(t.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn fenced_writes_change_nothing() {
    let (api, _) = world().await;
    let t = &api.t;
    let tables = [
        ("analytics.property", "/api/v1/analytics/properties"),
        ("analytics.metric", "/api/v1/analytics/catalog/metrics"),
        ("analytics.annotation", "/api/v1/analytics/annotations"),
        (
            "analytics.event_definition",
            "/api/v1/analytics/catalog/events",
        ),
    ];
    let bodies = [
        json!({"slug": "late", "name": "Late", "kind": "web", "namespace": "toucan",
               "hosts": [{"host": "late.shop.example"}]}),
        json!({"spec": {"slug": "late_metric", "name": "Late", "source": "product",
               "namespace": "toucan", "type": "unique", "unit": "account",
               "event": "workspace_created", "grain": "week"}}),
        json!({"kind": "release", "at": "2026-10-02T10:00:00Z", "label": "Late",
               "namespace": "toucan"}),
        json!({"namespace": "toucan", "name": "late_event", "description": "Late",
               "status": "active", "task": "T-7", "properties": []}),
    ];
    set_fence(t, true).await;
    for ((table, route), body) in tables.into_iter().zip(bodies) {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let before = count(t, &format!("SELECT count(*) FROM {table}")).await;
        let (status, _, body) = api.call(Some(&api.maya), "POST", route, Some(&body)).await;
        assert_ne!(status, 201, "{route} under the fence: {body}");
        assert_eq!(
            count(t, &format!("SELECT count(*) FROM {table}")).await,
            before,
            "{table}"
        );
    }
    // A registry write (a write key) and the service-level jobs.
    let (status, _, body) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/analytics/properties/shop/write-keys",
            Some(&json!({"label": "late"})),
        )
        .await;
    assert_ne!(status, 201, "{body}");
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM analytics.write_key WHERE label = 'late'"
        )
        .await,
        0
    );

    let d = deps(t);
    let cx = Ctx::system("test", t.clock.clone());
    let late = wrapt_analytics::run_project_backfill(&d, &cx).await;
    assert!(
        matches!(late, Err(wrapt_analytics_api::AnalyticsError::Disabled)),
        "a fenced back-fill is refused: {late:?}"
    );
    let usage = wrapt_analytics::usage_publisher(deps(t));
    let day: wrapt_core::Date = "2026-10-20".parse().unwrap();
    let rows = vec![wrapt_analytics_api::AccountUsage {
        namespace: "toucan".to_owned(),
        account_id: "acme-1".to_owned(),
        active_users_7d: 3,
    }];
    let late = usage.publish_usage(&cx, day, rows).await;
    assert!(
        matches!(late, Err(wrapt_analytics_api::AnalyticsError::Disabled)),
        "a fenced usage publish is refused: {late:?}"
    );
    assert_eq!(
        count(t, "SELECT count(*) FROM analytics.usage_summary_day").await,
        0
    );
    set_fence(t, false).await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    ok(
        &api,
        "POST",
        "/api/v1/analytics/catalog/events",
        Some(
            &json!({"namespace": "toucan", "name": "after_fence", "description": "ok",
                     "status": "active", "task": "T-7", "properties": []}),
        ),
        201,
    )
    .await;
}

#[tokio::test]
async fn erasure_and_expiry_still_run_with_the_fence_set() {
    let (api, _) = world().await;
    let t = &api.t;
    // A person row and an expired salt the retention job removes.
    sqlx::query(
        "INSERT INTO analytics.daily_salt (property_id, day, salt, created_at) \
         SELECT id, date '2026-01-01', decode(repeat('cd', 16), 'hex'), now() \
         FROM analytics.property WHERE slug = 'shop'",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    set_fence(t, true).await;
    let cx = Ctx::system("test", t.clock.clone());
    // Ordinary salt generation honours the fence (the salts job checks it); erasure and
    // retention run under the transaction-local fence exemption (ADR-0019).
    wrapt_analytics::ensure_salts(&deps(t), &cx)
        .await
        .expect_err("salt generation honours the fence");
    let expired = count(
        t,
        "SELECT count(*) FROM analytics.daily_salt WHERE day = date '2026-01-01'",
    )
    .await;
    assert_eq!(expired, 1, "the fence stops ordinary salt writes");
    // Erasure: a C15 request against an email runs to completion with the fence set.
    let intake = wrapt_privacy_api::Intake {
        request_type: wrapt_privacy_api::RequestType::Erasure,
        subject_kind: wrapt_privacy_api::SubjectKind::ExternalPerson,
        identifiers: {
            let mut s = wrapt_privacy_api::SubjectIdentifiers::new(
                wrapt_privacy_api::SubjectKind::ExternalPerson,
            );
            s.emails.push("ada@pl7.example".to_owned());
            s
        },
        erase_mode: Some(wrapt_privacy_api::EraseMode::Delete),
        source: wrapt_privacy_api::RequestSource::Admin,
        received_at: None,
        notes: None,
    };
    let id = t
        .app
        .platform
        .privacy
        .intake(&admin(t), intake)
        .await
        .unwrap()
        .id;
    t.app.platform.privacy.verify(&admin(t), id).await.unwrap();
    let _ = tokio::time::timeout(
        Duration::from_secs(30),
        drain_until_idle(
            &t.app.jobs,
            t.test.db(),
            DrainOptions::new().with_clock(t.clock.clone()),
        ),
    )
    .await;
    let status: String = sqlx::query_scalar("SELECT status FROM privacy.request WHERE id = $1")
        .bind(id)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_ne!(
        status, "failed",
        "the erasure ran under the fence exemption"
    );
}

/// A writer that holds a table lock keeps the fence row shared until it ends, so the purge's
/// fence update waits for it (a paused-writer test over a real, blocked service write).
#[tokio::test]
async fn a_purge_waits_for_a_write_held_inside_the_fence() {
    let (api, _) = world().await;
    let api = Arc::new(api);
    let t = &api.t;
    let mut holder = t.test.admin().begin().await.unwrap();
    sqlx::query("LOCK TABLE analytics.event_definition IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *holder)
        .await
        .unwrap();
    let writer = {
        let api = api.clone();
        tokio::spawn(async move {
            api.call(
                Some(&api.maya),
                "POST",
                "/api/v1/analytics/catalog/events",
                Some(
                    &json!({"namespace": "toucan", "name": "held_event", "description": "held",
                             "status": "active", "task": "T-7", "properties": []}),
                ),
            )
            .await
        })
    };
    let mut blocked = 0;
    for _ in 0..100 {
        blocked = count(
            t,
            "SELECT count(*) FROM pg_stat_activity \
             WHERE wait_event_type = 'Lock' AND query LIKE '%analytics.event_definition%' \
               AND query NOT LIKE '%pg_stat_activity%'",
        )
        .await;
        if blocked > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(blocked > 0, "the write reached the locked table");

    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let plugins = t.app.platform.plugins.clone();
    let cx = admin(t);
    let purge = tokio::spawn(async move { plugins.purge(&cx, PLUGIN, PLUGIN).await });
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(!purge.is_finished(), "the purge waits for the held write");

    holder.commit().await.unwrap();
    let (status, _, _) = tokio::time::timeout(Duration::from_secs(30), writer)
        .await
        .expect("the write finished")
        .unwrap();
    assert_eq!(status, 201, "the admitted write completed");
    let view = tokio::time::timeout(Duration::from_secs(60), purge)
        .await
        .expect("the purge finished once the write ended")
        .unwrap()
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
    assert_eq!(
        count(t, "SELECT count(*) FROM analytics.event_definition").await,
        0,
        "nothing was written after the purge"
    );
}

#[tokio::test]
async fn the_fence_hold_outlives_the_idle_in_transaction_timeout() {
    let (api, _) = world().await;
    let t = &api.t;
    // A pool whose sessions end after one idle second in a transaction (the deployment default is
    // 30 s while a call into another module may run for a minute).
    let options = t
        .test
        .connect_options()
        .options([("idle_in_transaction_session_timeout", "1000")]);
    let pool = wrapt_db::Db::pool_options(4, Duration::from_secs(10))
        .connect_with(options)
        .await
        .unwrap();
    let mut d = deps(t);
    d.db = wrapt_db::Db::from_pool(pool, t.test.db().statement_timeout());
    let cx = Ctx::system("test", t.clock.clone());
    // A usage publish whose second statement is held by a table lock for three seconds.
    let mut holder = t.test.admin().begin().await.unwrap();
    sqlx::query("LOCK TABLE analytics.usage_summary_day IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *holder)
        .await
        .unwrap();
    let usage = wrapt_analytics::usage_publisher(d);
    let day: wrapt_core::Date = "2026-10-20".parse().unwrap();
    let rows = vec![wrapt_analytics_api::AccountUsage {
        namespace: "toucan".to_owned(),
        account_id: "acme-1".to_owned(),
        active_users_7d: 3,
    }];
    let run = tokio::spawn(async move { usage.publish_usage(&cx, day, rows).await });
    tokio::time::sleep(Duration::from_millis(3000)).await;
    let taken = sqlx::query("SELECT 1 FROM analytics.purge_fence WHERE id FOR UPDATE NOWAIT")
        .execute(t.test.admin())
        .await;
    let code = taken
        .expect_err("the fence row is locked")
        .as_database_error()
        .and_then(|e| e.code().map(|c| c.to_string()));
    assert_eq!(
        code.as_deref(),
        Some("55P03"),
        "the held write still holds the fence row after the idle timeout"
    );
    holder.commit().await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .expect("the publish finished")
        .unwrap()
        .unwrap();
}

// ------------------------------------------------------------------------------ Product on

#[tokio::test]
async fn with_analytics_off_and_product_on_the_product_tools_proposals_search_and_refs_do_not_reach_analytics()
 {
    let (api, key) = world().await;
    let t = &api.t;
    force_state(t, PLUGIN, PluginState::Disabled).await;
    force_state(t, "product-analytics", PluginState::Enabled).await;
    let names = tool_list(&api).await;
    // The `product.*` tools are namespaced `product` but registered by Analytics: with Analytics
    // off none that reaches it is offered.
    assert!(
        names.iter().all(|n| !n.starts_with("product.metric")
            && !n.starts_with("product.event")
            && !n.starts_with("product.annotation")),
        "{names:?}"
    );
    // C8: a proposed event definition is not applied while Analytics is off.
    let before = count(t, "SELECT count(*) FROM analytics.event_definition").await;
    let (status, _, body) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/analytics/catalog/events",
            Some(
                &json!({"namespace": "toucan", "name": "x", "description": "x",
                         "status": "active", "task": "T-7", "properties": []}),
            ),
        )
        .await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(
        count(t, "SELECT count(*) FROM analytics.event_definition").await,
        before
    );
    // Search returns no metric document and the server-side ref resolver treats `MET` as
    // unresolved while Analytics is not enabled.
    let (status, _, body) = api
        .call(Some(&api.maya), "GET", "/api/v1/search?q=Weekly", None)
        .await;
    assert_eq!(status, 200, "{body}");
    assert!(!body.to_string().contains(&key), "{body}");
    let (status, _, body) = api
        .call(Some(&api.maya), "GET", &format!("/api/v1/refs/{key}"), None)
        .await;
    assert!(
        status == 404 || body["state"] == json!("unavailable"),
        "the metric ref is unresolved: {status} {body}"
    );
    // Dashboards (Product's own data) still work.
    ok(&api, "GET", "/api/v1/product/dashboards", None, 200).await;
}

// ------------------------------------------------------------------------------ legal holds

async fn metric_graph_id(t: &TestApp, key: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM graph.entity WHERE external_key = $1 OR (prefix || '-' || number::text) = $1")
        .bind(key)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_direct_legal_hold_on_a_metric_refuses_the_purge_before_any_deletion() {
    let (api, key) = world().await;
    let t = &api.t;
    let hold = t
        .app
        .platform
        .privacy
        .place_hold(&admin(t), &key, "litigation")
        .await
        .unwrap();
    assert!(
        blockers(t)
            .await
            .iter()
            .any(|b| matches!(b, PurgeBlocker::LegalHold { count } if *count >= 1)),
        "a hold on a metric blocks the purge"
    );
    assert!(count(t, "SELECT count(*) FROM analytics.property").await > 0);
    assert!(count(t, "SELECT count(*) FROM analytics.metric").await > 0);
    assert!(count(t, OWNED_ENTITIES).await >= 3, "nothing was deleted");
    assert_eq!(count(t, FENCE_SET).await, 0, "a refusal sets no fence");
    t.app
        .platform
        .privacy
        .release_hold(&admin(t), hold.id, "case closed")
        .await
        .unwrap();
    purge(t).await;
}

#[tokio::test]
async fn a_hold_inherited_through_a_link_refuses_the_purge_before_any_deletion() {
    let (api, key) = world().await;
    let t = &api.t;
    let metric = metric_graph_id(t, &key).await;
    // A fictional CRM company linked to the metric (ADR-0019: a hold on it protects the data
    // about it that other modules keep).
    let company: Uuid = sqlx::query_scalar(
        "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility) \
         VALUES (gen_random_uuid(), 'C', 9001, 'crm', 'company', 'Example Corp', 'org') RETURNING id",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO graph.link (id, from_id, to_id, kind, source, created_by, created_via) \
         SELECT gen_random_uuid(), $1, $2, (SELECT kind FROM graph.link_kind \
             WHERE allowed_from IS NULL AND allowed_to IS NULL LIMIT 1), 'test', \
             $3, '{}'::jsonb",
    )
    .bind(company)
    .bind(metric)
    .bind(MAYA.as_uuid())
    .execute(t.test.admin())
    .await
    .unwrap();
    let hold = t
        .app
        .platform
        .privacy
        .place_hold(&admin(t), "C-9001", "litigation")
        .await
        .unwrap();
    assert!(
        blockers(t)
            .await
            .iter()
            .any(|b| matches!(b, PurgeBlocker::LegalHold { count } if *count >= 1)),
        "a hold on a linked company blocks the purge"
    );
    assert!(count(t, "SELECT count(*) FROM analytics.metric").await > 0);
    t.app
        .platform
        .privacy
        .release_hold(&admin(t), hold.id, "case closed")
        .await
        .unwrap();
}

// ------------------------------------------------------------------------------ the collector

const SNAPSHOT: &str = "/api/internal/analytics/collect/snapshot";
const LISTENER: (&str, &str) = ("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:18084");

struct Snap {
    t: TestApp,
    token: String,
}

/// The app with a listed collector service account and the property `shop`, as in
/// `analytics_snapshot.rs`.
async fn snap_world() -> Snap {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, &[LISTENER]);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    let collector: CreatedServiceAccount = t
        .app
        .platform
        .identity
        .service_accounts()
        .create(
            &Ctx::system("pl7-test", t.clock.clone()),
            CreateServiceAccount {
                name: "collect-edge".to_owned(),
                scopes: vec!["web:admin".parse().unwrap()],
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    let mut cfg = config(&t.test, &[LISTENER]);
    cfg.analytics.collect_accounts = vec![collector.id];
    let t = build_on(t.test, cfg, ProcessRole::Server, vec![]).await;
    support::sync_jobs(&t).await;
    let service = wrapt_analytics::service(deps(&t));
    let cx = Ctx::system("pl7-test", t.clock.clone());
    service
        .create(
            &cx,
            wrapt_analytics_api::CreateProperty {
                slug: "shop".into(),
                name: "Fictional shop".into(),
                kind: wrapt_analytics_api::PropertyKind::Web,
                namespace: None,
                timezone: Some("UTC".into()),
                cookie_domain: None,
                hosts: vec![wrapt_analytics_api::HostEntry {
                    host: "www.shop.example".into(),
                    environment: "production".into(),
                }],
                internal_networks: vec![],
                write_key_label: None,
            },
        )
        .await
        .unwrap();
    wrapt_analytics::ensure_salts(&deps(&t), &cx).await.unwrap();
    Snap {
        t,
        token: collector.token,
    }
}

async fn snapshot(s: &Snap, state: Option<(&str, &str)>) -> (u16, Value) {
    let sandbox = http::sandbox_app(&s.t.app).unwrap();
    let mut b = Request::builder()
        .method("GET")
        .uri(SNAPSHOT)
        .header(header::AUTHORIZATION, format!("Bearer {}", s.token));
    if let Some((state, instance)) = state {
        b = b
            .header("x-collect-state", state)
            .header("x-collect-instance", instance);
    }
    let res = send(&sandbox, b.body(Body::empty()).unwrap(), None).await;
    let status = res.status().as_u16();
    let body = if status == 200 {
        body_json(res).await
    } else {
        Value::Null
    };
    (status, body)
}

#[tokio::test]
async fn the_snapshot_keeps_being_served_while_analytics_is_off_and_stops_accepting_once_purged() {
    let s = Box::pin(snap_world()).await;
    let (status, body) = snapshot(&s, None).await;
    assert_eq!(status, 200);
    assert!(body["accepting"].as_bool().unwrap_or(true), "{body}");
    for state in [PluginState::Disabled, PluginState::Maintenance] {
        force_state(&s.t, PLUGIN, state).await;
        let (status, body) = snapshot(&s, None).await;
        assert_eq!(
            status, 200,
            "{state:?}: the snapshot is exempt from the gate"
        );
        assert_eq!(
            body["accepting"],
            json!(true),
            "{state:?}: collecting continues"
        );
    }
    purge(&s.t).await;
    let (status, body) = snapshot(&s, None).await;
    assert_eq!(status, 200, "purged: the snapshot still answers");
    assert_eq!(body["accepting"], json!(false), "purged: {body}");
}

#[tokio::test]
async fn the_purge_waits_until_every_seen_collector_instance_reports_quiesced() {
    let s = Box::pin(snap_world()).await;
    let t = &s.t;
    // A collector instance is seen, accepting.
    let (status, _) = snapshot(&s, Some(("accepting", "collect-0-aaaa"))).await;
    assert_eq!(status, 200);
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let err = t
        .app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await
        .unwrap_err();
    assert!(matches!(err, PluginsError::PurgeFailed), "{err:?}");
    assert!(count(t, "SELECT count(*) FROM analytics.property").await > 0);
    // The fence now carries quiesce: the snapshot says stop accepting.
    let (_, body) = snapshot(&s, Some(("accepting", "collect-0-aaaa"))).await;
    assert_eq!(body["accepting"], json!(false), "{body}");
    // The collector flushes and reports quiesced: the wait is over. This process has no
    // ClickHouse and a collector was served a snapshot, so the retry now stops at the proof of
    // emptiness (`without_clickhouse_a_collector_that_was_served_a_snapshot_...`), not at the wait.
    let (status, _) = snapshot(&s, Some(("quiesced", "collect-0-aaaa"))).await;
    assert_eq!(status, 200);
    let pending: i64 = count(
        t,
        "SELECT count(*) FROM analytics.collector_seen c, analytics.purge_fence f \
         WHERE NOT (c.state = 'quiesced' AND c.seen_at >= f.quiesce_at)",
    )
    .await;
    assert_eq!(pending, 0, "no instance is pending any more");
    // With no instance ever seen (development) nothing waits: covered by every other purge test.
}

#[tokio::test]
async fn salts_are_still_generated_beyond_the_snapshots_last_covered_day_while_disabled() {
    let s = Box::pin(snap_world()).await;
    let t = &s.t;
    force_state(t, PLUGIN, PluginState::Disabled).await;
    let before = count(t, "SELECT count(*) FROM analytics.daily_salt").await;
    assert!(
        before > 0,
        "the world generated salts for today and tomorrow"
    );
    let last_before: String = sqlx::query_scalar("SELECT max(day)::text FROM analytics.daily_salt")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    // Three days later the cookieless events of the new day need a salt the snapshot carries.
    t.clock.advance(jiff::SignedDuration::from_hours(72));
    enqueue(t, "analytics.salts").await;
    let _ = tokio::time::timeout(
        Duration::from_secs(30),
        drain_until_idle(
            &t.app.jobs,
            t.test.db(),
            DrainOptions::new().with_clock(t.clock.clone()),
        ),
    )
    .await;
    let last_after: String = sqlx::query_scalar("SELECT max(day)::text FROM analytics.daily_salt")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert!(
        last_after > last_before,
        "the salts job ran while disabled: {last_before} -> {last_after}"
    );
    let (status, body) = snapshot(&s, None).await;
    assert_eq!(status, 200);
    assert_eq!(body["accepting"], json!(true));
    assert!(
        body.to_string().contains(&last_after),
        "the snapshot carries the new salt"
    );
}

// ------------------------------------------------------------------------------ no ClickHouse

#[tokio::test]
async fn without_clickhouse_the_states_pass_and_the_purge_proves_nothing_was_provisioned() {
    let (api, _) = world().await;
    let t = &api.t;
    // `clickhouse = None`: the states pass (the tests above) and the purge succeeds because
    // Postgres proves no ClickHouse data was written (no archive receipts, no ledgers).
    assert_eq!(
        count(t, "SELECT count(*) FROM analytics.archive_ledger").await,
        0
    );
    purge(t).await;
}

#[tokio::test]
async fn without_clickhouse_the_purge_fails_naming_the_missing_configuration_when_data_was_provisioned()
 {
    let (api, _) = world().await;
    let t = &api.t;
    // Postgres says an hour was reconciled into ClickHouse, which this process cannot reach.
    sqlx::query(
        "INSERT INTO analytics.reconcile_state (id, last_success_started_at) VALUES (true, now()) \
         ON CONFLICT (id) DO UPDATE SET last_success_started_at = now()",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    let err = purge_result(t).await.unwrap_err();
    assert!(matches!(err, PluginsError::PurgeFailed), "{err:?}");
    let state: String = sqlx::query_scalar("SELECT state FROM plugins.plugin WHERE id = $1")
        .bind(PLUGIN)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "maintenance");
}

// ------------------------------------------------------------------ other modules' writes

#[tokio::test]
async fn the_system_annotation_entry_points_answer_disabled_while_the_plugin_is_off() {
    use wrapt_analytics_api::{
        AnalyticsError, AnnotationKind, AnnotationOrigin, AnnotationScope, AnnotationService,
        AutoAnnotation,
    };
    let (api, _) = world().await;
    let t = &api.t;
    let gate = t.app.platform.plugin_gate.clone();
    let service = wrapt_analytics::service(deps(t)).with_plugin_gate(Arc::new(move || {
        gate.module_enabled(wrapt_analytics_api::MODULE)
    }));
    let system = Ctx::system("campaigns.tests", t.clock.clone());
    let annotation = || AutoAnnotation {
        dedupe_key: "campaign-launch:MC-9".to_owned(),
        kind: AnnotationKind::Campaign,
        origin: AnnotationOrigin::Campaign,
        namespace: None,
        at: wrapt_core::time::Clock::now(t.clock.as_ref()),
        ends_at: None,
        scope: AnnotationScope::default(),
        reference: Some("MC-9".to_owned()),
        label: "Fictional launch".to_owned(),
        source_entity_id: None,
    };
    force_state(t, PLUGIN, PluginState::Disabled).await;
    let made = service.insert_if_absent(&system, annotation()).await;
    assert!(matches!(made, Err(AnalyticsError::Disabled)), "{made:?}");
    let retitled = service.retitle_for_source(&system, Uuid::now_v7()).await;
    assert!(
        matches!(retitled, Err(AnalyticsError::Disabled)),
        "{retitled:?}"
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM analytics.annotation WHERE dedupe_key = 'campaign-launch:MC-9'"
        )
        .await,
        0
    );
    force_state(t, PLUGIN, PluginState::Enabled).await;
    let made = service.insert_if_absent(&system, annotation()).await;
    assert!(matches!(made, Ok(Some(_))), "{made:?}");
}

// ------------------------------------------------------------ the purge's proof of emptiness

#[tokio::test]
async fn without_clickhouse_a_collector_that_was_served_a_snapshot_fails_the_purge_before_any_deletion()
 {
    let s = Box::pin(snap_world()).await;
    let t = &s.t;
    // A collector asks for its snapshot and starts writing to ClickHouse directly; the
    // reconciler has not run, so no ledger row exists yet.
    let (status, _) = snapshot(&s, Some(("accepting", "collect-0-cccc"))).await;
    assert_eq!(status, 200);
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let first = t
        .app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await;
    assert!(matches!(first, Err(PluginsError::PurgeFailed)), "{first:?}");
    // The collector flushed and stopped; ClickHouse is still not configured here.
    let (status, _) = snapshot(&s, Some(("quiesced", "collect-0-cccc"))).await;
    assert_eq!(status, 200);
    let second = t
        .app
        .platform
        .plugins
        .purge(&admin(t), PLUGIN, PLUGIN)
        .await;
    assert!(
        matches!(second, Err(PluginsError::PurgeFailed)),
        "an empty ledger does not prove ClickHouse is empty: {second:?}"
    );
    assert!(count(t, "SELECT count(*) FROM analytics.property").await > 0);
}

/// A purge handler over `deps` with a ClickHouse that is not there and no archive reader, as a
/// process whose archive bucket setup failed builds it.
async fn purge_handler_without_archive(t: &TestApp) -> wrapt_analytics::AnalyticsPluginPurge {
    let p = &t.app.platform;
    let mut config = wrapt_clickhouse::ClickHouseConfig::new(
        "http://127.0.0.1:9",
        wrapt_config::Secret::new("unused".to_owned()),
    );
    config.request_timeout_secs = 2;
    let mut d = deps(t);
    d.clickhouse = Some(
        wrapt_clickhouse::ClickHouse::connect(&config)
            .unwrap()
            .with_databases(wrapt_clickhouse::Databases::identity(&["analytics"])),
    );
    d.archive = None;
    let search = Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        projects: None,
    }));
    wrapt_analytics::AnalyticsPluginPurge::new(d, search)
}

#[tokio::test]
async fn a_missing_archive_reader_refuses_the_purge_before_any_deletion_once_a_collector_ran() {
    use wrapt_plugins_api::{PluginPurge, PurgeCtx};
    let (api, _) = world().await;
    let t = &api.t;
    // A collector was served a snapshot long ago: objects may sit in buckets this process
    // cannot reach, because its bucket setup failed.
    sqlx::query(
        "INSERT INTO analytics.collector_seen (instance, state, seen_at) \
         VALUES ('collect-0-old', 'quiesced', now() - interval '30 hours')",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    let handler = purge_handler_without_archive(t).await;
    let cx = admin(t);
    let result = handler
        .purge(PurgeCtx {
            plugin: PLUGIN,
            cx: &cx,
        })
        .await;
    assert!(result.is_err(), "{result:?}");
    assert!(
        count(t, "SELECT count(*) FROM analytics.property").await > 0,
        "no row was deleted"
    );
    assert!(
        count(t, OWNED_ENTITIES).await > 0,
        "no graph entity was purged"
    );
}

// ------------------------------------------------------------------------ a stale enable

#[tokio::test]
async fn a_delayed_enable_hook_does_not_clear_a_later_purge_attempts_fence() {
    use tokio::sync::Notify;
    let (api, _) = world().await;
    let t = &api.t;
    // A purge attempt fails and leaves the fence set; an admin enables the plugin again.
    make_running(t, "analytics.compaction").await;
    purge_result(t).await.unwrap_err();
    assert_eq!(count(t, FENCE_SET).await, 1);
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
    t.app
        .platform
        .plugins
        .enable(&admin(t), PLUGIN)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), entered.notified())
        .await
        .expect("the enable hook started");
    // While the hook is paused another purge attempt runs and sets the fence again.
    purge_result(t).await.unwrap_err();
    assert_eq!(count(t, FENCE_SET).await, 1);
    release.notify_one();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        count(t, FENCE_SET).await,
        1,
        "the stale hook left the later purge's fence alone"
    );
}

// ------------------------------------------------------------ the session rebuild's fence

/// Reads no rules: it parks inside the rebuild (the rules are read under the fence) until the
/// test lets it go.
struct ParkedRules {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl wrapt_analytics_api::SessionRulesSource for ParkedRules {
    async fn session_rules(
        &self,
        _property_id: u16,
    ) -> Result<wrapt_analytics_api::SessionRules, wrapt_analytics_api::AnalyticsError> {
        self.entered.notify_one();
        self.release.notified().await;
        Err(wrapt_analytics_api::AnalyticsError::Internal)
    }
}

#[tokio::test]
async fn a_purge_is_refused_while_a_session_rebuild_is_in_progress() {
    let (api, _) = world().await;
    let t = &api.t;
    let mut config = wrapt_clickhouse::ClickHouseConfig::new(
        "http://127.0.0.1:9",
        wrapt_config::Secret::new("unused".to_owned()),
    );
    config.request_timeout_secs = 2;
    let mut d = deps(t);
    d.clickhouse = Some(
        wrapt_clickhouse::ClickHouse::connect(&config)
            .unwrap()
            .with_databases(wrapt_clickhouse::Databases::identity(&["analytics"])),
    );
    let rules = Arc::new(ParkedRules {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let rebuilder = wrapt_analytics::session_rebuilder(d, rules.clone());
    let property: i16 = sqlx::query_scalar("SELECT id FROM analytics.property LIMIT 1")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    let rebuild = {
        let cx = Ctx::system("web.rebuild", t.clock.clone());
        let day = wrapt_core::Date::from_jiff("2026-10-01".parse().unwrap()).unwrap();
        let property = u16::try_from(property).unwrap();
        tokio::spawn(async move { rebuilder.rebuild_day(&cx, property, day).await })
    };
    tokio::time::timeout(Duration::from_secs(10), rules.entered.notified())
        .await
        .expect("the rebuild is under way");
    force_state(t, PLUGIN, PluginState::Maintenance).await;
    let plugins = t.app.platform.plugins.clone();
    let cx = admin(t);
    // The rebuild holds a sessions lease (plan db-external-calls-rest D2.5): the purge does not
    // wait for it holding a transaction, it fails and the admin retries once the rebuild ended.
    let refused = tokio::time::timeout(Duration::from_secs(30), plugins.purge(&cx, PLUGIN, PLUGIN))
        .await
        .expect("the purge answers while the rebuild runs");
    assert!(
        matches!(refused, Err(PluginsError::PurgeFailed)),
        "the purge is refused while a sessions write is in flight: {refused:?}"
    );
    rules.release.notify_one();
    let _ = tokio::time::timeout(Duration::from_secs(30), rebuild)
        .await
        .expect("the rebuild ended");
    // The rebuild failed against the unreachable ClickHouse, so its queries cannot be settled
    // and its lease row stays until the lease ends; this test clears it.
    sqlx::query("DELETE FROM analytics.session_writer")
        .execute(t.test.admin())
        .await
        .unwrap();
    let view = tokio::time::timeout(Duration::from_secs(60), plugins.purge(&cx, PLUGIN, PLUGIN))
        .await
        .expect("the purge finished once the rebuild ended")
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
}
