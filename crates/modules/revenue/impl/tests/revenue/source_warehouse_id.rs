//! `revenue.source.warehouse_id` (PJ8h T1, ADR-0112 "PJ8h notes", ADR-0003): the immutable
//! warehouse identity of a source. Every existing source has `warehouse_id = key`; the previous
//! binary's insert (N-1), which knows nothing of the column, still works and gets it from the
//! default trigger; a second source with the same key in another project gets `key_<uuid hex>`,
//! allocated under a per-key advisory lock so concurrent creates never collide.

use uuid::Uuid;
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_testkit::TestDb;

/// The exact INSERT of the previous binary (sources.rs before PJ8h): no `warehouse_id`. Frozen:
/// do not edit it to fit a later schema (ADR-0003).
const N1_SOURCE: &str = "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency,
        reporting_timezone, seat_metadata_key, workspace_metadata_key, created_by, catalog_expanded_at, project_id)
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, now(), $12)";

/// The deployed N-1 seed statement (seed.rs of release 1): `ON CONFLICT (project_id,
/// key)`. Frozen. The N-2 seed (before PJ8h) used `ON CONFLICT (key)`; it needs the global unique
/// that PJ8h-2 dropped (42P10 without it), so it is no longer supported and not run.
const N1_SEED: &str = "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency,
                                     reporting_timezone, status, pause_reason, project_id)
         VALUES ($1, $2, $3, $4, $5, $6, 'usd', 'Europe/London', 'paused', 'synthetic', $7)
         ON CONFLICT (project_id, key) DO NOTHING RETURNING id";

async fn n1_source(
    test: &TestDb,
    key: &str,
    account: &str,
    project: Uuid,
) -> sqlx::Result<(Uuid, String)> {
    let id = Uuid::now_v7();
    sqlx::query(N1_SOURCE)
        .bind(id)
        .bind(key)
        .bind("N-1 source")
        .bind(Uuid::now_v7())
        .bind(account)
        .bind("2026-01-28")
        .bind("usd")
        .bind("UTC")
        .bind("product_name")
        .bind(None::<String>)
        .bind(None::<Uuid>)
        .bind(project)
        .execute(test.admin())
        .await?;
    let warehouse_id = warehouse_id(test, id).await;
    Ok((id, warehouse_id))
}

async fn warehouse_id(test: &TestDb, id: Uuid) -> String {
    sqlx::query_scalar("SELECT warehouse_id FROM revenue.source WHERE id = $1")
        .bind(id)
        .fetch_one(test.admin())
        .await
        .unwrap()
}

async fn project(test: &TestDb, slug: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
        .bind(id)
        .bind(slug)
        .execute(test.admin())
        .await
        .unwrap();
    id
}

fn hex(id: Uuid) -> String {
    id.simple().to_string()
}

#[tokio::test]
async fn the_column_is_not_null_text_and_uniquely_indexed() {
    let test = TestDb::new().await.unwrap();
    let column: (String, String) = sqlx::query_as(
        "SELECT data_type, is_nullable FROM information_schema.columns
         WHERE table_schema = 'revenue' AND table_name = 'source' AND column_name = 'warehouse_id'",
    )
    .fetch_one(test.admin())
    .await
    .expect("warehouse_id column");
    assert_eq!(column, ("text".into(), "NO".into()));
    let unique: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid
         WHERE i.indrelid = 'revenue.source'::regclass AND c.relname = 'source_warehouse_id_key'
           AND i.indisunique AND i.indisvalid",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(unique, 1, "one valid unique index on warehouse_id");
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_frozen_n1_insert_gets_the_key_as_its_warehouse_id() {
    let test = TestDb::new().await.unwrap();
    // The owner-shaped sources: `toucan` and `demo`.
    let (_, toucan) = n1_source(&test, "toucan", "acct_T", DEFAULT_PROJECT_ID)
        .await
        .unwrap();
    let (_, demo) = n1_source(&test, "demo", "acct_D", DEFAULT_PROJECT_ID)
        .await
        .unwrap();
    assert_eq!((toucan.as_str(), demo.as_str()), ("toucan", "demo"));
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_frozen_n1_seed_conflict_on_project_and_key_still_resolves() {
    let test = TestDb::new().await.unwrap();
    let seed = |id: Uuid| {
        sqlx::query_scalar::<_, Uuid>(N1_SEED)
            .bind(id)
            .bind("demo")
            .bind("Demo")
            .bind(Uuid::from_u128(7))
            .bind("acct_DEMO")
            .bind("2024-11-20.acacia")
            .bind(DEFAULT_PROJECT_ID)
    };
    let first = seed(Uuid::now_v7())
        .fetch_optional(test.admin())
        .await
        .unwrap();
    assert!(first.is_some(), "the first seed inserts");
    let again = seed(Uuid::now_v7())
        .fetch_optional(test.admin())
        .await
        .unwrap();
    assert!(
        again.is_none(),
        "the second seed hits ON CONFLICT (project_id, key) and does nothing"
    );
    assert_eq!(warehouse_id(&test, first.unwrap()).await, "demo");
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_second_source_with_the_same_key_gets_a_suffixed_warehouse_id() {
    let test = TestDb::new().await.unwrap();
    let (a, b, c) = (
        project(&test, "alpha").await,
        project(&test, "beta").await,
        project(&test, "gamma").await,
    );
    // Three same-key sources inside one second: no reliance on time.
    let (first, w1) = n1_source(&test, "same", "acct_1", a).await.unwrap();
    let (second, w2) = n1_source(&test, "same", "acct_2", b).await.unwrap();
    let (third, w3) = n1_source(&test, "same", "acct_3", c).await.unwrap();
    assert_eq!(w1, "same", "the first source keeps the bare key");
    assert_eq!(w2, format!("same_{}", hex(second)));
    assert_eq!(w3, format!("same_{}", hex(third)));
    assert_ne!(w2, w3);
    assert_ne!(first, second);
    // The suffixed value keeps the key charset (letters, digits and underscore).
    for w in [&w2, &w3] {
        assert!(
            w.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        );
    }
    test.close().await.unwrap();
}

#[tokio::test]
async fn an_explicit_warehouse_id_is_kept() {
    let test = TestDb::new().await.unwrap();
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency,
            reporting_timezone, project_id, warehouse_id)
         VALUES ($1, 'named', 'n', $2, 'acct_N', '2026-01-28', 'usd', 'UTC', $3, 'chosen')",
    )
    .bind(id)
    .bind(Uuid::now_v7())
    .bind(DEFAULT_PROJECT_ID)
    .execute(test.admin())
    .await
    .unwrap();
    assert_eq!(warehouse_id(&test, id).await, "chosen");
    test.close().await.unwrap();
}

#[tokio::test]
async fn concurrent_creates_of_one_key_allocate_the_bare_key_once() {
    let test = TestDb::new().await.unwrap();
    let mut projects = Vec::new();
    for n in 0..6 {
        projects.push(project(&test, &format!("p{n}")).await);
    }
    let mut tasks = Vec::new();
    for (n, project) in projects.into_iter().enumerate() {
        let pool = test.admin().clone();
        tasks.push(tokio::spawn(async move {
            let id = Uuid::now_v7();
            let mut tx = pool.begin().await.unwrap();
            sqlx::query(N1_SOURCE)
                .bind(id)
                .bind("race")
                .bind("race")
                .bind(Uuid::now_v7())
                .bind(format!("acct_race{n}"))
                .bind("2026-01-28")
                .bind("usd")
                .bind("UTC")
                .bind("product_name")
                .bind(None::<String>)
                .bind(None::<Uuid>)
                .bind(project)
                .execute(&mut *tx)
                .await
                .unwrap();
            // Hold the transaction open a moment so the creates overlap.
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            tx.commit().await.unwrap();
            id
        }));
    }
    let mut ids = Vec::new();
    for task in tasks {
        ids.push(task.await.unwrap());
    }
    let mut values = Vec::new();
    for id in ids {
        values.push(warehouse_id(&test, id).await);
    }
    assert_eq!(values.iter().filter(|w| *w == "race").count(), 1);
    let mut distinct = values.clone();
    distinct.sort();
    distinct.dedup();
    assert_eq!(
        distinct.len(),
        values.len(),
        "no two sources share a warehouse id"
    );
    test.close().await.unwrap();
}
