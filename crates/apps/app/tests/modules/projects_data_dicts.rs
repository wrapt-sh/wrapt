//! The ClickHouse project dimensions (ADR-0112, PJ7 T7 and T7b): `dim.property_project` pushed
//! from `analytics.property`, `dim.company_domains_by_project` pushed by the CRM sync from a
//! per-project export, and the dictionaries over them. Additive only: no event, session or raw
//! Stripe table changes. Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*` (each
//! test skips without them and fails under `CI`). Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use support::{TestApp, app_pool, config};
use uuid::Uuid;
use wrapt_analytics::{
    AnalyticsDeps, CrmSyncArgs, CrmSyncDeps, run_crm_sync, run_property_project_push,
};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_clickhouse::ClickHouse;
use wrapt_clickhouse::migrate::run;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::Ctx;
use wrapt_core::Timestamp;
use wrapt_crm_api::{
    AccountCompanyRow, CompanyDimRow, CompanyDomainRow, CrmError, CrmExports, ExportBatch,
    ExportPage, FirmographicsRow, PersonKeyRow, ProjectCompanyDomainRow, RedirectRow,
};
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_testkit::TestDb;

struct Fx {
    t: TestApp,
    _ch: TestClickHouse,
    ch: ClickHouse,
    dim: String,
    sys: Ctx,
}

impl Fx {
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
        let test = TestDb::new().await.unwrap();
        support::grant_platform_roles(&test).await;
        let clock = wrapt_testkit::manual_clock();
        clock.set("2026-11-13T10:00:00Z".parse().unwrap());
        let dyn_clock: Arc<dyn wrapt_core::time::Clock> = clock.clone();
        let app = Box::pin(build_with(
            config(&test, &[]),
            ProcessRole::Worker,
            Overrides {
                db: Some(app_pool(&test).await),
                clickhouse: Some(handle.clone()),
                clock: Some(dyn_clock),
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
        let sys = Ctx::system("projects-dicts-test", t.clock.clone());
        Some(Self {
            dim: dbs.get("dim").unwrap().to_owned(),
            t,
            _ch: ch,
            ch: handle,
            sys,
        })
    }

    fn pg(&self) -> &sqlx::PgPool {
        self.t.test.admin()
    }

    fn deps(&self) -> AnalyticsDeps {
        let p = &self.t.app.platform;
        AnalyticsDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            events: p.events.clone(),
            identity: p.identity.clone(),
            settings: p.settings.clone(),
            clock: p.clock.clone(),
            clickhouse: Some(self.ch.clone()),
            archive: None,
            jobs: p.late_jobs.clone(),
        }
    }

    async fn strings(&self, sql: &str) -> Vec<String> {
        self.ch
            .client()
            .query_raw(&sql.replace("{dim}", &self.dim))
            .fetch_all::<String>()
            .await
            .unwrap()
    }

    async fn reload(&self, dict: &str) {
        self.ch
            .execute(&format!("SYSTEM RELOAD DICTIONARY `{}`.{dict}", self.dim))
            .await
            .unwrap();
    }

    fn hours(&self, n: i64) {
        self.t.clock.advance(jiff::SignedDuration::from_hours(n));
    }

    async fn project(&self, slug: &str) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
            .bind(id)
            .bind(slug)
            .execute(self.pg())
            .await
            .unwrap();
        id
    }

    async fn property(&self, slug: &str, project: Option<Uuid>) -> i16 {
        sqlx::query_scalar(
            "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, project_id, created_at, updated_at)
             VALUES ($1, $1, 'web', $1, 'UTC', $2, now(), now()) RETURNING id",
        )
        .bind(slug)
        .bind(project)
        .fetch_one(self.pg())
        .await
        .unwrap()
    }

    async fn project_of_property(&self, id: i16) -> String {
        self.reload("property_project_dict").await;
        self.strings(&format!(
            "SELECT toString(dictGetOrDefault('{{dim}}.property_project_dict', 'project_id', ({id}::UInt16), toUUID('00000000-0000-0000-0000-000000000000')))"
        ))
        .await
        .remove(0)
    }
}

// ---- schema ---------------------------------------------------------------------------------

#[tokio::test]
async fn the_new_migrations_are_additive_and_leave_events_sessions_and_raw_stripe_alone() {
    // No ClickHouse needed: the list and the SQL are the contract (ADR-0003 expand only).
    let newest: Vec<(&str, &str)> = wrapt_analytics_clickhouse::SCHEMA
        .migrations
        .iter()
        .filter(|m| m.version >= 20261113130000)
        .map(|m| (m.name, m.sql))
        .collect();
    assert_eq!(
        newest.iter().map(|m| m.0).collect::<Vec<_>>(),
        [
            "property_project",
            "company_domains_by_project",
            "directory_dims"
        ]
    );
    let revenue: Vec<(&str, &str)> = wrapt_revenue_clickhouse::SCHEMA
        .migrations
        .iter()
        .filter(|m| m.version >= 20261113130000)
        .map(|m| (m.name, m.sql))
        .collect();
    assert_eq!(
        revenue.iter().map(|m| m.0).collect::<Vec<_>>(),
        ["source_project"]
    );
    for (name, sql) in newest.iter().chain(revenue.iter()) {
        let sql = sql.to_ascii_uppercase();
        for forbidden in [
            "ALTER ",
            "DROP ",
            "TRUNCATE",
            "INSERT ",
            "RENAME",
            "OPTIMIZE",
            "DELETE FROM",
        ] {
            assert!(!sql.contains(forbidden), "{name} contains {forbidden}");
        }
        for protected in [
            ".EVENTS",
            ".SESSIONS",
            "RAW_STRIPE",
            "${REVENUE_RAW}",
            "EXPERIMENT_EXPOSURES",
        ] {
            assert!(!sql.contains(protected), "{name} mentions {protected}");
        }
    }
}

#[tokio::test]
async fn the_tables_and_dictionaries_exist_with_the_account_company_conventions() {
    let Some(fx) = Fx::new("dicts_schema").await else {
        return;
    };
    let cols = fx
        .strings(
            "SELECT groupConcat(',')(name || ' ' || type) FROM (SELECT name, type FROM system.columns WHERE database = '{dim}' AND table = 'property_project' ORDER BY position)",
        )
        .await;
    assert_eq!(
        cols,
        ["property_id UInt16,project_id UUID,version UInt64,is_deleted UInt8"]
    );
    let cols = fx
        .strings(
            "SELECT groupConcat(',')(name || ' ' || type) FROM (SELECT name, type FROM system.columns WHERE database = '{dim}' AND table = 'company_domains_by_project' ORDER BY position)",
        )
        .await;
    assert_eq!(
        cols,
        [
            "project_id UUID,domain String,company_id UUID,company_key String,version UInt64,is_deleted UInt8"
        ]
    );
    for table in ["property_project", "company_domains_by_project"] {
        let engine = fx
            .strings(&format!(
                "SELECT engine_full FROM system.tables WHERE database = '{{dim}}' AND name = '{table}'"
            ))
            .await;
        assert!(
            engine[0].starts_with("ReplacingMergeTree(version, is_deleted)"),
            "{engine:?}"
        );
    }
    let dicts = fx
        .strings(
            "SELECT name || ':' || if(position(create_table_query, 'LIFETIME(MIN 60 MAX 300)') > 0, '60-300', 'other') FROM system.tables WHERE engine = 'Dictionary' AND database = '{dim}' AND name IN ('property_project_dict', 'company_domains_by_project_dict', 'company_domains_dict', 'account_company_dict') ORDER BY name",
        )
        .await;
    assert_eq!(
        dicts,
        [
            "account_company_dict:60-300",
            "company_domains_by_project_dict:60-300",
            "company_domains_dict:60-300",
            "property_project_dict:60-300",
        ]
    );
    // The old dictionary and table are still there and untouched.
    let old = fx
        .strings(
            "SELECT toString(count()) FROM system.tables WHERE database = '{dim}' AND name IN ('company_domains', 'company_domains_dict')",
        )
        .await;
    assert_eq!(old, ["2"]);
}

// ---- property_project -------------------------------------------------------------------------

#[tokio::test]
async fn the_property_push_fills_the_dimension_and_a_project_move_updates_it_on_the_next_push() {
    let Some(fx) = Fx::new("dicts_property").await else {
        return;
    };
    let a = fx.project("alpha").await;
    let b = fx.project("beta").await;
    let one = fx.property("one-web", Some(a)).await;
    let two = fx.property("two-web", Some(DEFAULT_PROJECT_ID)).await;
    let report = run_property_project_push(&fx.deps(), &fx.sys)
        .await
        .unwrap();
    assert_eq!(report.written, 2);
    assert_eq!(fx.project_of_property(one).await, a.to_string());
    // A property in the first project.
    assert_eq!(
        fx.project_of_property(two).await,
        DEFAULT_PROJECT_ID.to_string()
    );
    // Nothing changed: nothing is written.
    fx.hours(1);
    assert_eq!(
        run_property_project_push(&fx.deps(), &fx.sys)
            .await
            .unwrap()
            .written,
        0
    );
    // The move.
    sqlx::query("UPDATE analytics.property SET project_id = $2 WHERE id = $1")
        .bind(one)
        .bind(b)
        .execute(fx.pg())
        .await
        .unwrap();
    fx.hours(1);
    let report = run_property_project_push(&fx.deps(), &fx.sys)
        .await
        .unwrap();
    assert_eq!(report.written, 1);
    assert_eq!(fx.project_of_property(one).await, b.to_string());
    assert_eq!(
        fx.project_of_property(two).await,
        DEFAULT_PROJECT_ID.to_string()
    );
    // A property that is gone leaves the dictionary.
    sqlx::query("DELETE FROM analytics.property WHERE id = $1")
        .bind(two)
        .execute(fx.pg())
        .await
        .unwrap();
    fx.hours(1);
    run_property_project_push(&fx.deps(), &fx.sys)
        .await
        .unwrap();
    assert_eq!(
        fx.project_of_property(two).await,
        "00000000-0000-0000-0000-000000000000"
    );
}

// ---- company_domains_by_project ---------------------------------------------------------------

/// A CRM whose exports are fixed lists; only the per-project domains and the plain domains carry
/// rows. It overrides `company_domains_by_project` the way PJ6's CRM will.
struct FakeCrm {
    domains: Mutex<Vec<ProjectCompanyDomainRow>>,
}

fn empty<T>() -> Result<ExportBatch<T>, CrmError> {
    Ok(ExportBatch {
        rows: Vec::new(),
        next: None,
    })
}

#[async_trait]
impl CrmExports for FakeCrm {
    async fn company_domains(
        &self,
        _: Option<Timestamp>,
        _: ExportPage,
    ) -> Result<ExportBatch<CompanyDomainRow>, CrmError> {
        // The project-blind export: one row per domain (the last company wins in ClickHouse).
        let rows = self
            .domains
            .lock()
            .unwrap()
            .iter()
            .map(|r| CompanyDomainRow {
                domain: r.domain.clone(),
                company_id: r.company_id,
                company_key: r.company_key.clone(),
                removed: r.removed,
            })
            .collect();
        Ok(ExportBatch { rows, next: None })
    }

    async fn company_domains_by_project(
        &self,
        _: Option<Timestamp>,
        _: ExportPage,
    ) -> Result<ExportBatch<ProjectCompanyDomainRow>, CrmError> {
        Ok(ExportBatch {
            rows: self.domains.lock().unwrap().clone(),
            next: None,
        })
    }

    async fn account_companies(
        &self,
        _: Option<Timestamp>,
        _: ExportPage,
    ) -> Result<ExportBatch<AccountCompanyRow>, CrmError> {
        empty()
    }

    async fn company_redirects(
        &self,
        _: Option<Timestamp>,
        _: ExportPage,
    ) -> Result<ExportBatch<RedirectRow>, CrmError> {
        empty()
    }

    async fn companies(
        &self,
        _: Option<Timestamp>,
        _: ExportPage,
    ) -> Result<ExportBatch<CompanyDimRow>, CrmError> {
        empty()
    }

    async fn person_email_keys(
        &self,
        _: Option<Timestamp>,
        _: ExportPage,
    ) -> Result<ExportBatch<PersonKeyRow>, CrmError> {
        empty()
    }

    async fn company_firmographics(
        &self,
        _: Option<Timestamp>,
        _: ExportPage,
    ) -> Result<ExportBatch<FirmographicsRow>, CrmError> {
        empty()
    }
}

/// A CRM that only has the required methods: `company_domains_by_project` is the trait's default.
struct PlainCrm(FakeCrm);

#[async_trait]
impl CrmExports for PlainCrm {
    async fn company_domains(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<CompanyDomainRow>, CrmError> {
        self.0.company_domains(since, page).await
    }
    async fn account_companies(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<AccountCompanyRow>, CrmError> {
        self.0.account_companies(since, page).await
    }
    async fn company_redirects(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<RedirectRow>, CrmError> {
        self.0.company_redirects(since, page).await
    }
    async fn companies(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<CompanyDimRow>, CrmError> {
        self.0.companies(since, page).await
    }
    async fn person_email_keys(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<PersonKeyRow>, CrmError> {
        self.0.person_email_keys(since, page).await
    }
    async fn company_firmographics(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<FirmographicsRow>, CrmError> {
        self.0.company_firmographics(since, page).await
    }
}

fn domain_row(domain: &str, key: &str, project: Option<Uuid>) -> ProjectCompanyDomainRow {
    ProjectCompanyDomainRow {
        domain: domain.to_owned(),
        company_id: Uuid::now_v7(),
        company_key: key.to_owned(),
        project_id: project,
        removed: false,
    }
}

fn by_project(fx: &Fx, crm: Arc<dyn CrmExports>) -> CrmSyncDeps {
    CrmSyncDeps {
        base: fx.deps(),
        crm: Some(crm),
        email_pepper: None,
    }
}

fn only_domains_by_project() -> CrmSyncArgs {
    CrmSyncArgs {
        full: true,
        tables: Some(vec!["company_domains_by_project".to_owned()]),
    }
}

async fn company_in(fx: &Fx, project: Uuid, domain: &str) -> String {
    fx.reload("company_domains_by_project_dict").await;
    fx.strings(&format!(
        "SELECT dictGetOrDefault('{{dim}}.company_domains_by_project_dict', 'company_key', (toUUID('{project}'), '{domain}'), '-')"
    ))
    .await
    .remove(0)
}

#[tokio::test]
async fn the_same_domain_in_two_projects_gives_two_rows_and_each_project_its_company() {
    let Some(fx) = Fx::new("dicts_domains").await else {
        return;
    };
    let a = fx.project("alpha").await;
    let b = fx.project("beta").await;
    let crm = Arc::new(FakeCrm {
        domains: Mutex::new(vec![
            domain_row("kestrel.example", "C-1", Some(a)),
            domain_row("kestrel.example", "C-9", Some(b)),
            domain_row("orbit.example", "C-2", None),
        ]),
    });
    let report = run_crm_sync(
        &by_project(&fx, crm.clone()),
        &fx.sys,
        &only_domains_by_project(),
    )
    .await
    .unwrap();
    assert_eq!(report.written.get("company_domains_by_project"), Some(&3));
    let live = fx
        .strings(
            "SELECT toString(count()) FROM `{dim}`.company_domains_by_project FINAL WHERE domain = 'kestrel.example' AND is_deleted = 0",
        )
        .await;
    assert_eq!(live, ["2"], "one dictionary row per project");
    assert_eq!(company_in(&fx, a, "kestrel.example").await, "C-1");
    assert_eq!(company_in(&fx, b, "kestrel.example").await, "C-9");
    // No project means the first project.
    assert_eq!(
        company_in(&fx, DEFAULT_PROJECT_ID, "orbit.example").await,
        "C-2"
    );
    assert_eq!(company_in(&fx, a, "orbit.example").await, "-");
    // The old dictionary is keyed by domain alone and is not asked to carry projects.
    let old = fx
        .strings("SELECT toString(count()) FROM `{dim}`.company_domains")
        .await;
    assert_eq!(
        old,
        ["0"],
        "a run over the new table leaves company_domains alone"
    );
    // A removed domain leaves its project's row only.
    crm.domains.lock().unwrap()[1].removed = true;
    fx.hours(1);
    run_crm_sync(&by_project(&fx, crm), &fx.sys, &only_domains_by_project())
        .await
        .unwrap();
    assert_eq!(company_in(&fx, a, "kestrel.example").await, "C-1");
    assert_eq!(company_in(&fx, b, "kestrel.example").await, "-");
}

#[tokio::test]
async fn a_crm_without_projects_exports_the_first_project_through_the_default_method() {
    let Some(fx) = Fx::new("dicts_domains_default").await else {
        return;
    };
    let crm = Arc::new(PlainCrm(FakeCrm {
        domains: Mutex::new(vec![domain_row(
            "northwind.example",
            "C-3",
            Some(Uuid::now_v7()),
        )]),
    }));
    // The default method forgets the fake's project: the CRM crate carries none yet.
    run_crm_sync(&by_project(&fx, crm), &fx.sys, &only_domains_by_project())
        .await
        .unwrap();
    assert_eq!(
        company_in(&fx, DEFAULT_PROJECT_ID, "northwind.example").await,
        "C-3"
    );
}
