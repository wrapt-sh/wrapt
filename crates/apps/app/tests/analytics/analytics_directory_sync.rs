//! The Directory sync into Analytics' `dim` tables (DR4 task 6, ADR-0126 section 14):
//! `analytics.directory_sync` takes over the base dimensions from the CRM sync once the Directory
//! serves; the CRM sync then writes only the facets; `dim.crm_companies` stays a table with
//! today's columns; the CRM and Directory purges truncate their own dimensions.
//!
//! The ClickHouse tests need `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*` (each skips
//! without them and fails under `CI`). Every name, address and key is fictional.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use futures_core::future::BoxFuture;
use serde_json::{Value, json};
use support::{MAYA, TestApp, app_pool, config};
use wrapt_analytics::{
    AnalyticsDeps, CrmSyncArgs, CrmSyncDeps, CrmSyncProbe, CrmSyncReport, DirectoryServes,
    DirectorySyncArgs, DirectorySyncDeps, LeaseTiming, directory_dimensions_purge,
    purge_directory_dimensions_with, run_crm_sync, run_directory_sync,
};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_clickhouse::ClickHouse;
use wrapt_clickhouse::migrate::run;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::principal::{DataClass, DataClassSet, Principal, PrincipalKind, Role};
use wrapt_core::{Actor, Ctx};
use wrapt_crm_api::CrmService;
use wrapt_directory::DriftMode;
use wrapt_testkit::TestDb;

const PEPPER: &[u8] = b"test-pepper";
/// Lease timing of a short test.
const SHORT: LeaseTiming = LeaseTiming {
    lease: std::time::Duration::from_secs(2),
    renew_every: std::time::Duration::from_millis(500),
    grace: std::time::Duration::from_millis(500),
    settle_every: std::time::Duration::from_millis(200),
    settle_bound: std::time::Duration::from_secs(3),
};

fn short() -> CrmSyncProbe {
    CrmSyncProbe {
        timing: Some(SHORT),
        claim_wait: Some(std::time::Duration::from_secs(30)),
        ..CrmSyncProbe::default()
    }
}

const ADA: &str = "ada@kestrel-robotics.example";
const ADA_WORK: &str = "ada.work@kestrel-robotics.example";

fn cmd<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

/// A Directory that never serves.
struct Never;

impl DirectoryServes for Never {
    fn serves<'a>(&'a self, _: &'a Ctx) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }
}

struct Fx {
    t: TestApp,
    _ch: Option<TestClickHouse>,
    ch: Option<ClickHouse>,
    dim: String,
    crm: Arc<dyn CrmService>,
    admin: Ctx,
    sys: Ctx,
}

impl Fx {
    /// With ClickHouse (`None` skips the test).
    async fn new(name: &str) -> Option<Self> {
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
        let handle = ch.handle(dbs.clone());
        let fx = Self::build(Some((ch, handle)), dbs.get("dim").unwrap().to_owned()).await;
        Some(fx)
    }

    async fn build(ch: Option<(TestClickHouse, ClickHouse)>, dim: String) -> Self {
        let test = TestDb::new().await.unwrap();
        support::grant_platform_roles(&test).await;
        let clock = wrapt_testkit::manual_clock();
        clock.set("2026-10-27T10:00:00Z".parse().unwrap());
        let dyn_clock: Arc<dyn wrapt_core::time::Clock> = clock.clone();
        let cfg = config(
            &test,
            &[(
                "WRAPT__ANALYTICS__EMAIL_PEPPER",
                std::str::from_utf8(PEPPER).unwrap(),
            )],
        );
        let app = Box::pin(build_with(
            cfg,
            ProcessRole::Worker,
            Overrides {
                db: Some(app_pool(&test).await),
                clickhouse: ch.as_ref().map(|(_, h)| h.clone()),
                clock: Some(dyn_clock),
                ..Overrides::default()
            },
        ))
        .await
        .unwrap();
        if let Some((tch, handle)) = &ch {
            for spec in &app.clickhouse_schemas {
                run(handle, spec, handle.databases(), &tch.lock())
                    .await
                    .unwrap();
            }
        }
        let t = TestApp { test, app, clock };
        let sys = Ctx::system("directory-sync-test", t.clock.clone());
        t.app
            .platform
            .graph
            .sync_registry(&t.app.platform.db, &sys)
            .await
            .unwrap();
        t.app
            .jobs
            .sync(&t.app.platform.db, &sys, wrapt_jobs::Generation(1))
            .await
            .unwrap();
        support::load_fixture_people(&t).await;
        let principal = Principal::new(MAYA, Role::Admin, PrincipalKind::Session)
            .with_data_classes(DataClassSet::from_iter([DataClass::CrmPii]));
        let admin = Ctx::builder(
            Actor::User { user_id: MAYA },
            principal,
            t.clock.clone() as Arc<dyn wrapt_core::time::Clock>,
        )
        .build()
        .unwrap();
        let crm = wrapt_app::modules::crm::service(&t.app.platform);
        sqlx::query(
            "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, created_at, updated_at, project_id)
             VALUES ('quince-web', 'Quince web', 'web', 'quince', 'UTC', now(), now(), '01930000-0000-7000-8000-00000000de01')",
        )
        .execute(t.test.admin())
        .await
        .unwrap();
        let (tch, handle) = match ch {
            Some((a, b)) => (Some(a), Some(b)),
            None => (None, None),
        };
        Self {
            t,
            _ch: tch,
            ch: handle,
            dim,
            crm,
            admin,
            sys,
        }
    }

    fn handle(&self) -> ClickHouse {
        self.ch.clone().expect("a ClickHouse test")
    }

    fn analytics_deps(&self, clickhouse: Option<ClickHouse>) -> AnalyticsDeps {
        let p = &self.t.app.platform;
        AnalyticsDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            events: p.events.clone(),
            identity: p.identity.clone(),
            settings: p.settings.clone(),
            clock: p.clock.clone(),
            clickhouse,
            archive: None,
            jobs: p.late_jobs.clone(),
        }
    }

    fn crm_deps(&self, clickhouse: Option<ClickHouse>) -> CrmSyncDeps {
        CrmSyncDeps {
            base: self.analytics_deps(clickhouse),
            crm: Some(wrapt_app::modules::crm::exports(
                &self.t.app.platform,
                Some(PEPPER.to_vec()),
            )),
            email_pepper: Some(PEPPER.to_vec()),
        }
    }

    fn directory_deps(
        &self,
        clickhouse: Option<ClickHouse>,
        serves: Arc<dyn DirectoryServes>,
    ) -> DirectorySyncDeps {
        DirectorySyncDeps {
            base: self.analytics_deps(clickhouse),
            directory: Some(wrapt_app::modules::directory::exports(
                &self.t.app.platform,
                Some(PEPPER.to_vec()),
            )),
            serves: Some(serves),
            email_pepper: Some(PEPPER.to_vec()),
        }
    }

    fn gate(&self) -> Arc<dyn DirectoryServes> {
        Arc::new(wrapt_app::modules::directory::gate(&self.t.app.platform))
    }

    async fn crm_sync(&self, full: bool) -> CrmSyncReport {
        run_crm_sync(
            &self.crm_deps(self.ch.clone()),
            &self.sys,
            &CrmSyncArgs { full, tables: None },
        )
        .await
        .unwrap()
    }

    async fn directory_sync(&self, full: bool) -> CrmSyncReport {
        run_directory_sync(
            &self.directory_deps(self.ch.clone(), self.gate()),
            &self.sys,
            &DirectorySyncArgs { full, tables: None },
        )
        .await
        .unwrap()
    }

    /// The back-fill and a full drift run, so the Directory serves.
    async fn directory_serves(&self) {
        let job = wrapt_app::modules::crm::directory_backfill(&self.t.app.platform);
        assert!(job.run(&self.sys, 7, || false).await.unwrap().done);
        let drift = wrapt_app::modules::directory::drift_checker(&self.t.app.platform);
        assert_eq!(
            drift.check(&self.sys, DriftMode::Full).await.unwrap().drift,
            0
        );
        assert!(self.gate().serves(&self.sys).await);
    }

    /// A company merge (C-3 into C-1) that reaches the Directory: the only way
    /// `dim.company_redirects` gets a row.
    async fn merge_and_sync(&self) {
        self.crm
            .merge_company(&self.admin, "C-3", cmd(json!({"into": "C-1"})), None)
            .await
            .unwrap();
        self.t.clock.advance(jiff::SignedDuration::from_mins(10));
        self.directory_sync(false).await;
    }

    async fn disable_crm(&self) {
        sqlx::query("UPDATE plugins.plugin SET state = 'disabled' WHERE id = 'crm'")
            .execute(self.t.test.admin())
            .await
            .unwrap();
        self.t
            .app
            .platform
            .plugin_gate
            .refresh(&self.t.app.platform.plugins)
            .await
            .unwrap();
    }

    fn sql(&self, sql: &str) -> String {
        sql.replace("{dim}", &self.dim)
    }

    async fn count(&self, sql: &str) -> u64 {
        self.handle()
            .client()
            .query_raw(&self.sql(sql))
            .fetch_one::<u64>()
            .await
            .unwrap()
    }

    async fn strings(&self, sql: &str) -> Vec<String> {
        self.handle()
            .client()
            .query_raw(&self.sql(sql))
            .fetch_all::<String>()
            .await
            .unwrap()
    }

    /// The live companies as `key|name|status|owner|relationship`, ordered by key.
    async fn companies(&self) -> Vec<String> {
        self.strings(
            "SELECT company_key || '|' || name || '|' || status || '|' || ifNull(toString(owner_id), '') \
             || '|' || relationship FROM {dim}.crm_companies FINAL WHERE is_deleted = 0 \
             ORDER BY company_key",
        )
        .await
    }

    async fn base_counts(&self) -> Vec<(String, u64)> {
        let mut out = Vec::new();
        for table in [
            "company_domains",
            "company_domains_by_project",
            "account_company",
            "company_redirects",
            "person_email",
            "directory_companies",
        ] {
            let n = self
                .count(&format!("SELECT count() FROM {{dim}}.{table}"))
                .await;
            out.push((table.to_owned(), n));
        }
        out
    }

    /// C-1 Kestrel Robotics (account `quince:ws-1`), C-2 Northwind Logistics (two domains),
    /// C-3 Orbit Labs; P-1 Ada with two addresses at C-1.
    async fn crm_fixture(&self) {
        for body in [
            json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example"}),
            json!({"name": "Northwind Logistics", "website": "northwind.example"}),
            json!({"name": "Orbit Labs", "website": "orbit.example"}),
        ] {
            self.crm
                .create_company(&self.admin, cmd(body))
                .await
                .unwrap();
        }
        self.crm
            .add_domain(
                &self.admin,
                "C-2",
                cmd(json!({"domain": "northwind-logistics.example"})),
                None,
            )
            .await
            .unwrap();
        self.crm
            .add_contact(
                &self.admin,
                "C-1",
                cmd(json!({"person": {"full_name": "Ada Example",
                    "emails": [{"email": ADA, "primary": true}, {"email": ADA_WORK}]}})),
            )
            .await
            .unwrap();
        self.crm
            .link_account(
                &self.admin,
                "C-1",
                cmd(json!({"account_ref": "quince:ws-1"})),
            )
            .await
            .unwrap();
    }
}

// -- the shape of dim.crm_companies --------------------------------------------------------------

#[tokio::test]
async fn crm_companies_view_shape() {
    let Some(fx) = Fx::new("dir_sync_shape").await else {
        return;
    };
    fx.crm_fixture().await;
    // Before the takeover: the CRM sync alone, as today.
    let before = fx.crm_sync(false).await;
    assert_eq!(before.skipped, None);
    let columns = fx
        .strings(
            "SELECT name || ' ' || type FROM system.columns \
             WHERE database = '{dim}' AND table = 'crm_companies' ORDER BY position",
        )
        .await;
    assert_eq!(
        columns,
        [
            "company_id UUID",
            "company_key String",
            "name String",
            "status LowCardinality(String)",
            "owner_id Nullable(UUID)",
            "relationship LowCardinality(String)",
            "version UInt64",
            "is_deleted UInt8",
        ]
    );
    let today = fx.companies().await;
    assert_eq!(today.len(), 3);

    // The takeover: the Directory serves, the Directory sync runs once and the CRM sync narrows.
    fx.directory_serves().await;
    let takeover = fx.directory_sync(false).await;
    assert_eq!(takeover.skipped, None);
    assert!(takeover.cursor_moved);
    assert_eq!(fx.companies().await, today);
    let after_crm = fx.crm_sync(true).await;
    assert!(!after_crm.written.contains_key("company_domains"));
    assert_eq!(fx.companies().await, today);
    // The columns did not change.
    assert_eq!(
        fx.strings(
            "SELECT name || ' ' || type FROM system.columns \
             WHERE database = '{dim}' AND table = 'crm_companies' ORDER BY position"
        )
        .await,
        columns
    );
}

// -- the takeover ---------------------------------------------------------------------------------

#[tokio::test]
async fn the_takeover_waits_for_the_directory() {
    let Some(fx) = Fx::new("dir_sync_wait").await else {
        return;
    };
    fx.crm_fixture().await;
    // The Directory does not serve (no back-fill yet): the Directory sync does nothing.
    let report = run_directory_sync(
        &fx.directory_deps(fx.ch.clone(), fx.gate()),
        &fx.sys,
        &DirectorySyncArgs::default(),
    )
    .await
    .unwrap();
    assert!(report.skipped.is_some());
    assert!(!report.cursor_moved);
    assert_eq!(
        fx.count("SELECT count() FROM {dim}.directory_companies")
            .await,
        0
    );
    // The CRM sync writes all seven tables as today.
    let crm = fx.crm_sync(false).await;
    for table in [
        "company_domains",
        "company_domains_by_project",
        "account_company",
        "company_redirects",
        "crm_companies",
        "person_email",
        "crm_company_firmographics",
    ] {
        assert!(crm.written.contains_key(table), "{table} written");
    }
    assert_eq!(fx.companies().await.len(), 3);
}

#[tokio::test]
async fn directory_exports_sync_with_crm_off() {
    let Some(fx) = Fx::new("dir_sync_crm_off").await else {
        return;
    };
    fx.crm_fixture().await;
    fx.crm_sync(false).await;
    fx.directory_serves().await;
    fx.directory_sync(false).await;
    // After the takeover the CRM sync writes the facets.
    fx.crm_sync(false).await;
    let facets = fx
        .strings(
            "SELECT company_key || '|' || toString(f.version) FROM {dim}.crm_company_facets AS f \
             FINAL INNER JOIN {dim}.directory_companies AS b FINAL ON b.company_id = f.company_id \
             WHERE b.is_deleted = 0 ORDER BY company_key",
        )
        .await;
    assert_eq!(facets.len(), 3);

    // A change the CRM makes reaches the Directory; then the CRM goes off.
    fx.crm
        .merge_company(&fx.admin, "C-3", cmd(json!({"into": "C-1"})), None)
        .await
        .unwrap();
    fx.disable_crm().await;
    fx.t.clock.advance(jiff::SignedDuration::from_mins(10));
    let report = fx.directory_sync(false).await;
    assert_eq!(report.skipped, None);

    assert_eq!(
        fx.strings("SELECT from_key || '>' || to_key FROM {dim}.company_redirects FINAL")
            .await,
        ["C-3>C-1"]
    );
    assert_eq!(
        fx.strings(
            "SELECT company_key FROM {dim}.directory_companies FINAL WHERE is_deleted = 0 \
             ORDER BY company_key"
        )
        .await,
        ["C-1", "C-2"]
    );
    // The derived table follows the base; the facet rows stay exactly as they were.
    assert_eq!(
        fx.strings(
            "SELECT company_key FROM {dim}.crm_companies FINAL WHERE is_deleted = 0 \
             ORDER BY company_key"
        )
        .await,
        ["C-1", "C-2"]
    );
    assert_eq!(
        fx.strings(
            "SELECT company_key || '|' || toString(f.version) FROM {dim}.crm_company_facets AS f \
             FINAL INNER JOIN {dim}.directory_companies AS b FINAL ON b.company_id = f.company_id \
             WHERE b.is_deleted = 0 ORDER BY company_key"
        )
        .await
        .len(),
        2
    );
    assert_eq!(
        fx.count("SELECT count() FROM {dim}.crm_company_facets FINAL WHERE is_deleted = 1")
            .await,
        0,
        "facets are never reconciled as empty"
    );
    let _ = facets;
}

#[tokio::test]
async fn takeover_tombstones_stale_legacy_companies() {
    let Some(fx) = Fx::new("dir_sync_stale").await else {
        return;
    };
    fx.crm_fixture().await;
    fx.crm_sync(false).await;
    // A legacy row of a company that the CRM and the Directory no longer have.
    fx.handle()
        .execute(&fx.sql(
            "INSERT INTO {dim}.crm_companies VALUES \
             (toUUID('01930000-0000-7000-8000-00000000dead'), 'C-99', 'Gone Ltd', 'active', \
              NULL, '', 1, 0)",
        ))
        .await
        .unwrap();
    let live = "SELECT company_key FROM {dim}.crm_companies FINAL WHERE is_deleted = 0 \
                ORDER BY company_key";
    assert!(fx.strings(live).await.contains(&"C-99".to_owned()));

    fx.directory_serves().await;
    let takeover = fx.directory_sync(false).await;
    assert_eq!(takeover.skipped, None);
    assert_eq!(fx.strings(live).await, ["C-1", "C-2", "C-3"]);

    // It stays gone after a later full run, and the companies that exist stay.
    fx.t.clock.advance(jiff::SignedDuration::from_mins(10));
    fx.directory_sync(true).await;
    assert_eq!(fx.strings(live).await, ["C-1", "C-2", "C-3"]);
}

#[tokio::test]
async fn clearing_an_owner_reaches_crm_companies() {
    let Some(fx) = Fx::new("dir_sync_owner_clear").await else {
        return;
    };
    fx.crm_fixture().await;
    fx.crm
        .update_company(
            &fx.admin,
            "C-1",
            cmd(json!({"owner_id": MAYA.to_string()})),
            None,
        )
        .await
        .unwrap();
    fx.directory_serves().await;
    fx.directory_sync(false).await;
    fx.crm_sync(false).await;
    let owner = "SELECT ifNull(toString(owner_id), 'NULL') FROM {dim}.crm_companies FINAL \
                 WHERE company_key = 'C-1' AND is_deleted = 0";
    assert_eq!(fx.strings(owner).await, [MAYA.to_string()]);

    fx.t.clock.advance(jiff::SignedDuration::from_mins(10));
    fx.crm
        .update_company(&fx.admin, "C-1", cmd(json!({"owner_id": null})), None)
        .await
        .unwrap();
    fx.crm_sync(false).await;
    // Both facet versions are present (no OPTIMIZE): the cleared owner must still win.
    assert!(
        fx.count(
            "SELECT count() FROM {dim}.crm_company_facets AS f INNER JOIN \
             {dim}.directory_companies AS b ON b.company_id = f.company_id \
             WHERE b.company_key = 'C-1'"
        )
        .await
            >= 2
    );
    assert_eq!(fx.strings(owner).await, ["NULL"]);
}

// -- purges ----------------------------------------------------------------------------------------

#[tokio::test]
async fn crm_purge_keeps_base_dims() {
    let Some(fx) = Fx::new("dir_sync_crm_purge").await else {
        return;
    };
    fx.crm_fixture().await;
    fx.crm_sync(false).await;
    fx.directory_serves().await;
    fx.directory_sync(false).await;
    fx.merge_and_sync().await;
    fx.crm_sync(false).await;
    let base = fx.base_counts().await;
    assert!(base.iter().all(|(_, n)| *n > 0), "{base:?}");
    let names: Vec<String> = fx
        .strings("SELECT company_key || '|' || name FROM {dim}.crm_companies FINAL WHERE is_deleted = 0 ORDER BY company_key")
        .await;

    let port = wrapt_analytics::crm_dimensions_purge(fx.analytics_deps(fx.ch.clone()));
    port.purge_crm_dimensions(&fx.sys).await.unwrap();

    assert_eq!(fx.base_counts().await, base, "the base dims stay");
    for facet in ["crm_company_facets", "crm_company_firmographics"] {
        assert_eq!(
            fx.count(&format!("SELECT count() FROM {{dim}}.{facet}"))
                .await,
            0,
            "{facet} is gone"
        );
    }
    // crm_companies keeps its base columns with empty facets.
    assert_eq!(
        fx.strings("SELECT company_key || '|' || name FROM {dim}.crm_companies FINAL WHERE is_deleted = 0 ORDER BY company_key")
            .await,
        names
    );
    assert_eq!(
        fx.count("SELECT count() FROM {dim}.crm_companies FINAL WHERE is_deleted = 0 AND (owner_id IS NOT NULL OR relationship != '')")
            .await,
        0
    );
    // An immediate full Directory sync was requested.
    let queued: i64 =
        sqlx::query_scalar("SELECT count(*) FROM jobs.job WHERE kind = 'analytics.directory_sync'")
            .fetch_one(fx.t.test.admin())
            .await
            .unwrap();
    assert!(queued >= 1);
}

#[tokio::test]
async fn directory_purge_truncates_base_dims() {
    let Some(fx) = Fx::new("dir_sync_dir_purge").await else {
        return;
    };
    fx.crm_fixture().await;
    fx.directory_serves().await;
    fx.directory_sync(false).await;
    fx.merge_and_sync().await;
    fx.crm_sync(false).await;
    assert!(fx.base_counts().await.iter().all(|(_, n)| *n > 0));

    let port = directory_dimensions_purge(fx.analytics_deps(fx.ch.clone()));
    port.purge_directory_dimensions(&fx.sys).await.unwrap();
    for (table, n) in fx.base_counts().await {
        assert_eq!(n, 0, "{table}");
    }
    assert_eq!(fx.count("SELECT count() FROM {dim}.crm_companies").await, 0);
    // The takeover is undone and a second purge is a no-op.
    let cursors: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM analytics.job_cursor WHERE job = 'directory_sync' AND cursor IS NOT NULL",
    )
    .fetch_one(fx.t.test.admin())
    .await
    .unwrap();
    assert_eq!(cursors, 0);
    port.purge_directory_dimensions(&fx.sys).await.unwrap();
}

#[tokio::test]
async fn directory_purge_keeps_analytics_identity_dims() {
    let Some(fx) = Fx::new("dir_sync_dir_purge_keep").await else {
        return;
    };
    fx.crm_fixture().await;
    fx.directory_serves().await;
    fx.directory_sync(false).await;
    // `property_project` is Analytics' own dimension; its push fills it from the fixture property.
    wrapt_analytics::run_property_project_push(&fx.analytics_deps(fx.ch.clone()), &fx.sys)
        .await
        .unwrap();
    let own = fx.count("SELECT count() FROM {dim}.property_project").await;
    assert!(own > 0);
    let port = directory_dimensions_purge(fx.analytics_deps(fx.ch.clone()));
    port.purge_directory_dimensions(&fx.sys).await.unwrap();
    assert_eq!(
        fx.count("SELECT count() FROM {dim}.property_project").await,
        own
    );
}

#[tokio::test]
async fn directory_purge_fails_and_retries_while_clickhouse_down() {
    let Some(fx) = Fx::new("dir_sync_dir_purge_down").await else {
        return;
    };
    fx.crm_fixture().await;
    fx.directory_serves().await;
    fx.directory_sync(false).await;
    fx.merge_and_sync().await;
    fx.crm_sync(false).await;
    assert!(fx.base_counts().await.iter().all(|(_, n)| *n > 0));

    // ClickHouse is configured but unreachable.
    let ch = fx.handle();
    let config = wrapt_clickhouse::ClickHouseConfig::new(
        "http://127.0.0.1:9",
        wrapt_config::Secret::new("unused"),
    );
    let down = ClickHouse::connect(&config)
        .unwrap()
        .with_databases(ch.databases().clone());
    assert!(
        purge_directory_dimensions_with(&fx.analytics_deps(Some(down)), &fx.sys, &short())
            .await
            .is_err()
    );
    assert!(fx.base_counts().await.iter().all(|(_, n)| *n > 0));

    // It comes back: the retry (it waits for the failed attempt's short lease) succeeds.
    purge_directory_dimensions_with(&fx.analytics_deps(fx.ch.clone()), &fx.sys, &short())
        .await
        .unwrap();
    for (table, n) in fx.base_counts().await {
        assert_eq!(n, 0, "{table}");
    }
}

// -- Postgres only -----------------------------------------------------------------------------------

#[tokio::test]
async fn the_directory_sync_does_nothing_without_clickhouse_and_writes_no_takeover_cursor() {
    let fx = Fx::build(None, String::new()).await;
    let report = run_directory_sync(
        &fx.directory_deps(None, Arc::new(Never)),
        &fx.sys,
        &DirectorySyncArgs::default(),
    )
    .await
    .unwrap();
    assert!(report.skipped.is_some());
    assert!(!report.cursor_moved);
    let cursors: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM analytics.job_cursor WHERE job = 'directory_sync'",
    )
    .fetch_one(fx.t.test.admin())
    .await
    .unwrap();
    assert_eq!(cursors, 0);
    // Nor does the purge port fail without ClickHouse.
    directory_dimensions_purge(fx.analytics_deps(None))
        .purge_directory_dimensions(&fx.sys)
        .await
        .unwrap();
}
