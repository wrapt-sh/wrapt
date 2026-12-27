//! The one-time catalog re-fetch (CP0): `revenue.catalog_refetch` requests every stored price of
//! an active source that was not re-fetched yet, marks the source, and does nothing again.
//! Needs `WRAPT_TEST_CLICKHOUSE_*`.

use serde_json::{Value, json};
use wrapt_integrations_api::stripe::StripeObjectKind;
use wrapt_jobs::JobDraft;
use wrapt_revenue::CATALOG_REFETCH;
use wrapt_revenue::raw::Table;

use crate::fetch::{advance, connect, deliver, event_of, latest, retrievals, webhook};
use crate::support::World;

const PRICES: &str =
    include_str!("../../../../../services/integrations/stripe/fixtures/acacia/prices.json");

fn price(id: &str) -> Value {
    serde_json::from_str::<Vec<Value>>(PRICES)
        .unwrap()
        .into_iter()
        .find(|p| p["id"] == id)
        .unwrap()
}

async fn run_refetch(w: &World) {
    let cx = w.system_cx();
    let mut tx = wrapt_db::Tx::begin(&w.deps.db, wrapt_revenue::SCHEMA, &cx)
        .await
        .unwrap();
    w.deps
        .jobs
        .get()
        .unwrap()
        .enqueue(&mut tx, JobDraft::new(CATALOG_REFETCH, &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    w.run_jobs(false).await;
}

async fn marked(w: &World) -> bool {
    sqlx::query_scalar("SELECT catalog_expanded_at IS NOT NULL FROM revenue.source")
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

async fn unmark(w: &World) {
    sqlx::query("UPDATE revenue.source SET catalog_expanded_at = NULL")
        .execute(w.test.admin())
        .await
        .unwrap();
}

/// A source with two stored prices (one per-unit, one tiered).
async fn stored(name: &str) -> Option<World> {
    let w = World::with_clickhouse(name).await?;
    connect(&w).await;
    for (n, id) in ["price_DT7aFixture0005", "price_DT7aFixture0006"]
        .into_iter()
        .enumerate()
    {
        let p = price(id);
        w.stripe.insert(StripeObjectKind::Price, p.clone());
        deliver(
            &w,
            &event_of(&w, &format!("evt_DT7cRefetch0{n}"), "price.created", &p),
            webhook("p"),
        )
        .await;
    }
    advance(&w, 11);
    w.run_jobs(false).await;
    Some(w)
}

#[tokio::test]
async fn a_new_source_is_already_marked() {
    let Some(w) = World::with_clickhouse("refetch_new").await else {
        return;
    };
    connect(&w).await;
    assert!(marked(&w).await);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn the_refetch_requests_every_stored_price_once_and_marks_the_source() {
    let Some(w) = stored("refetch_once").await else {
        return;
    };
    // As for a source whose prices were stored before the catalog expansions.
    unmark(&w).await;
    let before = retrievals(&w);
    run_refetch(&w).await;
    assert!(marked(&w).await);
    // Two prices; the tiered one needs its discovery retrieve too.
    assert_eq!(retrievals(&w) - before, 3);
    run_refetch(&w).await;
    assert_eq!(retrievals(&w) - before, 3, "the second run does nothing");
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_stored_active_price_stripe_now_reports_inactive_becomes_inactive() {
    let Some(w) = stored("refetch_inactive").await else {
        return;
    };
    assert_eq!(
        latest(&w, Table::Prices, "price_DT7aFixture0005")
            .await
            .unwrap()["active"],
        true
    );
    let mut archived = price("price_DT7aFixture0005");
    archived["active"] = json!(false);
    w.stripe.insert(StripeObjectKind::Price, archived);
    unmark(&w).await;
    // The clock stands still by itself, and `latest` orders by the time of the fetch.
    advance(&w, 1);
    run_refetch(&w).await;
    assert_eq!(
        latest(&w, Table::Prices, "price_DT7aFixture0005")
            .await
            .unwrap()["active"],
        false
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_paused_source_is_skipped_until_it_is_active() {
    #[allow(non_upper_case_globals)]
    const Revenue: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
    use wrapt_revenue_api::{PauseSource, RevenueAdmin};
    let Some(w) = stored("refetch_paused").await else {
        return;
    };
    wrapt_revenue::service(w.deps.clone())
        .pause_source(
            &w.cx(crate::support::admin(&[Revenue])),
            "toucan",
            PauseSource { reason: None },
        )
        .await
        .unwrap();
    unmark(&w).await;
    let before = retrievals(&w);
    run_refetch(&w).await;
    assert!(!marked(&w).await);
    assert_eq!(retrievals(&w), before);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn the_refetch_also_requests_a_price_backfill_that_recovers_archived_prices() {
    let Some(w) = stored("refetch_archived").await else {
        return;
    };
    // An upgrade: the earlier backfill is complete (no run open), and Stripe holds an archived
    // price that was never stored (the old backfill listed active prices only).
    w.stripe.insert(
        StripeObjectKind::Customer,
        json!({"id": "cus_DT7cOld01", "object": "customer", "created": 1_788_000_000, "email": "ops@old.example", "name": "Old"}),
    );
    let mut archived = price("price_DT7aFixture0007");
    archived["created"] = json!(1_788_100_000);
    archived["active"] = json!(false);
    w.stripe.insert(StripeObjectKind::Price, archived);
    assert!(
        latest(&w, Table::Prices, "price_DT7aFixture0007")
            .await
            .is_none()
    );
    unmark(&w).await;
    run_refetch(&w).await;
    assert!(marked(&w).await);
    // The refetch job enqueued the backfill; it runs in its window.
    w.run_jobs(true).await;
    let stored = latest(&w, Table::Prices, "price_DT7aFixture0007")
        .await
        .expect("the archived price is stored");
    assert_eq!(stored["active"], false);
    w.test.close().await.unwrap();
}
