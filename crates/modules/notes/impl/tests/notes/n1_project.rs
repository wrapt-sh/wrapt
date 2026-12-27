//! PJ3 (ADR-0112): the previous binary (N-1) against the new schema. Frozen, test-only copies of
//! N-1's `INSERT INTO notes.space` (with the `ON CONFLICT (owner_id) WHERE kind = 'private'`
//! clause of the private-space upsert) and `INSERT INTO notes.note` run, as the module's database
//! role, against the full migration sequence: the compatibility trigger gives a space the first
//! project and a note its space's project, and the per-project index replaces the global one.
//! PJ8a dropped `space_private_owner`, so the frozen `ON CONFLICT (owner_id) WHERE kind =
//! 'private'` arbiter now fails with 42P10: the known N-1 limit of the contract step (ADR-0003).
//! No migration of this package touches the collaboration or projection tables. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::{Postgres, Transaction};
use uuid::Uuid;
use wrapt_core::Timestamp;

use crate::support::{Fx, user};

/// The id of the Default (first) project, seeded by the projects migration.
const FIRST: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_de01);

fn at() -> Timestamp {
    Timestamp::from_microsecond(1_790_000_000_000_000).unwrap()
}

/// The N-1 statements, copied as they were before PJ3 (`repo.rs` `insert_space`, `page_sql.rs`
/// `insert`). They must keep working until the contract step (PJ8).
mod n_minus_1 {
    use super::*;

    /// The private-space upsert of N-1; `true` when it inserted. Its arbiter is the global
    /// `space_private_owner` index that PJ8a drops: with `arbiter` the frozen statement fails with
    /// 42P10 (the known N-1 limit); without it the same insert runs as the production code does.
    pub async fn insert_private_space(
        tx: &mut Transaction<'_, Postgres>,
        id: Uuid,
        owner: Uuid,
        arbiter: bool,
    ) -> Result<bool, sqlx::Error> {
        let sql = if arbiter {
            "INSERT INTO notes.space
                (id, name, icon, kind, owner_id, rank, default_role, default_agent_policy,
                 created_at, created_by, created_via, updated_at, updated_by, updated_via)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $9, $10, $11)
             ON CONFLICT (owner_id) WHERE kind = 'private' DO NOTHING"
        } else {
            "INSERT INTO notes.space
                (id, name, icon, kind, owner_id, rank, default_role, default_agent_policy,
                 created_at, created_by, created_via, updated_at, updated_by, updated_via)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $9, $10, $11)"
        };
        Ok(sqlx::query(sql)
            .bind(id)
            .bind("Private")
            .bind(None::<String>)
            .bind("private")
            .bind(Some(owner))
            .bind("0000000001790000")
            .bind("editor")
            .bind("direct")
            .bind(at())
            .bind(owner)
            .bind(serde_json::json!({"type": "user"}))
            .execute(&mut **tx)
            .await?
            .rows_affected()
            == 1)
    }

    /// N-1's space insert without its arbiter clause (the clause only matters for a private space,
    /// and fails against the contracted schema; see the private-space test).
    pub async fn insert_shared_space(tx: &mut Transaction<'_, Postgres>, id: Uuid, by: Uuid) {
        sqlx::query(
            "INSERT INTO notes.space
                (id, name, icon, kind, owner_id, rank, default_role, default_agent_policy,
                 created_at, created_by, created_via, updated_at, updated_by, updated_via)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $9, $10, $11)",
        )
        .bind(id)
        .bind("Fictional shared")
        .bind(None::<String>)
        .bind("workspace")
        .bind(None::<Uuid>)
        .bind("0000000001790001")
        .bind("editor")
        .bind("direct")
        .bind(at())
        .bind(by)
        .bind(serde_json::json!({"type": "user"}))
        .execute(&mut **tx)
        .await
        .unwrap();
    }

    pub async fn insert_note(
        tx: &mut Transaction<'_, Postgres>,
        id: Uuid,
        number: i64,
        space: Uuid,
        by: Uuid,
    ) {
        sqlx::query(
            "INSERT INTO notes.note
                (id, number, visibility, acl_principals, space_id, parent_id, rank, title, icon,
                 owner_id, created_at, created_by, created_via, updated_at, updated_by, updated_via)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $11, $12, $13)",
        )
        .bind(id)
        .bind(number)
        .bind("org")
        .bind(Vec::<Uuid>::new())
        .bind(space)
        .bind(None::<Uuid>)
        .bind("a0")
        .bind("Fictional N-1 page")
        .bind(None::<String>)
        .bind(by)
        .bind(at())
        .bind(by)
        .bind(serde_json::json!({"type": "user"}))
        .execute(&mut **tx)
        .await
        .unwrap();
    }

    /// The frozen read of a space and a page row (the N-1 column lists).
    pub async fn read_space(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> (String, String) {
        sqlx::query_as(
            "SELECT s.name, s.kind FROM notes.space s WHERE s.id = $1 AND s.archived_at IS NULL",
        )
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .unwrap()
    }

    pub async fn read_note(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> (i64, String) {
        sqlx::query_as("SELECT n.number, n.title FROM notes.note n WHERE n.id = $1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await
            .unwrap()
    }
}

/// A transaction that runs as the module's role, the way the binary does.
async fn as_notes(fx: &Fx) -> Transaction<'_, Postgres> {
    let mut tx = fx.test.admin().begin().await.unwrap();
    sqlx::query("SET LOCAL ROLE harness_notes")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

async fn project_of(tx: &mut Transaction<'_, Postgres>, table: &str, id: Uuid) -> Option<Uuid> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT project_id FROM notes.{table} WHERE id = $1"
    )))
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .unwrap()
}

#[tokio::test]
async fn an_n_minus_1_space_gets_the_first_project_and_its_note_copies_it() {
    let fx = Fx::new().await;
    let by = user(2).as_uuid();
    let mut tx = as_notes(&fx).await;
    let space = Uuid::now_v7();
    n_minus_1::insert_shared_space(&mut tx, space, by).await;
    assert_eq!(project_of(&mut tx, "space", space).await, Some(FIRST));
    let note = Uuid::now_v7();
    n_minus_1::insert_note(&mut tx, note, 1, space, by).await;
    assert_eq!(project_of(&mut tx, "note", note).await, Some(FIRST));
    assert_eq!(n_minus_1::read_space(&mut tx, space).await.1, "workspace");
    assert_eq!(
        n_minus_1::read_note(&mut tx, note).await,
        (1, "Fictional N-1 page".to_owned())
    );
}

#[tokio::test]
async fn an_n_minus_1_note_in_another_projects_space_copies_that_project() {
    let fx = Fx::new().await;
    let other = fx.add_project("halcyon", "Halcyon").await;
    let by = user(2).as_uuid();
    let space = Uuid::now_v7();
    // N writes the column explicitly; the trigger leaves it alone.
    sqlx::query(
        "INSERT INTO notes.space (id, name, kind, rank, created_at, created_by, created_via,
            updated_at, updated_by, updated_via, project_id)
         VALUES ($1, 'Fictional other', 'workspace', 'a', $2, $3, '{}', $2, $3, '{}', $4)",
    )
    .bind(space)
    .bind(at())
    .bind(by)
    .bind(other)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let mut tx = as_notes(&fx).await;
    assert_eq!(project_of(&mut tx, "space", space).await, Some(other));
    let note = Uuid::now_v7();
    n_minus_1::insert_note(&mut tx, note, 1, space, by).await;
    assert_eq!(
        project_of(&mut tx, "note", note).await,
        Some(other),
        "the trigger copies the space's project"
    );
}

/// The known N-1 limit of the contract step (ADR-0003, PJ8a): the previous release's private-space
/// upsert names the global `(owner_id) WHERE kind = 'private'` arbiter, which no longer exists, so
/// it fails with 42P10 (a rollback across the contract is not promised). The same insert without
/// the arbiter works, gets the first project from the trigger, and the per-project index keeps one
/// private space per owner and project.
#[tokio::test]
async fn the_frozen_private_space_upsert_fails_on_the_dropped_arbiter_and_the_arbiterless_form_works()
 {
    let fx = Fx::new().await;
    let owner = user(2).as_uuid();
    let mut tx = as_notes(&fx).await;
    let error = n_minus_1::insert_private_space(&mut tx, Uuid::now_v7(), owner, true)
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

    let mut tx = as_notes(&fx).await;
    let first = Uuid::now_v7();
    assert!(
        n_minus_1::insert_private_space(&mut tx, first, owner, false)
            .await
            .unwrap()
    );
    assert_eq!(project_of(&mut tx, "space", first).await, Some(FIRST));
    let error = n_minus_1::insert_private_space(&mut tx, Uuid::now_v7(), owner, false)
        .await
        .unwrap_err();
    assert_eq!(
        error.as_database_error().and_then(|e| e.constraint()),
        Some("space_private_project")
    );
}

#[tokio::test]
async fn the_project_columns_are_not_null_and_the_foreign_keys_are_validated() {
    let fx = Fx::new().await;
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_name::text, is_nullable::text FROM information_schema.columns
         WHERE table_schema = 'notes' AND table_name IN ('space', 'note') AND column_name = 'project_id'
         ORDER BY table_name",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        rows,
        [
            ("note".to_owned(), "NO".to_owned()),
            ("space".to_owned(), "NO".to_owned())
        ]
    );
    let fks: Vec<(String, bool)> = sqlx::query_as(
        "SELECT conname::text, convalidated FROM pg_constraint
         WHERE conname IN ('space_project_fk', 'note_project_fk') ORDER BY conname",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        fks,
        [
            ("note_project_fk".to_owned(), true),
            ("space_project_fk".to_owned(), true)
        ],
        "validated by PJ8a"
    );
}

#[tokio::test]
async fn the_per_project_private_index_replaces_the_global_one() {
    let fx = Fx::new().await;
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT indexname::text FROM pg_indexes WHERE schemaname = 'notes' AND indexname IN (
           'space_private_owner', 'space_private_project', 'space_project_idx', 'note_project_idx')
         ORDER BY indexname",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        names,
        [
            "note_project_idx",
            "space_private_project",
            "space_project_idx"
        ]
    );
    let invalid: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid
         JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'notes' AND NOT i.indisvalid",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(invalid, 0, "no invalid index from a concurrent build");
    // two projects: one private space per owner and project at the per-project index
    let other = fx.add_project("halcyon", "Halcyon").await;
    let owner = user(2).as_uuid();
    let mut tx = fx.test.admin().begin().await.unwrap();
    let stmt = "INSERT INTO notes.space (id, name, kind, owner_id, rank, created_at, created_by,
            created_via, updated_at, updated_by, updated_via, project_id)
         VALUES ($1, 'Private', 'private', $2, 'a', $3, $2, '{}', $3, $2, '{}', $4)";
    for project in [FIRST, other] {
        sqlx::query(stmt)
            .bind(Uuid::now_v7())
            .bind(owner)
            .bind(at())
            .bind(project)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    let err = sqlx::query(stmt)
        .bind(Uuid::now_v7())
        .bind(owner)
        .bind(at())
        .bind(other)
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(
        err.as_database_error().unwrap().constraint(),
        Some("space_private_project")
    );
    tx.rollback().await.unwrap();
}

/// The collaboration and projection storage is untouched by this package: no migration from
/// `20261113140000` up to the project contract step names `doc_*`, `projection*` or
/// `collab_leader`. The PL7 purge fence (`20261122120000`) guards every Notes table on purpose and
/// is outside this package.
#[test]
fn no_project_migration_touches_the_collaboration_or_projection_tables() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut checked = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        if name.as_str() < "20261113140000" || name.as_str() >= "20261122000000" {
            continue;
        }
        let sql = std::fs::read_to_string(&path).unwrap().to_lowercase();
        // comments are prose; only statements count
        let statements: String = sql
            .lines()
            .filter(|l| !l.trim_start().starts_with("--"))
            .collect::<Vec<_>>()
            .join("\n");
        for table in ["doc_", "projection", "collab_leader"] {
            assert!(
                !statements.contains(&format!("notes.{table}")),
                "{name} touches notes.{table}*"
            );
        }
        checked += 1;
    }
    assert!(checked >= 5, "the PJ3 migrations were found ({checked})");
}
