//! The Boards schema: every check constraint refuses a bad row, the unique indexes and keys
//! (plan BD1b task 2). Rows are written as the superuser; values are bound and fictional.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::PgPool;
use uuid::Uuid;
use wrapt_boards_api::PREFIX;
use wrapt_core::Ctx;
use wrapt_core::time::SystemClock;
use wrapt_db::Tx;
use wrapt_testkit::TestDb;

const VIA: &str = r#"{"kind":"user","user_id":"00000000-0000-7000-8000-000000000001"}"#;
const USER: Uuid = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0001);

async fn fixture() -> (TestDb, Uuid) {
    let test = TestDb::new().await.unwrap();
    sqlx::query(
        "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at)
         VALUES ($1, 'maya@wrapt.example', '@maya', 'Fictional Maya', 'admin', 'active', now(), now())",
    )
    .bind(USER)
    .execute(test.admin())
    .await
    .unwrap();
    let board = insert_board(test.admin(), 1).await;
    (test, board)
}

async fn insert_board(pool: &PgPool, number: i64) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO boards.board (id, number, title, owner_id, created_at, created_by, created_via,
            updated_at, updated_by, updated_via, project_id)
         VALUES ($1, $2, 'Fictional board', $3, now(), $3, $4::jsonb, now(), $3, $4::jsonb, '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(id)
    .bind(number)
    .bind(USER)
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

async fn refused(pool: &PgPool, sql: &str, id: Uuid) -> (String, Option<String>) {
    let error = sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(id)
        .execute(pool)
        .await
        .unwrap_err();
    code_and_constraint(&error)
}

#[tokio::test]
async fn board_checks_refuse_bad_rows() {
    let (test, board) = fixture().await;
    for (assignment, constraint) in [
        ("title = ''", "board_title_check"),
        ("title = repeat('x', 256)", "board_title_check"),
        ("visibility = 'public'", "board_visibility_check"),
        ("org_role = 'owner'", "board_org_role_check"),
        ("agent_policy = 'never'", "board_agent_policy_check"),
        ("item_count = -1", "board_item_count_check"),
        (
            "description = repeat('x', 10001)",
            "board_description_check",
        ),
        // Only a trashed board has a deleter; only a template has a scope or category.
        ("deleted_by = created_by", "board_deleted_by_check"),
        ("template_category = 'retro'", "board_template_check"),
    ] {
        let sql = format!("UPDATE boards.board SET {assignment} WHERE id = $1");
        let (code, name) = refused(test.admin(), &sql, board).await;
        assert_eq!(code, "23514", "{assignment}");
        assert_eq!(name.as_deref(), Some(constraint), "{assignment}");
    }
}

#[tokio::test]
async fn board_numbers_are_unique_and_acl_is_a_uuid_array() {
    let (test, board) = fixture().await;
    let error = sqlx::query(
        "INSERT INTO boards.board (id, number, title, owner_id, created_at, created_by, created_via,
            updated_at, updated_by, updated_via, project_id)
         VALUES ($1, 1, 'Again', $2, now(), $2, '{}', now(), $2, '{}', '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(Uuid::now_v7())
    .bind(USER)
    .execute(test.admin())
    .await
    .unwrap_err();
    assert_eq!(
        code_and_constraint(&error),
        ("23505".to_owned(), Some("board_number_key".to_owned()))
    );
    sqlx::query("UPDATE boards.board SET visibility = 'restricted', acl_principals = ARRAY[$2]::uuid[], version = 2 WHERE id = $1")
        .bind(board)
        .bind(USER)
        .execute(test.admin())
        .await
        .unwrap();
    let (acl, version): (Vec<Uuid>, i64) =
        sqlx::query_as("SELECT acl_principals, version FROM boards.board WHERE id = $1")
            .bind(board)
            .fetch_one(test.admin())
            .await
            .unwrap();
    assert_eq!((acl, version), (vec![USER], 2));
}

#[tokio::test]
async fn members_are_unique_per_principal_and_roles_are_checked() {
    let (test, board) = fixture().await;
    let pool = test.admin();
    let add = |role: &'static str| {
        sqlx::query(
            "INSERT INTO boards.board_member (board_id, principal, role, created_at, created_by)
             VALUES ($1, $2, $3, now(), $2)",
        )
        .bind(board)
        .bind(USER)
        .bind(role)
        .execute(pool)
    };
    assert_eq!(
        code_and_constraint(&add("admin").await.unwrap_err()),
        (
            "23514".to_owned(),
            Some("board_member_role_check".to_owned())
        )
    );
    add("editor").await.unwrap();
    assert_eq!(
        code_and_constraint(&add("viewer").await.unwrap_err()),
        ("23505".to_owned(), Some("board_member_pkey".to_owned()))
    );
}

#[tokio::test]
async fn versions_item_index_and_requests_are_checked() {
    let (test, board) = fixture().await;
    let pool = test.admin();
    let version = |kind: &'static str, label: Option<&'static str>| {
        sqlx::query(
            "INSERT INTO boards.version (id, board_id, kind, label, doc_seq, state, item_count, created_at, created_by)
             VALUES ($1, $2, $3, $4, 0, '\\x00', 0, now(), $5)",
        )
        .bind(Uuid::now_v7())
        .bind(board)
        .bind(kind)
        .bind(label)
        .bind(USER)
        .execute(pool)
    };
    assert_eq!(
        code_and_constraint(&version("weekly", None).await.unwrap_err())
            .1
            .as_deref(),
        Some("version_kind_check")
    );
    assert_eq!(
        code_and_constraint(&version("manual", None).await.unwrap_err())
            .1
            .as_deref(),
        Some("version_manual_label_check")
    );
    version("manual", Some("Before the workshop"))
        .await
        .unwrap();
    version("auto", None).await.unwrap();

    let item = |id: &'static str| {
        sqlx::query(
            "INSERT INTO boards.item_index (board_id, item_id, type, updated_at) VALUES ($1, $2, 'sticky', now())",
        )
        .bind(board)
        .bind(id)
        .execute(pool)
    };
    assert_eq!(
        code_and_constraint(&item("short").await.unwrap_err())
            .1
            .as_deref(),
        Some("item_index_item_id_check")
    );
    item("k3f9Xa2LmQ7p").await.unwrap();
    assert_eq!(
        code_and_constraint(&item("k3f9Xa2LmQ7p").await.unwrap_err())
            .1
            .as_deref(),
        Some("item_index_pkey")
    );

    // Updates, snapshots, clients and requests belong to a board and go with it.
    sqlx::query("INSERT INTO boards.doc_update (doc_id, update, actor_ids) VALUES ($1, '\\x00', ARRAY[$2]::uuid[])")
        .bind(board)
        .bind(USER)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO boards.doc_request (id, doc_id, kind, body, caller, created_at, deadline) VALUES ($1, $2, 'apply_ops', '{}', '{}', now(), now())")
        .bind(Uuid::now_v7())
        .bind(board)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO boards.agent_edit (id, board_id, actor, ops, before, created_at) VALUES ($1, $2, '{}', '[]', '{}', now())")
        .bind(Uuid::now_v7())
        .bind(board)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM boards.board WHERE id = $1")
        .bind(board)
        .execute(pool)
        .await
        .unwrap();
    for table in [
        "doc_update",
        "version",
        "item_index",
        "doc_request",
        "agent_edit",
    ] {
        let sql = format!("SELECT count(*) FROM boards.{table}");
        let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(n, 0, "{table}");
    }
}

#[tokio::test]
async fn boards_allocate_keys_of_prefix_b_through_the_module_role() {
    let (test, _) = fixture().await;
    let allowed: bool = sqlx::query_scalar(
        "SELECT has_sequence_privilege('harness_boards', 'graph.key_seq_b', 'USAGE')",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert!(allowed);
    // The module role cannot draw another module's numbers.
    let other: bool = sqlx::query_scalar(
        "SELECT has_sequence_privilege('harness_boards', 'graph.key_seq_n', 'USAGE')",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert!(!other);

    // `allocate_key` hands out B-1, B-2 in order, inside the module's own transaction.
    let registry = wrapt_graph::GraphRegistry::builder()
        .module(wrapt_boards::module_graph())
        .build()
        .unwrap();
    let graph = wrapt_graph::Graph::new(registry);
    let cx = Ctx::system("boards.tests", std::sync::Arc::new(SystemClock));
    let mut tx = Tx::begin(test.db(), wrapt_boards::SCHEMA, &cx)
        .await
        .unwrap();
    let first = graph.allocate_key(&mut tx, PREFIX).await.unwrap();
    let second = graph.allocate_key(&mut tx, PREFIX).await.unwrap();
    assert_eq!(
        (first.to_string(), second.to_string()),
        ("B-1".to_owned(), "B-2".to_owned())
    );
}

/// The collaboration tables are exactly `wrapt_collab::ddl` for `boards.board`: same columns,
/// keys, checks, indexes and foreign keys (BD1a's `tests/pg_ddl.rs` pins the shape itself).
#[tokio::test]
async fn the_collaboration_tables_are_the_canonical_ddl() {
    let (test, board) = fixture().await;
    let canonical = wrapt_collab::ddl(&wrapt_db::Schema::new("collabcmp"), "boards.board");
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE SCHEMA collabcmp; {canonical}"
    )))
    .execute(test.admin())
    .await
    .unwrap();
    for table in [
        "doc_update",
        "doc_snapshot",
        "doc_client",
        "collab_leader",
        "doc_request",
    ] {
        let columns = |schema: &'static str| {
            let pool = test.admin().clone();
            async move {
                sqlx::query_as::<_, (String, String, String, Option<String>)>(
                    "SELECT column_name, data_type, is_nullable, is_identity::text
                     FROM information_schema.columns
                     WHERE table_schema = $1 AND table_name = $2 ORDER BY ordinal_position",
                )
                .bind(schema)
                .bind(table)
                .fetch_all(&pool)
                .await
                .unwrap()
            }
        };
        assert_eq!(
            columns("boards").await,
            columns("collabcmp").await,
            "{table} columns"
        );
        let constraints = |schema: &'static str| {
            let pool = test.admin().clone();
            async move {
                sqlx::query_as::<_, (String, String)>(
                    "SELECT c.conname, pg_get_constraintdef(c.oid)
                     FROM pg_constraint c JOIN pg_class t ON t.oid = c.conrelid
                     JOIN pg_namespace n ON n.oid = t.relnamespace
                     WHERE n.nspname = $1 AND t.relname = $2 ORDER BY c.conname",
                )
                .bind(schema)
                .bind(table)
                .fetch_all(&pool)
                .await
                .unwrap()
            }
        };
        assert_eq!(
            constraints("boards").await,
            constraints("collabcmp").await,
            "{table} keys and checks"
        );
        let indexes = |schema: &'static str| {
            let pool = test.admin().clone();
            async move {
                sqlx::query_as::<_, (String, String)>(
                    "SELECT indexname, replace(indexdef, $1 || '.', 'S.') FROM pg_indexes
                     WHERE schemaname = $1 AND tablename = $2 ORDER BY indexname",
                )
                .bind(schema)
                .bind(table)
                .fetch_all(&pool)
                .await
                .unwrap()
            }
        };
        assert_eq!(
            indexes("boards").await,
            indexes("collabcmp").await,
            "{table} indexes"
        );
        // The module role reads and writes them.
        for privilege in ["SELECT", "INSERT", "UPDATE", "DELETE"] {
            let allowed: bool =
                sqlx::query_scalar("SELECT has_table_privilege('harness_boards', $1, $2)")
                    .bind(format!("boards.{table}"))
                    .bind(privilege)
                    .fetch_one(test.admin())
                    .await
                    .unwrap();
            assert!(allowed, "{table} {privilege}");
        }
    }
    // The identity sequence of the update log is usable by the module role.
    let usable: bool = sqlx::query_scalar(
        "SELECT has_sequence_privilege('harness_boards', pg_get_serial_sequence('boards.doc_update', 'seq'), 'USAGE')",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert!(usable);
    // `doc_request.kind` is open text: the request kinds belong to the handlers.
    sqlx::query("INSERT INTO boards.doc_request (id, doc_id, kind, body, caller, created_at, deadline) VALUES ($1, $2, repeat('k', 200), '{}', '{}', now(), now())")
        .bind(Uuid::now_v7())
        .bind(board)
        .execute(test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn folders_are_checked_unique_ignoring_case_and_set_null_on_delete() {
    let (test, board) = fixture().await;
    let pool = test.admin();
    let insert = |id: Uuid, name: &'static str| {
        sqlx::query("INSERT INTO boards.folder (id, name, created_at, updated_at, project_id) VALUES ($1, $2, now(), now(), $3)")
            .bind(id)
            .bind(name)
            .bind(wrapt_projects_api::DEFAULT_PROJECT_ID)
            .execute(pool)
    };
    let folder = Uuid::now_v7();
    insert(folder, "Roadmaps").await.unwrap();
    assert_eq!(
        code_and_constraint(&insert(Uuid::now_v7(), "ROADMAPS").await.unwrap_err()),
        ("23505".to_owned(), Some("folder_project_name".to_owned()))
    );
    for bad in ["", &"x".repeat(81)] {
        let error = sqlx::query(
            "INSERT INTO boards.folder (id, name, created_at, updated_at, project_id) VALUES ($1, $2, now(), now(), $3)",
        )
        .bind(Uuid::now_v7())
        .bind(bad)
        .bind(wrapt_projects_api::DEFAULT_PROJECT_ID)
        .execute(pool)
        .await
        .unwrap_err();
        assert_eq!(
            code_and_constraint(&error),
            ("23514".to_owned(), Some("folder_name_check".to_owned()))
        );
    }
    // A board refers to a folder that exists, and loses it when the folder goes.
    let error = sqlx::query("UPDATE boards.board SET folder_id = $2 WHERE id = $1")
        .bind(board)
        .bind(Uuid::now_v7())
        .execute(pool)
        .await
        .unwrap_err();
    assert_eq!(code_and_constraint(&error).0, "23503");
    sqlx::query("UPDATE boards.board SET folder_id = $2 WHERE id = $1")
        .bind(board)
        .bind(folder)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM boards.folder WHERE id = $1")
        .bind(folder)
        .execute(pool)
        .await
        .unwrap();
    let filed: Option<Uuid> =
        sqlx::query_scalar("SELECT folder_id FROM boards.board WHERE id = $1")
            .bind(board)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(filed, None);
    // The module role reads and writes folders.
    for privilege in ["SELECT", "INSERT", "UPDATE", "DELETE"] {
        let allowed: bool =
            sqlx::query_scalar("SELECT has_table_privilege('harness_boards', 'boards.folder', $1)")
                .bind(privilege)
                .fetch_one(pool)
                .await
                .unwrap();
        assert!(allowed, "folder {privilege}");
    }
}

/// PF-28: the hot-row table keeps free page space and vacuums early (reloptions migration).
#[tokio::test]
async fn board_sets_hot_row_reloptions() {
    let test = TestDb::new().await.unwrap();
    let options: Vec<String> = sqlx::query_scalar(
        "SELECT unnest(reloptions) FROM pg_class WHERE oid = 'boards.board'::regclass ORDER BY 1",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert!(
        options.iter().any(|o| o.starts_with("fillfactor=")),
        "{options:?}"
    );
    assert!(
        options
            .iter()
            .any(|o| o.starts_with("autovacuum_vacuum_scale_factor=")),
        "{options:?}"
    );
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `boards` table, and the
/// storage options of the TOAST table where the plan names them.
#[tokio::test]
async fn boards_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: [(&str, &[&str], &[&str]); 7] = [
        (
            "boards.tool_request",
            &[
                "autovacuum_vacuum_scale_factor=0.01",
                "autovacuum_vacuum_threshold=100",
                "fillfactor=70",
            ],
            &[],
        ),
        (
            "boards.doc_request",
            &[
                "autovacuum_vacuum_scale_factor=0.01",
                "autovacuum_vacuum_threshold=100",
                "fillfactor=70",
            ],
            &[],
        ),
        (
            "boards.doc_snapshot",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
            &[],
        ),
        (
            "boards.doc_client",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
            &[],
        ),
        (
            "boards.item_index",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
            &[],
        ),
        (
            "boards.viewer_sample",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
            &[],
        ),
        (
            "boards.doc_update",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.01",
            ],
            &["autovacuum_vacuum_scale_factor=0.02"],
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
