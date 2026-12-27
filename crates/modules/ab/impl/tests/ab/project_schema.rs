//! `project_id` on experiments, flags and layers (ADR-0112, PJ7 T1, PJ8b): NOT NULL, indexed, with
//! a foreign key to the registry and per-project unique keys (the global ones are dropped); the
//! frozen statements of the previous binary (N-1) that leave the project out are refused, and the
//! shapes it writes today (with a project) still work.

use uuid::Uuid;
use wrapt_ab_api::{CreateFlag, CreateLayer, FlagType, LayerSlot, UpdateExperiment};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::registry::input;
use crate::support::{Fx, SYSTEM, member};

/// The exact INSERT of the previous binary for an experiment (service/write.rs before PJ7).
/// Frozen: do not edit it to fit a later schema (ADR-0003).
const N1_EXPERIMENT: &str = "INSERT INTO experiments.experiment (
        id, number, created_at, updated_at, created_by, updated_by, created_via, updated_via,
        title, status, origin_task_id, origin_task_key, owner_id, ai_drafted, surface,
        property_id, property_slug, unit_type, delivery, hypothesis, audience_id, condition,
        coverage, sticky_bucketing, planned_units_per_arm, mde_rel, alpha, power,
        max_duration_days, analysis_mode, results_mode, cuped, auto_stop_on_breach)
     VALUES ($1, $2, now(), now(), $3, $3, '{}', '{}', 'N1 test', 'draft', $4, 'T-1', $3, false,
        'web', NULL, NULL, 'visitor', NULL, '', NULL, NULL, 1.0::float8::numeric, true, NULL, NULL,
        0.05::float8::numeric, 0.8::float8::numeric, 30, 'fixed', 'automatic', false, false)";

/// The exact INSERT of the previous binary for a flag (flags/mod.rs before PJ7).
const N1_FLAG: &str = "INSERT INTO experiments.flag
        (id, number, created_at, updated_at, created_by, updated_by, created_via,
         updated_via, key, description, type, default_value, owner_id, browser_visible,
         last_changed_at)
     VALUES ($1, $2, now(), now(), $3, $3, '{}', '{}', $4, '', 'boolean', 'false'::jsonb, $3, false, now())";

/// The exact INSERT of the previous binary for a layer (flags/layers.rs before PJ7).
const N1_LAYER: &str = "INSERT INTO experiments.layer (id, key, salt, property_id, created_at)
     VALUES ($1, $2, $3, $4, now())";

/// The same statement with `project_id` added as the last column and parameter `$n` (the shape
/// the previous binary writes today).
fn with_project(sql: &str, n: u8) -> String {
    let (columns, values) = sql.split_once("\n     VALUES (").expect("a VALUES clause");
    let columns = columns.strip_suffix(')').expect("a column list");
    let values = values.strip_suffix(')').expect("a value list");
    format!("{columns}, project_id)\n     VALUES ({values}, ${n})")
}

async fn project(fx: &Fx, slug: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
        .bind(id)
        .bind(slug)
        .execute(fx.test.admin())
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn the_columns_are_not_null_uuid_and_indexed() {
    let fx = Fx::new().await;
    for table in ["experiment", "flag", "layer"] {
        let column: (String, String) = sqlx::query_as(
            "SELECT data_type, is_nullable FROM information_schema.columns
             WHERE table_schema = 'experiments' AND table_name = $1 AND column_name = 'project_id'",
        )
        .bind(table)
        .fetch_one(fx.test.admin())
        .await
        .expect("project_id column");
        assert_eq!(column, ("uuid".into(), "NO".into()), "{table}");
        let indexes: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_indexes WHERE schemaname = 'experiments' AND tablename = $1
             AND indexdef LIKE '%(project_id)%' AND indexdef LIKE '%WHERE (project_id IS NOT NULL)%'",
        )
        .bind(table)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        assert_eq!(indexes, 1, "{table}: one partial index on project_id");
        let fk: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_constraint WHERE conrelid = ('experiments.' || $1)::regclass
             AND contype = 'f' AND confrelid = 'projects.project'::regclass",
        )
        .bind(table)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        assert_eq!(fk, 1, "{table}: foreign key to projects.project");
    }
}

#[tokio::test]
async fn frozen_n1_inserts_without_a_project_are_refused_and_the_ones_with_it_work() {
    let fx = Fx::new().await;
    let user: Uuid = SYSTEM.parse().unwrap();
    let code = |e: sqlx::Error| e.as_database_error().unwrap().code().map(|c| c.to_string());
    let refused = sqlx::query(N1_EXPERIMENT)
        .bind(Uuid::now_v7())
        .bind(1_i64)
        .bind(user)
        .bind(Uuid::now_v7())
        .execute(fx.test.admin())
        .await
        .unwrap_err();
    assert_eq!(code(refused).as_deref(), Some("23502"));
    let refused = sqlx::query(N1_FLAG)
        .bind(Uuid::now_v7())
        .bind(1_i64)
        .bind(user)
        .bind("n1-flag")
        .execute(fx.test.admin())
        .await
        .unwrap_err();
    assert_eq!(code(refused).as_deref(), Some("23502"));
    let refused = sqlx::query(N1_LAYER)
        .bind(Uuid::now_v7())
        .bind("n1-layer")
        .bind("0123456789abcdef")
        .bind(1_i64)
        .execute(fx.test.admin())
        .await
        .unwrap_err();
    assert_eq!(code(refused).as_deref(), Some("23502"));

    let experiment = Uuid::now_v7();
    sqlx::query(sqlx::AssertSqlSafe(with_project(N1_EXPERIMENT, 5)))
        .bind(experiment)
        .bind(1_i64)
        .bind(user)
        .bind(Uuid::now_v7())
        .bind(DEFAULT_PROJECT_ID)
        .execute(fx.test.admin())
        .await
        .expect("N-1 experiment insert with a project");
    let flag = Uuid::now_v7();
    sqlx::query(sqlx::AssertSqlSafe(with_project(N1_FLAG, 5)))
        .bind(flag)
        .bind(1_i64)
        .bind(user)
        .bind("n1-flag")
        .bind(DEFAULT_PROJECT_ID)
        .execute(fx.test.admin())
        .await
        .expect("N-1 flag insert with a project");
    let layer = Uuid::now_v7();
    sqlx::query(sqlx::AssertSqlSafe(with_project(N1_LAYER, 5)))
        .bind(layer)
        .bind("n1-layer")
        .bind("0123456789abcdef")
        .bind(1_i64)
        .bind(DEFAULT_PROJECT_ID)
        .execute(fx.test.admin())
        .await
        .expect("N-1 layer insert with a project");
    for (table, id) in [("experiment", experiment), ("flag", flag), ("layer", layer)] {
        let project: Uuid = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT project_id FROM experiments.{table} WHERE id = $1"
        )))
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        assert_eq!(project, DEFAULT_PROJECT_ID, "{table}");
    }
}

#[tokio::test]
async fn flag_and_layer_keys_are_unique_per_project() {
    let fx = Fx::new().await;
    let alpha = project(&fx, "alpha").await;
    let user: Uuid = SYSTEM.parse().unwrap();
    let flag = "INSERT INTO experiments.flag (id, number, key, type, default_value, created_by,
        updated_by, created_via, updated_via, project_id)
        VALUES ($1, $2, 'shared-key', 'boolean', 'false'::jsonb, $3, $3, '{}', '{}', $4)";
    sqlx::query(flag)
        .bind(Uuid::now_v7())
        .bind(1_i64)
        .bind(user)
        .bind(alpha)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let again = sqlx::query(flag)
        .bind(Uuid::now_v7())
        .bind(2_i64)
        .bind(user)
        .bind(alpha)
        .execute(fx.test.admin())
        .await
        .expect_err("a duplicate live key");
    let sqlx::Error::Database(db) = again else {
        panic!("{again}")
    };
    assert_eq!(db.constraint(), Some("flag_project_key"));
    let layer = "INSERT INTO experiments.layer (id, key, salt, property_id, project_id)
        VALUES ($1, 'shared-layer', '0123456789abcdef', 1, $2)";
    sqlx::query(layer)
        .bind(Uuid::now_v7())
        .bind(alpha)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let again = sqlx::query(layer)
        .bind(Uuid::now_v7())
        .bind(alpha)
        .execute(fx.test.admin())
        .await
        .expect_err("a duplicate layer key");
    let sqlx::Error::Database(db) = again else {
        panic!("{again}")
    };
    assert_eq!(db.constraint(), Some("layer_project_key"));
    let indexes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE schemaname = 'experiments'
         AND indexname IN ('flag_project_key', 'layer_project_key') AND indexdef LIKE 'CREATE UNIQUE%'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(indexes, 2);
    // The live-key index is partial: a deleted flag releases the key.
    let def: String =
        sqlx::query_scalar("SELECT indexdef FROM pg_indexes WHERE indexname = 'flag_project_key'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(def.contains("deleted_at IS NULL"), "{def}");
}

#[tokio::test]
async fn a_project_that_does_not_exist_is_refused() {
    let fx = Fx::new().await;
    let user: Uuid = SYSTEM.parse().unwrap();
    let error = sqlx::query(
        "INSERT INTO experiments.flag (id, number, key, type, default_value, created_by,
            updated_by, created_via, updated_via, project_id)
         VALUES ($1, 1, 'ghost-flag', 'boolean', 'false'::jsonb, $2, $2, '{}', '{}', $3)",
    )
    .bind(Uuid::now_v7())
    .bind(user)
    .bind(Uuid::now_v7())
    .execute(fx.test.admin())
    .await
    .expect_err("the foreign key refuses an unknown project");
    let sqlx::Error::Database(db) = error else {
        panic!("{error}")
    };
    assert_eq!(db.constraint(), Some("flag_project_fk"));
}

/// PJ8a: with no project directory wired the writers stamp the first project (the columns are
/// contracted in PJ8b), never null.
#[tokio::test]
async fn experiments_flags_and_layers_made_with_no_project_directory_carry_the_first_project() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.task("todo").await;
    fx.service.create(&cx, input(&task)).await.unwrap();
    fx.flags
        .create_flag(
            &cx,
            CreateFlag {
                key: "new-checkout".into(),
                description: "Controls new-checkout".into(),
                flag_type: FlagType::Boolean,
                default_value: serde_json::json!(false),
                browser_visible: false,
                owner_id: None,
            },
        )
        .await
        .unwrap();
    fx.flags
        .create_layer(
            &cx,
            CreateLayer {
                key: "pricing-page".into(),
                property: "web-app".into(),
            },
        )
        .await
        .unwrap();
    for (table, sql) in [
        (
            "experiment",
            "SELECT project_id FROM experiments.experiment",
        ),
        ("flag", "SELECT project_id FROM experiments.flag"),
        ("layer", "SELECT project_id FROM experiments.layer"),
    ] {
        let stored: Vec<Option<Uuid>> = sqlx::query_scalar(sql)
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
        assert_eq!(stored, vec![Some(DEFAULT_PROJECT_ID)], "{table}");
    }
}

/// A layer key is unique per project: an experiment's layer slot reaches the layer of its own
/// project, whichever project's layer with that key is stored first.
#[tokio::test]
async fn a_layer_slot_finds_the_layer_of_the_experiments_own_project() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let id = fx.ready().await;
    let other = project(&fx, "elsewhere").await;
    let property = 1_i64; // the fixture's `web-app`
    sqlx::query(
        "INSERT INTO experiments.layer (id, key, salt, property_id, created_at, project_id)
         VALUES ($1, 'pricing-page', '0123456789abcdef', $2, now(), $3)",
    )
    .bind(Uuid::now_v7())
    .bind(property)
    .bind(other)
    .execute(fx.test.admin())
    .await
    .unwrap();
    fx.flags
        .create_layer(
            &cx,
            CreateLayer {
                key: "pricing-page".into(),
                property: "web-app".into(),
            },
        )
        .await
        .unwrap();
    let got = fx
        .service
        .update(
            &cx,
            &id,
            UpdateExperiment {
                layer: Some(Some(LayerSlot {
                    layer: "pricing-page".into(),
                    start: 0.0,
                    end: 0.5,
                })),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(got.layer.map(|l| l.layer), Some("pricing-page".to_owned()));
    let layer_project: Uuid = sqlx::query_scalar(
        "SELECT l.project_id FROM experiments.layer_allocation a
         JOIN experiments.layer l ON l.id = a.layer_id",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(layer_project, DEFAULT_PROJECT_ID);
}
