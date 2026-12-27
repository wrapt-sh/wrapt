//! PJ3 and PJ8e (ADR-0112): the previous binary (N-1) against the new schema. Frozen, test-only
//! copies of N-1's statements run, as the module's database role, against the full migration
//! sequence. N-1 is PJ8d now: its task insert names `platform_project_id` and never the old
//! Threads `project_id`, which PJ8e dropped together with the stamping triggers, so an insert with
//! no project is refused and the column and its index are gone. The per-project indexes replace the
//! global ones. PJ8a dropped `label_name` and `task_live_status_rank`, so a frozen label upsert
//! (`ON CONFLICT (lower(name))`) fails with 42P10: the known N-1 limit of the contract step
//! (ADR-0003). Needs `WRAPT_TEST_DATABASE_URL`.

use sqlx::{Postgres, Transaction};
use uuid::Uuid;
use wrapt_core::{Date, Timestamp};
use wrapt_testkit::TestDb;

/// The id of the Default (first) project, seeded by the projects migration.
const FIRST: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_de01);
const OTHER: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_de02);
const USER: Uuid = Uuid::from_u128(0x0000_0000_0000_7000_8000_0000_0000_0001);

/// The N-1 statements as PJ8d ships them (`repo.rs` `insert`) and the PJ3-era label upsert.
mod n_minus_1 {
    use super::*;

    pub struct Values {
        pub id: Uuid,
        pub number: i64,
        pub rank: &'static str,
        /// `None` is an insert that names no project: refused since PJ8e (no trigger stamps it).
        pub project_id: Option<Uuid>,
    }

    pub async fn try_insert_task(
        tx: &mut Transaction<'_, Postgres>,
        v: &Values,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("INSERT INTO tasks.task (id,number,visibility,acl_principals,custom,created_at,updated_at,created_by,updated_by,created_via,updated_via,type_key,title,description_md,description_rev,status,priority,assignee_id,parent_id,rank,due_date,origin_channel,started_at,completed_at,canceled_at,cancel_reason,data_class,source_ref,source_anchor,source_meta,source_excerpt,ai_provenance,idempotency_key,suggestion,platform_project_id) VALUES ($1,$2,$3,$4,$5,$6,$6,$7,$7,$8,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23,$24,$25,$26,$27,$28,$29,$30,$31,$32)")
            .bind(v.id).bind(v.number).bind("org").bind(Vec::<Uuid>::new())
            .bind(serde_json::json!({})).bind(chrono_now()).bind(USER)
            .bind(serde_json::json!({"type":"user"})).bind("dev").bind("Fictional N-1 task")
            .bind("").bind(0_i64).bind("todo").bind(0_i64).bind(None::<Uuid>).bind(None::<Uuid>)
            .bind(v.rank).bind(None::<Date>).bind("api")
            .bind(None::<Timestamp>).bind(None::<Timestamp>)
            .bind(None::<Timestamp>).bind(None::<String>).bind(None::<String>)
            .bind(None::<String>).bind(None::<String>).bind(None::<serde_json::Value>)
            .bind(None::<String>).bind(None::<serde_json::Value>).bind(None::<String>)
            .bind(None::<serde_json::Value>).bind(v.project_id)
            .execute(&mut **tx).await.map(|_| ())
    }

    pub async fn insert_task(tx: &mut Transaction<'_, Postgres>, v: &Values) {
        try_insert_task(tx, v).await.unwrap();
    }

    /// The previous release's label upsert, frozen: its arbiter is the global `label_name` index
    /// that PJ8a drops, so against the contracted schema it fails with 42P10.
    pub async fn upsert_label(
        tx: &mut Transaction<'_, Postgres>,
        name: &str,
    ) -> Result<(Uuid, bool), sqlx::Error> {
        let (id, archived_at): (Uuid, Option<Timestamp>) = sqlx::query_as("INSERT INTO tasks.label (id,name,color,created_at,created_by) VALUES ($1,$2,'#6B7280',$3,$4) ON CONFLICT (lower(name)) DO UPDATE SET name=tasks.label.name RETURNING id, archived_at")
            .bind(Uuid::now_v7()).bind(name).bind(chrono_now()).bind(USER)
            .fetch_one(&mut **tx).await?;
        Ok((id, archived_at.is_some()))
    }

    /// The frozen read of a task row (the PJ8d column list, ending with the platform project).
    pub async fn read_task(
        tx: &mut Transaction<'_, Postgres>,
        id: Uuid,
    ) -> (i64, String, Option<Uuid>) {
        sqlx::query_as("SELECT t.number, t.rank, t.platform_project_id FROM tasks.task t WHERE t.id=$1 AND t.deleted_at IS NULL")
            .bind(id).fetch_one(&mut **tx).await.unwrap()
    }
}

fn chrono_now() -> Timestamp {
    Timestamp::from_microsecond(1_790_000_000_000_000).unwrap()
}

/// A transaction that runs as the module's role, the way the binary does.
async fn as_tasks(test: &TestDb) -> Transaction<'_, Postgres> {
    let mut tx = test.admin().begin().await.unwrap();
    sqlx::query("SET LOCAL ROLE harness_tasks")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

async fn second_project(test: &TestDb) {
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, 'halcyon', 'Halcyon')")
        .bind(OTHER)
        .execute(test.admin())
        .await
        .unwrap();
}

/// The second project with its own `dev` type: since PJ8c types fk a task needs its project's type.
async fn second_project_with_dev(test: &TestDb) {
    second_project(test).await;
    sqlx::query("INSERT INTO tasks.task_type (key,label,color,icon,position,project_id) VALUES ('dev','Halcyon dev','#111111','code',0,$1)")
        .bind(OTHER)
        .execute(test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_pj8d_task_insert_with_the_first_project_works_and_one_without_a_project_is_refused() {
    let test = TestDb::new().await.unwrap();
    let mut tx = as_tasks(&test).await;
    let id = Uuid::now_v7();
    n_minus_1::insert_task(
        &mut tx,
        &n_minus_1::Values {
            id,
            number: 1,
            rank: "a0",
            project_id: Some(FIRST),
        },
    )
    .await;
    assert_eq!(
        n_minus_1::read_task(&mut tx, id).await,
        (1, "a0".to_owned(), Some(FIRST))
    );
    tx.rollback().await.unwrap();

    // PJ8e dropped the PJ3 trigger: nothing stamps a missing project any more (NOT NULL, 23502).
    let mut tx = as_tasks(&test).await;
    let error = n_minus_1::try_insert_task(
        &mut tx,
        &n_minus_1::Values {
            id: Uuid::now_v7(),
            number: 2,
            rank: "a1",
            project_id: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(
        error
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::code)
            .as_deref(),
        Some("23502"),
        "{error}"
    );
}

#[tokio::test]
async fn the_old_threads_project_column_and_its_index_are_gone_from_tasks() {
    let test = TestDb::new().await.unwrap();
    let columns: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns
         WHERE table_schema='tasks' AND table_name='task' AND column_name='project_id'",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(columns, 0);
    let mut tx = as_tasks(&test).await;
    let error = sqlx::query("SELECT project_id FROM tasks.task")
        .fetch_all(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(
        error
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::code)
            .as_deref(),
        Some("42703"),
        "{error}"
    );
}

#[tokio::test]
async fn an_n_style_insert_with_a_platform_project_keeps_it_and_n_minus_1_reads_it() {
    let test = TestDb::new().await.unwrap();
    second_project_with_dev(&test).await;
    let mut tx = as_tasks(&test).await;
    let id = Uuid::now_v7();
    // N writes the platform column and never the old one.
    sqlx::query("INSERT INTO tasks.task (id,number,created_by,updated_by,created_via,updated_via,type_key,title,rank,origin_channel,platform_project_id) VALUES ($1,7,$2,$2,'{}','{}','dev','Fictional N task','b0','api',$3)")
        .bind(id).bind(USER).bind(OTHER).execute(&mut *tx).await.unwrap();
    let platform: Option<Uuid> =
        sqlx::query_scalar("SELECT platform_project_id FROM tasks.task WHERE id=$1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(platform, Some(OTHER), "an explicit project is kept");
    assert_eq!(
        n_minus_1::read_task(&mut tx, id).await,
        (7, "b0".to_owned(), Some(OTHER))
    );
}

/// The known N-1 limit of the contract step (ADR-0003, PJ8a): the previous release's label upsert
/// names the global `lower(name)` arbiter, which no longer exists, so it fails with 42P10; a
/// rollback across the contract is not promised. The arbiter-less form (what production uses)
/// keeps working when it names the project; PJ8e dropped the trigger that stamped the first one.
#[tokio::test]
async fn the_frozen_n_minus_1_label_upsert_fails_on_the_dropped_arbiter_and_the_arbiterless_form_needs_a_project()
 {
    let test = TestDb::new().await.unwrap();
    let mut tx = as_tasks(&test).await;
    let error = n_minus_1::upsert_label(&mut tx, "Fictional Label")
        .await
        .unwrap_err();
    assert_eq!(
        error
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::code)
            .as_deref(),
        Some("42P10"),
        "{error}"
    );
    tx.rollback().await.unwrap();

    // Without a project the label is refused (no trigger stamps it any more).
    let mut tx = as_tasks(&test).await;
    let error = sqlx::query("INSERT INTO tasks.label (id,name,color,created_at,created_by) VALUES ($1,'Fictional Label','#6B7280',$2,$3) ON CONFLICT DO NOTHING")
        .bind(Uuid::now_v7()).bind(chrono_now()).bind(USER)
        .execute(&mut *tx).await.unwrap_err();
    assert_eq!(
        error
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::code)
            .as_deref(),
        Some("23502"),
        "{error}"
    );
    tx.rollback().await.unwrap();

    let mut tx = as_tasks(&test).await;
    let id = Uuid::now_v7();
    for _ in 0..2 {
        sqlx::query("INSERT INTO tasks.label (id,name,color,created_at,created_by,project_id) VALUES ($1,'Fictional Label','#6B7280',$2,$3,$4) ON CONFLICT DO NOTHING")
            .bind(id).bind(chrono_now()).bind(USER).bind(FIRST)
            .execute(&mut *tx).await.unwrap();
    }
    let projects: Vec<Option<Uuid>> =
        sqlx::query_scalar("SELECT project_id FROM tasks.label WHERE name = 'Fictional Label'")
            .fetch_all(&mut *tx)
            .await
            .unwrap();
    assert_eq!(projects, vec![Some(FIRST)]);
}

#[tokio::test]
async fn inserts_of_types_and_field_definitions_need_a_project_since_the_triggers_are_gone() {
    let test = TestDb::new().await.unwrap();
    // No project: refused (23502); the PJ3 triggers that stamped the first one are dropped.
    for sql in [
        "INSERT INTO tasks.task_type (key,label,color,icon,position) VALUES ('fictional','Fictional','#000000','x',99)",
        "INSERT INTO tasks.custom_field_def (id,entity_type,key,label,type,position) VALUES (gen_random_uuid(),'task','fictional_field','Fictional','text',99)",
    ] {
        let mut tx = as_tasks(&test).await;
        let error = sqlx::query(sql).execute(&mut *tx).await.unwrap_err();
        assert_eq!(
            error
                .as_database_error()
                .and_then(sqlx::error::DatabaseError::code)
                .as_deref(),
            Some("23502"),
            "{sql}: {error}"
        );
    }
    let mut tx = as_tasks(&test).await;
    sqlx::query("INSERT INTO tasks.task_type (key,label,color,icon,position,project_id) VALUES ('fictional','Fictional','#000000','x',99,$1)")
        .bind(FIRST).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO tasks.custom_field_def (id,entity_type,key,label,type,position,project_id) VALUES ($1,'task','fictional_field','Fictional','text',99,$2)")
        .bind(Uuid::now_v7()).bind(FIRST).execute(&mut *tx).await.unwrap();
    for sql in [
        "SELECT project_id FROM tasks.task_type WHERE key='fictional'",
        "SELECT project_id FROM tasks.custom_field_def WHERE key='fictional_field'",
    ] {
        let p: Option<Uuid> = sqlx::query_scalar(sql).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(p, Some(FIRST), "{sql}");
    }
}

#[tokio::test]
async fn the_project_columns_are_not_null_and_the_foreign_keys_are_validated() {
    let test = TestDb::new().await.unwrap();
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT table_name, column_name, is_nullable FROM information_schema.columns
         WHERE table_schema='tasks' AND ((table_name='task' AND column_name IN ('platform_project_id','project_id'))
            OR (table_name IN ('label','task_type','custom_field_def') AND column_name='project_id'))
         ORDER BY table_name, column_name",
    ).fetch_all(test.admin()).await.unwrap();
    // `task.project_id` (the old Threads project) is gone since PJ8e: four columns remain.
    assert_eq!(rows.len(), 4, "{rows:?}");
    for (table, column, nullable) in &rows {
        assert_eq!(nullable, "NO", "{table}.{column}");
    }
    let fks: Vec<(String, bool)> = sqlx::query_as(
        "SELECT conname::text, convalidated FROM pg_constraint
         WHERE connamespace = 'tasks'::regnamespace
           AND conname IN ('task_platform_project_fk','label_project_fk','task_type_project_fk','custom_field_def_project_fk')
         ORDER BY conname",
    ).fetch_all(test.admin()).await.unwrap();
    assert_eq!(fks.len(), 4, "{fks:?}");
    assert!(fks.iter().all(|f| f.1), "validated by PJ8a: {fks:?}");
}

#[tokio::test]
async fn the_per_project_indexes_exist_and_the_global_ones_and_the_old_project_index_are_dropped() {
    let test = TestDb::new().await.unwrap();
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT indexname::text FROM pg_indexes WHERE schemaname='tasks' AND indexname IN (
           'task_live_status_rank','task_status_priority_rank','label_name','task_project',
           'task_platform_project_idx','task_project_status_rank','task_project_status_priority_rank',
           'label_project_name','task_type_project_idx','custom_field_def_project_idx')
         ORDER BY indexname",
    ).fetch_all(test.admin()).await.unwrap();
    assert_eq!(
        names,
        [
            "custom_field_def_project_idx",
            "label_project_name",
            "task_platform_project_idx",
            "task_project_status_priority_rank",
            "task_project_status_rank",
            "task_status_priority_rank",
            "task_type_project_idx",
        ]
    );
    let valid: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_index i JOIN pg_class c ON c.oid=i.indexrelid
         JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='tasks' AND NOT i.indisvalid",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(valid, 0, "no invalid index from a concurrent build");
}

#[tokio::test]
async fn a_duplicate_project_status_rank_is_refused_and_another_project_may_reuse_a_rank() {
    let test = TestDb::new().await.unwrap();
    second_project_with_dev(&test).await;
    let mut tx = test.admin().begin().await.unwrap();
    let stmt = "INSERT INTO tasks.task (id,number,created_by,updated_by,created_via,updated_via,type_key,title,rank,origin_channel,platform_project_id,status) VALUES ($1,$2,$3,$3,'{}','{}','dev','Fictional',$5,'api',$4,'todo')";
    for (n, project, rank) in [(1_i64, FIRST, "a0"), (2, OTHER, "a0")] {
        sqlx::query(stmt)
            .bind(Uuid::now_v7())
            .bind(n)
            .bind(USER)
            .bind(project)
            .bind(rank)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    let err = sqlx::query(stmt)
        .bind(Uuid::now_v7())
        .bind(3_i64)
        .bind(USER)
        .bind(FIRST)
        .bind("a0")
        .execute(&mut *tx)
        .await
        .unwrap_err();
    let db = err.as_database_error().unwrap();
    assert_eq!(db.code().as_deref(), Some("23505"));
    assert_eq!(db.constraint(), Some("task_project_status_rank"));
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn the_dropped_global_rank_index_no_longer_refuses_a_duplicate_across_projects() {
    let test = TestDb::new().await.unwrap();
    second_project_with_dev(&test).await;
    let stmt = "INSERT INTO tasks.task (id,number,created_by,updated_by,created_via,updated_via,type_key,title,rank,origin_channel,platform_project_id,status) VALUES ($1,$2,$3,$3,'{}','{}','dev','Fictional',$5,'api',$4,'todo')";
    sqlx::query(stmt)
        .bind(Uuid::now_v7())
        .bind(1_i64)
        .bind(USER)
        .bind(FIRST)
        .bind("a0")
        .execute(test.admin())
        .await
        .unwrap();
    // The global index is gone (PJ8a): another project may hold the same status and rank.
    sqlx::query(stmt)
        .bind(Uuid::now_v7())
        .bind(2_i64)
        .bind(USER)
        .bind(OTHER)
        .bind("a0")
        .execute(test.admin())
        .await
        .unwrap();
}

// ---- PJ8c (expand and drop): per-project uniques; the global custom field unique is gone ----------------------------------

/// The unique indexes of `schema.table` as `(name, valid, columns)`.
async fn unique_indexes(test: &TestDb, schema: &str, table: &str) -> Vec<(String, bool, String)> {
    sqlx::query_as(
        "SELECT c.relname::text, i.indisvalid,
                (SELECT string_agg(a.attname::text, ',' ORDER BY k.ord)
                   FROM unnest(i.indkey) WITH ORDINALITY k(attnum, ord)
                   JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum)
           FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid
           JOIN pg_class t ON t.oid = i.indrelid JOIN pg_namespace n ON n.oid = t.relnamespace
          WHERE n.nspname = $1 AND t.relname = $2 AND i.indisunique ORDER BY 1",
    )
    .bind(schema)
    .bind(table)
    .fetch_all(test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn the_catalog_per_project_uniques_are_the_only_keys_of_types_and_definitions() {
    let test = TestDb::new().await.unwrap();
    let types = unique_indexes(&test, "tasks", "task_type").await;
    assert_eq!(
        types,
        [(
            "task_type_project_key".into(),
            true,
            "project_id,key".into()
        ),]
    );
    // PJ8c types seed (release 2) dropped task_type_pkey and type_field_pkey and the two foreign
    // keys on type_key alone; the per-project indexes are the keys now.
    let fields_of_types = unique_indexes(&test, "tasks", "type_field").await;
    assert_eq!(
        fields_of_types,
        [(
            "type_field_project_key".into(),
            true,
            "project_id,type_key,field_key".into()
        )]
    );
    let old: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_constraint WHERE conname = ANY($1) AND connamespace = 'tasks'::regnamespace",
    )
    .bind(["task_type_pkey", "type_field_pkey", "type_field_type_key_fkey", "task_type_key_fkey"])
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(old, 0);
    let fields = unique_indexes(&test, "tasks", "custom_field_def").await;
    assert_eq!(
        fields,
        [
            ("custom_field_def_pkey".into(), true, "id".into()),
            (
                "custom_field_def_project_key".into(),
                true,
                "project_id,entity_type,key".into()
            ),
        ]
    );
}

const FIELD: &str = "INSERT INTO tasks.custom_field_def (id, entity_type, key, label, type, position, project_id) VALUES ($1, 'task', 'region', 'Region', 'text', 1, $2)";
const TYPE: &str = "INSERT INTO tasks.task_type (key, label, color, icon, position, project_id) VALUES ('ops-x', 'Ops', '#888888', 'wrench', 99, $1)";

async fn code(result: Result<sqlx::postgres::PgQueryResult, sqlx::Error>) -> (String, String) {
    let error = result.unwrap_err();
    let db = error.as_database_error().unwrap();
    (
        db.code().unwrap().to_string(),
        db.constraint().unwrap_or_default().to_string(),
    )
}

#[tokio::test]
async fn the_catalog_uniques_are_per_project_for_definitions_types_and_mappings() {
    let test = TestDb::new().await.unwrap();
    second_project(&test).await;
    // The global custom field unique is dropped (PJ8c-drop): the same key lives in two projects.
    let global: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_constraint WHERE conname = 'custom_field_def_entity_type_key_key' AND conrelid = 'tasks.custom_field_def'::regclass",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(global, 0);
    for project in [FIRST, OTHER] {
        sqlx::query(FIELD)
            .bind(Uuid::now_v7())
            .bind(project)
            .execute(test.admin())
            .await
            .unwrap();
    }
    let refused = sqlx::query(FIELD)
        .bind(Uuid::now_v7())
        .bind(OTHER)
        .execute(test.admin())
        .await;
    assert_eq!(
        code(refused).await,
        ("23505".into(), "custom_field_def_project_key".into())
    );
    // The type key is per project too (PJ8c types seed): the same key lives in two projects and
    // a repeat in one project is refused by the per-project index.
    for project in [FIRST, OTHER] {
        sqlx::query(TYPE)
            .bind(project)
            .execute(test.admin())
            .await
            .unwrap();
        sqlx::query("INSERT INTO tasks.type_field (type_key,field_key,position,rule,project_id) VALUES ('ops-x','region',0,'{}',$1)")
            .bind(project)
            .execute(test.admin())
            .await
            .unwrap();
    }
    let refused = sqlx::query(TYPE).bind(OTHER).execute(test.admin()).await;
    assert_eq!(
        code(refused).await,
        ("23505".into(), "task_type_project_key".into())
    );
    let refused = sqlx::query("INSERT INTO tasks.type_field (type_key,field_key,position,rule,project_id) VALUES ('ops-x','region',0,'{}',$1)")
        .bind(OTHER)
        .execute(test.admin())
        .await;
    assert_eq!(
        code(refused).await,
        ("23505".into(), "type_field_project_key".into())
    );
    // the composite key refuses a mapping for a type the project lacks
    let refused = sqlx::query("INSERT INTO tasks.type_field (type_key,field_key,position,rule,project_id) VALUES ('nope','region',0,'{}',$1)")
        .bind(OTHER)
        .execute(test.admin())
        .await;
    assert_eq!(code(refused).await.0, "23503");
    // dropping a primary key keeps the key columns NOT NULL
    for (table, column) in [
        ("task_type", "key"),
        ("type_field", "type_key"),
        ("type_field", "field_key"),
    ] {
        let nullable: bool = sqlx::query_scalar(
            "SELECT is_nullable = 'YES' FROM information_schema.columns WHERE table_schema='tasks' AND table_name=$1 AND column_name=$2",
        )
        .bind(table)
        .bind(column)
        .fetch_one(test.admin())
        .await
        .unwrap();
        assert!(!nullable, "{table}.{column}");
    }
}

// ---- PJ8c types seed (release 2) against the previous binary (release 1) -----------------------------

/// Release 1's statements, frozen as they were in #277: the type lookup that prefers the
/// project's own row and falls back to the first project's, and the field-set join within the
/// type's home project.
mod release_1 {
    use super::*;

    pub async fn type_label(
        tx: &mut Transaction<'_, Postgres>,
        key: &str,
        project: Uuid,
    ) -> Option<(String, Uuid)> {
        sqlx::query_as("SELECT label, project_id FROM tasks.task_type WHERE key=$1 AND project_id IN ($2,$3) ORDER BY (project_id=$2) DESC LIMIT 1")
            .bind(key).bind(project).bind(FIRST).fetch_optional(&mut **tx).await.unwrap()
    }

    pub async fn field_keys(
        tx: &mut Transaction<'_, Postgres>,
        project: Uuid,
        type_key: &str,
    ) -> Vec<(Uuid, String)> {
        sqlx::query_as("SELECT tf.project_id,f.key FROM tasks.type_field tf JOIN tasks.custom_field_def f ON f.project_id=tf.project_id AND f.key=tf.field_key AND f.entity_type='task' WHERE ($1::uuid IS NULL OR tf.project_id=$1) AND ($2::text IS NULL OR tf.type_key=$2) ORDER BY tf.project_id,tf.type_key,tf.position")
            .bind(project).bind(type_key).fetch_all(&mut **tx).await.unwrap()
    }
}

#[tokio::test]
async fn release_1_statements_still_work_with_per_project_types_and_without_the_old_keys() {
    let test = TestDb::new().await.unwrap();
    second_project(&test).await;
    let pool = test.admin();
    // the project's own catalog: its own `dev`, with a different label and one field
    sqlx::query("INSERT INTO tasks.task_type (key,label,color,icon,position,project_id) VALUES ('dev','Halcyon dev','#111111','code',0,$1)")
        .bind(OTHER).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO tasks.custom_field_def (id,entity_type,key,label,type,options,required,position,project_id) VALUES ($1,'task','kind','Kind','text','{}',false,0,$2)")
        .bind(Uuid::now_v7()).bind(OTHER).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO tasks.type_field (type_key,field_key,position,rule,project_id) VALUES ('dev','kind',0,'{}',$1)")
        .bind(OTHER).execute(pool).await.unwrap();
    let mut tx = as_tasks(&test).await;
    // the project's own row wins over the first project's
    let own = release_1::type_label(&mut tx, "dev", OTHER).await.unwrap();
    assert_eq!(own, ("Halcyon dev".to_owned(), OTHER));
    let first = release_1::type_label(&mut tx, "dev", FIRST).await.unwrap();
    assert_eq!(first.1, FIRST);
    // a project with no row of its own still falls back to the first project's (release 1's rule)
    let fallback = release_1::type_label(&mut tx, "infra", OTHER)
        .await
        .unwrap();
    assert_eq!(fallback.1, FIRST);
    // the field sets stay apart per project
    let sets = release_1::field_keys(&mut tx, OTHER, "dev").await;
    assert_eq!(sets, [(OTHER, "kind".to_owned())]);
    let sets = release_1::field_keys(&mut tx, FIRST, "dev").await;
    assert!(
        sets.iter().all(|(p, _)| *p == FIRST) && sets.len() == 3,
        "{sets:?}"
    );
    // release 1's task insert, in the project with a type key that exists in both projects, is
    // accepted (no foreign key on the key alone any more) and lands in that project
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO tasks.task (id,number,created_by,updated_by,created_via,updated_via,type_key,title,rank,origin_channel,platform_project_id) VALUES ($1,90,$2,$2,'{}','{}','dev','Fictional N task','b0','api',$3)")
        .bind(id).bind(USER).bind(OTHER).execute(&mut *tx).await.unwrap();
    let home: Option<Uuid> =
        sqlx::query_scalar("SELECT platform_project_id FROM tasks.task WHERE id=$1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(home, Some(OTHER));
    // release 1's type update statements, with the same key in two projects
    let homes: Vec<Uuid> = sqlx::query_scalar(
        "SELECT project_id FROM tasks.task_type WHERE key=$1 ORDER BY project_id",
    )
    .bind("dev")
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(homes, [FIRST, OTHER]);
    let row: (String,) = sqlx::query_as(
        "SELECT label FROM tasks.task_type WHERE project_id=$1 AND key=$2 FOR UPDATE",
    )
    .bind(OTHER)
    .bind("dev")
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(row.0, "Halcyon dev");
    sqlx::query("UPDATE tasks.task_type SET label=$3,color=$4,archived_at=$5 WHERE project_id=$1 AND key=$2")
        .bind(OTHER).bind("dev").bind("Renamed").bind("#222222").bind(None::<Timestamp>)
        .execute(&mut *tx).await.unwrap();
    let labels: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT project_id,label FROM tasks.task_type WHERE key='dev' ORDER BY project_id",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(labels[1], (OTHER, "Renamed".to_owned()));
    assert_ne!(
        labels[0].1, "Renamed",
        "the first project's row is untouched"
    );
    tx.rollback().await.unwrap();
}
