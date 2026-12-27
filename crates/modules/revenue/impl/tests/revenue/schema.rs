//! The revenue schema and its constraints on a real Postgres database (DT7c D5 to D16).

use uuid::Uuid;
use wrapt_testkit::TestDb;

const TABLES: &[&str] = &[
    "source",
    "ingestion_job",
    "stripe_event",
    "fetch_request",
    "archive_outbox",
    "pii_key",
    "build",
    "build_state",
    "seat_setting",
    "price_override",
    "mrr_override",
    "exclusion",
    "privacy_tombstone",
    "customer_link",
    "link_suggestion",
    "account_trait",
    "account_company",
    "movement_ledger",
    "customer_state",
    "segment",
    "methodology_change",
    "processed_event",
    "price_notified",
];

async fn source(test: &TestDb, key: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency, reporting_timezone, project_id)
         VALUES ($1, $2, 'Quince DT7c', $3, $4, '2026-01-28', 'usd', 'Europe/London', '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(id)
    .bind(key)
    .bind(Uuid::now_v7())
    .bind(format!("acct_DT7c{key}"))
    .execute(test.admin())
    .await
    .unwrap();
    id
}

async fn build(test: &TestDb, number: i64, status: &str, current: bool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO revenue.build (id, number, database, kind, status, trigger, is_current)
         VALUES ($1, $2, $3, 'incremental', $4, 'dirty', $5)",
    )
    .bind(Uuid::now_v7())
    .bind(number)
    .bind(format!("revenue_b{number}"))
    .bind(status)
    .bind(current)
    .execute(test.admin())
    .await
    .map(|_| ())
}

async fn link(
    test: &TestDb,
    source: Uuid,
    customer: &str,
    closed: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO revenue.customer_link (id, source_id, stripe_customer_id, account_ref, account_method, account_confidence, valid_from, valid_to)
         VALUES ($1, $2, $3, 'quince:acc-1', 'product_trait', 1.0, now() - interval '1 day', CASE WHEN $4 THEN now() ELSE NULL END)",
    )
    .bind(Uuid::now_v7())
    .bind(source)
    .bind(customer)
    .bind(closed)
    .execute(test.admin())
    .await
    .map(|_| ())
}

fn unique_violation(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .is_some_and(|c| c == "23505")
}

#[tokio::test]
async fn every_table_of_the_plan_exists_including_mrr_override() {
    let test = TestDb::new().await.unwrap();
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables WHERE table_schema = 'revenue' AND table_name <> '_sqlx_migrations'",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    for table in TABLES {
        assert!(
            names.iter().any(|n| n == table),
            "missing {table}: {names:?}"
        );
    }
    test.close().await.unwrap();
}

#[tokio::test]
async fn one_current_link_per_customer_but_history_is_kept() {
    let test = TestDb::new().await.unwrap();
    let s = source(&test, "quince").await;
    link(&test, s, "cus_DT7cAcme01", true).await.unwrap();
    link(&test, s, "cus_DT7cAcme01", false).await.unwrap();
    let err = link(&test, s, "cus_DT7cAcme01", false).await.unwrap_err();
    assert!(unique_violation(&err), "{err:?}");
    // Another customer, and the same customer id in another source, are separate.
    link(&test, s, "cus_DT7cAcme02", false).await.unwrap();
    let t = source(&test, "toucan").await;
    link(&test, t, "cus_DT7cAcme01", false).await.unwrap();
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_link_with_a_method_needs_its_reference_and_a_closed_interval_must_be_ordered() {
    let test = TestDb::new().await.unwrap();
    let s = source(&test, "quince").await;
    let no_ref = sqlx::query(
        "INSERT INTO revenue.customer_link (id, source_id, stripe_customer_id, account_method, valid_from) VALUES ($1, $2, 'cus_DT7cX', 'manual', now())",
    )
    .bind(Uuid::now_v7())
    .bind(s)
    .execute(test.admin())
    .await;
    assert!(no_ref.is_err());
    let backwards = sqlx::query(
        "INSERT INTO revenue.customer_link (id, source_id, stripe_customer_id, valid_from, valid_to) VALUES ($1, $2, 'cus_DT7cY', now(), now() - interval '1 hour')",
    )
    .bind(Uuid::now_v7())
    .bind(s)
    .execute(test.admin())
    .await;
    assert!(backwards.is_err());
    test.close().await.unwrap();
}

#[tokio::test]
async fn only_one_build_is_in_flight_at_a_time() {
    let test = TestDb::new().await.unwrap();
    build(&test, 1, "published", false).await.unwrap();
    build(&test, 2, "failed", false).await.unwrap();
    build(&test, 3, "running", false).await.unwrap();
    for (n, status) in [
        (4, "queued"),
        (5, "running"),
        (6, "testing"),
        (7, "publishing"),
    ] {
        let err = build(&test, n, status, false).await.unwrap_err();
        assert!(unique_violation(&err), "{status}: {err:?}");
    }
    // Once the build finishes, the next one may start.
    sqlx::query("UPDATE revenue.build SET status = 'published' WHERE number = 3")
        .execute(test.admin())
        .await
        .unwrap();
    build(&test, 8, "queued", false).await.unwrap();
    test.close().await.unwrap();
}

#[tokio::test]
async fn only_one_build_is_current() {
    let test = TestDb::new().await.unwrap();
    build(&test, 1, "published", true).await.unwrap();
    let err = build(&test, 2, "published", true).await.unwrap_err();
    assert!(unique_violation(&err), "{err:?}");
    build(&test, 3, "published", false).await.unwrap();
    test.close().await.unwrap();
}

#[tokio::test]
async fn build_state_is_a_single_row() {
    let test = TestDb::new().await.unwrap();
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM revenue.build_state")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 1);
    let second = sqlx::query("INSERT INTO revenue.build_state (id) VALUES (2)")
        .execute(test.admin())
        .await;
    assert!(second.is_err());
    test.close().await.unwrap();
}

#[tokio::test]
async fn price_overrides_and_exclusions_are_unique_while_live() {
    let test = TestDb::new().await.unwrap();
    let s = source(&test, "quince").await;
    let insert = |price: &'static str| {
        let admin = test.admin().clone();
        async move {
            sqlx::query(
                "INSERT INTO revenue.price_override (id, source_id, price_id, override_category) VALUES ($1, $2, $3, 'seat')",
            )
            .bind(Uuid::now_v7())
            .bind(s)
            .bind(price)
            .execute(&admin)
            .await
        }
    };
    insert("price_DT7cOne").await.unwrap();
    let err = insert("price_DT7cOne").await.unwrap_err();
    assert!(unique_violation(&err), "{err:?}");
    sqlx::query(
        "UPDATE revenue.price_override SET deleted_at = now() WHERE price_id = 'price_DT7cOne'",
    )
    .execute(test.admin())
    .await
    .unwrap();
    insert("price_DT7cOne").await.unwrap();
    test.close().await.unwrap();
}

#[tokio::test]
async fn enums_are_checked_text_and_money_is_bigint() {
    let test = TestDb::new().await.unwrap();
    let s = source(&test, "quince").await;
    let bad = sqlx::query("UPDATE revenue.source SET status = 'sleeping' WHERE id = $1")
        .bind(s)
        .execute(test.admin())
        .await;
    assert!(bad.is_err());
    let types: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_name::text, data_type::text FROM information_schema.columns
         WHERE table_schema = 'revenue' AND column_name IN ('mrr_delta_cents', 'mrr_before_cents', 'mrr_after_cents', 'mrr_cents')",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert!(!types.is_empty());
    assert!(types.iter().all(|(_, t)| t == "bigint"), "{types:?}");
    test.close().await.unwrap();
}

#[tokio::test]
async fn an_mrr_override_is_non_negative_and_its_interval_is_ordered() {
    let test = TestDb::new().await.unwrap();
    let s = source(&test, "quince").await;
    let insert = |mrr: i64, to: &'static str| {
        let admin = test.admin().clone();
        async move {
            sqlx::query(
                "INSERT INTO revenue.mrr_override (id, source_id, stripe_subscription_id, stripe_customer_id, mrr_cents, currency, effective_from, effective_to, reason)
                 VALUES ($1, $2, 'sub_DT7cOne', 'cus_DT7cAcme01', $3, 'usd', '2026-10-01T00:00:00Z', NULLIF($4, '')::timestamptz, 'negotiated')",
            )
            .bind(Uuid::now_v7())
            .bind(s)
            .bind(mrr)
            .bind(to)
            .execute(&admin)
            .await
        }
    };
    insert(1000, "").await.unwrap();
    assert!(insert(-1, "").await.is_err());
    assert!(insert(1000, "2026-09-01T00:00:00Z").await.is_err());
    assert!(insert(1000, "2026-09-01T00:00:00Z").await.is_err());
    insert(0, "2026-11-01T00:00:00Z").await.unwrap();
    test.close().await.unwrap();
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `revenue` table.
#[tokio::test]
async fn revenue_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: &[(&str, &[&str])] = &[
        (
            "revenue.build_state",
            &[
                "autovacuum_analyze_scale_factor=0.5",
                "autovacuum_vacuum_scale_factor=0",
                "autovacuum_vacuum_threshold=50",
                "fillfactor=50",
            ],
        ),
        (
            "revenue.archive_flush",
            &[
                "autovacuum_vacuum_scale_factor=0.01",
                "autovacuum_vacuum_threshold=100",
                "fillfactor=70",
            ],
        ),
        (
            "revenue.raw_batch",
            &[
                "autovacuum_vacuum_scale_factor=0.01",
                "autovacuum_vacuum_threshold=100",
                "fillfactor=70",
            ],
        ),
        (
            "revenue.dict_push_claim",
            &[
                "autovacuum_vacuum_scale_factor=0.01",
                "autovacuum_vacuum_threshold=100",
                "fillfactor=70",
            ],
        ),
        (
            "revenue.movement_ledger",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
        ),
        (
            "revenue.customer_state",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
        ),
        (
            "revenue.stripe_event",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
        ),
        (
            "revenue.processed_event",
            &[
                "autovacuum_analyze_scale_factor=0.1",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.02",
            ],
        ),
        (
            "revenue.archive_outbox",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
        (
            "revenue.fetch_request",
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
