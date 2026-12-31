//! The registry's migrations on an empty database and on one upgraded from main's schema, under
//! the real schema roles (PJ1a plan decision 6). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::{Executor, PgConnection, Row};
use uuid::Uuid;
use wrapt_db::Schema;
use wrapt_db::migrate::{MigrationOrder, MigrationPlan, MigratorSpec, run_all};
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_testkit::{TestDb, workspace_plan, workspace_root};

/// The versions of the expand migrations of graph, settings, threads, loops and boards that need the registry's
/// schema (PJ1a, PJ5: a foreign key to `projects.project`); not on main.
const NEW_FROM: i64 = 20_261_112_100_000;
/// The first migration of PJ6 (the `project_id` columns of the CRM, Campaigns and Outreach):
/// main does not have them.
const PJ6_FROM: i64 = 20_261_113_000_000;
/// The versions of the PJ7 expand migrations of the data modules (analytics, product, experiments,
/// revenue): their foreign keys point at `projects.project`, which main's schema does not have.
const PJ7_FROM: i64 = 20_261_113_100_000;
/// The versions of Meetings' PJ4 expand migrations (not on main): they reference `projects`.
const MEETINGS_NEW_FROM: i64 = 20_261_113_000_000;
/// The versions of Tasks' and Notes' PJ3 expand migrations (not on main): they reference `projects`.
const TASKS_NEW_FROM: i64 = 20_261_113_130_000;
const NOTES_NEW_FROM: i64 = 20_261_113_140_000;

const NOT_ON_MAIN: [&str; 4] = [
    "projects",
    "directory",
    "wrapt_foundation_v1",
    "wrapt_api_v1",
];

async fn main_plan() -> MigrationPlan {
    let full = workspace_plan().await.unwrap();
    let text = std::fs::read_to_string(workspace_root().join("crates/platform/db/migrators.toml"))
        .unwrap();
    // Drop the projects entry: main has no such schema. Nor has it the Directory (ADR-0126,
    // DR3), whose tables reference `projects.project`, or the functions for plugins, which name
    // the columns that the upgrade adds.
    let text = text
        .split("\n\n")
        .filter(|block| {
            !NOT_ON_MAIN
                .iter()
                .any(|schema| block.contains(&format!("schema = \"{schema}\"")))
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let order = MigrationOrder::from_toml(&text).unwrap();
    let specs: Vec<MigratorSpec> = full
        .specs()
        .iter()
        .filter(|s| !NOT_ON_MAIN.contains(&s.schema().name()))
        .map(|s| {
            let keep: Vec<(i64, String)> = s
                .migrator()
                .iter()
                .filter(|m| {
                    !(matches!(
                        s.schema().name(),
                        "graph" | "settings" | "threads" | "loops" | "boards"
                    ) && m.version >= NEW_FROM)
                        && !(matches!(s.schema().name(), "crm" | "campaigns" | "outreach")
                            && m.version >= PJ6_FROM)
                        && !(matches!(
                            s.schema().name(),
                            "analytics" | "product" | "experiments" | "revenue"
                        ) && m.version >= PJ7_FROM)
                        && !(s.schema().name() == "meetings" && m.version >= MEETINGS_NEW_FROM)
                        && !(s.schema().name() == "tasks" && m.version >= TASKS_NEW_FROM)
                        && !(s.schema().name() == "notes" && m.version >= NOTES_NEW_FROM)
                })
                .map(|m| (m.version, m.sql.as_str().to_owned()))
                .collect();
            let refs: Vec<(i64, &str)> = keep.iter().map(|(v, q)| (*v, q.as_str())).collect();
            MigratorSpec::from_migrations(
                Schema::parse(s.schema().name()).unwrap(),
                s.crate_name(),
                &refs,
            )
        })
        .collect();
    MigrationPlan::new(&order, specs).unwrap()
}

async fn as_role(conn: &mut PgConnection, role: &str, sql: &str) -> Result<(), sqlx::Error> {
    conn.execute(sqlx::AssertSqlSafe(format!("SET ROLE {role}")))
        .await?;
    let r = conn.execute(sqlx::AssertSqlSafe(sql.to_owned())).await;
    conn.execute("RESET ROLE").await?;
    r.map(|_| ())
}

fn code(e: &sqlx::Error) -> String {
    e.as_database_error()
        .and_then(|d| d.code().map(|c| c.to_string()))
        .unwrap_or_default()
}

async fn assert_registry(conn: &mut PgConnection) {
    // "Default": fixed id, slug, name, USD, flags false.
    let row = sqlx::query("SELECT id, slug, name, currency, status, currency_initialized, members_initialized FROM projects.project")
        .fetch_all(&mut *conn)
        .await
        .unwrap();
    assert_eq!(row.len(), 1);
    assert_eq!(row[0].get::<Uuid, _>("id"), DEFAULT_PROJECT_ID);
    assert_eq!(row[0].get::<String, _>("slug"), "default");
    assert_eq!(row[0].get::<String, _>("name"), "Default");
    assert_eq!(row[0].get::<String, _>("currency"), "USD");
    assert_eq!(row[0].get::<String, _>("status"), "active");
    assert!(!row[0].get::<bool, _>("currency_initialized"));
    assert!(!row[0].get::<bool, _>("members_initialized"));
    // The fixed id is a UUIDv7.
    assert_eq!(DEFAULT_PROJECT_ID.get_version_num(), 7);
    // graph.entity_project_fk exists and is not validated (NOT VALID).
    let fk = sqlx::query("SELECT convalidated, pg_get_constraintdef(oid) AS def FROM pg_constraint WHERE conname = 'entity_project_fk' AND conrelid = 'graph.entity'::regclass")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert!(!fk.get::<bool, _>("convalidated"));
    assert!(fk.get::<String, _>("def").contains("projects.project(id)"));
    // The module roles: files cannot touch the registry; the registry's own role can.
    let e = as_role(conn, "harness_files", "SELECT 1 FROM projects.project")
        .await
        .unwrap_err();
    assert_eq!(code(&e), "42501");
    as_role(conn, "harness_projects", "SELECT 1 FROM projects.project")
        .await
        .unwrap();
}

#[tokio::test]
async fn an_empty_database_gets_the_registry_default_and_the_not_valid_fk() {
    let t = TestDb::new().await.unwrap();
    let mut conn = t.connect_admin().await.unwrap();
    assert_registry(&mut conn).await;
}

#[tokio::test]
async fn a_database_upgraded_from_main_keeps_its_rows_and_gains_the_registry() {
    let t = TestDb::empty().await.unwrap();
    let mut conn = t.connect_admin().await.unwrap();
    run_all(&mut conn, &main_plan().await).await.unwrap();
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('projects.project') IS NOT NULL")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert!(!exists);
    // Rows written by main's code.
    let user = Uuid::now_v7();
    sqlx::query("INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at) VALUES ($1, 'old@wrapt.example', '@old', 'Old User', 'member', 'active', now(), now())")
        .bind(user)
        .execute(&mut conn)
        .await
        .unwrap();
    let entity = Uuid::now_v7();
    sqlx::query("INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility) VALUES ($1, 'fx:old-1', 'fx_widgets', 'widget', 'Old', 'org')")
        .bind(entity)
        .execute(&mut conn)
        .await
        .unwrap();
    // The upgrade: the full sequence, in declared order, on top of main's schema.
    let report = run_all(&mut conn, &workspace_plan().await.unwrap())
        .await
        .unwrap();
    let applied = |s: &str| {
        report
            .migrators
            .iter()
            .find(|m| m.schema == s)
            .map(|m| m.applied.len())
            .unwrap_or(0)
    };
    assert!(applied("projects") >= 1);
    assert_eq!(
        applied("graph"),
        8,
        "column, index, foreign key, shared projects column and index, autovacuum profile, \
         people and organizations owned by the Directory, and who opens a contact"
    );
    // The order: projects before graph.
    let order: Vec<&str> = report.migrators.iter().map(|m| m.schema.as_str()).collect();
    let pos = |s: &str| order.iter().position(|x| *x == s).unwrap();
    assert!(pos("identity") < pos("projects") && pos("projects") < pos("graph"));
    assert_registry(&mut conn).await;
    // Existing rows survive untouched; the null project is read as Default until the contract step.
    let pid: Option<Uuid> = sqlx::query_scalar("SELECT project_id FROM graph.entity WHERE id = $1")
        .bind(entity)
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(pid, None);
    // PJ4S: the shared-projects column defaults to an empty list for rows made without it
    let shared: Vec<Uuid> =
        sqlx::query_scalar("SELECT shared_project_ids FROM graph.entity WHERE id = $1")
            .bind(entity)
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert!(shared.is_empty());
    // N-1 insert (no project column) still works under the graph role; a new row may name Default
    // but not a project that does not exist.
    as_role(&mut conn, "harness_graph", "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility) VALUES (gen_random_uuid(), 'fx:old-2', 'fx_widgets', 'widget', 'Old 2', 'org')")
        .await
        .unwrap();
    as_role(&mut conn, "harness_graph", &format!("INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility, project_id) VALUES (gen_random_uuid(), 'fx:new-1', 'fx_widgets', 'widget', 'New', 'org', '{DEFAULT_PROJECT_ID}')"))
        .await
        .unwrap();
    let e = as_role(&mut conn, "harness_graph", "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility, project_id) VALUES (gen_random_uuid(), 'fx:bad-1', 'fx_widgets', 'widget', 'Bad', 'org', gen_random_uuid())")
        .await
        .unwrap_err();
    assert_eq!(code(&e), "23503");
    // the N-1 insert above (no shared column) reads `{}` too
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM graph.entity WHERE external_key = 'fx:old-2' AND shared_project_ids = '{}'",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(n, 1);
    // A second run applies nothing.
    let again = run_all(&mut conn, &workspace_plan().await.unwrap())
        .await
        .unwrap();
    assert!(again.migrators.iter().all(|m| m.applied.is_empty()));
}
