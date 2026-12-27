//! PJ8c (types fk, ADR-0112): release 3 of 3. `tasks.task (platform_project_id, type_key)`
//! references `tasks.task_type (project_id, key)`, both catalog tables have per-project primary
//! keys, and the migrations' tail seed repairs a project that holds tasks and no types. The
//! previous binary's (release 2) statements keep working against the new constraints. Needs
//! `WRAPT_TEST_DATABASE_URL`.

use crate::support::Fx;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;
use wrapt_projects_api::DEFAULT_PROJECT_ID as FIRST;
use wrapt_testkit::TestDb;

const OTHER: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_de02);
const THIRD: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_de03);
const USER: Uuid = Uuid::from_u128(0x0000_0000_0000_7000_8000_0000_0000_0001);

/// The migration's own tail seed: from the first statement to the `ALTER TABLE` that ends the
/// file, read from the file so the test cannot drift from it. Both files carry the same text.
fn tail_seed() -> String {
    let sql = include_str!("../../migrations/20261116140004_task_type_key_project_fk_validate.sql");
    let from = sql
        .find("WITH empty AS")
        .expect("the tail seed starts here");
    let to = sql
        .find("\nALTER TABLE tasks.task VALIDATE")
        .expect("and ends here");
    let seed = sql[from..to].to_owned();
    let other =
        include_str!("../../migrations/20261116140003_task_contract_type_key_project_fk.sql");
    let from = other.find("WITH empty AS").unwrap();
    let to = other.find("\nALTER TABLE tasks.task ADD").unwrap();
    assert_eq!(seed, other[from..to], "the two files hold the same seed");
    seed
}

async fn project(pool: &PgPool, id: Uuid, slug: &str) {
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
        .bind(id)
        .bind(slug)
        .execute(pool)
        .await
        .unwrap();
}

async fn type_in(pool: &PgPool, project: Uuid, key: &str, label: &str) {
    sqlx::query("INSERT INTO tasks.task_type (key,label,color,icon,position,project_id) VALUES ($1,$2,'#111111','code',50,$3)")
        .bind(key)
        .bind(label)
        .bind(project)
        .execute(pool)
        .await
        .unwrap();
}

const TASK: &str = "INSERT INTO tasks.task (id,number,created_by,updated_by,created_via,updated_via,type_key,title,rank,origin_channel,platform_project_id) VALUES ($1,$2,$3,$3,'{}','{}',$4,'Fictional task','a' || $2::text,'api',$5)";

async fn task_in(pool: &PgPool, number: i64, key: &str, project: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(TASK)
        .bind(id)
        .bind(number)
        .bind(USER)
        .bind(key)
        .bind(project)
        .execute(pool)
        .await
        .unwrap();
    id
}

/// SQLSTATE and constraint name of a failed statement.
fn code<T>(result: Result<T, sqlx::Error>) -> (String, String) {
    let error = result.err().expect("the statement was refused");
    let db = error.as_database_error().unwrap();
    (
        db.code().unwrap().to_string(),
        db.constraint().unwrap_or_default().to_string(),
    )
}

/// `(types, definitions, mappings)` of a project.
async fn counts(pool: &PgPool, project: Uuid) -> (i64, i64, i64) {
    let mut out = [0_i64; 3];
    for (slot, table) in out
        .iter_mut()
        .zip(["task_type", "custom_field_def", "type_field"])
    {
        *slot = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM tasks.{table} WHERE project_id = $1"
        )))
        .bind(project)
        .fetch_one(pool)
        .await
        .unwrap();
    }
    (out[0], out[1], out[2])
}

async fn as_tasks(test: &TestDb) -> Transaction<'_, Postgres> {
    let mut tx = test.admin().begin().await.unwrap();
    sqlx::query("SET LOCAL ROLE harness_tasks")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

#[tokio::test]
async fn the_catalog_has_per_project_primary_keys_and_the_task_foreign_key_is_validated() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    for (table, name, columns) in [
        ("task_type", "task_type_project_key", "project_id,key"),
        (
            "type_field",
            "type_field_project_key",
            "project_id,type_key,field_key",
        ),
    ] {
        let found: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT c.conname::text, i.relname::text,
                    (SELECT string_agg(a.attname::text, ',' ORDER BY k.ord)
                       FROM unnest(c.conkey) WITH ORDINALITY k(attnum, ord)
                       JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.attnum)
               FROM pg_constraint c JOIN pg_class i ON i.oid = c.conindid
              WHERE c.conrelid = ('tasks.' || $1)::regclass AND c.contype = 'p'",
        )
        .bind(table)
        .fetch_all(pool)
        .await
        .unwrap();
        // the constraint adopted the existing index, so its name is unchanged
        assert_eq!(
            found,
            [(name.into(), name.into(), columns.into())],
            "{table}"
        );
    }
    let nullable: bool = sqlx::query_scalar(
        "SELECT is_nullable = 'YES' FROM information_schema.columns WHERE table_schema='tasks' AND table_name='type_field' AND column_name='project_id'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(!nullable);
    let refused = sqlx::query("INSERT INTO tasks.type_field (type_key,field_key,position,rule,project_id) VALUES ('dev','kind',9,'{}',NULL)")
        .execute(pool)
        .await;
    assert_eq!(code(refused).0, "23502");
    let (kind, validated, target): (String, bool, String) = sqlx::query_as(
        "SELECT contype::text, convalidated, confrelid::regclass::text FROM pg_constraint WHERE conrelid = 'tasks.task'::regclass AND conname = 'task_type_key_project_fk'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!((kind.as_str(), validated), ("f", true));
    assert_eq!(target, "tasks.task_type");
}

#[tokio::test]
async fn a_task_cannot_use_another_projects_type() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    project(pool, OTHER, "halcyon").await;
    project(pool, THIRD, "tern").await;
    // `solo` exists only in OTHER; `shared` in both OTHER and THIRD; `dev` is the first project's
    type_in(pool, OTHER, "solo", "Solo").await;
    type_in(pool, OTHER, "shared", "Shared").await;
    type_in(pool, THIRD, "shared", "Shared").await;
    type_in(pool, THIRD, "plain", "Plain").await;
    // an insert with a key that exists only in another project
    let refused = sqlx::query(TASK)
        .bind(Uuid::now_v7())
        .bind(1_i64)
        .bind(USER)
        .bind("solo")
        .bind(THIRD)
        .execute(pool)
        .await;
    assert_eq!(
        code(refused),
        ("23503".into(), "task_type_key_project_fk".into())
    );
    let refused = sqlx::query(TASK)
        .bind(Uuid::now_v7())
        .bind(1_i64)
        .bind(USER)
        .bind("dev")
        .bind(THIRD)
        .execute(pool)
        .await;
    assert_eq!(
        code(refused).0,
        "23503",
        "dev lives in the first project only"
    );
    // the same key in both projects is accepted in each
    let a = task_in(pool, 2, "shared", OTHER).await;
    let b = task_in(pool, 3, "shared", THIRD).await;
    // an update of the type key to one the task's project lacks
    let refused = sqlx::query("UPDATE tasks.task SET type_key = 'solo' WHERE id = $1")
        .bind(b)
        .execute(pool)
        .await;
    assert_eq!(code(refused).0, "23503");
    sqlx::query("UPDATE tasks.task SET type_key = 'solo' WHERE id = $1")
        .bind(a)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE tasks.task SET type_key = 'shared' WHERE id = $1")
        .bind(a)
        .execute(pool)
        .await
        .unwrap();
    // a move to a project that lacks the task's key; one that has it works
    let refused = sqlx::query("UPDATE tasks.task SET platform_project_id = $2 WHERE id = $1")
        .bind(b)
        .bind(FIRST)
        .execute(pool)
        .await;
    assert_eq!(code(refused).0, "23503");
    sqlx::query("UPDATE tasks.task SET platform_project_id = $2 WHERE id = $1")
        .bind(b)
        .bind(OTHER)
        .execute(pool)
        .await
        .unwrap();
    // a type that tasks still use cannot be deleted
    let refused =
        sqlx::query("DELETE FROM tasks.task_type WHERE project_id = $1 AND key = 'shared'")
            .bind(OTHER)
            .execute(pool)
            .await;
    assert_eq!(code(refused).0, "23503");
}

/// Release 2's statements, verbatim from #279 (`service.rs` `type_row`, `catalog_seed.rs`, the
/// task insert, the type change and `moveToProject`'s update), run as the module's role against
/// the per-project primary keys and the foreign key.
#[tokio::test]
async fn release_2_statements_still_work_against_the_new_constraints() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    project(pool, OTHER, "halcyon").await;
    let mut tx = as_tasks(&test).await;
    // type_row: found in the project, then a miss seeds, then found
    let find = "SELECT * FROM tasks.task_type WHERE key=$1 AND project_id=$2";
    let miss = sqlx::query(find)
        .bind("dev")
        .bind(OTHER)
        .fetch_optional(&mut *tx)
        .await
        .unwrap();
    assert!(miss.is_none());
    // the seed's three inserts, with their ON CONFLICT targets (a repeat does nothing)
    for _ in 0..2 {
        sqlx::query("INSERT INTO tasks.task_type (key, label, color, icon, template_md, position, project_id) VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT (project_id, key) DO NOTHING")
            .bind("dev").bind("Development").bind("#5E6AD2").bind("code").bind("").bind(0_i64).bind(OTHER)
            .execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO tasks.task_type (key, label, color, icon, template_md, position, project_id) VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT (project_id, key) DO NOTHING")
            .bind("infra").bind("Infrastructure").bind("#888888").bind("server").bind("").bind(1_i64).bind(OTHER)
            .execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO tasks.custom_field_def (id, entity_type, key, label, type, options, required, position, project_id) VALUES ($1, 'task', $2, $3, $4, $5::jsonb, false, $6, $7) ON CONFLICT (project_id, entity_type, key) DO NOTHING")
            .bind(Uuid::now_v7()).bind("kind").bind("Kind").bind("text").bind("{}").bind(0_i64).bind(OTHER)
            .execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO tasks.type_field (type_key, field_key, position, rule, project_id) VALUES ($1, $2, $3, '{}', $4) ON CONFLICT (project_id, type_key, field_key) DO NOTHING")
            .bind("dev").bind("kind").bind(0_i64).bind(OTHER)
            .execute(&mut *tx).await.unwrap();
    }
    let hit = sqlx::query(find)
        .bind("dev")
        .bind(OTHER)
        .fetch_optional(&mut *tx)
        .await
        .unwrap();
    assert!(hit.is_some());
    // the task insert (the platform project and the type of that project)
    let id = Uuid::now_v7();
    sqlx::query(TASK)
        .bind(id)
        .bind(91_i64)
        .bind(USER)
        .bind("dev")
        .bind(OTHER)
        .execute(&mut *tx)
        .await
        .unwrap();
    // a type change resolves the type in the task's project, then updates the task
    sqlx::query("UPDATE tasks.task SET version=2,type_key=$2,platform_project_id=$3 WHERE id=$1")
        .bind(id)
        .bind("infra")
        .bind(OTHER)
        .execute(&mut *tx)
        .await
        .unwrap();
    // type_update changes the row by key, never the key
    sqlx::query("UPDATE tasks.task_type SET label=$3,color=$4,archived_at=$5 WHERE project_id=$1 AND key=$2")
        .bind(OTHER).bind("infra").bind("Ops").bind("#222222").bind(None::<wrapt_core::Timestamp>)
        .execute(&mut *tx).await.unwrap();
    // moveToProject to the first project, which has the task's key
    sqlx::query("UPDATE tasks.task SET version=3,type_key=$2,platform_project_id=$3 WHERE id=$1")
        .bind(id)
        .bind("infra")
        .bind(FIRST)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn a_database_with_only_the_first_project_holds_its_catalog_and_a_valid_key() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    let projects: i64 = sqlx::query_scalar("SELECT count(*) FROM projects.project")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(projects, 1);
    assert_eq!(counts(pool, FIRST).await, (6, 16, 16));
    let validated: bool = sqlx::query_scalar(
        "SELECT convalidated FROM pg_constraint WHERE conname = 'task_type_key_project_fk'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(validated);
    // and the tail seed, run on this database, adds nothing
    sqlx::raw_sql(sqlx::AssertSqlSafe(tail_seed()))
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(counts(pool, FIRST).await, (6, 16, 16));
}

/// Drops the foreign key on the scratch database, so a task of an unseeded project can be written
/// the way an older database carried one.
async fn drop_fk(pool: &PgPool) {
    sqlx::query("ALTER TABLE tasks.task DROP CONSTRAINT task_type_key_project_fk")
        .execute(pool)
        .await
        .unwrap();
}

async fn run_tail(pool: &PgPool) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(tail_seed()))
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn the_tail_seed_gives_a_project_with_tasks_and_no_types_the_whole_catalog() {
    let f = Fx::new().await;
    let pool = f.test.admin();
    let first = counts(pool, FIRST).await;
    assert_eq!(first, (6, 16, 16));
    let halcyon = f.add_project("halcyon", "Halcyon").await;
    drop_fk(pool).await;
    task_in(pool, 1, "dev", halcyon).await;
    run_tail(pool).await;
    assert_eq!(counts(pool, halcyon).await, first);
    // the new definition ids are UUIDv7 and not the first project's
    let v7: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks.custom_field_def WHERE project_id = $1 AND substr(id::text, 15, 1) = '7'",
    )
    .bind(halcyon)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(v7, 16);
    let shared: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks.custom_field_def a JOIN tasks.custom_field_def b ON a.id = b.id AND a.project_id <> b.project_id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(shared, 0);
    // an unused default type is there, so it can be used afterwards
    let sales: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks.task_type WHERE project_id = $1 AND key = 'sales'",
    )
    .bind(halcyon)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(sales, 1);
    // the seed and the unseeded count then change nothing; a rerun of the tail adds nothing
    let job = wrapt_tasks::TasksProjectBackfill::new(f.test.db().clone(), f.graph.clone());
    let cx = wrapt_core::Ctx::system("tasks.tests", f.clock.clone());
    assert_eq!(job.count_unseeded(&cx).await.unwrap(), 0);
    job.backfill(&cx, || false).await.unwrap();
    run_tail(pool).await;
    assert_eq!(counts(pool, halcyon).await, first);
    assert_eq!(counts(pool, FIRST).await, first);
    // the foreign key can be put back and validates
    sqlx::query("ALTER TABLE tasks.task ADD CONSTRAINT task_type_key_project_fk FOREIGN KEY (platform_project_id, type_key) REFERENCES tasks.task_type (project_id, key)")
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn the_tail_seed_adds_only_the_missing_type_to_a_customised_project() {
    let f = Fx::new().await;
    let pool = f.test.admin();
    let halcyon = f.add_project("halcyon", "Halcyon").await;
    type_in(pool, halcyon, "dev", "Halcyon dev").await;
    sqlx::query("INSERT INTO tasks.custom_field_def (id,entity_type,key,label,type,options,required,position,project_id) VALUES ($1,'task','kind','Own kind','text','{}',false,0,$2)")
        .bind(Uuid::now_v7()).bind(halcyon).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO tasks.type_field (type_key,field_key,position,rule,project_id) VALUES ('dev','kind',0,'{}',$1)")
        .bind(halcyon).execute(pool).await.unwrap();
    drop_fk(pool).await;
    task_in(pool, 1, "ab", halcyon).await;
    run_tail(pool).await;
    // `ab` arrives with its mappings and the definitions they need; nothing else does
    let types: Vec<String> =
        sqlx::query_scalar("SELECT key FROM tasks.task_type WHERE project_id = $1 ORDER BY key")
            .bind(halcyon)
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(types, ["ab", "dev"]);
    let wanted: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks.type_field WHERE project_id = $1 AND type_key = 'ab'",
    )
    .bind(FIRST)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(wanted > 0);
    let mapped: Vec<(String, String)> = sqlx::query_as(
        "SELECT type_key, field_key FROM tasks.type_field WHERE project_id = $1 ORDER BY 1, 2",
    )
    .bind(halcyon)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        mapped.iter().filter(|(t, _)| t == "ab").count() as i64,
        wanted
    );
    assert_eq!(
        mapped
            .iter()
            .filter(|(t, _)| t == "dev")
            .collect::<Vec<_>>(),
        [&("dev".to_owned(), "kind".to_owned())],
        "dev keeps its one own mapping"
    );
    let defs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks.custom_field_def WHERE project_id = $1 AND key IN (SELECT field_key FROM tasks.type_field WHERE project_id = $1 AND type_key = 'ab')",
    )
    .bind(halcyon)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(defs, wanted, "a definition for each mapping of ab");
    let label: String = sqlx::query_scalar(
        "SELECT label FROM tasks.task_type WHERE project_id = $1 AND key = 'dev'",
    )
    .bind(halcyon)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(label, "Halcyon dev");
    let own: String = sqlx::query_scalar(
        "SELECT label FROM tasks.custom_field_def WHERE project_id = $1 AND key = 'kind'",
    )
    .bind(halcyon)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(own, "Own kind");
    let before = counts(pool, halcyon).await;
    run_tail(pool).await;
    assert_eq!(counts(pool, halcyon).await, before);
}
