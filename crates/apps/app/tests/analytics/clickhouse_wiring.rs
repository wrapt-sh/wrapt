//! ClickHouse wiring (DT2 plan T3): the optional `[clickhouse]` section, the ClickHouse step of
//! `wrapt-server migrate`, the migration lock, the startup check and
//! schema registration. The ClickHouse tests need `WRAPT_TEST_CLICKHOUSE_*` (they skip without
//! it, and fail under `CI`); all need `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use sqlx::{Connection, PgConnection};
use support::{app_pool, config};
use wrapt_app::migrate::{self, MigrateError};
use wrapt_app::{
    App, BuildError, ClickHouseStatus, Overrides, ProcessRole, StartupProblem, build_with,
};
use wrapt_clickhouse::ClickHouse;
use wrapt_clickhouse::migrate::{Databases, SchemaSpec};
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_testkit::TestDb;

const ANALYTICS_MIGRATIONS: usize = 21;
const REVENUE_MIGRATIONS: usize = wrapt_revenue_clickhouse::SCHEMA.migrations.len();

/// The report of the schema `owner`.
fn of<'a>(
    schemas: &'a [wrapt_app::migrate::ClickHouseSchemaReport],
    owner: &str,
) -> &'a wrapt_app::migrate::ClickHouseSchemaReport {
    schemas
        .iter()
        .find(|s| s.owner == owner)
        .unwrap_or_else(|| panic!("no report for {owner}"))
}

/// An app on an empty database (nothing migrated), with `settings` as configuration overrides,
/// the injected ClickHouse handle and `extra` registrations.
async fn build(
    test: &TestDb,
    settings: &[(&str, &str)],
    clickhouse: Option<ClickHouse>,
    extra: Vec<wrapt_app::Registration>,
) -> Result<App, BuildError> {
    let config = config(test, settings);
    Box::pin(build_with(
        config,
        ProcessRole::Server,
        Overrides {
            db: Some(app_pool(test).await),
            clickhouse,
            extra,
            ..Overrides::default()
        },
    ))
    .await
}

/// A started test: an empty Postgres database and the test ClickHouse with prefixed databases.
struct Env {
    test: TestDb,
    /// Keeps the prefixed databases alive; they are dropped with the test.
    _ch: TestClickHouse,
    handle: ClickHouse,
    dbs: Databases,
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
        Some(Self {
            test: TestDb::empty().await.unwrap(),
            _ch: ch,
            handle,
            dbs,
        })
    }

    async fn app(&self) -> App {
        build(&self.test, &[], Some(self.handle.clone()), vec![])
            .await
            .unwrap()
    }

    fn analytics(&self) -> String {
        self.dbs.get("analytics").unwrap().to_owned()
    }

    async fn ledger_count(&self) -> u64 {
        let sql = format!(
            "SELECT count() FROM {}.schema_migrations FINAL",
            self.analytics()
        );
        self.handle
            .client()
            .query_raw(&sql)
            .fetch_one::<u64>()
            .await
            .unwrap()
    }
}

async fn count(handle: &ClickHouse, sql: &str) -> u64 {
    handle
        .client()
        .query_raw(sql)
        .fetch_one::<u64>()
        .await
        .unwrap()
}

#[tokio::test]
async fn migrate_without_clickhouse_succeeds_and_reports_skipped() {
    let test = TestDb::empty().await.unwrap();
    let app = build(&test, &[], None, vec![]).await.unwrap();
    assert!(app.platform.clickhouse.is_none());
    let report = migrate::run(&app, Some(1)).await.unwrap();
    assert_eq!(
        report.clickhouse_lines(),
        ["clickhouse: not configured, skipped"]
    );
}

#[tokio::test]
async fn an_empty_url_is_not_configured() {
    let test = TestDb::empty().await.unwrap();
    let app = build(
        &test,
        &[
            ("WRAPT__CLICKHOUSE__URL", ""),
            ("WRAPT__CLICKHOUSE__PASSWORD", "never-shown-pw"),
        ],
        None,
        vec![],
    )
    .await
    .unwrap();
    assert!(app.platform.clickhouse.is_none());
}

#[tokio::test]
async fn a_configured_url_builds_a_handle_without_io() {
    let test = TestDb::empty().await.unwrap();
    // Nothing listens on port 1: building must not touch the network.
    let app = build(
        &test,
        &[
            ("WRAPT__CLICKHOUSE__URL", "http://127.0.0.1:1"),
            ("WRAPT__CLICKHOUSE__PASSWORD", "never-shown-pw"),
        ],
        None,
        vec![],
    )
    .await
    .unwrap();
    let handle = app.platform.clickhouse.as_ref().unwrap();
    assert_eq!(handle.url(), "http://127.0.0.1:1");
    // The production databases are the registered schemas' own names.
    assert_eq!(handle.databases().get("analytics"), Some("analytics"));
    assert_eq!(handle.databases().get("dim"), Some("dim"));
    assert_eq!(handle.databases().get("revenue_raw"), Some("revenue_raw"));
    assert_eq!(handle.databases().get("revenue_dict"), Some("revenue_dict"));
    assert_eq!(handle.databases().get("revenue_api"), Some("revenue_api"));
}

#[tokio::test]
async fn migrate_against_an_unreachable_clickhouse_fails_naming_the_url_but_not_the_password() {
    let test = TestDb::empty().await.unwrap();
    let app = build(
        &test,
        &[
            ("WRAPT__CLICKHOUSE__URL", "http://127.0.0.1:1"),
            ("WRAPT__CLICKHOUSE__PASSWORD", "never-shown-pw"),
        ],
        None,
        vec![],
    )
    .await
    .unwrap();
    let error = migrate::run(&app, Some(1)).await.unwrap_err();
    assert!(matches!(error, MigrateError::ClickHouse(_)), "{error:?}");
    let text = error.to_string();
    assert!(text.contains("http://127.0.0.1:1"), "{text}");
    assert!(text.contains("analytics profile"), "{text}");
    assert!(text.contains("WRAPT_CH_PASSWORD"), "{text}");
    assert!(!text.contains("never-shown-pw"), "{text}");
    assert!(!format!("{error:?}").contains("never-shown-pw"));
}

#[tokio::test]
async fn migrate_applies_the_analytics_schema_and_a_second_run_applies_nothing() {
    let Some(env) = Env::new("migrate_applies_the_analytics_schema").await else {
        return;
    };
    let app = env.app().await;
    let report = migrate::run(&app, Some(1)).await.unwrap();
    let schemas = report.clickhouse.schemas().unwrap();
    // The A/B tests schema follows analytics' (its view is chained on the raw exposure table).
    assert_eq!(schemas.len(), 3);
    assert_eq!(of(schemas, "analytics").applied.len(), ANALYTICS_MIGRATIONS);
    assert!(of(schemas, "analytics").skipped.is_empty());
    assert_eq!(of(schemas, "ab").applied.len(), 2);
    assert_eq!(of(schemas, "revenue").applied.len(), REVENUE_MIGRATIONS);
    assert!(of(schemas, "revenue").skipped.is_empty());
    assert_eq!(env.ledger_count().await, ANALYTICS_MIGRATIONS as u64);
    let revenue_ledger = count(
        &env.handle,
        &format!(
            "SELECT count() FROM {}.schema_migrations FINAL",
            env.dbs.get("revenue_raw").unwrap()
        ),
    )
    .await;
    assert_eq!(revenue_ledger, REVENUE_MIGRATIONS as u64);
    let tables = count(
        &env.handle,
        &format!(
            "SELECT count() FROM system.tables WHERE database = '{}' AND name = 'events'",
            env.analytics()
        ),
    )
    .await;
    assert_eq!(tables, 1);
    let lines = report.clickhouse_lines();
    assert_eq!(lines.len(), 3);
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("clickhouse analytics: applied [")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("clickhouse revenue: applied [")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("clickhouse ab: applied [")),
        "{lines:?}"
    );

    let again = migrate::run(&app, Some(2)).await.unwrap();
    let schemas = again.clickhouse.schemas().unwrap();
    assert!(schemas.iter().all(|s| s.applied.is_empty()));
    assert_eq!(of(schemas, "analytics").skipped.len(), ANALYTICS_MIGRATIONS);
    assert_eq!(of(schemas, "ab").skipped.len(), 2);
    assert_eq!(of(schemas, "revenue").skipped.len(), REVENUE_MIGRATIONS);
    assert_eq!(env.ledger_count().await, ANALYTICS_MIGRATIONS as u64);
}

/// A person whose upgrade failed restores the Postgres dump and starts the older version again. The
/// analytics store is not in that dump and stays as the newer version left it, so the older server
/// has to start with it. The command `migrate` still refuses it.
#[tokio::test]
async fn an_older_server_starts_with_a_store_that_a_newer_version_migrated() {
    let Some(env) = Env::new("an_older_server_starts_with_a_newer_store").await else {
        return;
    };
    let app = env.app().await;
    // On an empty store the start migrates like the command.
    let first = migrate::run_at_start(&app).await.unwrap();
    let schemas = first.clickhouse.schemas().unwrap();
    assert_eq!(of(schemas, "analytics").applied.len(), ANALYTICS_MIGRATIONS);

    let ledger = format!("{}.schema_migrations", env.analytics());
    let execute = async |sql: String| {
        env.handle.client().query_raw(&sql).execute().await.unwrap();
    };
    execute(format!(
        "INSERT INTO {ledger} (version, name, checksum) \
         VALUES (99991231000000, 'from_a_newer_release', '{}')",
        "0".repeat(64)
    ))
    .await;
    let refused = migrate::run(&app, Some(2)).await.unwrap_err().to_string();
    assert!(refused.contains("99991231000000"), "{refused}");
    let started = migrate::run_at_start(&app).await.unwrap();
    let schemas = started.clickhouse.schemas().unwrap();
    assert_eq!(schemas.len(), 3);
    assert!(schemas.iter().all(|s| s.applied.is_empty()));
    assert_eq!(of(schemas, "analytics").skipped.len(), ANALYTICS_MIGRATIONS);

    // A store that also lacks a migration of this version is not one that it can work with.
    execute(format!(
        "ALTER TABLE {ledger} DELETE WHERE version = 20261205100000 SETTINGS mutations_sync = 1"
    ))
    .await;
    let refused = migrate::run_at_start(&app).await.unwrap_err().to_string();
    assert!(refused.contains("99991231000000"), "{refused}");
}

/// Review M2: the ClickHouse step waits for the Postgres advisory lock another session holds.
#[tokio::test]
async fn migrate_waits_for_the_advisory_lock_before_it_touches_clickhouse() {
    let Some(env) = Env::new("migrate_waits_for_the_advisory_lock").await else {
        return;
    };
    let app = Arc::new(env.app().await);

    let mut holder = PgConnection::connect_with(&env.test.connect_options())
        .await
        .unwrap();
    let key = migrate::clickhouse_lock_key();
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(key)
        .execute(&mut holder)
        .await
        .unwrap();

    let task = {
        let app = Arc::clone(&app);
        tokio::spawn(async move { migrate::run(&app, Some(1)).await })
    };

    // Wait until migrate is blocked on the lock (its Postgres steps come first).
    let mut blocked = false;
    for _ in 0..600 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
             AND wait_event_type = 'Lock' AND query LIKE '%pg_advisory_lock%'",
        )
        .fetch_one(env.test.admin())
        .await
        .unwrap();
        if waiting > 0 {
            blocked = true;
            break;
        }
        assert!(
            !task.is_finished(),
            "migrate finished while the lock was held"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(blocked, "migrate never waited for the advisory lock");

    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!task.is_finished());
    let ledgers = count(
        &env.handle,
        &format!(
            "SELECT count() FROM system.tables WHERE database = '{}' AND name = 'schema_migrations'",
            env.analytics()
        ),
    )
    .await;
    assert_eq!(ledgers, 0, "the ClickHouse step started without the lock");

    sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(key)
        .execute(&mut holder)
        .await
        .unwrap();
    let report = tokio::time::timeout(Duration::from_secs(120), task)
        .await
        .expect("migrate completes after the lock is released")
        .unwrap()
        .unwrap();
    assert_eq!(
        of(report.clickhouse.schemas().unwrap(), "analytics")
            .applied
            .len(),
        ANALYTICS_MIGRATIONS
    );
    assert_eq!(env.ledger_count().await, ANALYTICS_MIGRATIONS as u64);
}

#[tokio::test]
async fn the_lock_is_released_when_migrate_ends() {
    let Some(env) = Env::new("the_lock_is_released_when_migrate_ends").await else {
        return;
    };
    let app = env.app().await;
    migrate::run(&app, Some(1)).await.unwrap();
    let mut other = PgConnection::connect_with(&env.test.connect_options())
        .await
        .unwrap();
    let got: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(migrate::clickhouse_lock_key())
        .fetch_one(&mut other)
        .await
        .unwrap();
    assert!(got, "migrate left the advisory lock held");
}

#[tokio::test]
async fn startup_passes_on_a_current_schema_and_tolerates_a_newer_one() {
    let Some(env) = Env::new("startup_passes_on_a_current_schema").await else {
        return;
    };
    let app = env.app().await;
    migrate::run(&app, Some(1)).await.unwrap();

    let report = app.startup_checks(None).await.unwrap();
    assert_eq!(
        report.clickhouse,
        ClickHouseStatus::Current { newer: vec![] }
    );

    // Review B1: a newer binary applied one more migration; a rollback still starts.
    env.handle
        .execute(&format!(
            "INSERT INTO {}.schema_migrations (version, name, checksum) \
             VALUES (29990101000000, 'from_the_future', '{}')",
            env.analytics(),
            "a".repeat(64)
        ))
        .await
        .unwrap();
    let report = app.startup_checks(None).await.unwrap();
    assert_eq!(
        report.clickhouse,
        ClickHouseStatus::Current {
            newer: vec![29_990_101_000_000]
        }
    );
}

#[tokio::test]
async fn startup_fails_when_a_ledger_row_is_missing() {
    let Some(env) = Env::new("startup_fails_when_a_ledger_row_is_missing").await else {
        return;
    };
    let app = env.app().await;
    migrate::run(&app, Some(1)).await.unwrap();
    env.handle
        .execute(&format!(
            "ALTER TABLE {}.schema_migrations DELETE WHERE version = 20261027100500 \
             SETTINGS mutations_sync = 2",
            env.analytics()
        ))
        .await
        .unwrap();
    let error = app.startup_checks(None).await.unwrap_err();
    assert_eq!(error.problems.len(), 1, "{error}");
    assert!(
        matches!(&error.problems[0], StartupProblem::ClickHouse(_)),
        "{error}"
    );
    let text = error.to_string();
    assert!(text.contains("20261027100500"), "{text}");
    assert!(text.contains("wrapt-server migrate"), "{text}");
}

#[tokio::test]
async fn startup_fails_on_a_changed_ledger_checksum() {
    let Some(env) = Env::new("startup_fails_on_a_changed_ledger_checksum").await else {
        return;
    };
    let app = env.app().await;
    migrate::run(&app, Some(1)).await.unwrap();
    env.handle
        .execute(&format!(
            "ALTER TABLE {}.schema_migrations UPDATE checksum = '{}' \
             WHERE version = 20261027100500 SETTINGS mutations_sync = 2",
            env.analytics(),
            "b".repeat(64)
        ))
        .await
        .unwrap();
    let error = app.startup_checks(None).await.unwrap_err();
    assert!(
        matches!(&error.problems[0], StartupProblem::ClickHouse(_)),
        "{error}"
    );
    assert!(error.to_string().contains("20261027100500"), "{error}");
}

#[tokio::test]
async fn startup_starts_when_clickhouse_is_unreachable() {
    let test = TestDb::empty().await.unwrap();
    let app = build(
        &test,
        &[
            ("WRAPT__CLICKHOUSE__URL", "http://127.0.0.1:1"),
            ("WRAPT__CLICKHOUSE__PASSWORD", "never-shown-pw"),
        ],
        None,
        vec![],
    )
    .await
    .unwrap();
    // Postgres side: migrate without ClickHouse by building a second app, then check with ours.
    let plain = build(&test, &[], None, vec![]).await.unwrap();
    migrate::run(&plain, Some(1)).await.unwrap();
    let report = app.startup_checks(None).await.unwrap();
    match report.clickhouse {
        ClickHouseStatus::Unreachable { url } => assert_eq!(url, "http://127.0.0.1:1"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn startup_without_clickhouse_reports_not_configured() {
    let test = TestDb::empty().await.unwrap();
    let app = build(&test, &[], None, vec![]).await.unwrap();
    migrate::run(&app, Some(1)).await.unwrap();
    let report = app.startup_checks(None).await.unwrap();
    assert_eq!(report.clickhouse, ClickHouseStatus::NotConfigured);
}

const SPEC_A: SchemaSpec = SchemaSpec {
    owner: "analytics",
    databases: &["extra_one"],
    ledger_database: "extra_one",
    migrations: &[],
};
const SPEC_B: SchemaSpec = SchemaSpec {
    owner: "other",
    databases: &["dim"],
    ledger_database: "dim",
    migrations: &[],
};
const SPEC_C: SchemaSpec = SchemaSpec {
    owner: "other",
    databases: &["other_db"],
    ledger_database: "other_db",
    migrations: &[],
};

#[tokio::test]
async fn a_duplicate_schema_owner_or_database_is_a_build_error() {
    let test = TestDb::empty().await.unwrap();
    let register = |specs: Vec<SchemaSpec>| -> Vec<wrapt_app::Registration> {
        vec![Box::new(move |app: &mut wrapt_app::AppBuilder| {
            for spec in specs {
                app.clickhouse_schema(spec);
            }
        })]
    };

    let error = build(&test, &[], None, register(vec![SPEC_A]))
        .await
        .unwrap_err();
    let BuildError::Registration { problems } = error else {
        panic!("expected a registration error")
    };
    assert!(
        problems
            .iter()
            .any(|p| p.contains("`analytics`") && p.contains("twice")),
        "{problems:?}"
    );

    let error = build(&test, &[], None, register(vec![SPEC_B]))
        .await
        .unwrap_err();
    let BuildError::Registration { problems } = error else {
        panic!("expected a registration error")
    };
    assert!(
        problems.iter().any(|p| p.contains("database `dim`")),
        "{problems:?}"
    );

    // A schema that collides with nothing registers fine.
    build(&test, &[], None, register(vec![SPEC_C]))
        .await
        .unwrap();
}
