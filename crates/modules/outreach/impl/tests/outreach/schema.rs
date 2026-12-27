//! The tables of ADR-0110 as created by the first migration.

use uuid::Uuid;

use crate::support::Fx;

async fn insert_request(
    fx: &Fx,
    key: &str,
    status: &str,
    error_code: Option<&str>,
    body: Option<&str>,
    to: &[&str],
) -> Result<(), sqlx::Error> {
    let to: Vec<String> = to.iter().map(|s| (*s).to_owned()).collect();
    sqlx::query(
        "INSERT INTO outreach.send_request \
         (id, sender_user_id, idempotency_key, request_fingerprint, to_addrs, subject, body_md, \
          status, error_code, created_at, updated_at, project_id) \
         VALUES ($1, $2, $3, 'f', $4, 'Hello', $5, $6, $7, now(), now(), '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(Uuid::now_v7())
    .bind(crate::support::user(1).as_uuid())
    .bind(key)
    .bind(to)
    .bind(body)
    .bind(status)
    .bind(error_code)
    .execute(fx.test.admin())
    .await
    .map(|_| ())
}

#[tokio::test]
async fn the_tables_exist() {
    let fx = Fx::new().await;
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables WHERE table_schema = 'outreach' \
         AND table_name NOT LIKE '\\_%' ORDER BY table_name",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        tables,
        [
            "apply_ledger",
            "draft",
            "processed_event",
            "purge_fence",
            "send_request"
        ]
    );
}

#[tokio::test]
async fn the_idempotency_key_is_unique_and_the_fingerprint_is_required() {
    let fx = Fx::new().await;
    insert_request(
        &fx,
        "user:1:k1",
        "sending",
        None,
        Some("b"),
        &["a@x.example"],
    )
    .await
    .unwrap();
    assert!(
        insert_request(
            &fx,
            "user:1:k1",
            "sending",
            None,
            Some("b"),
            &["a@x.example"]
        )
        .await
        .is_err(),
        "the same key twice"
    );
    insert_request(
        &fx,
        "user:1:k2",
        "sending",
        None,
        Some("b"),
        &["a@x.example"],
    )
    .await
    .unwrap();
    let missing = sqlx::query(
        "INSERT INTO outreach.send_request (id, sender_user_id, idempotency_key, to_addrs, subject, status, created_at, updated_at, project_id) \
         VALUES ($1, $2, 'k3', '{a@x.example}', 's', 'sending', now(), now(), '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(Uuid::now_v7())
    .bind(crate::support::user(1).as_uuid())
    .execute(fx.test.admin())
    .await;
    assert!(missing.is_err(), "request_fingerprint is not null");
}

#[tokio::test]
async fn the_database_refuses_what_the_domain_forbids() {
    let fx = Fx::new().await;
    let one = &["a@x.example"];
    // A status outside the closed set.
    assert!(
        insert_request(&fx, "k1", "queued", None, None, one)
            .await
            .is_err()
    );
    // A failure without a code, and a code outside the closed set.
    assert!(
        insert_request(&fx, "k2", "failed", None, None, one)
            .await
            .is_err()
    );
    assert!(
        insert_request(&fx, "k3", "failed", Some("boom"), None, one)
            .await
            .is_err()
    );
    insert_request(&fx, "k4", "failed", Some("unknown_outcome"), None, one)
        .await
        .unwrap();
    // The body is gone once sent.
    assert!(
        insert_request(&fx, "k5", "sent", None, Some("text"), one)
            .await
            .is_err()
    );
    insert_request(&fx, "k6", "sent", None, None, one)
        .await
        .unwrap();
    // No recipient, and more than twenty.
    assert!(
        insert_request(&fx, "k7", "sending", None, Some("b"), &[])
            .await
            .is_err()
    );
    let many: Vec<String> = (0..21).map(|n| format!("p{n}@x.example")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    assert!(
        insert_request(&fx, "k8", "sending", None, Some("b"), &many)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_source_kind_and_ref_come_as_a_pair_from_the_closed_set() {
    let fx = Fx::new().await;
    let with = |kind: Option<&'static str>, r: Option<&'static str>| {
        let fx = &fx;
        async move {
            sqlx::query(
                "INSERT INTO outreach.send_request \
                 (id, sender_user_id, idempotency_key, request_fingerprint, to_addrs, subject, body_md, \
                  status, source_kind, source_ref, created_at, updated_at, project_id) \
                 VALUES ($1, $2, $3, 'f', '{a@x.example}', 's', 'b', 'sending', $4, $5, now(), now(), '01930000-0000-7000-8000-00000000de01')",
            )
            .bind(Uuid::now_v7())
            .bind(crate::support::user(1).as_uuid())
            .bind(Uuid::now_v7().to_string())
            .bind(kind)
            .bind(r)
            .execute(fx.test.admin())
            .await
        }
    };
    with(Some("crm_person"), Some("P-12")).await.unwrap();
    with(None, None).await.unwrap();
    assert!(with(Some("crm_person"), None).await.is_err());
    assert!(with(None, Some("P-12")).await.is_err());
    assert!(with(Some("deal"), Some("D-1")).await.is_err());
}

#[tokio::test]
async fn a_draft_has_a_unique_number_and_submit_key_and_a_closed_status() {
    let fx = Fx::new().await;
    let insert = |number: i64,
                  key: &'static str,
                  status: &'static str,
                  body: Option<&'static str>| {
        let fx = &fx;
        async move {
            sqlx::query(
                "INSERT INTO outreach.draft \
                 (id, number, on_behalf_of_user_id, status, to_addrs, subject, body_md, submit_key, \
                  request_fingerprint, created_at, updated_at, project_id) \
                 VALUES ($1, $2, $3, $4, '{a@x.example}', 's', $5, $6, 'f', now(), now(), '01930000-0000-7000-8000-00000000de01')",
            )
            .bind(Uuid::now_v7())
            .bind(number)
            .bind(crate::support::user(1).as_uuid())
            .bind(status)
            .bind(body)
            .bind(key)
            .execute(fx.test.admin())
            .await
        }
    };
    insert(1, "draft:1:a", "pending_submit", Some("b"))
        .await
        .unwrap();
    assert!(
        insert(1, "draft:1:b", "pending_submit", Some("b"))
            .await
            .is_err(),
        "number"
    );
    assert!(
        insert(2, "draft:1:a", "pending_submit", Some("b"))
            .await
            .is_err(),
        "submit key"
    );
    assert!(
        insert(3, "draft:1:c", "waiting", Some("b")).await.is_err(),
        "status"
    );
    assert!(
        insert(4, "draft:1:d", "rejected", Some("b")).await.is_err(),
        "body gone"
    );
    insert(5, "draft:1:e", "rejected", None).await.unwrap();
}

#[tokio::test]
async fn the_ledger_has_one_row_per_proposal_and_operation() {
    let fx = Fx::new().await;
    let id = Uuid::now_v7();
    let put = |op: &'static str| {
        let fx = &fx;
        async move {
            sqlx::query(
                "INSERT INTO outreach.apply_ledger (proposal_id, operation) VALUES ($1, $2)",
            )
            .bind(id)
            .bind(op)
            .execute(fx.test.admin())
            .await
        }
    };
    put("apply").await.unwrap();
    assert!(put("apply").await.is_err());
    put("revert").await.unwrap();
    let fenced: i64 = sqlx::query_scalar(
        "SELECT fenced_through FROM outreach.apply_ledger WHERE proposal_id = $1 AND operation = 'apply'",
    )
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(fenced, 0);
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `outreach` table.
#[tokio::test]
async fn outreach_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: &[(&str, &[&str])] = &[
        (
            "outreach.processed_event",
            &[
                "autovacuum_analyze_scale_factor=0.1",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.02",
            ],
        ),
        (
            "outreach.send_request",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
        (
            "outreach.draft",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
    ];
    for (table, expected) in cases {
        let mut options: Vec<String> =
            sqlx::query_scalar("SELECT unnest(reloptions) FROM pg_class WHERE oid = $1::regclass")
                .bind(table)
                .fetch_all(test.admin())
                .await
                .unwrap();
        options.sort();
        assert_eq!(options, *expected, "{table}");
    }
}
