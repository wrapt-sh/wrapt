//! The Notes schema: every check constraint refuses a bad row, the unique indexes and keys
//! (plan D2). Rows are written as the superuser; entity values are bound.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::PgPool;
use uuid::Uuid;
use wrapt_testkit::TestDb;

use crate::support::{Fx, user};

const VIA: &str = r#"{"kind":"user","user_id":"00000000-0000-7000-8000-000000000001"}"#;

async fn insert_space(pool: &PgPool, kind: &str, owner: Option<Uuid>) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO notes.space (id, name, kind, owner_id, rank, created_at, created_by,
            created_via, updated_at, updated_by, updated_via)
         VALUES ($1, 'Fictional space', $2, $3, 'a0', now(), $4, $5::jsonb, now(), $4, $5::jsonb)",
    )
    .bind(id)
    .bind(kind)
    .bind(owner)
    .bind(user(1).as_uuid())
    .bind(VIA)
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn insert_note(pool: &PgPool, space: Uuid, number: i64, rank: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO notes.note (id, number, space_id, rank, title, owner_id, created_at,
            created_by, created_via, updated_at, updated_by, updated_via)
         VALUES ($1, $2, $3, $4, 'Fictional page', $5, now(), $5, $6::jsonb, now(), $5, $6::jsonb)",
    )
    .bind(id)
    .bind(number)
    .bind(space)
    .bind(rank)
    .bind(user(1).as_uuid())
    .bind(VIA)
    .execute(pool)
    .await
    .unwrap();
    id
}

fn code_and_constraint(error: &sqlx::Error) -> (String, Option<String>) {
    let db = error.as_database_error().expect("a database error");
    (
        db.code().unwrap().to_string(),
        db.constraint().map(str::to_owned),
    )
}

/// A fixture with the fictional users the foreign keys need, and a workspace space.
async fn fixture() -> (Fx, Uuid) {
    let fx = Fx::new().await;
    let space = insert_space(fx.test.admin(), "workspace", None).await;
    (fx, space)
}

/// Runs one fixed UPDATE statement and returns what Postgres refused it with.
async fn refused(pool: &PgPool, sql: &str, id: Uuid) -> (String, Option<String>) {
    let error = sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(id)
        .execute(pool)
        .await
        .unwrap_err();
    code_and_constraint(&error)
}

#[tokio::test]
async fn space_checks_refuse_bad_rows() {
    let (fx, space) = fixture().await;
    let pool = fx.test.admin();
    for (assignment, constraint) in [
        ("kind = 'unknown'", "space_kind_check"),
        ("name = ''", "space_name_check"),
        ("name = repeat('x', 101)", "space_name_check"),
        ("icon = repeat('x', 65)", "space_icon_check"),
        ("default_role = 'admin'", "space_default_role_check"),
        (
            "default_agent_policy = 'never'",
            "space_default_agent_policy_check",
        ),
        // A private space needs an owner, and only a private space has one.
        ("kind = 'private'", "space_private_owner_check"),
        (
            "owner_id = '00000000-0000-7000-8000-000000000001'",
            "space_private_owner_check",
        ),
    ] {
        let sql = format!("UPDATE notes.space SET {assignment} WHERE id = $1");
        let (code, name) = refused(pool, &sql, space).await;
        assert_eq!(code, "23514", "{assignment}");
        assert_eq!(name.as_deref(), Some(constraint), "{assignment}");
    }
}

#[tokio::test]
async fn each_owner_has_one_private_space() {
    let (fx, _) = fixture().await;
    let pool = fx.test.admin();
    insert_space(pool, "private", Some(user(2).as_uuid())).await;
    // Another owner is fine; a second private space of the same owner is not.
    insert_space(pool, "private", Some(user(3).as_uuid())).await;
    let error = sqlx::query(
        "INSERT INTO notes.space (id, name, kind, owner_id, rank, created_at, created_by,
            created_via, updated_at, updated_by, updated_via)
         VALUES ($1, 'Again', 'private', $2, 'a1', now(), $2, '{}', now(), $2, '{}')",
    )
    .bind(Uuid::now_v7())
    .bind(user(2).as_uuid())
    .execute(pool)
    .await
    .unwrap_err();
    assert_eq!(
        code_and_constraint(&error),
        ("23505".to_owned(), Some("space_private_project".to_owned()))
    );
}

#[tokio::test]
async fn member_roles_are_checked_and_rows_are_unique_per_user() {
    let (fx, space) = fixture().await;
    let pool = fx.test.admin();
    let add = |role: &'static str| {
        sqlx::query(
            "INSERT INTO notes.space_member (space_id, user_id, role, created_at, created_by)
             VALUES ($1, $2, $3, now(), $2)",
        )
        .bind(space)
        .bind(user(2).as_uuid())
        .bind(role)
        .execute(pool)
    };
    let error = add("owner").await.unwrap_err();
    assert_eq!(
        code_and_constraint(&error),
        (
            "23514".to_owned(),
            Some("space_member_role_check".to_owned())
        )
    );
    add("editor").await.unwrap();
    let error = add("viewer").await.unwrap_err();
    assert_eq!(
        code_and_constraint(&error),
        ("23505".to_owned(), Some("space_member_pkey".to_owned()))
    );
}

#[tokio::test]
async fn note_checks_refuse_bad_rows() {
    let (fx, space) = fixture().await;
    let pool = fx.test.admin();
    let note = insert_note(pool, space, 1, "a0").await;
    for (assignment, constraint) in [
        ("title = ''", "note_title_check"),
        ("title = repeat('🦀', 256)", "note_title_check"),
        ("visibility = 'private'", "note_visibility_check"),
        ("agent_policy = 'never'", "note_agent_policy_check"),
        ("icon = repeat('x', 65)", "note_icon_check"),
        // A trashed page has a batch, a live page has none.
        ("deleted_at = now()", "note_trash_batch_check"),
        (
            "trash_batch = '00000000-0000-7000-8000-0000000000aa'",
            "note_trash_batch_check",
        ),
    ] {
        let sql = format!("UPDATE notes.note SET {assignment} WHERE id = $1");
        let (code, name) = refused(pool, &sql, note).await;
        assert_eq!(code, "23514", "{assignment}");
        assert_eq!(name.as_deref(), Some(constraint), "{assignment}");
    }
}

#[tokio::test]
async fn live_sibling_ranks_are_unique_and_reusable_in_the_trash() {
    let (fx, space) = fixture().await;
    let pool = fx.test.admin();
    let first = insert_note(pool, space, 1, "a0").await;
    let second = insert_note(pool, space, 2, "a1").await;
    let clash = sqlx::query("UPDATE notes.note SET rank = 'a0' WHERE id = $1")
        .bind(second)
        .execute(pool)
        .await
        .unwrap_err();
    assert_eq!(
        code_and_constraint(&clash),
        ("23505".to_owned(), Some("note_sibling_rank".to_owned()))
    );
    // Siblings under another parent, and in another space, may share the rank.
    let other_space = insert_space(pool, "workspace", None).await;
    insert_note(pool, other_space, 3, "a0").await;
    let child = insert_note(pool, space, 4, "a2").await;
    sqlx::query("UPDATE notes.note SET parent_id = $2, rank = 'a0' WHERE id = $1")
        .bind(child)
        .bind(first)
        .execute(pool)
        .await
        .unwrap();
    // A trashed page leaves the index, so its rank can be reused.
    sqlx::query("UPDATE notes.note SET deleted_at = now(), trash_batch = $2 WHERE id = $1")
        .bind(first)
        .bind(Uuid::now_v7())
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE notes.note SET rank = 'a0' WHERE id = $1")
        .bind(second)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn note_numbers_are_unique() {
    let (fx, space) = fixture().await;
    let pool = fx.test.admin();
    insert_note(pool, space, 7, "a0").await;
    let error = sqlx::query(
        "INSERT INTO notes.note (id, number, space_id, rank, title, owner_id, created_at,
            created_by, created_via, updated_at, updated_by, updated_via)
         VALUES ($1, 7, $2, 'a1', 'Again', $3, now(), $3, '{}', now(), $3, '{}')",
    )
    .bind(Uuid::now_v7())
    .bind(space)
    .bind(user(1).as_uuid())
    .execute(pool)
    .await
    .unwrap_err();
    assert_eq!(
        code_and_constraint(&error),
        ("23505".to_owned(), Some("note_number_key".to_owned()))
    );
}

#[tokio::test]
async fn the_collaboration_store_refuses_bad_rows() {
    let (fx, space) = fixture().await;
    let pool = fx.test.admin();
    let note = insert_note(pool, space, 1, "a0").await;

    // doc_update: the 20 MB cap.
    let error = sqlx::query(
        "INSERT INTO notes.doc_update (note_id, update, actor_ids)
         VALUES ($1, '\\x00'::bytea || decode(repeat('00', 20971520), 'hex'), '{}')",
    )
    .bind(note)
    .execute(pool)
    .await
    .unwrap_err();
    assert_eq!(
        code_and_constraint(&error),
        (
            "23514".to_owned(),
            Some("doc_update_update_check".to_owned())
        )
    );
    // The sequence is generated, in commit order.
    for _ in 0..2 {
        sqlx::query(
            "INSERT INTO notes.doc_update (note_id, update, actor_ids) VALUES ($1, '\\x00', '{}')",
        )
        .bind(note)
        .execute(pool)
        .await
        .unwrap();
    }
    let seqs: Vec<i64> =
        sqlx::query_scalar("SELECT seq FROM notes.doc_update WHERE note_id = $1 ORDER BY seq")
            .bind(note)
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(seqs.len(), 2);
    assert!(seqs[0] < seqs[1]);

    // collab_leader: exactly one row, id 1.
    let error = sqlx::query(
        "INSERT INTO notes.collab_leader (id, epoch, instance, acquired_at) VALUES (2, 1, 'x', now())",
    )
    .execute(pool)
    .await
    .unwrap_err();
    assert_eq!(
        code_and_constraint(&error),
        (
            "23514".to_owned(),
            Some("collab_leader_id_check".to_owned())
        )
    );
    sqlx::query("INSERT INTO notes.collab_leader (id, epoch, instance, acquired_at) VALUES (1, 1, 'x', now())")
        .execute(pool)
        .await
        .unwrap();
    let error = sqlx::query(
        "INSERT INTO notes.collab_leader (id, epoch, instance, acquired_at) VALUES (1, 2, 'y', now())",
    )
    .execute(pool)
    .await
    .unwrap_err();
    assert_eq!(code_and_constraint(&error).0, "23505");

    // doc_client: one row per (note, client id).
    let client = || {
        sqlx::query(
            "INSERT INTO notes.doc_client (note_id, client_id, actor_id, seen_at)
             VALUES ($1, 42, $2, now())",
        )
        .bind(note)
        .bind(user(1).as_uuid())
        .execute(pool)
    };
    client().await.unwrap();
    assert_eq!(code_and_constraint(&client().await.unwrap_err()).0, "23505");

    // doc_request: the kinds.
    let error = sqlx::query(
        "INSERT INTO notes.doc_request (id, note_id, kind, body, caller, created_at, deadline)
         VALUES ($1, $2, 'shred', '{}', '{}', now(), now())",
    )
    .bind(Uuid::now_v7())
    .bind(note)
    .execute(pool)
    .await
    .unwrap_err();
    assert_eq!(
        code_and_constraint(&error),
        (
            "23514".to_owned(),
            Some("doc_request_kind_check".to_owned())
        )
    );

    // version: only the agent "before" kind exists so far.
    let error = sqlx::query(
        "INSERT INTO notes.version (id, note_id, kind, doc_seq, state, authors, created_at, created_by)
         VALUES ($1, $2, 'named', 1, '\\x00', '[]', now(), $3)",
    )
    .bind(Uuid::now_v7())
    .bind(note)
    .bind(user(1).as_uuid())
    .execute(pool)
    .await
    .unwrap_err();
    assert_eq!(
        code_and_constraint(&error),
        ("23514".to_owned(), Some("version_kind_check".to_owned()))
    );
}

#[tokio::test]
async fn agent_edit_idempotency_keys_are_unique_per_note_and_source() {
    let (fx, space) = fixture().await;
    let pool = fx.test.admin();
    let note = insert_note(pool, space, 1, "a0").await;
    let edit = |source: &'static str, key: Option<&'static str>| {
        sqlx::query(
            "INSERT INTO notes.agent_edit (id, note_id, actor, source_ref, idempotency_key, ops,
                before, after_hashes, doc_seq_before, doc_seq_after, summary, created_at)
             VALUES ($1, $2, '{}', $3, $4, '[]', '{}', '{}', 1, 2, '{}', now())",
        )
        .bind(Uuid::now_v7())
        .bind(note)
        .bind(source)
        .bind(key)
        .execute(pool)
    };
    edit("TH-1", Some("k1")).await.unwrap();
    edit("TH-2", Some("k1")).await.unwrap();
    edit("TH-1", Some("k2")).await.unwrap();
    // Without a key there is nothing to dedupe.
    edit("TH-1", None).await.unwrap();
    edit("TH-1", None).await.unwrap();
    let error = edit("TH-1", Some("k1")).await.unwrap_err();
    assert_eq!(
        code_and_constraint(&error),
        (
            "23505".to_owned(),
            Some("agent_edit_idempotency".to_owned())
        )
    );
}

#[tokio::test]
async fn the_apply_ledger_and_the_dedupe_table_are_keyed() {
    let fx = Fx::new().await;
    let pool = fx.test.admin();
    let proposal = Uuid::now_v7();
    let ledger = |operation: &'static str| {
        sqlx::query("INSERT INTO notes.apply_ledger (proposal_id, operation) VALUES ($1, $2)")
            .bind(proposal)
            .bind(operation)
            .execute(pool)
    };
    ledger("apply").await.unwrap();
    ledger("revert").await.unwrap();
    assert_eq!(
        code_and_constraint(&ledger("apply").await.unwrap_err()),
        ("23505".to_owned(), Some("apply_ledger_pkey".to_owned()))
    );
    let fenced: i64 = sqlx::query_scalar(
        "SELECT fenced_through FROM notes.apply_ledger WHERE proposal_id = $1 AND operation = 'apply'",
    )
    .bind(proposal)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(fenced, 0);

    let event = Uuid::now_v7();
    let dedupe = || {
        sqlx::query(
            "INSERT INTO notes.processed_event (consumer, event_id) VALUES ('notes.test', $1)",
        )
        .bind(event)
        .execute(pool)
    };
    dedupe().await.unwrap();
    assert_eq!(
        code_and_constraint(&dedupe().await.unwrap_err()),
        ("23505".to_owned(), Some("processed_event_pkey".to_owned()))
    );
}

#[tokio::test]
async fn deleting_a_page_removes_its_document_rows() {
    let (fx, space) = fixture().await;
    let pool = fx.test.admin();
    let note = insert_note(pool, space, 1, "a0").await;
    sqlx::query(
        "INSERT INTO notes.doc_update (note_id, update, actor_ids) VALUES ($1, '\\x00', '{}')",
    )
    .bind(note)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO notes.projection (note_id, doc_seq, markdown, doc_json, plain_text, outline,
            block_index, refs, sections, size_bytes, projected_at)
         VALUES ($1, 1, '', '{}', '', '[]', '{}', '{}', '[]', 0, now())",
    )
    .bind(note)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM notes.note WHERE id = $1")
        .bind(note)
        .execute(pool)
        .await
        .unwrap();
    for table in ["doc_update", "projection"] {
        let sql = format!("SELECT count(*) FROM notes.{table}");
        let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(count, 0, "{table}");
    }
}

#[tokio::test]
async fn every_numeric_column_is_bigint() {
    let test = TestDb::new().await.unwrap();
    let columns: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT table_name, column_name, data_type FROM information_schema.columns
         WHERE table_schema = 'notes' AND data_type IN ('smallint', 'integer')",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert!(columns.is_empty(), "{columns:?}");
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `notes` table, and the
/// storage options of the TOAST table where the plan names them.
#[tokio::test]
async fn notes_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: [(&str, &[&str], &[&str]); 8] = [
        (
            "notes.tool_request",
            &[
                "autovacuum_vacuum_scale_factor=0.01",
                "autovacuum_vacuum_threshold=100",
                "fillfactor=70",
            ],
            &[],
        ),
        (
            "notes.doc_request",
            &[
                "autovacuum_vacuum_scale_factor=0.01",
                "autovacuum_vacuum_threshold=100",
                "fillfactor=70",
            ],
            &[],
        ),
        (
            "notes.projection_history",
            &[
                "autovacuum_vacuum_scale_factor=0.01",
                "autovacuum_vacuum_threshold=100",
                "fillfactor=70",
            ],
            &[],
        ),
        (
            "notes.doc_snapshot",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
            &[],
        ),
        (
            "notes.doc_client",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
            &[],
        ),
        (
            "notes.projection",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
            &[],
        ),
        (
            "notes.doc_update",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.01",
            ],
            &["autovacuum_vacuum_scale_factor=0.02"],
        ),
        (
            "notes.processed_event",
            &[
                "autovacuum_analyze_scale_factor=0.1",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.02",
            ],
            &[],
        ),
    ];
    for (table, expected, toast) in cases {
        let mut options: Vec<String> =
            sqlx::query_scalar("SELECT unnest(reloptions) FROM pg_class WHERE oid = $1::regclass")
                .bind(table)
                .fetch_all(test.admin())
                .await
                .unwrap();
        options.sort();
        let mut expected: Vec<&str> = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(options, expected, "{table}");
        let mut toast_options: Vec<String> = sqlx::query_scalar(
            "SELECT unnest(t.reloptions) FROM pg_class c JOIN pg_class t ON t.oid = c.reltoastrelid \
             WHERE c.oid = $1::regclass",
        )
        .bind(table)
        .fetch_all(test.admin())
        .await
        .unwrap();
        toast_options.sort();
        assert_eq!(toast_options, toast, "{table} toast");
    }
}
