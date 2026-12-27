//! The whole path of ADR-0003 on real crates: embedded migrations, `wrapt-db` bootstrap, the
//! test kit's templates, compile-checked queries with the wrapt type overrides, role isolation
//! and optimistic concurrency. Needs `WRAPT_TEST_DATABASE_URL`.

// Test helpers outside #[test] functions also unwrap: a failing helper must fail the test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::{query, query_scalar};
use wrapt_core::time::{Date, Timestamp};
use wrapt_core::{ErrorCode, HasErrorCode, Version, VersionConflict};
use wrapt_db::migrate::{
    MigrationOrder, MigrationPlan, VersionCheckError, VersionProblem, check_versions, run_all,
};
use wrapt_db::{DbError, Tx};
use wrapt_fixture_widgets::{WidgetId, get, insert, migrator_spec, rename};
use wrapt_testkit::{TestDb, manual_clock, user_ctx, workspace_plan};

fn embedded_plan() -> MigrationPlan {
    MigrationPlan::declared([
        wrapt_fixture_gadgets::migrator_spec(),
        wrapt_fixture_widgets::migrator_spec(),
    ])
    .unwrap()
}

fn v(n: i64) -> Version {
    Version::try_from(n).unwrap()
}

fn sqlstate(err: &sqlx::Error) -> String {
    err.as_database_error().unwrap().code().unwrap().to_string()
}

#[tokio::test]
async fn schemas_roles_and_history_tables_exist_and_nothing_lands_in_public() {
    let test = TestDb::new().await.unwrap();
    for schema in ["fx_widgets", "fx_gadgets"] {
        let schemas: i64 = query_scalar("SELECT count(*) FROM pg_namespace WHERE nspname = $1")
            .bind(schema)
            .fetch_one(test.admin())
            .await
            .unwrap();
        let roles: i64 = query_scalar("SELECT count(*) FROM pg_roles WHERE rolname = $1")
            .bind(format!("harness_{schema}"))
            .fetch_one(test.admin())
            .await
            .unwrap();
        let history: i64 = query_scalar(
            "SELECT count(*) FROM pg_tables WHERE schemaname = $1 AND tablename = '_sqlx_migrations'",
        )
        .bind(schema)
        .fetch_one(test.admin())
        .await
        .unwrap();
        assert_eq!((schemas, roles, history), (1, 1, 1), "{schema}");
    }
    let in_public: i64 = query_scalar(
        "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'public' AND c.relkind IN ('r', 'v', 'm', 'S', 'i') \
         AND c.relname IN ('widget', 'gadget', '_sqlx_migrations', 'widget_title_idx')",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(in_public, 0);
}

#[tokio::test]
async fn the_concurrent_index_exists_and_is_valid() {
    let test = TestDb::new().await.unwrap();
    let valid: Option<bool> = query_scalar(
        "SELECT i.indisvalid FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'fx_widgets' AND c.relname = 'widget_title_idx'",
    )
    .fetch_optional(test.admin())
    .await
    .unwrap();
    assert_eq!(valid, Some(true));
}

#[tokio::test]
async fn embedded_specs_and_the_workspace_plan_agree_on_versions_and_checksums() {
    let workspace = workspace_plan().await.unwrap();
    let embedded = embedded_plan();
    for spec in embedded.specs() {
        let on_disk = workspace
            .specs()
            .iter()
            .find(|s| s.crate_name() == spec.crate_name())
            .unwrap_or_else(|| panic!("{} is not in the workspace plan", spec.crate_name()));
        let list = |s: &wrapt_db::migrate::MigratorSpec| {
            s.migrator()
                .iter()
                .map(|m| (m.version, m.checksum.to_vec()))
                .collect::<Vec<_>>()
        };
        assert_eq!(list(spec), list(on_disk), "{}", spec.crate_name());
        assert!(!list(spec).is_empty());
    }
    let widgets: Vec<i64> = migrator_spec()
        .migrator()
        .iter()
        .map(|m| m.version)
        .collect();
    assert_eq!(
        widgets,
        [
            20_261_021_000_001,
            20_261_021_000_002,
            20_261_021_000_003,
            20_261_022_000_920,
            20_261_022_111_014,
            20_261_022_111_015,
            20_261_022_124_911,
            20_261_022_124_912,
            20_261_022_124_913,
            20_261_022_171_559,
            20_261_023_000_001,
            20_261_024_235_102,
            20_261_103_100_000
        ]
    );
}

#[tokio::test]
async fn check_versions_passes_with_the_embedded_specs() {
    let test = TestDb::new().await.unwrap();
    check_versions(test.db(), &embedded_plan()).await.unwrap();
}

#[tokio::test]
async fn timestamps_dates_and_optional_dates_round_trip() {
    let test = TestDb::new().await.unwrap();
    let cx = user_ctx(manual_clock());
    let created: Timestamp = "2026-10-21T09:30:15.123456Z".parse().unwrap();
    let due: Date = "2026-12-31".parse().unwrap();

    let mut tx = Tx::begin(test.db(), wrapt_fixture_widgets::SCHEMA, &cx)
        .await
        .unwrap();
    let with_due = insert(&mut tx, "Assemble sprocket", Some(due), created)
        .await
        .unwrap();
    let without_due = insert(&mut tx, "Polish cog", None, created).await.unwrap();
    tx.commit().await.unwrap();

    let mut tx = Tx::begin(test.db(), wrapt_fixture_widgets::SCHEMA, &cx)
        .await
        .unwrap();
    let a = get(&mut tx, with_due).await.unwrap();
    let b = get(&mut tx, without_due).await.unwrap();
    assert_eq!(a.id, with_due);
    assert_eq!(a.version, v(1));
    assert_eq!(a.title, "Assemble sprocket");
    assert_eq!(a.due_on, Some(due));
    assert_eq!(a.created_at, created);
    assert_eq!(a.created_at.as_microsecond() % 1_000_000, 123_456);
    assert_eq!(a.note, None);
    assert_eq!(b.due_on, None);
    assert!(matches!(
        get(&mut tx, WidgetId::new()).await,
        Err(DbError::NotFound)
    ));
}

#[tokio::test]
async fn rename_checks_the_version() {
    let test = TestDb::new().await.unwrap();
    let cx = user_ctx(manual_clock());
    let created: Timestamp = "2026-10-21T09:30:15Z".parse().unwrap();

    let mut tx = Tx::begin(test.db(), wrapt_fixture_widgets::SCHEMA, &cx)
        .await
        .unwrap();
    let id = insert(&mut tx, "Old name", None, created).await.unwrap();
    assert_eq!(
        rename(&mut tx, id, Some(v(1)), "New name").await.unwrap(),
        v(2)
    );

    let stale = rename(&mut tx, id, Some(v(1)), "Stale name")
        .await
        .unwrap_err();
    assert!(
        matches!(&stale, DbError::VersionConflict(VersionConflict { expected, actual })
            if (*expected, *actual) == (v(1), v(2))),
        "{stale:?}"
    );
    assert_eq!(stale.error_code(), ErrorCode::VersionConflict);
    assert_eq!(stale.error_code().status(), 412);

    let unknown = rename(&mut tx, WidgetId::new(), Some(v(1)), "Nobody")
        .await
        .unwrap_err();
    assert!(matches!(unknown, DbError::NotFound), "{unknown:?}");
    assert_eq!(unknown.error_code().status(), 404);

    assert_eq!(get(&mut tx, id).await.unwrap().title, "New name");
}

#[tokio::test]
async fn a_widgets_transaction_is_confined_to_its_own_schema() {
    let test = TestDb::new().await.unwrap();
    let cx = user_ctx(manual_clock());

    let mut tx = Tx::begin(test.db(), wrapt_fixture_widgets::SCHEMA, &cx)
        .await
        .unwrap();
    let err = query("SELECT * FROM fx_gadgets.gadget")
        .fetch_all(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&err), "42501", "{err}");
    drop(tx);

    let mut tx = Tx::begin(test.db(), wrapt_fixture_widgets::SCHEMA, &cx)
        .await
        .unwrap();
    let err = query("DELETE FROM fx_widgets._sqlx_migrations")
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&err), "42501", "{err}");
}

#[tokio::test]
async fn check_versions_names_the_crate_and_the_missing_widget_versions() {
    let test = TestDb::empty().await.unwrap();
    let order = MigrationOrder::from_toml(
        "[[migrator]]\nschema = \"fx_widgets\"\ncrate = \"wrapt-fixture-widgets\"\n\
         path = \"crates/fixtures/widgets\"\n",
    )
    .unwrap();
    let first_only = wrapt_db::migrate::MigratorSpec::from_migrations(
        wrapt_fixture_widgets::SCHEMA,
        "wrapt-fixture-widgets",
        &[(
            20_261_021_000_001,
            include_str!("../../migrations/20261021000001_create_widget.sql"),
        )],
    );
    let mut conn = test.connect_admin().await.unwrap();
    run_all(
        &mut conn,
        &MigrationPlan::new(&order, [first_only]).unwrap(),
    )
    .await
    .unwrap();

    let embedded = MigrationPlan::new(&order, [migrator_spec()]).unwrap();
    let err = check_versions(test.db(), &embedded).await.unwrap_err();
    let VersionCheckError::NotReady { problems } = &err else {
        panic!("{err:?}");
    };
    assert_eq!(
        problems,
        &[VersionProblem::Behind {
            schema: "fx_widgets".to_owned(),
            crate_name: "wrapt-fixture-widgets".to_owned(),
            missing: vec![
                20_261_021_000_002,
                20_261_021_000_003,
                20_261_022_000_920,
                20_261_022_111_014,
                20_261_022_111_015,
                20_261_022_124_911,
                20_261_022_124_912,
                20_261_022_124_913,
                20_261_022_171_559,
                20_261_023_000_001,
                20_261_024_235_102,
                20_261_103_100_000
            ],
        }]
    );
    let text = err.to_string();
    assert!(text.contains("wrapt-fixture-widgets"), "{text}");
    assert!(
        text.contains("20261021000002") && text.contains("20261021000003"),
        "{text}"
    );
}
