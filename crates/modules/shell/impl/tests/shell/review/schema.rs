//! D2 as migrated, including role access, idempotency and all closed sets.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::{AssertSqlSafe, PgPool};
use wrapt_testkit::TestDb;

const USER: &str = "00000000-0000-7000-8000-000000000001";
const ID: &str = "01920000-0000-7000-8000-000000000091";
const TABLES: &[&str] = &["proposal", "proposal_transition", "run_counter"];
const INDEXES: &[&str] = &[
    "proposal_pkey",
    "proposal_number_key",
    "proposal_idempotency_key",
    "proposal_pending_expiry_idx",
    "proposal_op_idx",
    "proposal_source_idx",
    "proposal_target_idx",
    "proposal_created_idx",
    "proposal_reviewers_idx",
    "proposal_transition_pkey",
    "run_counter_pkey",
];

fn proposal(overrides: &[(&str, &str)]) -> String {
    let mut columns = vec![
        ("id", format!("'{ID}'")),
        ("number", "1".into()),
        ("kind", "'crm.field'".into()),
        ("class", "'entity_patch'".into()),
        ("target_ref", "'C-1'".into()),
        ("target_id", "'01920000-0000-7000-8000-000000000092'".into()),
        ("target_module", "'crm'".into()),
        ("payload", "'{}'".into()),
        ("source_ref", "'user'".into()),
        ("proposer", "'{}'".into()),
        ("created_by", format!("'{USER}'")),
        ("submitted", "'{}'".into()),
        ("idempotency_key", "'request-1'".into()),
        ("state", "'pending'".into()),
        ("reviewers", "'{}'".into()),
        ("expires_at", "now() + interval '14 days'".into()),
        ("visibility", "'org'".into()),
        ("acl_principals", "'{}'".into()),
    ];
    for (name, value) in overrides {
        if let Some(c) = columns.iter_mut().find(|(n, _)| n == name) {
            c.1 = (*value).into();
        } else {
            columns.push((name, (*value).into()));
        }
    }
    format!(
        "INSERT INTO shell.proposal ({}) VALUES ({})",
        columns.iter().map(|c| c.0).collect::<Vec<_>>().join(", "),
        columns
            .iter()
            .map(|c| c.1.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    )
}

async fn refused(pool: &PgPool, sql: String, constraint: &str) {
    match sqlx::query(AssertSqlSafe(sql.clone()))
        .execute(pool)
        .await
        .unwrap_err()
    {
        sqlx::Error::Database(e) => assert_eq!(e.constraint(), Some(constraint), "{sql}: {e}"),
        other => panic!("{sql}: {other}"),
    }
}

#[tokio::test]
async fn review_tables_indexes_and_checks_exist() {
    let test = TestDb::new().await.unwrap();
    for table in TABLES {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM information_schema.tables WHERE table_schema = 'shell' AND table_name = $1)").bind(table).fetch_one(test.admin()).await.unwrap();
        assert!(exists, "{table}");
    }
    for index in INDEXES {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_indexes WHERE schemaname = 'shell' AND indexname = $1)").bind(index).fetch_one(test.admin()).await.unwrap();
        assert!(exists, "{index}");
    }
    let checks: Vec<String> = sqlx::query_scalar("SELECT conname::text FROM pg_constraint WHERE connamespace = 'shell'::regnamespace AND contype = 'c' AND conrelid IN ('shell.proposal'::regclass, 'shell.proposal_transition'::regclass, 'shell.run_counter'::regclass)").fetch_all(test.admin()).await.unwrap();
    for name in [
        "proposal_state_check",
        "proposal_class_check",
        "proposal_target_check",
        "proposal_decided_by_check",
        "proposal_op_check",
        "proposal_op_state_check",
        "proposal_attempt_check",
        "proposal_op_attempts_check",
        "proposal_version_check",
        "proposal_visibility_check",
        "proposal_confidence_check",
        "proposal_transition_from_state_check",
        "proposal_transition_to_state_check",
        "proposal_transition_seq_check",
        "run_counter_count_check",
    ] {
        assert!(checks.iter().any(|c| c == name), "{name}: {checks:?}");
    }
    let columns: Vec<String> = sqlx::query_scalar("SELECT column_name::text FROM information_schema.columns WHERE table_schema = 'shell' AND table_name = 'proposal'").fetch_all(test.admin()).await.unwrap();
    let expected = [
        "id",
        "number",
        "kind",
        "class",
        "target_ref",
        "target_id",
        "target_module",
        "base_version",
        "payload",
        "rationale_md",
        "sources",
        "confidence",
        "source_ref",
        "source_id",
        "proposer",
        "created_by",
        "submitted",
        "idempotency_key",
        "state",
        "decided_by",
        "decision",
        "guards",
        "policy_outcome",
        "test",
        "reviewers",
        "applied",
        "error",
        "stale_at",
        "expires_at",
        "visibility",
        "acl_principals",
        "data_class",
        "version",
        "created_at",
        "updated_at",
        "fields",
        "field_classes",
        "edits",
        "validated",
        "op",
        "op_actor",
        "attempt",
        "op_attempts",
        "last_attempt_at",
        "project_id",
    ];
    assert_eq!(columns.len(), expected.len());
    for name in expected {
        assert!(columns.iter().any(|c| c == name), "{name}");
    }
}

#[tokio::test]
async fn review_proposal_checks_refuse_bad_values_and_accept_boundaries() {
    let test = TestDb::new().await.unwrap();
    for (column, value, constraint) in [
        ("state", "'stale'", "proposal_state_check"),
        ("class", "'code'", "proposal_class_check"),
        ("decided_by", "'agent'", "proposal_decided_by_check"),
        ("op", "'delete'", "proposal_op_check"),
        ("op", "'revert'", "proposal_op_state_check"),
        ("op", "'retry'", "proposal_op_state_check"),
        ("op", "'apply'", "proposal_op_state_check"),
        ("attempt", "-1", "proposal_attempt_check"),
        ("op_attempts", "-1", "proposal_op_attempts_check"),
        ("version", "0", "proposal_version_check"),
        ("visibility", "'public'", "proposal_visibility_check"),
        ("confidence", "-0.1", "proposal_confidence_check"),
        ("confidence", "1.1", "proposal_confidence_check"),
        ("confidence", "'NaN'::real", "proposal_confidence_check"),
        ("target_id", "NULL", "proposal_target_check"),
    ] {
        refused(test.admin(), proposal(&[(column, value)]), constraint).await;
    }
    refused(
        test.admin(),
        proposal(&[("class", "'entity_create'")]),
        "proposal_target_check",
    )
    .await;
    refused(
        test.admin(),
        proposal(&[("state", "'approved'"), ("op", "'retry'")]),
        "proposal_op_state_check",
    )
    .await;
    // SQL CHECK must not admit NULL decided_by through three-valued logic.
    refused(
        test.admin(),
        proposal(&[("op", "'apply'"), ("decided_by", "NULL")]),
        "proposal_op_state_check",
    )
    .await;
    for overrides in [
        vec![],
        vec![("op", "'apply'"), ("decided_by", "'policy'")],
        vec![("op", "'apply'"), ("state", "'approved'")],
        vec![("op", "'retry'"), ("state", "'failed'")],
        vec![("op", "'revert'"), ("state", "'applied'")],
        vec![("op", "'revert'"), ("state", "'auto_applied'")],
        vec![
            ("class", "'entity_create'"),
            ("target_ref", "NULL"),
            ("target_id", "NULL"),
        ],
        vec![("class", "'entity_create'"), ("state", "'applied'")],
        vec![("class", "'entity_create'"), ("state", "'reverted'")],
        vec![("confidence", "0")],
        vec![("confidence", "1")],
    ] {
        let mut tx = test.admin().begin().await.unwrap();
        sqlx::query(AssertSqlSafe(proposal(&overrides)))
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.rollback().await.unwrap();
    }
}

#[tokio::test]
async fn review_idempotency_is_per_accountable_user() {
    let test = TestDb::new().await.unwrap();
    sqlx::query(AssertSqlSafe(proposal(&[])))
        .execute(test.admin())
        .await
        .unwrap();
    let other_id = "'01920000-0000-7000-8000-000000000099'";
    refused(
        test.admin(),
        proposal(&[("id", other_id), ("number", "2")]),
        "proposal_idempotency_key",
    )
    .await;
    let other_user: uuid::Uuid = sqlx::query_scalar("INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at) VALUES ($1, 'builder@acme.example', '@builder', 'Builder', 'member', 'active', now(), now()) RETURNING id").bind(uuid::Uuid::now_v7()).fetch_one(test.admin()).await.unwrap();
    sqlx::query(AssertSqlSafe(proposal(&[
        ("id", other_id),
        ("number", "2"),
        ("created_by", &format!("'{other_user}'")),
    ])))
    .execute(test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn review_transition_and_counter_checks_and_cascade() {
    let test = TestDb::new().await.unwrap();
    sqlx::query(AssertSqlSafe(proposal(&[])))
        .execute(test.admin())
        .await
        .unwrap();
    for (from, to, seq, constraint) in [
        (
            "bogus",
            "approved",
            1,
            "proposal_transition_from_state_check",
        ),
        ("pending", "bogus", 1, "proposal_transition_to_state_check"),
        ("pending", "approved", -1, "proposal_transition_seq_check"),
    ] {
        refused(test.admin(), format!("INSERT INTO shell.proposal_transition VALUES ('{ID}', {seq}, '{from}', '{to}', '{{}}', now(), NULL)"), constraint).await;
    }
    sqlx::query("INSERT INTO shell.proposal_transition VALUES ($1::uuid, 1, 'pending', 'approved', '{}', now(), NULL)").bind(ID).execute(test.admin()).await.unwrap();
    sqlx::query("DELETE FROM shell.proposal WHERE id = $1::uuid")
        .bind(ID)
        .execute(test.admin())
        .await
        .unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.proposal_transition")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(count, 0);
    refused(
        test.admin(),
        "INSERT INTO shell.run_counter VALUES ('L-1/run-1', 'crm.field', -1)".into(),
        "run_counter_count_check",
    )
    .await;
}

#[tokio::test]
async fn review_shell_role_can_insert_select_and_draw_pc_keys() {
    let test = TestDb::new().await.unwrap();
    let mut tx = test.admin().begin().await.unwrap();
    sqlx::query("SET LOCAL ROLE harness_shell")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(AssertSqlSafe(proposal(&[])))
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO shell.proposal_transition VALUES ($1::uuid, 1, 'pending', 'approved', '{}', now(), NULL)").bind(ID).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO shell.run_counter VALUES ('L-1/run-1', 'crm.field', 0)")
        .execute(&mut *tx)
        .await
        .unwrap();
    for table in TABLES {
        let count: i64 =
            sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM shell.{table}")))
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_eq!(count, 1);
    }
    let first: i64 = sqlx::query_scalar("SELECT nextval('graph.key_seq_pc')")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let second: i64 = sqlx::query_scalar("SELECT nextval('graph.key_seq_pc')")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(second, first + 1);
    tx.rollback().await.unwrap();
}
