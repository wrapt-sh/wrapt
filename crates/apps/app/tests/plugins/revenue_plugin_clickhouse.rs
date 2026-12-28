//! Revenue as a removable plugin over a real ClickHouse (PL7 plan T1, the cases that need the
//! warehouse): disabling or entering maintenance deletes nothing in Postgres or ClickHouse; the
//! real purge handler empties the `revenue_raw`, `revenue_dict` and `revenue_api` tables, drops the
//! build databases, leaves the `revenue_api` views answering zero rows and the archive bucket empty,
//! and a second purge is a no-op; the erasure ledger (`privacy_tombstone`) survives with the
//! minimal, sanitized source row it needs; with CRM off a build still publishes and mapping
//! snoozes; Product's workspace read and an Analytics web metric keep working with Revenue off.
//! Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*` (the tests skip without
//! the latter, and fail under `CI`), like `clickhouse_revenue.rs`.
//!
//! Not covered here (the test ClickHouse offers no way to inject a statement failure): a purge
//! retried after an injected ClickHouse failure. The object-store failure retry and the missing
//! configuration refusal are in `revenue_plugin_states.rs`.
//!
//! Written before the implementation: `plugins.purge("revenue")` answers
//! `plugin_purge_unsupported` today. Fictional data only (source `demo`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Value, json};
use support::integrations::{Api, session};
use support::{MAYA, TOM, TestApp, grant_platform_roles, session_cx, sync_jobs};
use wrapt_app::seed::{self, Dataset};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_clickhouse::ClickHouse;
use wrapt_clickhouse::migrate::run;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::Ctx;
use wrapt_core::principal::{DataClass, Role};
use wrapt_files::FilesConfig;
use wrapt_files::store::memory::MemoryStore;
use wrapt_identity::GrantTarget;
use wrapt_jobs::JobDraft;
use wrapt_plugins_api::{PluginState, PluginsService};
use wrapt_privacy_api::{
    EraseMode, Intake, RequestSource, RequestType, SubjectIdentifiers, SubjectKind,
};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};
use wrapt_testkit::{TestDb, TestKitError, manual_clock};

const BUCKET: &str = "hns-test-revenue-raw";
const ARCHIVE_KEY: &str = "stripe/demo/2026/10/20/13/customers-0192.ndjson.zst";

pub(crate) struct W {
    pub(crate) api: Api,
    pub(crate) ch: ClickHouse,
    store: Arc<MemoryStore>,
    _ch: TestClickHouse,
}

/// The app on the lane ClickHouse with every registered schema applied and the Revenue sample
/// seed published (source `demo`, one build).
pub(crate) async fn world(name: &str) -> Option<W> {
    let ch = TestClickHouse::require(name)?;
    ch.ensure_dict_user().await;
    let dbs = ch.databases(&[
        "analytics",
        "dim",
        "revenue_raw",
        "revenue_dict",
        "revenue_api",
        "experiments",
    ]);
    let handle = ch.handle(dbs);
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let clock = manual_clock();
    let dyn_clock: Arc<dyn wrapt_core::time::Clock> = clock.clone();
    let store = Arc::new(MemoryStore::new());
    let app = Box::pin(build_with(
        support::config(&test, &[]),
        ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(&test).await),
            clickhouse: Some(handle.clone()),
            clock: Some(dyn_clock),
            files: Some((store.clone(), FilesConfig::new("hns-test"))),
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    for spec in &app.clickhouse_schemas {
        run(&handle, spec, handle.databases(), &ch.lock())
            .await
            .unwrap();
    }
    let t = TestApp { test, app, clock };
    sync_jobs(&t).await;
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    // The seeded child pages wait for a collaboration leader, which this app does not run: a drain
    // would go through all of their attempts.
    let cx = Ctx::system("test", t.clock.clone());
    t.app
        .jobs
        .cancel_by_kind_prefix(t.test.db(), &cx, "notes.child_block")
        .await
        .unwrap();
    support::load_fixture_people(&t).await;
    let http = support::http_app(&t);
    let spec = support::spec::Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    let maya = session(&t, &http, MAYA).await;
    let tom = session(&t, &http, TOM).await;
    let admin = session_cx(&t, MAYA, Role::Admin, 60);
    t.app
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
    Some(W {
        api: Api {
            t,
            app: http,
            spec,
            maya,
            tom,
        },
        ch: handle,
        store,
        _ch: ch,
    })
}

fn admin(t: &TestApp) -> Ctx {
    session_cx(t, MAYA, Role::Admin, 0)
}

async fn force_state(t: &TestApp, state: PluginState) {
    sqlx::query("UPDATE plugins.plugin SET state = $1 WHERE id = 'revenue'")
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

async fn pg_counts(t: &TestApp) -> BTreeMap<String, i64> {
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
        out.insert(
            table.clone(),
            count(t, &format!("SELECT count(*) FROM revenue.\"{table}\"")).await,
        );
    }
    out
}

impl W {
    fn db(&self, name: &str) -> String {
        self.ch.databases().get(name).unwrap().to_owned()
    }

    async fn strings(&self, sql: &str) -> Vec<String> {
        self.ch
            .client()
            .query_raw(sql)
            .fetch_all::<String>()
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
    }

    /// The row count of every table (not view, not dictionary, not the migration ledger) of the
    /// three Revenue databases.
    async fn ch_counts(&self) -> BTreeMap<String, u64> {
        let mut out = BTreeMap::new();
        for logical in ["revenue_raw", "revenue_dict", "revenue_api"] {
            let db = self.db(logical);
            let tables = self
                .strings(&format!(
                    "SELECT name FROM system.tables WHERE database = '{db}' \
                     AND engine LIKE '%MergeTree' AND name != 'schema_migrations' ORDER BY name"
                ))
                .await;
            for table in tables {
                let n: u64 = self
                    .ch
                    .client()
                    .query_raw(&format!("SELECT count() FROM {db}.{table}"))
                    .fetch_one::<u64>()
                    .await
                    .unwrap();
                out.insert(format!("{db}.{table}"), n);
            }
        }
        out
    }

    async fn builds(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT database FROM revenue.build ORDER BY number")
            .fetch_all(self.api.t.test.admin())
            .await
            .unwrap()
    }

    async fn database_exists(&self, name: &str) -> bool {
        self.strings(&format!(
            "SELECT name FROM system.databases WHERE name = '{name}'"
        ))
        .await
        .len()
            == 1
    }
}

#[tokio::test]
async fn disabling_and_maintenance_delete_nothing_in_postgres_or_clickhouse() {
    let Some(w) = world("rev_plug_keep").await else {
        return;
    };
    let t = &w.api.t;
    let (pg, ch) = (pg_counts(t).await, w.ch_counts().await);
    assert!(pg["source"] >= 1 && pg["build"] >= 1);
    assert!(ch.values().any(|n| *n > 0), "the seed loaded the warehouse");
    for state in [
        PluginState::Disabled,
        PluginState::Maintenance,
        PluginState::Enabled,
    ] {
        force_state(t, state).await;
        let jobs = drain_until_idle(
            &t.app.jobs,
            t.test.db(),
            DrainOptions::new()
                .with_clock(t.clock.clone())
                .with_max_rounds(20),
        );
        match support::clock::running(&t.clock, jobs).await {
            Ok(_) | Err(TestKitError::NotSettled { .. }) => {}
            Err(error) => panic!("{state:?}: the job drain: {error}"),
        }
        assert_eq!(pg_counts(t).await, pg, "{state:?}: Postgres");
        assert_eq!(w.ch_counts().await, ch, "{state:?}: ClickHouse");
        for database in w.builds().await {
            assert!(w.database_exists(&database).await, "{state:?}: {database}");
        }
    }
}

#[tokio::test]
async fn the_real_purge_empties_the_warehouse_drops_builds_and_leaves_zero_row_views() {
    let Some(w) = world("rev_plug_purge").await else {
        return;
    };
    let t = &w.api.t;
    w.store.put_object(BUCKET, ARCHIVE_KEY, b"first".to_vec());
    let builds = w.builds().await;
    assert!(!builds.is_empty());
    for database in &builds {
        assert!(w.database_exists(database).await, "published: {database}");
    }
    force_state(t, PluginState::Maintenance).await;
    let view = t
        .app
        .platform
        .plugins
        .purge(&admin(t), "revenue", "revenue")
        .await
        .expect("the real handler (today plugin_purge_unsupported)");
    assert_eq!(view.state, PluginState::Purged);

    // Postgres: empty but for the keepers.
    for (table, n) in pg_counts(t).await {
        if !["purge_fence", "privacy_tombstone", "source"].contains(&table.as_str()) {
            assert_eq!(n, 0, "revenue.{table}");
        }
    }
    // ClickHouse: every table empty, the build databases dropped.
    for (table, n) in w.ch_counts().await {
        assert_eq!(n, 0, "{table}");
    }
    for database in &builds {
        assert!(!w.database_exists(database).await, "dropped: {database}");
    }
    // The views stay and answer zero rows (they hold no reference to a build database).
    let api = w.db("revenue_api");
    let views = w
        .strings(&format!(
            "SELECT name FROM system.tables WHERE database = '{api}' AND engine = 'View'"
        ))
        .await;
    assert!(!views.is_empty(), "the revenue_api views exist");
    for name in views {
        let n: u64 =
            w.ch.client()
                .query_raw(&format!("SELECT count() FROM {api}.{name}"))
                .fetch_one::<u64>()
                .await
                .unwrap_or_else(|e| panic!("{name} must answer: {e}"));
        assert_eq!(n, 0, "{name}");
    }
    // The raw archive bucket has no object.
    assert!(w.store.keys(BUCKET).is_empty());

    // Idempotent: maintenance again, purge again.
    force_state(t, PluginState::Maintenance).await;
    let view = t
        .app
        .platform
        .plugins
        .purge(&admin(t), "revenue", "revenue")
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
}

#[tokio::test]
async fn a_purge_keeps_the_erasure_ledger_with_a_sanitized_source_row() {
    let Some(w) = world("rev_plug_tomb").await else {
        return;
    };
    let t = &w.api.t;
    let (source, label, account): (uuid::Uuid, String, String) = sqlx::query_as(
        "SELECT id, label, stripe_account_id FROM revenue.source WHERE key = 'demo'",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    // A second source with no tombstone: it goes entirely.
    sqlx::query(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, \
         api_version, currency, reporting_timezone, warehouse_id, project_id) \
         SELECT gen_random_uuid(), 'other', 'Other Example', gen_random_uuid(), 'acct_PL7Other01', \
                api_version, currency, reporting_timezone, 'other', project_id \
         FROM revenue.source WHERE id = $1",
    )
    .bind(source)
    .execute(t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO revenue.privacy_tombstone (source_id, stripe_customer_id, salt) \
         VALUES ($1, 'cus_PL7Erased01', '\\x0102030405060708')",
    )
    .bind(source)
    .execute(t.test.admin())
    .await
    .unwrap();

    force_state(t, PluginState::Maintenance).await;
    t.app
        .platform
        .plugins
        .purge(&admin(t), "revenue", "revenue")
        .await
        .expect("the real handler (today plugin_purge_unsupported)");

    assert_eq!(
        count(t, "SELECT count(*) FROM revenue.privacy_tombstone").await,
        1,
        "the erasure ledger of ADR-0019 is kept"
    );
    let kept: Vec<(uuid::Uuid, String, String)> =
        sqlx::query_as("SELECT id, label, stripe_account_id FROM revenue.source")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    assert_eq!(kept.len(), 1, "only the source the ledger needs: {kept:?}");
    assert_eq!(kept[0].0, source);
    assert_ne!(kept[0].1, label, "the name is cleared");
    assert_ne!(
        kept[0].2, account,
        "the Stripe account reference is removed"
    );
}

/// What Revenue asserted in the Directory goes with the customer (an erasure takes the history
/// too) and with the plugin; the organization stays, the CRM holds it.
#[tokio::test]
async fn an_erasure_and_a_purge_take_the_stripe_customers_from_the_directory() {
    use wrapt_revenue_api::{LinkCustomer, RevenueMapping};
    let Some(w) = world("rev_plug_dir").await else {
        return;
    };
    let t = &w.api.t;
    let cx = Ctx::system("revenue.directory.test", t.clock.clone());
    let body = serde_json::from_value(json!({"name": "Kestrel Robotics",
        "domains": ["kestrel.example"]}))
    .unwrap();
    let company = wrapt_app::modules::crm::service(&t.app.platform)
        .create_company(&cx, body)
        .await
        .unwrap();
    let customers: Vec<String> = sqlx::query_scalar(
        "SELECT stripe_customer_id FROM revenue.customer_state ORDER BY 1 LIMIT 2",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    for customer in &customers {
        let input = LinkCustomer {
            account_ref: None,
            company_key: Some(company.key.clone()),
        };
        wrapt_app::revenue_service(&t.app.platform)
            .link_customer(&cx, "demo", customer, input)
            .await
            .unwrap();
    }
    let held = async || -> Vec<String> {
        sqlx::query_scalar(
            "SELECT value_norm FROM directory.identifier \
             WHERE kind = 'revenue.stripe_customer' ORDER BY 1",
        )
        .fetch_all(t.test.admin())
        .await
        .unwrap()
    };
    let value = |customer: &str| format!("demo:{customer}");
    assert_eq!(held().await, [value(&customers[0]), value(&customers[1])]);

    let request = t
        .app
        .platform
        .privacy
        .intake(
            &admin(t),
            Intake {
                request_type: RequestType::Erasure,
                subject_kind: SubjectKind::ExternalPerson,
                identifiers: SubjectIdentifiers {
                    stripe_customer_ids: vec![customers[0].clone()],
                    ..SubjectIdentifiers::new(SubjectKind::ExternalPerson)
                },
                erase_mode: Some(EraseMode::Delete),
                source: RequestSource::Admin,
                received_at: None,
                notes: None,
            },
        )
        .await
        .unwrap()
        .id;
    t.app
        .platform
        .privacy
        .verify(&admin(t), request)
        .await
        .unwrap();
    let jobs = drain_until_idle(
        &t.app.jobs,
        t.test.db(),
        DrainOptions::new()
            .with_clock(t.clock.clone())
            .with_max_rounds(30),
    );
    let _ = support::clock::running(&t.clock, jobs).await;
    assert_eq!(held().await, [value(&customers[1])], "erased");
    // The warehouse deletion of the request is not what this test waits for.
    for sql in [
        "UPDATE privacy.request_task SET status = 'done'",
        "UPDATE privacy.request SET status = 'completed'",
    ] {
        sqlx::query(sql).execute(t.test.admin()).await.unwrap();
    }

    force_state(t, PluginState::Maintenance).await;
    t.app
        .platform
        .plugins
        .purge(&admin(t), "revenue", "revenue")
        .await
        .unwrap();
    assert_eq!(held().await, Vec::<String>::new(), "purged");
    let sources: Vec<String> =
        sqlx::query_scalar("SELECT unnest(sources) FROM directory.organization WHERE id = $1")
            .bind(company.id)
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    assert_eq!(sources, ["crm"], "the organization stays");
}

#[tokio::test]
async fn with_crm_off_a_build_still_publishes_and_mapping_snoozes_without_errors() {
    let Some(w) = world("rev_plug_crm").await else {
        return;
    };
    let t = &w.api.t;
    force_state_of(t, "crm", PluginState::Disabled).await;
    let builds = count(t, "SELECT count(*) FROM revenue.build").await;
    // Ingest and build again with CRM off: the seed publishes (no CRM directory is needed).
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    assert!(count(t, "SELECT count(*) FROM revenue.build").await >= builds);
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM revenue.build WHERE is_current AND status = 'published'"
        )
        .await,
        1
    );
    // The mapping job waits for CRM: snoozed, not failed.
    let jobs = t.app.platform.late_jobs.get().unwrap();
    let cx = Ctx::system("test", t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_revenue::SCHEMA, &cx)
        .await
        .unwrap();
    jobs.enqueue(&mut tx, JobDraft::new("revenue.map_customers", &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let report = drain_until_idle(&t.app.jobs, t.test.db(), DrainOptions::new())
        .await
        .unwrap();
    assert!(
        report.snoozed >= 1 || !report.pending.is_empty(),
        "mapping snoozed: {report:?}"
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM jobs.job WHERE kind LIKE 'revenue.%' AND state = 'discarded'"
        )
        .await,
        0,
        "nothing errored"
    );
}

/// DR4: with the CRM off and the Directory serving, a customer whose metadata domain an
/// organization holds is mapped through the resolver (no account link involved).
#[tokio::test]
async fn revenue_maps_by_domain_with_crm_off() {
    let Some(w) = world("rev_plug_dom").await else {
        return;
    };
    let t = &w.api.t;
    let system = Ctx::system("test", t.clock.clone());
    // An organization that holds the domain, made through the CRM (the Directory is dual-written).
    let crm = wrapt_app::modules::crm::service(&t.app.platform);
    let body: wrapt_crm_api::CreateCompany = serde_json::from_value(json!({
        "name": "Dr4 Domain Company", "website": "dr4-domain.example"
    }))
    .unwrap();
    let company = crm.create_company(&system, body).await.unwrap();
    // A Stripe customer whose metadata names that domain.
    let warehouse: String =
        sqlx::query_scalar("SELECT warehouse_id FROM revenue.source WHERE key = 'demo'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    let raw = w.ch.databases().get("revenue_raw").unwrap().to_owned();
    w.ch.execute(&format!(
        "INSERT INTO {raw}.stripe_customers (source_id, id, payload, _fetched_at, _fetch_reason, _api_version)
         VALUES ('{warehouse}', 'cus_dr4dom', '{{\"id\":\"cus_dr4dom\",\"object\":\"customer\",\"name\":\"Zzz Unrelated\",\"metadata\":{{\"domain\":\"dr4-domain.example\"}}}}', now64(3), 'webhook', '2024-11-20.acacia')"
    ))
    .await
    .unwrap();
    // The Directory serves: back-fill and a clean full drift run.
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
    force_state_of(t, "crm", PluginState::Disabled).await;
    let jobs = t.app.platform.late_jobs.get().unwrap();
    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_revenue::SCHEMA, &system)
        .await
        .unwrap();
    jobs.enqueue(&mut tx, JobDraft::new("revenue.map_customers", &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    drain_until_idle(&t.app.jobs, t.test.db(), DrainOptions::new())
        .await
        .unwrap();
    let mapped: Option<(String, String)> = sqlx::query_as(
        "SELECT company_key, company_method FROM revenue.customer_link \
         WHERE stripe_customer_id = 'cus_dr4dom' AND valid_to IS NULL",
    )
    .fetch_optional(t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        mapped,
        Some((company.key.clone(), "crm_resolver_domain".to_owned())),
        "mapped by the domain through the resolver while the CRM is off"
    );
}

async fn force_state_of(t: &TestApp, id: &str, state: PluginState) {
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

#[tokio::test]
async fn product_workspaces_and_an_analytics_web_metric_work_with_revenue_off() {
    let Some(w) = world("rev_plug_reads").await else {
        return;
    };
    let t = &w.api.t;
    let get = |uri: &'static str| {
        let w = &w;
        async move { w.api.call(Some(&w.api.maya), "GET", uri, None).await }
    };
    for state in [
        PluginState::Disabled,
        PluginState::Maintenance,
        PluginState::Purged,
    ] {
        force_state(t, state).await;
        let (status, _, list) = get("/api/v1/product/workspaces").await;
        assert_eq!(status, 200, "{state:?}: {list}");
        assert!(
            !list.to_string().contains("mrr_cents"),
            "{state:?}: no revenue enrichment: {list}"
        );
        if let Some(first) = list["items"].as_array().and_then(|a| a.first()) {
            let uri = format!(
                "/api/v1/product/workspaces/{}/{}",
                first["namespace"].as_str().unwrap(),
                first["account_id"].as_str().unwrap()
            );
            let (status, _, detail) = w.api.call(Some(&w.api.maya), "GET", &uri, None).await;
            assert_eq!(status, 200, "{state:?}: {detail}");
        }
        // A web metric still evaluates (or is merely unconfigured); it never reports revenue as
        // the reason.
        let web: Option<String> = sqlx::query_scalar(
            "SELECT key FROM analytics.metric WHERE source <> 'revenue' ORDER BY slug LIMIT 1",
        )
        .fetch_optional(t.test.admin())
        .await
        .unwrap();
        if let Some(key) = web {
            let (status, _, body) = w
                .api
                .call(
                    Some(&w.api.maya),
                    "POST",
                    &format!("/api/v1/analytics/metrics/{key}:query"),
                    Some(&json!({"range": {"from": "2026-08-01T00:00:00Z",
                                           "to": "2026-10-01T00:00:00Z"}, "grain": "month"})),
                )
                .await;
            assert_ne!(
                body["reason"],
                Value::String("revenue_unavailable".into()),
                "{state:?} {status}: {body}"
            );
        }
    }
}
