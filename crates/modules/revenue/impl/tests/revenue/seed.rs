//! The development seed (plan DT7c K1): the fictional source `demo`, DT7b's synthetic Stripe
//! data in `revenue_raw`, and a published build. Without a dbt runner the build is the committed
//! fixture of the marts, published through the real `Publisher`; with one, the normal tick
//! queues the build. Running it again changes nothing. Needs `WRAPT_TEST_CLICKHOUSE_*`.

use wrapt_revenue::{NoAfterPublish, seed_demo};

use crate::support::World;

/// Lines of `stripe_customers.ndjson` (one per customer in the seed; none repeated).
const CUSTOMERS: u64 = 10;

async fn raw_count(w: &World, table: &str) -> u64 {
    let ch = w.ch.as_ref().unwrap();
    ch.count(&format!(
        "SELECT count() FROM {}.{table} WHERE source_id = 'demo'",
        ch.raw()
    ))
    .await
}

async fn pg_count(w: &World, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_seed_creates_the_source_loads_the_raw_rows_and_publishes_the_fixture_marts_once() {
    let Some(w) = World::with_clickhouse("seed_fixture").await else {
        return;
    };
    let first = seed_demo(&w.deps, &NoAfterPublish).await.unwrap();
    assert!(first.source_created && first.raw_rows > 0 && first.published_build == Some(1));

    assert_eq!(
        pg_count(&w, "SELECT count(*) FROM revenue.source WHERE key = 'demo'").await,
        1
    );
    let label: String = sqlx::query_scalar("SELECT label FROM revenue.source WHERE key = 'demo'")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(label, "Demo (synthetic)");
    assert_eq!(raw_count(&w, "stripe_customers").await, CUSTOMERS);
    let invoices = raw_count(&w, "stripe_invoices").await;
    assert!(invoices > 0);

    // The published build is current, with the marts behind the views.
    let (number, current, status): (i64, bool, String) =
        sqlx::query_as("SELECT number, is_current, status FROM revenue.build")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!((number, current, status.as_str()), (1, true, "published"));
    let ch = w.ch.as_ref().unwrap();
    let api = ch.dbs.get("revenue_api").unwrap();
    let facts = ch
        .count(&format!("SELECT count() FROM {api}.account_revenue_facts"))
        .await;
    assert!(facts > 0, "the views serve the fixture marts");
    assert_eq!(w.events_of("revenue.build.published").await.len(), 1);

    // Again: one source, the same raw rows, one build, no second event.
    let second = seed_demo(&w.deps, &NoAfterPublish).await.unwrap();
    assert!(!second.source_created && second.raw_rows == 0 && second.published_build.is_none());
    assert_eq!(pg_count(&w, "SELECT count(*) FROM revenue.source").await, 1);
    assert_eq!(pg_count(&w, "SELECT count(*) FROM revenue.build").await, 1);
    assert_eq!(raw_count(&w, "stripe_customers").await, CUSTOMERS);
    assert_eq!(raw_count(&w, "stripe_invoices").await, invoices);
    assert_eq!(w.events_of("revenue.build.published").await.len(), 1);

    // The seeded source is paused: nothing calls Stripe for it.
    let status: String = sqlx::query_scalar("SELECT status FROM revenue.source WHERE key = 'demo'")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "paused");
}

#[tokio::test]
async fn with_a_runner_the_seed_loads_raw_data_and_the_tick_queues_the_build() {
    let Some(w) = World::with_clickhouse_and_runner("seed_runner").await else {
        return;
    };
    let first = seed_demo(&w.deps, &NoAfterPublish).await.unwrap();
    assert!(first.raw_rows > 0);
    assert_eq!(
        first.published_build, None,
        "no fixture marts with a runner"
    );
    assert_eq!(first.queued_build, Some(1));
    let (number, status): (i64, String) =
        sqlx::query_as("SELECT number, status FROM revenue.build")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!((number, status.as_str()), (1, "queued"));

    // Again: the raw data is not written twice, so nothing is dirty and no second build starts.
    let second = seed_demo(&w.deps, &NoAfterPublish).await.unwrap();
    assert_eq!(second.raw_rows, 0);
    assert_eq!(second.queued_build, None);
    assert_eq!(pg_count(&w, "SELECT count(*) FROM revenue.build").await, 1);
    assert_eq!(raw_count(&w, "stripe_customers").await, CUSTOMERS);
}
