//! Runner tests on fixture migrations (plan T1.3). They need a ClickHouse server
//! (`WRAPT_TEST_CLICKHOUSE_*`) and skip without one.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use wrapt_clickhouse::migrate::{
    self, MigrateError, Migration, RunReport, SchemaSpec, SchemaState,
};
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_clickhouse::{ClickHouse, ClickHouseConfig, Databases};
use wrapt_config::Secret;

const M1: Migration = Migration {
    version: 20_260_101_000_001,
    name: "create_items",
    sql: include_str!("../fixtures/20260101000001_create_items.sql"),
};
const M2: Migration = Migration {
    version: 20_260_101_000_002,
    name: "seed_items",
    sql: include_str!("../fixtures/20260101000002_seed_items.sql"),
};
const M3: Migration = Migration {
    version: 20_260_101_000_003,
    name: "items_view",
    sql: include_str!("../fixtures/20260101000003_items_view.sql"),
};
const M4_FAILS: Migration = Migration {
    version: 20_260_101_000_004,
    name: "fails_on_second_statement",
    sql: include_str!("../fixtures/20260101000004_fails_on_second_statement.sql"),
};
const VIEW_V1: Migration = Migration {
    version: 20_260_101_000_005,
    name: "view_v1",
    sql: include_str!("../fixtures/20260101000005_view_v1.sql"),
};
const VIEW_V2: Migration = Migration {
    version: 20_260_101_000_006,
    name: "view_v2",
    sql: include_str!("../fixtures/20260101000006_view_v2.sql"),
};

static ALL_THREE: [Migration; 3] = [M1, M2, M3];
static FIRST_TWO: [Migration; 2] = [M1, M2];
static FIRST_AND_THIRD: [Migration; 2] = [M1, M3];
static WITH_FAILING: [Migration; 2] = [M1, M4_FAILS];
static TWO_VIEWS: [Migration; 3] = [M1, VIEW_V1, VIEW_V2];
static DECREASING: [Migration; 2] = [M2, M1];

fn spec(migrations: &'static [Migration]) -> SchemaSpec {
    SchemaSpec {
        owner: "fixture",
        databases: &["fx"],
        ledger_database: "fx",
        migrations,
    }
}

struct Env {
    t: TestClickHouse,
    dbs: Databases,
    ch: ClickHouse,
}

fn env(name: &str) -> Option<Env> {
    let t = TestClickHouse::require(name)?;
    let dbs = t.databases(&["fx"]);
    let ch = t.handle(dbs.clone());
    Some(Env { t, dbs, ch })
}

impl Env {
    fn fx(&self) -> &str {
        self.dbs.get("fx").unwrap()
    }

    async fn count(&self, sql: &str) -> u64 {
        self.ch
            .client()
            .query_raw(sql)
            .fetch_one::<u64>()
            .await
            .unwrap()
    }

    async fn ledger_versions(&self) -> Vec<u64> {
        self.ch
            .client()
            .query_raw(&format!(
                "SELECT version FROM {}.schema_migrations FINAL ORDER BY version",
                self.fx()
            ))
            .fetch_all::<u64>()
            .await
            .unwrap()
    }

    async fn run(&self, s: &SchemaSpec) -> Result<RunReport, MigrateError> {
        migrate::run(&self.ch, s, &self.dbs, &self.t.lock()).await
    }
}

#[tokio::test]
async fn first_run_applies_all_and_second_applies_nothing() {
    let Some(e) = env("first_run_applies_all_and_second_applies_nothing") else {
        return;
    };
    let s = spec(&ALL_THREE);

    let report = e.run(&s).await.unwrap();
    assert_eq!(report.applied, [M1.version, M2.version, M3.version]);
    assert!(report.skipped.is_empty());
    assert_eq!(
        e.ledger_versions().await,
        [M1.version, M2.version, M3.version]
    );
    // The ledger row carries the checksum of the file as written.
    let sum =
        e.ch.client()
            .query_raw(&format!(
                "SELECT toString(checksum) FROM {}.schema_migrations FINAL WHERE version = {}",
                e.fx(),
                M1.version
            ))
            .fetch_one::<String>()
            .await
            .unwrap();
    assert_eq!(sum, migrate::checksum(M1.sql));
    // Placeholders were substituted in identifiers and in string literals; the splitter kept
    // semicolons inside strings.
    let names =
        e.ch.client()
            .query_raw(&format!("SELECT name FROM {}.items_v ORDER BY id", e.fx()))
            .fetch_all::<String>()
            .await
            .unwrap();
    assert_eq!(names, ["alpha;one".to_owned(), format!("it's {}", e.fx())]);

    let again = e.run(&s).await.unwrap();
    assert!(again.applied.is_empty());
    assert_eq!(again.skipped, [M1.version, M2.version, M3.version]);
    assert_eq!(
        e.count(&format!("SELECT count() FROM {}.items", e.fx()))
            .await,
        2
    );
    assert_eq!(e.ledger_versions().await.len(), 3);
}

#[tokio::test]
async fn failure_on_second_statement_leaves_no_row_and_the_fixed_run_applies_it() {
    let Some(e) = env("failure_on_second_statement") else {
        return;
    };
    let s = spec(&WITH_FAILING);

    let err = e.run(&s).await.unwrap_err();
    assert!(
        matches!(err, MigrateError::Statement { version, statement: 2, .. } if version == M4_FAILS.version),
        "{err}"
    );
    // The first migration is recorded, the failed one is not; its first statement ran.
    assert_eq!(e.ledger_versions().await, [M1.version]);
    assert_eq!(
        e.count(&format!(
            "SELECT count() FROM system.tables WHERE database = '{}' AND name = 'marker'",
            e.fx()
        ))
        .await,
        1
    );

    // Fix the cause (the table the second statement needs) and run again: the migration starts
    // from its first, idempotent statement.
    e.ch.execute(&format!(
        "CREATE TABLE {}.later (v UInt8) ENGINE = MergeTree ORDER BY v",
        e.fx()
    ))
    .await
    .unwrap();
    let report = e.run(&s).await.unwrap();
    assert_eq!(report.applied, [M4_FAILS.version]);
    assert_eq!(report.skipped, [M1.version]);
    assert_eq!(e.ledger_versions().await, [M1.version, M4_FAILS.version]);
    assert_eq!(
        e.count(&format!("SELECT count() FROM {}.later", e.fx()))
            .await,
        1
    );
}

#[tokio::test]
async fn changed_checksum_is_modified_and_nothing_is_applied() {
    let Some(e) = env("changed_checksum") else {
        return;
    };
    e.run(&spec(&FIRST_TWO)).await.unwrap();

    // Version 2 now has other text; version 3 is new.
    static CHANGED: [Migration; 3] = [
        M1,
        Migration {
            sql: "INSERT INTO ${fx}.items (id, name) VALUES (9, 'x')",
            ..M2
        },
        M3,
    ];
    let err = e.run(&spec(&CHANGED)).await.unwrap_err();
    assert!(
        matches!(&err, MigrateError::Modified { versions } if versions == &[M2.version]),
        "{err}"
    );
    assert_eq!(e.ledger_versions().await, [M1.version, M2.version]);
    assert_eq!(
        e.count(&format!(
            "SELECT count() FROM system.tables WHERE database = '{}' AND name = 'items_v'",
            e.fx()
        ))
        .await,
        0
    );
    assert_eq!(
        migrate::check(&e.ch, &spec(&CHANGED), &e.dbs)
            .await
            .unwrap(),
        SchemaState::Modified {
            versions: vec![M2.version]
        }
    );
}

#[tokio::test]
async fn unknown_ledger_version_fails_run_but_check_is_current() {
    let Some(e) = env("unknown_ledger_version") else {
        return;
    };
    // A newer binary migrated three versions.
    e.run(&spec(&ALL_THREE)).await.unwrap();

    // The previous binary embeds two (review B1: rollback).
    let old = spec(&FIRST_TWO);
    let err = e.run(&old).await.unwrap_err();
    assert!(
        matches!(&err, MigrateError::Unknown { versions } if versions == &[M3.version]),
        "{err}"
    );
    assert_eq!(
        migrate::check(&e.ch, &old, &e.dbs).await.unwrap(),
        SchemaState::Current {
            newer: vec![M3.version]
        }
    );
}

#[tokio::test]
async fn check_reports_current_behind_and_modified() {
    let Some(e) = env("check_states") else { return };

    // Never migrated: behind, and the check does not create anything.
    let s = spec(&ALL_THREE);
    assert_eq!(
        migrate::check(&e.ch, &s, &e.dbs).await.unwrap(),
        SchemaState::Behind {
            pending: vec![M1.version, M2.version, M3.version]
        }
    );
    assert_eq!(
        e.count(&format!(
            "SELECT count() FROM system.databases WHERE name = '{}'",
            e.fx()
        ))
        .await,
        0
    );

    e.run(&spec(&FIRST_TWO)).await.unwrap();
    assert_eq!(
        migrate::check(&e.ch, &s, &e.dbs).await.unwrap(),
        SchemaState::Behind {
            pending: vec![M3.version]
        }
    );

    e.run(&s).await.unwrap();
    assert_eq!(
        migrate::check(&e.ch, &s, &e.dbs).await.unwrap(),
        SchemaState::Current { newer: vec![] }
    );

    // A deleted ledger row is behind again.
    e.ch.execute(&format!(
        "ALTER TABLE {}.schema_migrations DELETE WHERE version = {} SETTINGS mutations_sync = 2",
        e.fx(),
        M3.version
    ))
    .await
    .unwrap();
    assert_eq!(
        migrate::check(&e.ch, &s, &e.dbs).await.unwrap(),
        SchemaState::Behind {
            pending: vec![M3.version]
        }
    );

    // A changed file is modified, even while another is pending.
    static CHANGED: [Migration; 1] = [Migration {
        sql: "SELECT 1",
        ..M1
    }];
    assert_eq!(
        migrate::check(&e.ch, &spec(&CHANGED), &e.dbs)
            .await
            .unwrap(),
        SchemaState::Modified {
            versions: vec![M1.version]
        }
    );
    // A gap in the applied versions is not an error either way.
    assert_eq!(
        migrate::check(&e.ch, &spec(&FIRST_AND_THIRD), &e.dbs)
            .await
            .unwrap(),
        SchemaState::Behind {
            pending: vec![M3.version]
        }
    );
}

#[tokio::test]
async fn run_waits_for_the_migration_lock_and_replacing_migrations_end_in_order() {
    use wrapt_clickhouse::migrate::MigrationLock;

    let Some(e) = env("run_waits_for_the_lock") else {
        return;
    };
    let s = spec(&TWO_VIEWS);
    let lock = e.t.lock();

    // The test plays the first runner and holds the lock.
    let guard = lock.acquire().await.unwrap();
    let second = {
        let (ch, dbs, lock) = (e.ch.clone(), e.dbs.clone(), lock.clone());
        tokio::spawn(async move { migrate::run(&ch, &s, &dbs, &lock).await })
    };
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(!second.is_finished(), "the run must wait for the lock");
    // It has not touched the ledger: its database does not exist yet.
    assert_eq!(
        e.count(&format!(
            "SELECT count() FROM system.databases WHERE name = '{}'",
            e.fx()
        ))
        .await,
        0
    );

    drop(guard);
    let report = tokio::time::timeout(Duration::from_secs(30), second)
        .await
        .expect("the run finishes after the lock is released")
        .unwrap()
        .unwrap();
    assert_eq!(
        report.applied,
        [M1.version, VIEW_V1.version, VIEW_V2.version]
    );
    assert_eq!(
        e.ledger_versions().await,
        [M1.version, VIEW_V1.version, VIEW_V2.version]
    );
    assert_eq!(
        e.count(&format!("SELECT toUInt64(body) FROM {}.body_v", e.fx()))
            .await,
        2
    );

    // Two runners racing from an empty ledger: serialized, same end state, applied once.
    let e2 = env("run_waits_for_the_lock_race").unwrap();
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let (ch, dbs, lock) = (e2.ch.clone(), e2.dbs.clone(), e2.t.lock());
            tokio::spawn(async move { migrate::run(&ch, &spec(&TWO_VIEWS), &dbs, &lock).await })
        })
        .collect();
    let mut applied = 0;
    for h in handles {
        applied += h.await.unwrap().unwrap().applied.len();
    }
    assert_eq!(
        applied, 3,
        "each migration is applied by exactly one runner"
    );
    assert_eq!(
        e2.count(&format!("SELECT toUInt64(body) FROM {}.body_v", e2.fx()))
            .await,
        2
    );
    assert_eq!(e2.ledger_versions().await.len(), 3);
}

#[tokio::test]
async fn invalid_specs_are_refused_before_any_io() {
    // No server needed: nothing is sent.
    let config = ClickHouseConfig::new("http://127.0.0.1:1", Secret::new("x"));
    let ch = ClickHouse::connect(&config).unwrap();
    let dbs = Databases::identity(&["fx"]);
    let lock = wrapt_clickhouse::testing::InProcessLock::default();

    let err = migrate::run(&ch, &spec(&DECREASING), &dbs, &lock)
        .await
        .unwrap_err();
    assert!(matches!(err, MigrateError::InvalidSpec { .. }), "{err}");

    let no_ledger = SchemaSpec {
        ledger_database: "other",
        ..spec(&ALL_THREE)
    };
    let err = migrate::run(&ch, &no_ledger, &dbs, &lock)
        .await
        .unwrap_err();
    assert!(matches!(err, MigrateError::InvalidSpec { .. }), "{err}");

    static UNKNOWN_PLACEHOLDER: [Migration; 1] = [Migration {
        sql: "SELECT * FROM ${nope}.t",
        ..M1
    }];
    let err = migrate::run(&ch, &spec(&UNKNOWN_PLACEHOLDER), &dbs, &lock)
        .await
        .unwrap_err();
    assert!(matches!(err, MigrateError::Render { .. }), "{err}");
}

#[tokio::test]
async fn unreachable_server_error_names_the_url_but_not_the_password() {
    // Nothing listens on port 1.
    let config = ClickHouseConfig::new("http://127.0.0.1:1", Secret::new("canary-pw-4471"));
    let ch = ClickHouse::connect(&config).unwrap();
    let dbs = Databases::identity(&["fx"]);
    let lock = wrapt_clickhouse::testing::InProcessLock::default();

    let err = migrate::run(&ch, &spec(&ALL_THREE), &dbs, &lock)
        .await
        .unwrap_err();
    let text = format!("{err} / {err:?}");
    assert!(text.contains("http://127.0.0.1:1"), "{text}");
    assert!(!text.contains("canary-pw-4471"), "{text}");
    assert!(
        matches!(&err, MigrateError::ClickHouse(e) if e.is_unreachable()),
        "{err}"
    );

    let err = migrate::check(&ch, &spec(&ALL_THREE), &dbs)
        .await
        .unwrap_err();
    assert!(!format!("{err} {err:?}").contains("canary-pw-4471"));
}
