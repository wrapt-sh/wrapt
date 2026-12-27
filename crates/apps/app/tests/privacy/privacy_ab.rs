//! The A/B tests C15 handler over ClickHouse (DT10 A19b, plan D26): `find`, `export` and
//! `erase` of a visitor id and of a product user id through the wired expander, and the rule that
//! an erasure never completes for identifiers it cannot expand while exposures exist. Needs
//! `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*` (the tests skip without ClickHouse
//! and fail under `CI`).
//!
//! Fictional data only: invented experiment keys, units and `.example` namespaces.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_ab::{AbPrivacy, ExpandedKeys, SubjectExpander, SubjectKeys};
use wrapt_ab_api::AbError;
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_clickhouse::ClickHouse;
use wrapt_clickhouse::migrate::{Databases, run};
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::Ctx;
use wrapt_privacy_api::{
    EraseAction, EraseMode, LegalHolds, PrivacyCtx, PrivacyError, PrivacyHandler,
    SubjectIdentifiers, SubjectKind,
};
use wrapt_testkit::TestDb;

/// 2026-10-01T00:00:00Z.
const BASE: i64 = 1_790_812_800_000;
const NS: &str = "acme.example";
const STORE: &str = "clickhouse:experiments.exposures_first";

struct Env {
    _ch: TestClickHouse,
    handle: ClickHouse,
    dbs: Databases,
    app: wrapt_app::App,
    _test: TestDb,
}

impl Env {
    async fn new(name: &str) -> Option<Self> {
        let ch = TestClickHouse::require(name)?;
        ch.ensure_dict_user().await;
        let dbs = ch.databases(&[
            "analytics",
            "dim",
            "experiments",
            "revenue_raw",
            "revenue_dict",
            "revenue_api",
        ]);
        let handle = ch.handle(dbs.clone());
        let test = TestDb::new().await.unwrap();
        let app = Box::pin(build_with(
            support::config(&test, &[]),
            ProcessRole::Server,
            Overrides {
                db: Some(support::app_pool(&test).await),
                clickhouse: Some(handle.clone()),
                ..Overrides::default()
            },
        ))
        .await
        .unwrap();
        let handle = app.platform.clickhouse.clone().unwrap();
        for spec in &app.clickhouse_schemas {
            run(&handle, spec, handle.databases(), &ch.lock())
                .await
                .unwrap();
        }
        sqlx::query(
            "INSERT INTO analytics.property (slug, name, kind, namespace, timezone, version, created_at, updated_at, project_id)
             VALUES ('acme-web', 'Acme web', 'web', 'acme.example', 'UTC', 1, now(), now(), '01930000-0000-7000-8000-00000000de01')",
        )
        .execute(test.admin())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO analytics.consent_policy (property_id, version, default_mode, created_at)
             SELECT id, 1, 'full', now() FROM analytics.property WHERE slug = 'acme-web'",
        )
        .execute(test.admin())
        .await
        .unwrap();
        Some(Self {
            _ch: ch,
            handle,
            dbs,
            app,
            _test: test,
        })
    }

    fn a(&self) -> String {
        self.dbs.get("analytics").unwrap().to_owned()
    }

    fn x(&self) -> String {
        self.dbs.get("experiments").unwrap().to_owned()
    }

    async fn exec(&self, sql: &str) {
        self.handle
            .execute(sql)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }

    /// A production exposure through the raw table and the view.
    async fn expose(&self, key: &str, unit_type: &str, unit: &str, variation: &str, ts_ms: i64) {
        self.exec(&format!(
            "INSERT INTO `{a}`.experiment_exposures (namespace, property_id, experiment_key, phase, \
             variation_key, unit_type, unit_id, timestamp, uuid, environment, is_internal) \
             VALUES ('{NS}', 7, '{key}', 1, '{variation}', '{unit_type}', '{unit}', \
             fromUnixTimestamp64Milli({ts_ms}, 'UTC'), generateUUIDv4(), 'production', 0)",
            a = self.a(),
        ))
        .await;
    }

    async fn units(&self) -> Vec<String> {
        self.handle
            .client()
            .query_raw(&format!(
                "SELECT concat(experiment_key, '|', unit_type, '|', unit_id) \
                 FROM `{}`.exposures_first GROUP BY experiment_key, unit_type, unit_id ORDER BY 1",
                self.x()
            ))
            .fetch_all::<String>()
            .await
            .unwrap()
    }

    fn pcx(&self) -> PrivacyCtx {
        PrivacyCtx::system(
            "ab",
            self.app.platform.clock.clone(),
            LegalHolds::empty(),
            Some(Uuid::now_v7()),
        )
    }

    fn wired(&self) -> AbPrivacy {
        wrapt_app::ab_privacy(&self.app.platform)
    }

    fn with_expander(&self, expander: Arc<dyn SubjectExpander>) -> AbPrivacy {
        AbPrivacy::new(
            self.app.platform.db.clone(),
            wrapt_app::ab_exposure_subjects(&self.app.platform),
            expander,
        )
    }
}

struct FailingExpander;

#[async_trait]
impl SubjectExpander for FailingExpander {
    async fn expand(&self, _: &Ctx, _: &SubjectKeys) -> Result<ExpandedKeys, AbError> {
        Err(AbError::Unavailable)
    }
}

fn visitor(id: &str) -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Visitor);
    s.visitor_ids.push(id.into());
    s
}

fn deleted(report: &wrapt_privacy_api::EraseReport) -> u64 {
    report
        .entries
        .iter()
        .filter(|e| e.store == STORE && e.action == EraseAction::Deleted)
        .map(|e| e.count)
        .sum()
}

#[tokio::test]
async fn a_visitor_id_is_found_exported_and_erased() {
    let Some(env) = Env::new("ab_privacy_visitor").await else {
        return;
    };
    env.expose("AB-1", "visitor", "v-1", "B", BASE + 1_000)
        .await;
    env.expose("AB-1", "visitor", "v-1", "A", BASE + 9_000)
        .await;
    env.expose("AB-2", "visitor", "v-1", "A", BASE + 2_000)
        .await;
    env.expose("AB-1", "visitor", "v-2", "A", BASE + 3_000)
        .await;
    let h = env.wired();
    let found = h.find(&env.pcx(), &visitor("v-1")).await.unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(
        (found[0].store.as_str(), found[0].relation.as_str()),
        (STORE, "visitor")
    );
    assert_eq!(found[0].count, 2, "one aggregated row per experiment");
    let bundle = h.export(&env.pcx(), &visitor("v-1")).await.unwrap();
    let rows = &bundle.sections[0].rows;
    assert_eq!(bundle.sections[0].store, STORE);
    assert_eq!(rows.len(), 2);
    let first = &rows[0].data;
    assert_eq!(first["experiment_key"], "AB-1");
    assert_eq!(first["unit_type"], "visitor");
    assert_eq!(first["phase"], 1);
    assert_eq!(first["variant"], "B", "the first exposure's variant");
    assert!(
        first["first_exposure_at"]
            .as_str()
            .unwrap()
            .starts_with("2026-10-01T00:00:01"),
        "{first}"
    );
    assert!(first.get("experiment_title").is_some());
    // Nothing is deleted by find or export.
    assert_eq!(env.units().await.len(), 3);
    let report = h
        .erase(&env.pcx(), &visitor("v-1"), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(deleted(&report), 2);
    assert_eq!(env.units().await, ["AB-1|visitor|v-2"]);
    let again = h
        .erase(&env.pcx(), &visitor("v-1"), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(deleted(&again), 0);
    assert!(
        h.find(&env.pcx(), &visitor("v-1"))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_product_user_id_is_erased_through_the_wired_expander() {
    let Some(env) = Env::new("ab_privacy_user").await else {
        return;
    };
    let ada = Uuid::from_u128(0x0190_b0a1_0000_7000_8000_0000_0000_00a1);
    let bob = Uuid::from_u128(0x0190_b0a1_0000_7000_8000_0000_0000_00b2);
    env.expose("AB-1", "user", &ada.to_string(), "B", BASE + 1_000)
        .await;
    env.expose("AB-3", "user", &ada.to_string(), "A", BASE + 2_000)
        .await;
    env.expose("AB-1", "user", &bob.to_string(), "A", BASE + 3_000)
        .await;
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids.push(ada);
    let h = env.wired();
    let found = h.find(&env.pcx(), &s).await.unwrap();
    assert_eq!(
        (found[0].relation.as_str(), found[0].count),
        ("user", 2),
        "{found:?}"
    );
    let report = h.erase(&env.pcx(), &s, EraseMode::Delete).await.unwrap();
    assert_eq!(deleted(&report), 2);
    assert_eq!(env.units().await, [format!("AB-1|user|{bob}")]);
}

#[tokio::test]
async fn an_unexpandable_subject_is_unavailable_while_exposures_exist_and_completes_without() {
    let Some(env) = Env::new("ab_privacy_unavailable").await else {
        return;
    };
    env.expose("AB-1", "visitor", "v-1", "B", BASE + 1_000)
        .await;
    let h = env.with_expander(Arc::new(FailingExpander));
    let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    s.emails.push("ada@acme.example".into());
    assert!(matches!(
        h.find(&env.pcx(), &s).await,
        Err(PrivacyError::Unavailable(_))
    ));
    assert!(matches!(
        h.export(&env.pcx(), &s).await,
        Err(PrivacyError::Unavailable(_))
    ));
    assert!(matches!(
        h.erase(&env.pcx(), &s, EraseMode::Delete).await,
        Err(PrivacyError::Unavailable(_))
    ));
    assert_eq!(
        env.units().await.len(),
        1,
        "a failed erasure deletes nothing"
    );
    // The same subject, once the table holds no rows, completes without the expander.
    env.exec(&format!("TRUNCATE TABLE `{}`.exposures_first", env.x()))
        .await;
    assert!(h.find(&env.pcx(), &s).await.unwrap().is_empty());
    let report = h.erase(&env.pcx(), &s, EraseMode::Delete).await.unwrap();
    assert!(report.entries.is_empty() && report.pending.is_empty());
}
