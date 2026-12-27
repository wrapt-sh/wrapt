//! Project scope and guarded keys (ADR-0112, PJ1a T5): the `project_id` column, the `scope` and
//! `guarded` spec flags, refusal of generic writes to a guarded key, no override rows yet, and
//! the frozen statements of the previous binary (N-1) against the new schema.

#![allow(clippy::expect_used)]

use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::Clock;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_settings::{
    GuardedWrite, SettingKey, SettingPatch, SettingScope, Settings, SettingsConfig, SettingsError,
    SettingsRegistry,
};
use wrapt_testkit::{TestDb, ctx_for, manual_clock};

const ISOLATION: SettingKey<bool> = SettingKey::new("projects.isolation", || false);
const PLAIN: SettingKey<bool> = SettingKey::new("projects.plain", || false);
const SCOPED: SettingKey<u32> = SettingKey::new("tasks.limit", || 10);

fn registry() -> Result<SettingsRegistry, Vec<String>> {
    SettingsRegistry::build(vec![
        ("projects".into(), ISOLATION.spec().guarded().build()),
        ("projects".into(), PLAIN.spec().build()),
        ("tasks".into(), SCOPED.spec().project_scoped().build()),
    ])
}

struct F {
    test: TestDb,
    settings: Settings,
    cx: wrapt_core::Ctx,
}

async fn fixture() -> F {
    let test = TestDb::new().await.expect("test database");
    sqlx::raw_sql(
        "GRANT USAGE ON SCHEMA audit TO harness_settings; \
         GRANT INSERT ON audit.entry TO harness_settings",
    )
    .execute(test.admin())
    .await
    .expect("audit grants");
    let clock = manual_clock();
    let principal = Principal::new(UserId::new(), Role::Admin, PrincipalKind::Session)
        .with_auth_time(clock.now());
    let cx = ctx_for(principal, clock.clone());
    let settings = Settings::new(
        test.db().clone(),
        clock,
        registry().expect("registry"),
        SettingsConfig::default(),
    );
    F { test, settings, cx }
}

async fn stored(pool: &PgPool, key: &str) -> Option<(Option<Value>, i64)> {
    sqlx::query_as("SELECT value, version FROM settings.value WHERE key = $1")
        .bind(key)
        .fetch_optional(pool)
        .await
        .expect("read row")
}

#[test]
fn spec_flags_default_to_workspace_and_unguarded() {
    let reg = registry().expect("registry");
    let plain = reg.get("projects.plain").expect("plain");
    assert_eq!(plain.scope(), SettingScope::Workspace);
    assert!(!plain.guarded());
    assert_eq!(
        reg.get("tasks.limit").expect("scoped").scope(),
        SettingScope::Project
    );
    assert!(reg.get("projects.isolation").expect("guarded").guarded());
}

#[test]
fn a_guarded_key_without_a_guarded_writer_is_a_registration_problem() {
    const ODD: SettingKey<bool> = SettingKey::new("tasks.odd", || false);
    let problems = SettingsRegistry::build(vec![("tasks".into(), ODD.spec().guarded().build())])
        .err()
        .expect("refused");
    assert!(problems.iter().any(|p| p.contains("tasks.odd")));
}

#[tokio::test]
async fn generic_update_and_reset_of_a_guarded_key_are_refused() {
    let f = fixture().await;
    for patch in [SettingPatch::Merge(json!(true)), SettingPatch::Reset] {
        let err = f
            .settings
            .update(&f.cx, ISOLATION.name(), patch, None)
            .await
            .expect_err("guarded");
        assert!(matches!(err, SettingsError::Guarded(_)));
        assert_eq!(err.error_code(), ErrorCode::ProjectsIsolationGuarded);
    }
    assert!(stored(f.test.admin(), ISOLATION.name()).await.is_none());
    assert!(!f.settings.get(&ISOLATION));
}

#[tokio::test]
async fn the_owning_service_writes_a_guarded_key_with_its_token() {
    let f = fixture().await;
    let token = GuardedWrite::for_key("projects.isolation").expect("token");
    let view = f
        .settings
        .write_guarded(&f.cx, token, json!(true))
        .await
        .expect("guarded write");
    assert_eq!(view.effective, json!(true));
    assert!(f.settings.get(&ISOLATION), "the cache was reloaded");
    assert_eq!(
        stored(f.test.admin(), ISOLATION.name()).await,
        Some((Some(json!(true)), 2))
    );
}

#[test]
fn a_token_exists_only_for_the_guarded_key_list() {
    assert!(GuardedWrite::for_key("projects.plain").is_none());
    assert!(GuardedWrite::for_key("tasks.limit").is_none());
    assert!(GuardedWrite::for_key("projects.isolation").is_some());
}

#[tokio::test]
async fn unguarded_keys_update_as_before() {
    let f = fixture().await;
    f.settings
        .update(&f.cx, PLAIN.name(), SettingPatch::Merge(json!(true)), None)
        .await
        .expect("update");
    assert!(f.settings.get(&PLAIN));
    f.settings
        .update(&f.cx, SCOPED.name(), SettingPatch::Merge(json!(25)), None)
        .await
        .expect("a project-scoped key still has a workspace value");
    assert_eq!(f.settings.get(&SCOPED), 25);
}

#[tokio::test]
async fn project_reads_fall_back_to_the_workspace_value_and_overrides_are_refused() {
    let f = fixture().await;
    f.settings
        .update(&f.cx, SCOPED.name(), SettingPatch::Merge(json!(25)), None)
        .await
        .expect("update");
    let project = Uuid::now_v7();
    assert_eq!(f.settings.get_in_project(&SCOPED, Some(project)), 25);
    assert_eq!(f.settings.get_in_project(&SCOPED, None), 25);
    let err = f
        .settings
        .update_in_project(&f.cx, SCOPED.name(), project, SettingPatch::Merge(json!(5)))
        .await
        .expect_err("no override rows yet");
    assert!(matches!(err, SettingsError::ProjectOverridesUnavailable));
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM settings.value WHERE project_id IS NOT NULL")
            .fetch_one(f.test.admin())
            .await
            .expect("count");
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn the_project_id_column_is_nullable_and_indexed() {
    let f = fixture().await;
    let nullable: String = sqlx::query_scalar(
        "SELECT is_nullable FROM information_schema.columns WHERE table_schema = 'settings' \
         AND table_name = 'value' AND column_name = 'project_id'",
    )
    .fetch_one(f.test.admin())
    .await
    .expect("column");
    assert_eq!(nullable, "YES");
    let indexes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE schemaname = 'settings' AND tablename = 'value' \
         AND indexdef LIKE '%(project_id)%'",
    )
    .fetch_one(f.test.admin())
    .await
    .expect("index");
    assert_eq!(indexes, 1);
}

/// The exact statements of the previous binary (N-1), frozen: upsert and read of a setting row.
/// Do not edit them to fit a later schema (ADR-0003; plan decision 4).
mod frozen_n1 {
    pub const UPSERT: &str = "INSERT INTO settings.value (key, value, version, updated_at) \
        VALUES ($1, $2, $3, $4) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, \
        version = EXCLUDED.version, updated_at = EXCLUDED.updated_at";
    pub const READ_ALL: &str =
        "SELECT key, value, version, updated_by, updated_at FROM settings.value";
    pub const LOCK_ONE: &str = "SELECT key, value, version, updated_by, updated_at \
        FROM settings.value WHERE key = $1 FOR UPDATE";
    pub const UPDATE: &str = "UPDATE settings.value SET value = $2, version = version + 1, \
        updated_by = $3, updated_at = $4 WHERE key = $1";
}

#[tokio::test]
async fn frozen_n1_statements_still_work_on_the_new_schema() {
    let f = fixture().await;
    let pool = f.test.admin();
    let now: wrapt_core::Timestamp = "2026-11-12T10:00:00Z".parse().expect("time");
    sqlx::query(frozen_n1::UPSERT)
        .bind("tasks.limit")
        .bind(json!(7))
        .bind(1_i64)
        .bind(now)
        .execute(pool)
        .await
        .expect("upsert");
    sqlx::query(frozen_n1::UPSERT)
        .bind("tasks.limit")
        .bind(json!(8))
        .bind(2_i64)
        .bind(now)
        .execute(pool)
        .await
        .expect("upsert again");
    let rows = sqlx::query(frozen_n1::READ_ALL)
        .fetch_all(pool)
        .await
        .expect("read");
    assert_eq!(rows.len(), 1);
    let mut tx = pool.begin().await.expect("tx");
    sqlx::query(frozen_n1::LOCK_ONE)
        .bind("tasks.limit")
        .fetch_one(&mut *tx)
        .await
        .expect("lock");
    sqlx::query(frozen_n1::UPDATE)
        .bind("tasks.limit")
        .bind(json!(9))
        .bind(json!({"type": "user", "user_id": Uuid::now_v7()}))
        .bind(now)
        .execute(&mut *tx)
        .await
        .expect("update");
    tx.commit().await.expect("commit");
    assert_eq!(
        f.settings.reload().await.expect("reload"),
        vec!["tasks.limit"]
    );
    assert_eq!(f.settings.get(&SCOPED), 9);
    let project: Option<Uuid> = sqlx::query_scalar("SELECT project_id FROM settings.value")
        .fetch_one(pool)
        .await
        .expect("project");
    assert_eq!(project, None);
}
