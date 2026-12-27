//! The exact D4 table, constraints, indexes and derived jobs grants.
#![allow(clippy::unwrap_used)]

use sqlx::{PgPool, query, query_scalar};
use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_mail::SCHEMA;
use wrapt_testkit::{TestDb, manual_clock, system_ctx};

#[tokio::test]
async fn mail_message_has_the_d4_columns_and_indexes() {
    let db = TestDb::new().await.unwrap();
    let columns: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT column_name::text, data_type::text, is_nullable::text FROM information_schema.columns \
         WHERE table_schema = 'mail' AND table_name = 'message' ORDER BY ordinal_position",
    ).fetch_all(db.admin()).await.unwrap();
    let expected = [
        ("id", "uuid", "NO"),
        ("idempotency_key", "text", "NO"),
        ("fingerprint", "bytea", "NO"),
        ("delivery", "text", "NO"),
        ("template", "text", "NO"),
        ("recipient", "text", "NO"),
        ("recipient_name", "text", "YES"),
        ("subject", "text", "YES"),
        ("body_text", "text", "YES"),
        ("body_html", "text", "YES"),
        ("status", "text", "NO"),
        ("attempts", "integer", "NO"),
        ("lease_until", "timestamp with time zone", "YES"),
        ("last_error_code", "text", "YES"),
        ("last_smtp_status", "text", "YES"),
        ("provider_message_id", "text", "YES"),
        ("requested_by_kind", "text", "NO"),
        ("requested_by_user_id", "uuid", "NO"),
        ("correlation_id", "uuid", "NO"),
        ("created_at", "timestamp with time zone", "NO"),
        ("updated_at", "timestamp with time zone", "NO"),
        ("sent_at", "timestamp with time zone", "YES"),
        ("failed_at", "timestamp with time zone", "YES"),
        ("finished_at", "timestamp with time zone", "YES"),
    ];
    assert_eq!(
        columns,
        expected.map(|(a, b, c)| (a.to_owned(), b.to_owned(), c.to_owned()))
    );
    let indexes: Vec<(String, String)> = sqlx::query_as(
        "SELECT indexname::text, indexdef FROM pg_indexes WHERE schemaname = 'mail' AND tablename = 'message' ORDER BY indexname",
    ).fetch_all(db.admin()).await.unwrap();
    assert_eq!(
        indexes.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
        [
            "message_finished_at_idx",
            "message_idempotency_key_key",
            "message_pkey",
            "message_recipient_idx",
            "message_requested_by_idx",
            "message_unfinished_idx",
        ]
    );
    let definition = |name: &str| &indexes.iter().find(|(n, _)| n == name).unwrap().1;
    assert!(definition("message_recipient_idx").contains("lower(recipient)"));
    assert!(definition("message_requested_by_idx").contains("(requested_by_user_id)"));
    assert!(
        definition("message_finished_at_idx")
            .contains("(finished_at) WHERE (finished_at IS NOT NULL)")
    );
    assert!(
        definition("message_unfinished_idx").contains("(updated_at) WHERE (finished_at IS NULL)")
    );
    db.close().await.unwrap();
}

async fn insert(
    pool: &PgPool,
    (status, finished, sent, failed, lease): (&str, bool, bool, bool, bool),
    smtp_status: Option<&str>,
    provider: Option<&str>,
) -> Result<(), sqlx::Error> {
    query("INSERT INTO mail.message (id, idempotency_key, fingerprint, delivery, template, recipient, status, \
        requested_by_kind, requested_by_user_id, correlation_id, created_at, updated_at, finished_at, sent_at, failed_at, lease_until, last_smtp_status, provider_message_id) \
        VALUES ($1, $1::text, $2, 'direct', 'mail.test', 't-example@wrapt.example', $3, 'system', $1, $1, \
        '2026-10-24T00:00:00Z', '2026-10-24T00:00:00Z', \
        CASE WHEN $4 THEN '2026-10-24T00:00:00Z'::timestamptz END, \
        CASE WHEN $5 THEN '2026-10-24T00:00:00Z'::timestamptz END, \
        CASE WHEN $6 THEN '2026-10-24T00:00:00Z'::timestamptz END, \
        CASE WHEN $7 THEN '2026-10-24T00:00:01Z'::timestamptz END, $8, $9)")
        .bind(Uuid::now_v7()).bind(vec![0_u8;32]).bind(status).bind(finished).bind(sent).bind(failed)
        .bind(lease).bind(smtp_status).bind(provider).execute(pool).await.map(|_| ())
}

#[tokio::test]
async fn checks_reject_inconsistent_states_and_untrusted_reply_values() {
    let db = TestDb::new().await.unwrap();
    for (status, finished, sent, failed, lease, smtp, provider) in [
        ("sent", true, false, false, false, None, None),
        ("pending", true, false, false, false, None, None),
        ("sending", false, false, false, false, None, None),
        ("failed", true, false, false, false, None, None),
        ("pending", false, false, false, true, None, None),
        (
            "pending",
            false,
            false,
            false,
            false,
            Some("rejected by host"),
            None,
        ),
        ("pending", false, false, false, false, None, Some("a@b")),
    ] {
        let e = insert(
            db.admin(),
            (status, finished, sent, failed, lease),
            smtp,
            provider,
        )
        .await
        .unwrap_err();
        assert_eq!(
            e.as_database_error().unwrap().code().as_deref(),
            Some("23514"),
            "{e}"
        );
    }
    for (status, finished, sent, failed, lease) in [
        ("pending", false, false, false, false),
        ("sending", false, false, false, true),
        ("sent", true, true, false, false),
        ("failed", true, false, true, false),
    ] {
        insert(
            db.admin(),
            (status, finished, sent, failed, lease),
            Some("550 5.1.1"),
            Some("ABC123"),
        )
        .await
        .unwrap();
    }
    let attempts: Vec<i32> = query_scalar("SELECT attempts FROM mail.message")
        .fetch_all(db.admin())
        .await
        .unwrap();
    assert_eq!(attempts, vec![0; 4]);
    db.close().await.unwrap();
}

#[tokio::test]
async fn mail_role_can_enqueue_a_job_in_its_transaction() {
    let db = TestDb::new().await.unwrap();
    query("INSERT INTO jobs.queue (name, max_concurrency, updated_at) VALUES ('mail', 4, '2026-10-24T00:00:00Z')")
        .execute(db.admin()).await.unwrap();
    let cx = system_ctx(manual_clock());
    let mut tx = Tx::begin(db.db(), SCHEMA, &cx).await.unwrap();
    let role: String = query_scalar("SELECT current_user::text")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(role, "harness_mail");
    query("INSERT INTO jobs.job (id, queue, kind, args, state, run_at, actor, correlation_id, created_at, updated_at) \
        VALUES ($1, 'mail', 'mail.send', '{}', 'available', '2026-10-24T00:00:00Z', '{}', $1, '2026-10-24T00:00:00Z', '2026-10-24T00:00:00Z')")
        .bind(Uuid::now_v7()).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    db.close().await.unwrap();
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `mail` table.
#[tokio::test]
async fn mail_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: [(&str, &[&str]); 1] = [(
        "mail.message",
        &[
            "autovacuum_analyze_scale_factor=0.05",
            "autovacuum_vacuum_scale_factor=0.05",
        ],
    )];
    for (table, expected) in cases {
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
    }
}
