//! The CRM sync into Analytics' `dim` tables (CC6 E3, D14 to D20; ADR-0082, ADR-0062, ADR-0019):
//! `analytics.crm_sync` with the real CRM exports, the consumer that triggers it, removals
//! tombstoned by the full run, the shared email key, and the erasure of exported person keys.
//!
//! Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*` (each test skips without
//! them and fails under `CI`). Time is a manual clock; every name, address and key is fictional.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::SignedDuration;
use serde_json::{Value, json};
use support::analytics_world::{event as base_event, ms, uuid};
use support::{MAYA, TestApp, app_pool, config};
use tokio::sync::Notify;
use uuid::Uuid;
use wrapt_analytics::{
    AnalyticsDeps, AnalyticsPluginPurge, AnalyticsPrivacy, CrmGate, CrmSyncArgs, CrmSyncDeps,
    CrmSyncProbe, CrmSyncReport, IdentityDeps, LeaseTiming, purge_crm_dimensions_with,
    run_crm_sync, run_crm_sync_with, run_erasure_delete, run_erasure_purge, run_identity,
};
use wrapt_analytics_api::{AnalyticsError, email_hmac};
use wrapt_analytics_ingest::ids::person_id_for_user;
use wrapt_analytics_ingest::rows::{EventRow, IdentifyPiiRow};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_clickhouse::ClickHouse;
use wrapt_clickhouse::migrate::run;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::principal::{DataClass, DataClassSet, Principal, PrincipalKind, Role};
use wrapt_core::time::Clock as _;
use wrapt_core::{Actor, Ctx};
use wrapt_crm_api::CrmService;
use wrapt_plugins_api::{PluginPurge, PurgeCtx};
use wrapt_privacy_api::{
    EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};
use wrapt_testkit::TestDb;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

/// The fictional shared pepper (`[analytics] email_pepper`).
const PEPPER: &[u8] = b"test-pepper";
const NS: &str = "acme.example";
const DAY: &str = "2026-10-26T10:00:00Z";
const ADA: &str = "ada@kestrel-robotics.example";
const ADA_WORK: &str = "ada.work@kestrel-robotics.example";

fn cmd<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn hmac(email: &str) -> String {
    email_hmac(email, Some(PEPPER)).unwrap()
}

struct Fx {
    t: TestApp,
    _ch: TestClickHouse,
    ch: ClickHouse,
    db: String,
    dim: String,
    crm: Arc<dyn CrmService>,
    admin: Ctx,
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
        let sys = Ctx::system("crm-sync-test", t.clock.clone());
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
             VALUES ('quince-web', 'Quince web', 'web', 'quince', 'UTC', now(), now(), '01930000-0000-7000-8000-00000000de01'),
                    ('quince-app', 'Quince app', 'app', 'quince', 'UTC', now(), now(), '01930000-0000-7000-8000-00000000de01'),
                    ('other-web', 'Other web', 'web', 'other', 'UTC', now(), now(), '01930000-0000-7000-8000-00000000de01')",
        )
        .execute(t.test.admin())
        .await
        .unwrap();
        Some(Self {
            db: dbs.get("analytics").unwrap().to_owned(),
            dim: dbs.get("dim").unwrap().to_owned(),
            t,
            _ch: ch,
            ch: handle,
            crm,
            admin,
            sys,
        })
    }

    fn pg(&self) -> &sqlx::PgPool {
        self.t.test.admin()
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

    fn sync_deps(&self, clickhouse: Option<ClickHouse>) -> CrmSyncDeps {
        CrmSyncDeps {
            base: self.analytics_deps(clickhouse),
            crm: Some(wrapt_app::modules::crm::exports(
                &self.t.app.platform,
                Some(PEPPER.to_vec()),
            )),
            email_pepper: Some(PEPPER.to_vec()),
        }
    }

    async fn sync(&self, args: CrmSyncArgs) -> CrmSyncReport {
        run_crm_sync(&self.sync_deps(Some(self.ch.clone())), &self.sys, &args)
            .await
            .unwrap()
    }

    async fn incremental(&self) -> CrmSyncReport {
        self.sync(CrmSyncArgs::default()).await
    }

    async fn full(&self) -> CrmSyncReport {
        self.sync(CrmSyncArgs {
            full: true,
            tables: None,
        })
        .await
    }

    fn hours(&self, n: i64) {
        self.t.clock.advance(SignedDuration::from_hours(n));
    }

    /// Publishes and delivers the events, then runs the jobs the consumers queued.
    async fn settle(&self) {
        wrapt_testkit::events::drain(&self.t.app.platform.events, &self.t.app.platform.db)
            .await
            .unwrap();
        drain_until_idle(
            &self.t.app.jobs,
            &self.t.app.platform.db,
            DrainOptions::new(),
        )
        .await
        .unwrap();
    }

    fn sql(&self, sql: &str) -> String {
        sql.replace("{db}", &self.db).replace("{dim}", &self.dim)
    }

    async fn count(&self, sql: &str) -> u64 {
        self.ch
            .client()
            .query_raw(&self.sql(sql))
            .fetch_one::<u64>()
            .await
            .unwrap()
    }

    async fn strings(&self, sql: &str) -> Vec<String> {
        self.ch
            .client()
            .query_raw(&self.sql(sql))
            .fetch_all::<String>()
            .await
            .unwrap()
    }

    async fn exec(&self, sql: &str) {
        self.ch.execute(&self.sql(sql)).await.unwrap();
    }

    /// C-1 Kestrel Robotics (120 people, account `quince:ws-1`), C-2 Northwind Logistics (two
    /// domains), C-3 Orbit Labs; P-1 Ada with two addresses at C-1.
    async fn crm_fixture(&self) {
        for body in [
            json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example",
                   "custom": {"org_size": 120}}),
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

    async fn set_enabled(&self, on: bool) {
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ($1, $2, 1, $3, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
            .bind("analytics.enabled")
            .bind(json!({"all": on, "groups": [], "users": [], "percentage": 0}))
            .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
            .execute(self.pg())
            .await
            .unwrap();
        self.t.app.platform.settings.load().await.unwrap();
    }

    fn pcx(&self, request: Uuid) -> PrivacyCtx {
        PrivacyCtx::system(
            "analytics",
            self.t.clock.clone(),
            LegalHolds::empty(),
            Some(request),
        )
    }

    fn handler(&self) -> AnalyticsPrivacy {
        AnalyticsPrivacy::new(self.analytics_deps(Some(self.ch.clone())))
            .with_email_pepper(Some(PEPPER.to_vec()))
    }
}

fn ada_subject() -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Visitor);
    s.emails.push(ADA.to_owned());
    s.person_refs.push("P-1".to_owned());
    s
}

// -- E3: what a run writes ---------------------------------------------------------------------

#[tokio::test]
async fn an_incremental_run_writes_all_six_dim_tables() {
    let Some(fx) = Fx::new("crm_sync_six").await else {
        return;
    };
    fx.crm_fixture().await;
    fx.crm
        .merge_company(&fx.admin, "C-3", cmd(json!({"into": "C-1"})), None)
        .await
        .unwrap();
    let report = fx.incremental().await;
    assert_eq!(report.skipped, None);
    assert!(report.cursor_moved);

    assert_eq!(
        fx.strings("SELECT domain || ' ' || company_key FROM {dim}.company_domains FINAL WHERE is_deleted = 0 ORDER BY domain")
            .await,
        [
            "kestrel-robotics.example C-1",
            "northwind-logistics.example C-2",
            "northwind.example C-2",
            "orbit.example C-1"
        ]
    );
    assert_eq!(
        fx.strings(
            "SELECT from_key || '>' || to_key FROM {dim}.company_redirects FINAL ORDER BY from_key"
        )
        .await,
        ["C-3>C-1"]
    );
    assert_eq!(
        fx.strings("SELECT company_key || ' ' || name FROM {dim}.crm_companies FINAL WHERE is_deleted = 0 ORDER BY company_key")
            .await,
        ["C-1 Kestrel Robotics", "C-2 Northwind Logistics"]
    );
    // The merged company is a tombstone with status `merged`.
    assert_eq!(
        fx.count("SELECT count() FROM {dim}.crm_companies WHERE company_key = 'C-3' AND is_deleted = 1 AND status = 'merged'")
            .await,
        1
    );
    let keys = fx
        .strings("SELECT person_key FROM {dim}.person_email FINAL WHERE is_deleted = 0 ORDER BY email_hmac")
        .await;
    assert_eq!(keys, ["P-1", "P-1"]);
    assert_eq!(
        fx.strings("SELECT toString(email_hmac) FROM {dim}.person_email FINAL ORDER BY email_hmac")
            .await,
        {
            let mut want = vec![hmac(ADA), hmac(ADA_WORK)];
            want.sort();
            want
        }
    );
    assert_eq!(
        fx.strings("SELECT org_size || ' ' || employee_range FROM {dim}.crm_company_firmographics FINAL WHERE is_deleted = 0")
            .await,
        ["120 51-200"]
    );
    assert_eq!(
        fx.count("SELECT count() FROM {dim}.account_company FINAL WHERE is_deleted = 0")
            .await,
        2
    );
}

#[tokio::test]
async fn an_account_gets_one_row_per_property_with_its_namespace() {
    let Some(fx) = Fx::new("crm_sync_accounts").await else {
        return;
    };
    fx.crm_fixture().await;
    fx.incremental().await;
    let want: Vec<String> = sqlx::query_scalar::<_, i16>(
        "SELECT id FROM analytics.property WHERE namespace = 'quince' ORDER BY id",
    )
    .fetch_all(fx.pg())
    .await
    .unwrap()
    .into_iter()
    .map(|id| id.to_string())
    .collect();
    assert_eq!(want.len(), 2);
    assert_eq!(
        fx.strings("SELECT toString(property_id) FROM {dim}.account_company FINAL WHERE is_deleted = 0 ORDER BY property_id")
            .await,
        want
    );
    assert_eq!(
        fx.strings("SELECT DISTINCT namespace || ':' || account_id || ':' || company_key FROM {dim}.account_company FINAL")
            .await,
        ["quince:ws-1:C-1"]
    );
}

#[tokio::test]
async fn a_merge_reaches_the_dim_tables_through_the_consumer_and_a_job() {
    let Some(fx) = Fx::new("crm_sync_merge").await else {
        return;
    };
    fx.crm_fixture().await;
    fx.incremental().await;
    fx.hours(1);
    fx.crm
        .merge_company(&fx.admin, "C-2", cmd(json!({"into": "C-1"})), None)
        .await
        .unwrap();
    // Nothing is copied until the consumer's job has run.
    assert_eq!(
        fx.count("SELECT count() FROM {dim}.company_redirects FINAL")
            .await,
        0
    );
    fx.settle().await;

    // The loser's domains are the survivor's now, and the redirect and the tombstone follow.
    assert_eq!(
        fx.strings("SELECT domain || ' ' || company_key FROM {dim}.company_domains FINAL WHERE is_deleted = 0 ORDER BY domain")
            .await,
        [
            "kestrel-robotics.example C-1",
            "northwind-logistics.example C-1",
            "northwind.example C-1",
            "orbit.example C-3"
        ]
    );
    assert_eq!(
        fx.strings("SELECT from_key || '>' || to_key FROM {dim}.company_redirects FINAL")
            .await,
        ["C-2>C-1"]
    );
    assert_eq!(
        fx.count("SELECT count() FROM {dim}.crm_companies FINAL WHERE company_key = 'C-2'")
            .await,
        0
    );
    // Several triggered runs may each write the tombstone (the incremental window overlaps by
    // 5 minutes), so read the latest version rather than counting unmerged parts.
    assert_eq!(
        fx.strings("SELECT argMax(status, version) || ' ' || toString(argMax(is_deleted, version)) FROM {dim}.crm_companies WHERE company_key = 'C-2'")
            .await,
        ["merged 1"]
    );
}

#[tokio::test]
async fn a_removed_domain_triggers_a_full_company_domains_run_that_tombstones_it() {
    let Some(fx) = Fx::new("crm_sync_domain").await else {
        return;
    };
    fx.crm_fixture().await;
    fx.incremental().await;
    let domain = "northwind-logistics.example";
    assert_eq!(
        fx.count(&format!(
            "SELECT count() FROM {{dim}}.company_domains FINAL WHERE domain = '{domain}'"
        ))
        .await,
        1
    );
    fx.hours(1);
    fx.crm
        .remove_domain(&fx.admin, "C-2", domain, None)
        .await
        .unwrap();
    fx.settle().await;
    assert_eq!(
        fx.count(&format!(
            "SELECT count() FROM {{dim}}.company_domains FINAL WHERE domain = '{domain}'"
        ))
        .await,
        0
    );
    // The row is still there as a tombstone (the run never deletes domains physically).
    assert_eq!(
        fx.count(&format!(
            "SELECT count() FROM {{dim}}.company_domains WHERE domain = '{domain}' AND is_deleted = 1"
        ))
        .await,
        1
    );
}

#[tokio::test]
async fn a_run_over_some_tables_leaves_the_cursor_alone() {
    let Some(fx) = Fx::new("crm_sync_partial").await else {
        return;
    };
    fx.crm_fixture().await;
    let partial = fx
        .sync(CrmSyncArgs {
            full: true,
            tables: Some(vec!["company_domains".to_owned()]),
        })
        .await;
    assert!(!partial.cursor_moved);
    assert_eq!(
        partial.written.keys().copied().collect::<Vec<_>>(),
        ["company_domains"]
    );
    let cursor: Option<Option<wrapt_core::Timestamp>> =
        sqlx::query_scalar("SELECT cursor FROM analytics.job_cursor WHERE job = 'crm_sync'")
            .fetch_optional(fx.pg())
            .await
            .unwrap();
    assert_eq!(
        cursor,
        Some(None),
        "the row exists (the lock) with no cursor"
    );
    assert_eq!(
        fx.count("SELECT count() FROM {dim}.crm_companies").await,
        0,
        "other tables are untouched"
    );
    assert!(fx.incremental().await.cursor_moved);
}

#[tokio::test]
async fn a_full_run_tombstones_a_removed_email_and_deletes_its_key_physically() {
    let Some(fx) = Fx::new("crm_sync_email_removed").await else {
        return;
    };
    fx.crm_fixture().await;
    fx.incremental().await;
    let work = hmac(ADA_WORK);
    assert_eq!(
        fx.count("SELECT count() FROM {dim}.person_email FINAL WHERE is_deleted = 0")
            .await,
        2
    );
    fx.hours(1);
    fx.crm
        .update_person(
            &fx.admin,
            "P-1",
            cmd(json!({"emails": [{"email": ADA, "primary": true}]})),
            None,
        )
        .await
        .unwrap();
    // An incremental run cannot see an absent row.
    fx.incremental().await;
    assert_eq!(
        fx.count(&format!(
            "SELECT count() FROM {{dim}}.person_email FINAL WHERE email_hmac = '{work}'"
        ))
        .await,
        1
    );
    fx.hours(1);
    fx.full().await;
    assert_eq!(
        fx.count(&format!(
            "SELECT count() FROM {{dim}}.person_email FINAL WHERE email_hmac = '{work}'"
        ))
        .await,
        0
    );
    // Without FINAL too: the key is gone from the disk, not hidden (ADR-0019).
    assert_eq!(
        fx.count(&format!(
            "SELECT count() FROM {{dim}}.person_email WHERE email_hmac = '{work}'"
        ))
        .await,
        0
    );
    assert_eq!(
        fx.count(&format!(
            "SELECT count() FROM {{dim}}.person_email FINAL WHERE email_hmac = '{}'",
            hmac(ADA)
        ))
        .await,
        1
    );
}

// -- E3: when it does not run ------------------------------------------------------------------

#[tokio::test]
async fn the_run_does_nothing_without_clickhouse_and_with_analytics_off() {
    let Some(fx) = Fx::new("crm_sync_noop").await else {
        return;
    };
    fx.crm_fixture().await;
    let none = run_crm_sync(&fx.sync_deps(None), &fx.sys, &CrmSyncArgs::default())
        .await
        .unwrap();
    assert!(none.skipped.is_some(), "{none:?}");
    fx.set_enabled(false).await;
    let off = fx.incremental().await;
    assert!(off.skipped.is_some(), "{off:?}");
    assert_eq!(
        fx.count("SELECT count() FROM {dim}.company_domains").await,
        0
    );
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM analytics.job_cursor WHERE job = 'crm_sync'")
            .fetch_one(fx.pg())
            .await
            .unwrap();
    assert_eq!(rows, 0, "a skipped run leaves no cursor");
    fx.set_enabled(true).await;
    assert!(fx.incremental().await.skipped.is_none());
}

#[tokio::test]
async fn a_run_waits_for_the_one_before_it() {
    let Some(fx) = Fx::new("crm_sync_lock").await else {
        return;
    };
    fx.crm_fixture().await;
    // A run in flight holds the cursor row.
    let mut holder = fx.pg().begin().await.unwrap();
    sqlx::query(
        "INSERT INTO analytics.job_cursor (job, cursor, updated_at) VALUES ('crm_sync', NULL, now())
         ON CONFLICT (job) DO NOTHING",
    )
    .execute(&mut *holder)
    .await
    .unwrap();
    sqlx::query("SELECT 1 FROM analytics.job_cursor WHERE job = 'crm_sync' FOR UPDATE")
        .execute(&mut *holder)
        .await
        .unwrap();
    let deps = fx.sync_deps(Some(fx.ch.clone()));
    let sys = fx.sys.clone();
    let second = tokio::spawn(async move {
        run_crm_sync(&deps, &sys, &CrmSyncArgs::default())
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(
        !second.is_finished(),
        "the second run must wait for the lock"
    );
    assert_eq!(
        fx.count("SELECT count() FROM {dim}.company_domains").await,
        0
    );
    holder.commit().await.unwrap();
    let report = tokio::time::timeout(Duration::from_secs(30), second)
        .await
        .expect("the run proceeds once the lock is free")
        .unwrap();
    assert!(report.cursor_moved);
    assert!(
        fx.count("SELECT count() FROM {dim}.company_domains").await > 0,
        "and it wrote"
    );
}

// -- E3: the shared email key ------------------------------------------------------

fn ev(n: u128, anon: &str, user: &str) -> EventRow {
    let mut e = base_event(n, 1, n, DAY, 1);
    e.event = "$identify".into();
    e.anonymous_id = anon.into();
    e.user_id = user.into();
    e.person_id = person_id_for_user(NS, user);
    e
}

fn pii(n: u128, user: &str, anon: &str, email: &str) -> IdentifyPiiRow {
    IdentifyPiiRow {
        namespace: NS.into(),
        person_id: person_id_for_user(NS, user),
        user_id: user.into(),
        anonymous_id: anon.into(),
        traits: json!({"email": email}).to_string(),
        received_at: ms(DAY),
        uuid: uuid(n),
        batch_id: uuid(1),
    }
}

#[tokio::test]
async fn the_crm_and_analytics_derive_the_same_key_from_differently_written_addresses() {
    let Some(fx) = Fx::new("crm_sync_email_key").await else {
        return;
    };
    sqlx::query(
        "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, created_at, updated_at, project_id)
         VALUES ('acme-web', 'Acme web', 'web', 'acme.example', 'UTC', now(), now(), '01930000-0000-7000-8000-00000000de01')",
    )
    .execute(fx.pg())
    .await
    .unwrap();
    fx.crm
        .create_person(
            &fx.admin,
            cmd(json!({"full_name": "Jonas Example",
                "emails": [{"email": "jonas@bücher.example", "primary": true}]})),
        )
        .await
        .unwrap();
    // Analytics sees the same mailbox written two other ways.
    let client = fx.ch.insert_client().with_database(&fx.db);
    let mut insert = client.insert::<EventRow>("events").await.unwrap();
    for row in [ev(1, "a1", "u1"), ev(2, "a2", "u2")] {
        insert.write(&row).await.unwrap();
    }
    insert.end().await.unwrap();
    let mut insert = client
        .insert::<IdentifyPiiRow>("identify_pii_queue")
        .await
        .unwrap();
    for row in [
        pii(10, "u1", "a1", "Jonas@BÜCHER.example"),
        pii(11, "u2", "a2", "jonas@xn--bcher-kva.example"),
    ] {
        insert.write(&row).await.unwrap();
    }
    insert.end().await.unwrap();
    let p = &fx.t.app.platform;
    run_identity(
        &IdentityDeps {
            base: fx.analytics_deps(Some(fx.ch.clone())),
            events: p.events.clone(),
            privacy: Some(Arc::new(p.privacy.clone())),
            email_pepper: Some(PEPPER.to_vec()),
        },
        &fx.sys,
    )
    .await
    .unwrap();
    fx.incremental().await;

    let persons = fx
        .strings(
            "SELECT DISTINCT toString(email_hmac) FROM {db}.persons FINAL WHERE is_deleted = 0",
        )
        .await;
    let dim = fx
        .strings("SELECT toString(email_hmac) FROM {dim}.person_email FINAL WHERE is_deleted = 0")
        .await;
    assert_eq!(persons.len(), 1, "both spellings are one key: {persons:?}");
    assert_eq!(persons, dim);
    assert_eq!(persons, [hmac("jonas@xn--bcher-kva.example")]);
}

// -- E3: erasure of exported person keys (review B1, D20) --------------------------------------

#[tokio::test]
async fn an_erasure_tombstones_the_exported_keys_at_once_and_no_sync_writes_them_back() {
    let Some(fx) = Fx::new("crm_sync_erase").await else {
        return;
    };
    fx.crm_fixture().await;
    fx.incremental().await;
    let live =
        "SELECT count() FROM {dim}.person_email FINAL WHERE is_deleted = 0 AND person_key = 'P-1'";
    let physical = "SELECT count() FROM {dim}.person_email WHERE person_key = 'P-1'";
    assert_eq!(fx.count(live).await, 2);

    let request = Uuid::from_u128(0x77);
    fx.hours(1);
    fx.handler()
        .erase(&fx.pcx(request), &ada_subject(), EraseMode::Delete)
        .await
        .unwrap();
    // At once: no live row, and the request recorded both address keys and the person key.
    assert_eq!(fx.count(live).await, 0);
    assert!(fx.count(physical).await >= 2, "the rows wait for the purge");
    let (hmacs, keys): (Vec<String>, Vec<String>) = sqlx::query_as(
        "SELECT email_hmacs, person_keys FROM analytics.erasure_request WHERE request_id = $1",
    )
    .bind(request)
    .fetch_one(fx.pg())
    .await
    .unwrap();
    assert_eq!(hmacs, [hmac(ADA)]);
    assert_eq!(keys, ["P-1"]);

    // The CRM still holds Ada; its changed row is exported again and dropped: by the person key
    // for the second address, by the HMAC for the first.
    fx.hours(1);
    fx.crm
        .update_person(
            &fx.admin,
            "P-1",
            cmd(json!({"full_name": "Ada Example Jr"})),
            None,
        )
        .await
        .unwrap();
    let report = fx.incremental().await;
    assert!(report.erased_skipped >= 2, "{report:?}");
    assert_eq!(fx.count(live).await, 0);

    // The weekly delete, then the purge two weeks later: the rows leave the disk, and only then
    // is the request marked purged.
    run_erasure_delete(&fx.analytics_deps(Some(fx.ch.clone())), &fx.sys)
        .await
        .unwrap();
    let purged = || async {
        sqlx::query_scalar::<_, Option<wrapt_core::Timestamp>>(
            "SELECT purge_done_at FROM analytics.erasure_request WHERE request_id = $1",
        )
        .bind(request)
        .fetch_one(fx.pg())
        .await
        .unwrap()
    };
    assert_eq!(purged().await, None);
    assert!(fx.count(physical).await >= 2);
    fx.hours(24 * 15);
    run_erasure_purge(&fx.analytics_deps(Some(fx.ch.clone())), &fx.sys)
        .await
        .unwrap();
    assert_eq!(fx.count(physical).await, 0, "no row without FINAL either");
    assert!(purged().await.is_some());

    // A full run later still does not bring the key back.
    fx.hours(1);
    fx.full().await;
    assert_eq!(fx.count(physical).await, 0);
}

#[tokio::test]
async fn an_erasure_waits_for_a_run_in_flight_and_its_tombstone_wins() {
    let Some(fx) = Fx::new("crm_sync_erase_race").await else {
        return;
    };
    fx.crm_fixture().await;
    fx.incremental().await;
    fx.hours(1);
    // A run that started before the erase holds the cursor row and has just written its rows.
    let mut run = fx.pg().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM analytics.job_cursor WHERE job = 'crm_sync' FOR UPDATE")
        .execute(&mut *run)
        .await
        .unwrap();
    let micros = fx.t.clock.now().as_jiff().as_microsecond();
    fx.exec(&format!(
        "INSERT INTO {{dim}}.person_email (email_hmac, person_id, person_key, version, is_deleted)
         SELECT email_hmac, person_id, person_key, toUInt64({micros}), 0 FROM {{dim}}.person_email FINAL"
    ))
    .await;

    let handler = fx.handler();
    let cx = fx.pcx(Uuid::from_u128(0x78));
    let erase = tokio::spawn(async move {
        handler
            .erase(&cx, &ada_subject(), EraseMode::Delete)
            .await
            .unwrap();
    });
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(!erase.is_finished(), "the erase waits for the run");
    run.commit().await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), erase)
        .await
        .expect("the erase proceeds once the run is done")
        .unwrap();
    // The run's rows were written before the erase finished; the tombstone is newer.
    assert_eq!(
        fx.count("SELECT count() FROM {dim}.person_email FINAL WHERE is_deleted = 0 AND person_key = 'P-1'")
            .await,
        0
    );
}

// -- PL7 CRM: the Analytics-owned cleanup of the CRM-derived dimensions --------------------------

/// The seven `dim` tables the sync writes.
const CRM_DIMS: [&str; 7] = [
    "company_domains",
    "company_domains_by_project",
    "account_company",
    "company_redirects",
    "crm_companies",
    "person_email",
    "crm_company_firmographics",
];

async fn dim_rows(fx: &Fx) -> Vec<(&'static str, u64)> {
    let mut left = Vec::new();
    for table in CRM_DIMS {
        let n = fx
            .count(&format!("SELECT count() FROM {{dim}}.{table}"))
            .await;
        if n > 0 {
            left.push((table, n));
        }
    }
    left
}

#[tokio::test]
async fn the_crm_cleanup_physically_removes_every_crm_dimension_and_person_mapping_and_is_repeatable()
 {
    let Some(fx) = Fx::new("crm_sync_purge").await else {
        return;
    };
    fx.crm_fixture().await;
    fx.crm
        .merge_company(&fx.admin, "C-3", cmd(json!({"into": "C-1"})), None)
        .await
        .unwrap();
    fx.incremental().await;
    assert!(
        dim_rows(&fx).await.len() >= 6,
        "seeded: {:?}",
        dim_rows(&fx).await
    );
    let port = wrapt_analytics::crm_dimensions_purge(fx.analytics_deps(Some(fx.ch.clone())));
    port.purge_crm_dimensions(&fx.sys).await.unwrap();
    assert_eq!(dim_rows(&fx).await, Vec::<(&str, u64)>::new());
    // The email-HMAC person mappings are gone physically, not tombstoned.
    assert_eq!(fx.count("SELECT count() FROM {dim}.person_email").await, 0);
    // Again: nothing to do, still success.
    port.purge_crm_dimensions(&fx.sys).await.unwrap();
    assert_eq!(dim_rows(&fx).await, Vec::<(&str, u64)>::new());
}

#[tokio::test]
async fn the_crm_cleanup_waits_for_a_sync_in_flight_and_removes_what_it_wrote() {
    let Some(fx) = Fx::new("crm_sync_purge_lock").await else {
        return;
    };
    fx.crm_fixture().await;
    // A sync in flight holds the cursor row; the cleanup is serialised behind it.
    let mut holder = fx.pg().begin().await.unwrap();
    sqlx::query(
        "INSERT INTO analytics.job_cursor (job, cursor, updated_at) VALUES ('crm_sync', NULL, now())
         ON CONFLICT (job) DO NOTHING",
    )
    .execute(&mut *holder)
    .await
    .unwrap();
    sqlx::query("SELECT 1 FROM analytics.job_cursor WHERE job = 'crm_sync' FOR UPDATE")
        .execute(&mut *holder)
        .await
        .unwrap();
    let port = wrapt_analytics::crm_dimensions_purge(fx.analytics_deps(Some(fx.ch.clone())));
    let sys = fx.sys.clone();
    let cleanup = tokio::spawn(async move { port.purge_crm_dimensions(&sys).await });
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(!cleanup.is_finished(), "the cleanup waits for the sync");
    holder.commit().await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), cleanup)
        .await
        .expect("the cleanup proceeds once the lock is free")
        .unwrap()
        .unwrap();
    assert_eq!(dim_rows(&fx).await, Vec::<(&str, u64)>::new());
}

// -- the claim (plan `db-external-calls-analytics` D1, tests C1 to C11, P1) ----------------------

const BOUND: Duration = Duration::from_secs(30);
/// Lease timing of a short test: the lease runs 2 s and is renewed every 0.5 s.
const SHORT: LeaseTiming = LeaseTiming {
    lease: Duration::from_secs(2),
    renew_every: Duration::from_millis(500),
    grace: Duration::from_millis(500),
    settle_every: Duration::from_millis(200),
    settle_bound: Duration::from_secs(10),
};
const BUSY: &str = "a CRM sync is in flight";

async fn bounded<F: Future>(what: &str, f: F) -> F::Output {
    match tokio::time::timeout(BOUND, f).await {
        Ok(out) => out,
        Err(_) => panic!("{what} did not finish within 30 s"),
    }
}

/// A gate the test holds a writer at: `entered` fires when the writer arrives, `open` lets it go.
/// Only the first writer that arrives is held; later ones pass.
#[derive(Default)]
struct Gate {
    entered: Notify,
    open: Notify,
    holder: Mutex<Option<Uuid>>,
    used: AtomicBool,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn hook(self: &Arc<Self>) -> CrmGate {
        let g = self.clone();
        Arc::new(move |holder| {
            let g = g.clone();
            Box::pin(async move {
                if g.used.swap(true, Ordering::SeqCst) {
                    return;
                }
                *g.holder.lock().unwrap() = Some(holder);
                g.entered.notify_one();
                g.open.notified().await;
            })
        })
    }

    async fn wait_entered(&self) {
        bounded("the writer reaching its gate", self.entered.notified()).await;
    }

    fn release(&self) {
        self.open.notify_one();
    }

    fn holder(&self) -> Uuid {
        self.holder.lock().unwrap().expect("the gate held a writer")
    }
}

fn prefix(holder: Uuid) -> String {
    format!("analytics-crm-sync-{}-", holder.hyphenated())
}

fn full() -> CrmSyncArgs {
    CrmSyncArgs {
        full: true,
        tables: None,
    }
}

type Run = tokio::task::JoinHandle<Result<CrmSyncReport, AnalyticsError>>;

async fn join(run: Run) -> CrmSyncReport {
    bounded("the run", run).await.unwrap().unwrap()
}

async fn crash(run: Run) {
    run.abort();
    let _ = bounded("the aborted run", run).await;
}

impl Fx {
    fn spawn_run(&self, args: CrmSyncArgs, probe: CrmSyncProbe) -> Run {
        let deps = self.sync_deps(Some(self.ch.clone()));
        let sys = self.sys.clone();
        tokio::spawn(async move { run_crm_sync_with(&deps, &sys, &args, &probe).await })
    }

    fn spawn_cleanup(
        &self,
        probe: CrmSyncProbe,
    ) -> tokio::task::JoinHandle<Result<(), AnalyticsError>> {
        let deps = self.analytics_deps(Some(self.ch.clone()));
        let sys = self.sys.clone();
        tokio::spawn(async move { purge_crm_dimensions_with(&deps, &sys, &probe).await })
    }

    async fn ensure_fence_row(&self) {
        sqlx::query("INSERT INTO analytics.purge_fence (id) VALUES (true) ON CONFLICT DO NOTHING")
            .execute(self.pg())
            .await
            .unwrap();
    }

    async fn claim_count(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM analytics.crm_sync_claim")
            .fetch_one(self.pg())
            .await
            .unwrap()
    }

    async fn claim_holder(&self) -> Option<Uuid> {
        sqlx::query_scalar("SELECT holder FROM analytics.crm_sync_claim")
            .fetch_optional(self.pg())
            .await
            .unwrap()
    }

    /// The `cursor` of the `crm_sync` row as text (`None` when the cursor or the row is absent).
    async fn cursor(&self) -> Option<String> {
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT cursor::text FROM analytics.job_cursor WHERE job = 'crm_sync'",
        )
        .fetch_optional(self.pg())
        .await
        .unwrap()
        .flatten()
    }

    /// A claim row of a holder that is not in this process.
    async fn insert_claim(&self, holder: Uuid, lease_seconds: i64) {
        sqlx::query(
            "INSERT INTO analytics.crm_sync_claim (holder, cursor_seen, claimed_at, lease_until)
             VALUES ($1, (SELECT updated_at FROM analytics.job_cursor WHERE job = 'crm_sync'),
                     clock_timestamp(), clock_timestamp() + $2 * interval '1 second')",
        )
        .bind(holder)
        .bind(lease_seconds)
        .execute(self.pg())
        .await
        .unwrap();
    }

    async fn claim_expired(&self) -> bool {
        sqlx::query_scalar("SELECT lease_until <= clock_timestamp() FROM analytics.crm_sync_claim")
            .fetch_one(self.pg())
            .await
            .unwrap()
    }

    async fn expire_claim(&self) {
        sqlx::query(
            "UPDATE analytics.crm_sync_claim SET lease_until = clock_timestamp() - interval '1 second'",
        )
        .execute(self.pg())
        .await
        .unwrap();
    }

    async fn full_jobs(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM jobs.job
              WHERE kind = 'analytics.crm_sync' AND args @> '{\"full\": true}'",
        )
        .fetch_one(self.pg())
        .await
        .unwrap()
    }

    async fn until<F, Fut>(&self, what: &str, mut check: F)
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = bool>,
    {
        for _ in 0..200 {
            if check().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{what} did not happen within 10 s");
    }

    async fn running(&self, prefix: &str) -> u64 {
        self.ch
            .client()
            .query_raw(&format!(
                "SELECT count() FROM system.processes WHERE startsWith(query_id, '{prefix}')"
            ))
            .fetch_one::<u64>()
            .await
            .unwrap()
    }

    /// Starts a `sleep(3)` under `prefix` and returns when ClickHouse runs it.
    async fn stray(
        &self,
        prefix: &str,
    ) -> tokio::task::JoinHandle<Result<(), wrapt_clickhouse::ClickHouseError>> {
        let ch = self.ch.tagged(prefix);
        let task = tokio::spawn(async move { ch.execute("SELECT sleep(3) FORMAT Null").await });
        self.until("the stray query running", || async {
            self.running(prefix).await > 0
        })
        .await;
        task
    }

    async fn now_micros(&self) -> i64 {
        sqlx::query_scalar("SELECT (extract(epoch from clock_timestamp()) * 1000000)::bigint")
            .fetch_one(self.pg())
            .await
            .unwrap()
    }

    /// How many statements of `prefix` (the settling `KILL` and `SYSTEM` ones excluded) started
    /// after `since` (microseconds).
    async fn started_after(&self, prefix: &str, since: i64) -> u64 {
        self.ch.execute("SYSTEM FLUSH LOGS").await.unwrap();
        self.count(&format!(
            "SELECT count() FROM system.query_log
              WHERE startsWith(query_id, '{prefix}') AND type = 'QueryStart'
                AND query_start_time_microseconds > fromUnixTimestamp64Micro({since})
                AND NOT startsWith(query, 'KILL') AND NOT startsWith(query, 'SYSTEM')"
        ))
        .await
    }

    /// While a writer is held at a gate no transaction of it is open (checks (a) to (d)).
    async fn assert_no_transaction_open(&self) {
        let mut tx = self.pg().begin().await.unwrap();
        sqlx::query("SELECT 1 FROM analytics.job_cursor WHERE job = 'crm_sync' FOR UPDATE NOWAIT")
            .execute(&mut *tx)
            .await
            .expect("(a) the cursor row is free");
        sqlx::query("SELECT 1 FROM analytics.purge_fence WHERE id FOR UPDATE NOWAIT")
            .execute(&mut *tx)
            .await
            .expect("(b) the purge fence row is free");
        tx.rollback().await.unwrap();
        let idle: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
              WHERE datname = current_database() AND pid <> pg_backend_pid()
                AND state LIKE 'idle in transaction%'",
        )
        .fetch_one(self.pg())
        .await
        .unwrap();
        assert_eq!(idle, 0, "(c) no backend idles in a transaction");
        assert_eq!(self.claim_count().await, 1, "(d) the claim row exists");
    }

    fn purge_handler(&self) -> AnalyticsPluginPurge {
        let p = &self.t.app.platform;
        let search = Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            projects: None,
        }));
        AnalyticsPluginPurge::new(self.analytics_deps(Some(self.ch.clone())), search)
    }
}

macro_rules! fx {
    ($name:literal) => {
        match Fx::new($name).await {
            Some(fx) => fx,
            None => return,
        }
    };
}

// -- C1 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn c1_no_transaction_is_open_while_clickhouse_is_written() {
    let fx = fx!("crm_c1");
    fx.crm_fixture().await;
    fx.ensure_fence_row().await;
    let (claimed, written) = (Gate::new(), Gate::new());
    let run = fx.spawn_run(
        full(),
        CrmSyncProbe {
            after_claim: Some(claimed.hook()),
            after_writes: Some(written.hook()),
            ..CrmSyncProbe::default()
        },
    );
    claimed.wait_entered().await;
    fx.assert_no_transaction_open().await;
    claimed.release();
    written.wait_entered().await;
    fx.assert_no_transaction_open().await;
    assert!(fx.count("SELECT count() FROM {dim}.company_domains").await > 0);
    written.release();
    assert!(join(run).await.cursor_moved);
    assert_eq!(fx.claim_count().await, 0);
}

// -- C2 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn c2_a_live_claim_blocks_a_run_and_a_dead_holder_is_taken_over() {
    let fx = fx!("crm_c2");
    fx.crm_fixture().await;
    let other = Uuid::now_v7();
    fx.insert_claim(other, 120).await;
    let probe = CrmSyncProbe {
        claim_wait: Some(Duration::from_secs(2)),
        ..CrmSyncProbe::default()
    };
    let busy = bounded(
        "the blocked run",
        Box::pin(run_crm_sync_with(
            &fx.sync_deps(Some(fx.ch.clone())),
            &fx.sys,
            &full(),
            &probe,
        )),
    )
    .await;
    assert_eq!(busy, Err(AnalyticsError::Conflict(BUSY.to_owned())));
    assert_eq!(fx.claim_holder().await, Some(other), "the row is untouched");
    assert_eq!(
        fx.count("SELECT count() FROM {dim}.company_domains").await,
        0
    );

    // A holder that died with a statement still running.
    let stray = fx.stray(&format!("{}stray-", prefix(other))).await;
    fx.expire_claim().await;
    let report = bounded(
        "the takeover run",
        fx.spawn_run(full(), CrmSyncProbe::default()),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(report.cursor_moved);
    let ended = bounded("the stray query", stray).await.unwrap();
    assert!(
        ended.is_err(),
        "the dead holder's query was killed: {ended:?}"
    );
    assert_eq!(fx.claim_count().await, 0);
}

// -- C3 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn c3_a_held_claim_is_renewed_and_a_lost_claim_stops_the_run() {
    let fx = fx!("crm_c3");
    fx.crm_fixture().await;
    let lease_epoch = || async {
        sqlx::query_scalar::<_, f64>(
            "SELECT extract(epoch from lease_until)::float8 FROM analytics.crm_sync_claim",
        )
        .fetch_one(fx.pg())
        .await
        .unwrap()
    };
    // The lease (2 s) would end long before the 5 s hold does: renewals keep it.
    let hold: CrmGate = Arc::new(|_| Box::pin(tokio::time::sleep(Duration::from_secs(5))));
    let run = fx.spawn_run(
        full(),
        CrmSyncProbe {
            after_claim: Some(hold),
            timing: Some(SHORT),
            ..CrmSyncProbe::default()
        },
    );
    fx.until("the claim", || async { fx.claim_count().await == 1 })
        .await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let first = lease_epoch().await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let second = lease_epoch().await;
    assert!(second > first, "the lease moved: {first} -> {second}");
    assert!(join(run).await.cursor_moved, "the run completed");

    // A claim handed to another holder: the run stops before its next statement.
    let gate = Gate::new();
    let before = fx.cursor().await;
    let run = fx.spawn_run(
        full(),
        CrmSyncProbe {
            before_first_insert: Some(gate.hook()),
            timing: Some(SHORT),
            ..CrmSyncProbe::default()
        },
    );
    gate.wait_entered().await;
    let me = gate.holder();
    let new_holder = Uuid::now_v7();
    sqlx::query(
        "UPDATE analytics.crm_sync_claim SET holder = $1, lease_until = clock_timestamp() + interval '60 seconds'",
    )
    .bind(new_holder)
    .execute(fx.pg())
    .await
    .unwrap();
    let handed = fx.now_micros().await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    gate.release();
    let result = bounded("the run", run).await.unwrap();
    assert!(result.is_err(), "the run lost its claim: {result:?}");
    assert_eq!(fx.started_after(&prefix(me), handed).await, 0);
    assert_eq!(fx.cursor().await, before, "the cursor did not move");
    assert_eq!(
        fx.claim_holder().await,
        Some(new_holder),
        "the new holder's row stays"
    );
}

// -- C4 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn c4_a_failed_or_cancelled_run_releases_its_claim_once_its_queries_ended() {
    let fx = fx!("crm_c4");
    fx.crm_fixture().await;
    // An error while a query of the run still runs on the server.
    let (ch, stray): (_, Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>) =
        (fx.ch.clone(), Arc::new(Mutex::new(None)));
    let keep = stray.clone();
    let start_stray: CrmGate = Arc::new(move |holder| {
        let (ch, keep) = (ch.clone(), keep.clone());
        Box::pin(async move {
            let prefix = format!("{}stray-", prefix(holder));
            let tagged = ch.tagged(&prefix);
            *keep.lock().unwrap() = Some(tokio::spawn(async move {
                let _ = tagged.execute("SELECT sleep(3) FORMAT Null").await;
            }));
            for _ in 0..100 {
                let n: u64 = ch
                    .client()
                    .query_raw(&format!(
                        "SELECT count() FROM system.processes WHERE startsWith(query_id, '{prefix}')"
                    ))
                    .fetch_one()
                    .await
                    .unwrap();
                if n > 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
    });
    let failed = bounded(
        "the failing run",
        Box::pin(run_crm_sync_with(
            &fx.sync_deps(Some(fx.ch.clone())),
            &fx.sys,
            &full(),
            &CrmSyncProbe {
                before_first_insert: Some(start_stray),
                fail_after_first_insert: true,
                timing: Some(SHORT),
                ..CrmSyncProbe::default()
            },
        )),
    )
    .await;
    assert!(failed.is_err(), "{failed:?}");
    fx.until("the claim released", || async {
        fx.claim_count().await == 0
    })
    .await;
    let task = stray.lock().unwrap().take().unwrap();
    bounded("the stray query", task).await.unwrap();
    assert_eq!(fx.cursor().await, None, "the cursor did not move");

    // A cancelled run (the job was cancelled, the task dropped) settles and releases itself.
    let gate = Gate::new();
    let run = fx.spawn_run(
        full(),
        CrmSyncProbe {
            after_writes: Some(gate.hook()),
            timing: Some(SHORT),
            ..CrmSyncProbe::default()
        },
    );
    gate.wait_entered().await;
    crash(run).await;
    fx.until("the cancelled run's claim released", || async {
        fx.claim_count().await == 0
    })
    .await;
    assert_eq!(fx.cursor().await, None, "the cursor did not move");
}

// -- C5 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn c5_exactly_one_recoverer_takes_over_a_dead_holders_claim() {
    let fx = fx!("crm_c5");
    fx.crm_fixture().await;
    let old = Uuid::now_v7();
    fx.insert_claim(old, 120).await;
    let stray = fx.stray(&format!("{}stray-", prefix(old))).await;
    fx.expire_claim().await;
    let gate = Gate::new();
    let probe = |wait: u64| CrmSyncProbe {
        in_repair: Some(gate.hook()),
        claim_wait: Some(Duration::from_secs(wait)),
        ..CrmSyncProbe::default()
    };
    let a = fx.spawn_run(full(), probe(1));
    let b = fx.spawn_run(full(), probe(1));
    gate.wait_entered().await;
    let winner = gate.holder();
    assert_ne!(winner, old);
    assert_eq!(
        fx.claim_holder().await,
        Some(winner),
        "the winner holds the row"
    );
    // The loser answers busy once its wait ends and sends nothing under a prefix of its own.
    let third = fx.spawn_run(full(), CrmSyncProbe::default());
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(!third.is_finished(), "a third run waits for the winner");
    fx.ch.execute("SYSTEM FLUSH LOGS").await.unwrap();
    let strangers = fx
        .count(&format!(
            "SELECT count() FROM system.query_log
              WHERE startsWith(query_id, 'analytics-crm-sync-') AND type = 'QueryStart'
                AND (current_database = '{dim}' OR has(databases, '{dim}'))
                AND NOT startsWith(query_id, '{}')",
            prefix(old),
            dim = fx.dim
        ))
        .await;
    assert_eq!(strangers, 0, "no recoverer but the winner sent a statement");
    gate.release();
    let (a, b) = (
        bounded("run a", a).await.unwrap(),
        bounded("run b", b).await.unwrap(),
    );
    let (done, loser): (Vec<_>, Vec<_>) = [a, b].into_iter().partition(Result::is_ok);
    assert_eq!(done.len(), 1, "one run took over and completed");
    assert_eq!(loser[0], Err(AnalyticsError::Conflict(BUSY.to_owned())));
    assert!(join(third).await.cursor_moved);
    assert!(
        dim_rows(&fx).await.len() >= 6,
        "the third run's rows are not truncated: {:?}",
        dim_rows(&fx).await
    );
    let _ = bounded("the stray query", stray).await;
    assert_eq!(fx.claim_count().await, 0);
}

// -- C6 ----------------------------------------------------------------------------------------

const ADA_LIVE: &str =
    "SELECT count() FROM {dim}.person_email FINAL WHERE is_deleted = 0 AND person_key = 'P-1'";

#[tokio::test]
async fn c6_an_erasure_waits_for_a_run_in_flight_and_its_tombstone_wins() {
    let fx = fx!("crm_c6");
    fx.crm_fixture().await;
    fx.incremental().await;
    fx.hours(1);
    let before = fx.cursor().await;
    let gate = Gate::new();
    let run = fx.spawn_run(
        full(),
        CrmSyncProbe {
            after_writes: Some(gate.hook()),
            ..CrmSyncProbe::default()
        },
    );
    gate.wait_entered().await;
    assert_eq!(
        fx.count(ADA_LIVE).await,
        2,
        "the run wrote the subject's keys"
    );
    let handler = fx.handler();
    let cx = fx.pcx(Uuid::from_u128(0x61));
    let erase = tokio::spawn(async move {
        handler
            .erase(&cx, &ada_subject(), EraseMode::Delete)
            .await
            .unwrap();
    });
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(!erase.is_finished(), "the erase waits for the run");
    gate.release();
    let report = join(run).await;
    assert!(
        !report.cursor_moved,
        "an erasure waiting for the claim skips the cursor move"
    );
    bounded("the erase", erase).await.unwrap();
    assert_eq!(fx.count(ADA_LIVE).await, 0, "the tombstone is newer");
    assert_eq!(fx.cursor().await, before);
    assert_eq!(fx.full_jobs().await, 1, "a full run was queued");
}

// -- C7 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn c7_an_erasure_takes_over_a_dead_holders_claim() {
    let fx = fx!("crm_c7");
    fx.crm_fixture().await;
    fx.incremental().await;
    fx.hours(1);
    let old = Uuid::now_v7();
    fx.insert_claim(old, 120).await;
    let stray = fx.stray(&format!("{}stray-", prefix(old))).await;
    fx.expire_claim().await;
    let handler = fx.handler();
    let cx = fx.pcx(Uuid::from_u128(0x71));
    bounded(
        "the erase",
        handler.erase(&cx, &ada_subject(), EraseMode::Delete),
    )
    .await
    .unwrap();
    assert_eq!(
        fx.claim_count().await,
        0,
        "the dead claim was settled and deleted"
    );
    let ended = bounded("the stray query", stray).await.unwrap();
    assert!(ended.is_err(), "its query was killed: {ended:?}");
    assert_eq!(fx.count(ADA_LIVE).await, 0);
}

// -- C8 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn c8_the_release_repair_tombstones_the_keys_an_older_erasure_recorded() {
    let fx = fx!("crm_c8");
    fx.crm_fixture().await;
    let gate = Gate::new();
    let run = fx.spawn_run(
        full(),
        CrmSyncProbe {
            after_writes: Some(gate.hook()),
            ..CrmSyncProbe::default()
        },
    );
    gate.wait_entered().await;
    assert_eq!(fx.count(ADA_LIVE).await, 2);
    // An older release's erasure ignores claims: it records the keys and writes its tombstone
    // before the run's rows landed, so nothing of its own is left to do.
    sqlx::query(
        "INSERT INTO analytics.erasure_request (request_id, person_ids, created_at, email_hmacs, person_keys)
         VALUES ($1, '{}', now(), $2, $3)",
    )
    .bind(Uuid::from_u128(0x81))
    .bind(vec![hmac(ADA), hmac(ADA_WORK)])
    .bind(vec!["P-1".to_owned()])
    .execute(fx.pg())
    .await
    .unwrap();
    gate.release();
    join(run).await;
    assert_eq!(
        fx.count(ADA_LIVE).await,
        0,
        "the repair tombstoned the keys"
    );
}

// -- C9 ----------------------------------------------------------------------------------------

#[tokio::test]
async fn c9_the_release_repair_truncates_again_after_an_older_cleanup_reset_the_cursor() {
    let fx = fx!("crm_c9");
    fx.crm_fixture().await;
    let gate = Gate::new();
    let run = fx.spawn_run(
        full(),
        CrmSyncProbe {
            before_first_insert: Some(gate.hook()),
            ..CrmSyncProbe::default()
        },
    );
    gate.wait_entered().await;
    // An older release's cleanup: truncates the tables and resets the cursor.
    for table in CRM_DIMS {
        fx.exec(&format!("TRUNCATE TABLE {{dim}}.{table}")).await;
    }
    sqlx::query(
        "UPDATE analytics.job_cursor SET cursor = NULL, updated_at = now() WHERE job = 'crm_sync'",
    )
    .execute(fx.pg())
    .await
    .unwrap();
    gate.release();
    let report = join(run).await;
    assert_eq!(dim_rows(&fx).await, Vec::<(&str, u64)>::new());
    assert!(
        !report.cursor_moved,
        "the wiped run leaves the next one full"
    );
    assert_eq!(fx.cursor().await, None);
}

// -- C10 ---------------------------------------------------------------------------------------

#[tokio::test]
async fn c10_a_completion_that_overlapped_an_older_run_queues_a_full_run() {
    let fx = fx!("crm_c10");
    fx.crm_fixture().await;
    // (i) an older run holds the cursor row at the completion.
    let gate = Gate::new();
    let run = fx.spawn_run(
        CrmSyncArgs::default(),
        CrmSyncProbe {
            before_complete: Some(gate.hook()),
            ..CrmSyncProbe::default()
        },
    );
    gate.wait_entered().await;
    let mut older = fx.pg().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM analytics.job_cursor WHERE job = 'crm_sync' FOR UPDATE")
        .execute(&mut *older)
        .await
        .unwrap();
    gate.release();
    let report = join(run).await;
    older.commit().await.unwrap();
    assert!(!report.cursor_moved);
    assert_eq!(fx.cursor().await, None);
    assert_eq!(fx.full_jobs().await, 1);
    assert_eq!(fx.claim_count().await, 0);

    // (ii) an older run completed meanwhile: a cursor with a new `updated_at`.
    let gate = Gate::new();
    let run = fx.spawn_run(
        CrmSyncArgs::default(),
        CrmSyncProbe {
            after_writes: Some(gate.hook()),
            ..CrmSyncProbe::default()
        },
    );
    gate.wait_entered().await;
    sqlx::query(
        "UPDATE analytics.job_cursor SET cursor = '2026-10-27T09:00:00Z', updated_at = now()
          WHERE job = 'crm_sync'",
    )
    .execute(fx.pg())
    .await
    .unwrap();
    gate.release();
    let report = join(run).await;
    assert!(!report.cursor_moved);
    assert_eq!(fx.cursor().await.as_deref(), Some("2026-10-27 09:00:00+00"));
    assert_eq!(fx.full_jobs().await, 2);

    // (iii) nothing overlapped: the cursor moves and no job is queued.
    let report = fx.incremental().await;
    assert!(report.cursor_moved);
    assert_eq!(fx.full_jobs().await, 2);
}

/// Review M3: an older run that commits between the completion's cursor read and its lock is an
/// overlap; the lock returns the newest row and the completion judges that one.
#[tokio::test]
async fn c14_an_older_run_committing_between_the_cursor_read_and_the_lock_is_an_overlap() {
    let fx = fx!("crm_c14");
    fx.crm_fixture().await;
    let gate = Gate::new();
    let run = fx.spawn_run(
        CrmSyncArgs::default(),
        CrmSyncProbe {
            between_cursor_reads: Some(gate.hook()),
            ..CrmSyncProbe::default()
        },
    );
    gate.wait_entered().await;
    sqlx::query(
        "UPDATE analytics.job_cursor SET cursor = '2026-10-27T09:00:00Z', updated_at = now()
          WHERE job = 'crm_sync'",
    )
    .execute(fx.pg())
    .await
    .unwrap();
    gate.release();
    let report = join(run).await;
    assert!(!report.cursor_moved);
    assert_eq!(fx.cursor().await.as_deref(), Some("2026-10-27 09:00:00+00"));
    assert_eq!(fx.full_jobs().await, 1);
    assert_eq!(fx.claim_count().await, 0);
}

// -- C11 ---------------------------------------------------------------------------------------

#[tokio::test]
async fn c11_the_crm_cleanup_claims_like_a_run_and_never_needs_the_cursor_lock_again() {
    let fx = fx!("crm_c11");
    fx.crm_fixture().await;
    fx.ensure_fence_row().await;
    fx.incremental().await;
    assert!(fx.cursor().await.is_some());

    // A live claim: the cleanup waits for it.
    let other = Uuid::now_v7();
    fx.insert_claim(other, 120).await;
    let cleanup = fx.spawn_cleanup(CrmSyncProbe::default());
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        !cleanup.is_finished(),
        "the cleanup waits for the live claim"
    );
    assert!(!dim_rows(&fx).await.is_empty());
    sqlx::query("DELETE FROM analytics.crm_sync_claim")
        .execute(fx.pg())
        .await
        .unwrap();
    bounded("the cleanup", cleanup).await.unwrap().unwrap();
    assert_eq!(dim_rows(&fx).await, Vec::<(&str, u64)>::new());
    assert_eq!(fx.claim_count().await, 0);

    // No transaction is open while it truncates, and the cursor is already reset.
    fx.incremental().await;
    assert!(fx.cursor().await.is_some());
    let gate = Gate::new();
    let cleanup = fx.spawn_cleanup(CrmSyncProbe {
        after_claim: Some(gate.hook()),
        ..CrmSyncProbe::default()
    });
    gate.wait_entered().await;
    fx.assert_no_transaction_open().await;
    assert_eq!(fx.cursor().await, None, "the cursor is reset at the claim");
    // An erasure that starts now waits for the claim and neither side times out.
    let handler = fx.handler();
    let cx = fx.pcx(Uuid::from_u128(0xb1));
    let erase = tokio::spawn(async move {
        handler
            .erase(&cx, &ada_subject(), EraseMode::Delete)
            .await
            .unwrap();
    });
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert!(
        !erase.is_finished(),
        "the erasure waits for the cleanup's claim"
    );
    gate.release();
    bounded("the cleanup", cleanup).await.unwrap().unwrap();
    bounded("the erase", erase).await.unwrap();
    assert_eq!(dim_rows(&fx).await, Vec::<(&str, u64)>::new());

    // It works while the Analytics purge fence is set.
    fx.incremental().await;
    sqlx::query("UPDATE analytics.purge_fence SET purging_since = clock_timestamp()")
        .execute(fx.pg())
        .await
        .unwrap();
    let port = wrapt_analytics::crm_dimensions_purge(fx.analytics_deps(Some(fx.ch.clone())));
    bounded("the fenced cleanup", port.purge_crm_dimensions(&fx.sys))
        .await
        .unwrap();
    assert_eq!(dim_rows(&fx).await, Vec::<(&str, u64)>::new());
}

// -- P1 (the Analytics plugin purge, step 0; this binary holds it with the CRM tests) -----------

#[tokio::test]
async fn p1_the_plugin_purge_refuses_a_live_crm_sync_claim_and_recovers_a_dead_one() {
    let fx = fx!("crm_p1");
    fx.crm_fixture().await;
    let handler = fx.purge_handler();
    let cx = Ctx::system("purge-test", fx.t.clock.clone());
    let ctx = || PurgeCtx {
        plugin: "analytics",
        cx: &cx,
    };
    let old = Uuid::now_v7();
    fx.insert_claim(old, 120).await;
    let err = bounded("the purge", handler.purge(ctx()))
        .await
        .expect_err("a live claim fails the purge");
    assert_eq!(err.0, BUSY, "{err:?}");
    assert_eq!(fx.claim_count().await, 1);

    let stray = fx.stray(&format!("{}stray-", prefix(old))).await;
    fx.expire_claim().await;
    let settled = bounded("the purge", handler.purge(ctx())).await;
    if let Err(e) = settled {
        assert_ne!(e.0, BUSY, "{e:?}");
    }
    assert_eq!(fx.claim_count().await, 0, "the dead claim was recovered");
    let ended = bounded("the stray query", stray).await.unwrap();
    assert!(ended.is_err(), "its query was killed: {ended:?}");
}

// -- C13 ---------------------------------------------------------------------------------------

#[tokio::test]
async fn c13_an_interrupted_recovery_does_not_lose_the_old_prefix() {
    let fx = fx!("crm_c13");
    fx.crm_fixture().await;
    let old = Uuid::now_v7();
    fx.insert_claim(old, 120).await;
    fx.expire_claim().await;
    wrapt_analytics::settle_hold::hold(old);
    let handler = fx.purge_handler();
    let cx = Ctx::system("purge-test", fx.t.clock.clone());
    let ctx = || PurgeCtx {
        plugin: "analytics",
        cx: &cx,
    };

    // Taken over, then cancelled while looking at the old prefix: no hand-back.
    // Cancel only once the takeover has committed (polled, so a loaded machine cannot race it).
    let watch = async {
        for _ in 0..400 {
            if fx.claim_holder().await != Some(old) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    };
    let took_over = tokio::select! {
        r = handler.purge(ctx()) => panic!("the held recovery finished: {:?}", r.is_ok()),
        t = watch => t,
    };
    assert!(took_over, "the takeover committed");

    fx.expire_claim().await;
    let err = bounded("the purge", handler.purge(ctx()))
        .await
        .expect_err("the old prefix is still unsettled");
    assert_eq!(err.0, BUSY, "{err:?}");
    assert_eq!(fx.claim_count().await, 1, "the claim is not released");

    wrapt_analytics::settle_hold::release(old);
    fx.expire_claim().await;
    let settled = bounded("the purge", handler.purge(ctx())).await;
    if let Err(e) = settled {
        assert_ne!(e.0, BUSY, "{e:?}");
    }
    assert_eq!(fx.claim_count().await, 0);
}

// -- C12 ---------------------------------------------------------------------------------------

#[tokio::test]
async fn c12_a_takeover_that_cannot_settle_hands_the_row_back_to_the_old_holder() {
    let fx = fx!("crm_c12");
    fx.crm_fixture().await;
    let old = Uuid::now_v7();
    fx.insert_claim(old, 120).await;
    fx.expire_claim().await;
    wrapt_analytics::settle_hold::hold(old);

    // A claimer that took the row over cannot settle the old prefix: the run is refused and the
    // row is the old holder's again, expired.
    let probe = CrmSyncProbe {
        timing: Some(SHORT),
        claim_wait: Some(Duration::from_secs(1)),
        ..CrmSyncProbe::default()
    };
    let refused = bounded(
        "the refused run",
        Box::pin(run_crm_sync_with(
            &fx.sync_deps(Some(fx.ch.clone())),
            &fx.sys,
            &full(),
            &probe,
        )),
    )
    .await;
    assert_eq!(refused, Err(AnalyticsError::Conflict(BUSY.to_owned())));
    assert_eq!(fx.claim_holder().await, Some(old), "handed back");
    assert!(fx.claim_expired().await, "and expired");

    // The purge's recovery hands it back as well and still reports the claim.
    let handler = fx.purge_handler();
    let cx = Ctx::system("purge-test", fx.t.clock.clone());
    let err = bounded(
        "the purge",
        handler.purge(PurgeCtx {
            plugin: "analytics",
            cx: &cx,
        }),
    )
    .await
    .expect_err("an unsettled claim fails the purge");
    assert_eq!(err.0, BUSY, "{err:?}");
    assert_eq!(fx.claim_holder().await, Some(old), "handed back again");
    assert!(fx.claim_expired().await);

    // Settled at last: the next recoverer settles the original prefix and proceeds.
    wrapt_analytics::settle_hold::release(old);
    let settled = bounded(
        "the purge",
        handler.purge(PurgeCtx {
            plugin: "analytics",
            cx: &cx,
        }),
    )
    .await;
    if let Err(e) = settled {
        assert_ne!(e.0, BUSY, "{e:?}");
    }
    assert_eq!(fx.claim_count().await, 0);
}
