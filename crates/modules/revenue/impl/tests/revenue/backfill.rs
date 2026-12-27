//! The backfill (plan DT7c D6, task D3) against the in-memory Stripe, a real Postgres and the lane
//! ClickHouse: every object kind lands with `_fetch_reason = backfill`, a run resumes at the page,
//! windows run at most four at a time, embedded lists continue through their endpoints, and the
//! run ends with `revenue.backfill.completed` and a dirty environment. Needs
//! `WRAPT_TEST_CLICKHOUSE_*` (the tests skip without it, and fail under `CI`).

use std::time::Duration;

use serde_json::{Value, json};
use uuid::Uuid;
#[allow(non_upper_case_globals)]
const Revenue: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
use wrapt_integrations_api::stripe::{StripeApiError, StripeObjectKind};
use wrapt_revenue_api::{BackfillSource, CreateSource, RevenueAdmin};

use crate::support::{World, admin};

const ACCOUNT: &str = "acct_DT7cToucan01";

fn connection() -> Uuid {
    Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_00c0_0002)
}

fn ts(text: &str) -> i64 {
    format!("{text}T12:00:00Z")
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_second()
}

/// Connects the Toucan source (forced, so the run starts now).
async fn connect(w: &World) {
    w.integrations.add_stripe(
        connection(),
        ACCOUNT,
        &json!({"account_id": ACCOUNT, "source_key": "toucan"}),
    );
    wrapt_revenue::service(w.deps.clone())
        .create_source(
            &w.cx(admin(&[Revenue])),
            CreateSource {
                connection_id: connection(),
                key: None,
                label: None,
                project: None,
            },
        )
        .await
        .unwrap();
}

fn line(invoice: &str, n: usize, created: i64) -> Value {
    json!({
        "id": format!("il_DT7c{invoice}{n}"), "object": "line_item", "amount": 1000,
        "currency": "usd", "quantity": 1, "subscription": "sub_DT7cAcme01",
        "subscription_item": "si_DT7cAcme01", "price": {"id": "price_DT7cTeam01"},
        "period": {"start": created, "end": created + 2_592_000}
    })
}

/// A small account across three months: every kind, an invoice with five lines and a
/// subscription with three items (both continued through their endpoints at a page of two).
fn account(w: &World) {
    let s = &w.stripe;
    s.set_embedded_page(2);
    for (id, created, email) in [
        ("cus_DT7cAcme01", ts("2026-08-14"), "ops@acme.example"),
        ("cus_DT7cBolt02", ts("2026-09-09"), "ops@bolt.example"),
        ("cus_DT7cCinder3", ts("2026-10-05"), "ops@cinder.example"),
    ] {
        s.insert(
            StripeObjectKind::Customer,
            json!({"id": id, "object": "customer", "created": created, "email": email, "name": id}),
        );
    }
    s.insert(
        StripeObjectKind::Product,
        json!({"id": "prod_DT7cTeam", "object": "product", "created": ts("2026-08-01"), "name": "Team"}),
    );
    for (id, amount) in [("price_DT7cTeam01", 1000), ("price_DT7cTeam02", 12000)] {
        s.insert(
            StripeObjectKind::Price,
            json!({"id": id, "object": "price", "created": ts("2026-08-02"), "product": "prod_DT7cTeam",
                   "unit_amount": amount, "currency": "usd", "recurring": {"interval": "month", "interval_count": 1}}),
        );
    }
    s.insert(
        StripeObjectKind::Subscription,
        json!({"id": "sub_DT7cAcme01", "object": "subscription", "created": ts("2026-08-14"),
               "customer": "cus_DT7cAcme01", "status": "active",
               "current_period_start": ts("2026-10-14"), "current_period_end": ts("2026-11-14"),
               "items": {"object": "list", "has_more": false, "data": (1..=3).map(|n| json!({
                   "id": format!("si_DT7cAcme0{n}"), "object": "subscription_item",
                   "subscription": "sub_DT7cAcme01", "quantity": n, "price": {"id": "price_DT7cTeam01"}
               })).collect::<Vec<_>>()}}),
    );
    s.insert(
        StripeObjectKind::Invoice,
        json!({"id": "in_DT7cAcme01", "object": "invoice", "created": ts("2026-09-14"),
               "customer": "cus_DT7cAcme01", "subscription": "sub_DT7cAcme01", "status": "paid",
               "total": 5000, "amount_paid": 5000, "amount_due": 5000, "currency": "usd",
               "status_transitions": {"paid_at": ts("2026-09-14")},
               "lines": {"object": "list", "has_more": false,
                         "data": (1..=5).map(|n| line("in01", n, ts("2026-09-14"))).collect::<Vec<_>>()}}),
    );
    s.insert(
        StripeObjectKind::Invoice,
        json!({"id": "in_DT7cBolt02", "object": "invoice", "created": ts("2026-10-09"),
               "customer": "cus_DT7cBolt02", "status": "open", "total": 1000, "amount_paid": 0,
               "amount_due": 1000, "currency": "usd",
               "lines": {"object": "list", "has_more": false, "data": [line("in02", 1, ts("2026-10-09"))]}}),
    );
    s.insert(
        StripeObjectKind::Charge,
        json!({"id": "ch_DT7cAcme01", "object": "charge", "created": ts("2026-09-14"),
               "customer": "cus_DT7cAcme01", "invoice": "in_DT7cAcme01", "amount": 5000,
               "amount_refunded": 500, "currency": "usd", "status": "succeeded",
               "balance_transaction": "txn_DT7cAcme01"}),
    );
    s.insert(
        StripeObjectKind::Refund,
        json!({"id": "re_DT7cAcme01", "object": "refund", "created": ts("2026-09-20"),
               "charge": "ch_DT7cAcme01", "amount": 500, "currency": "usd", "status": "succeeded"}),
    );
    s.insert(
        StripeObjectKind::CreditNote,
        json!({"id": "cn_DT7cAcme01", "object": "credit_note", "created": ts("2026-09-21"),
               "invoice": "in_DT7cAcme01", "customer": "cus_DT7cAcme01", "amount": 500, "total": 500}),
    );
    for (id, created) in [
        ("txn_DT7cAcme01", ts("2026-09-14")),
        ("txn_DT7cAcme02", ts("2026-09-20")),
    ] {
        s.insert(
            StripeObjectKind::BalanceTransaction,
            json!({"id": id, "object": "balance_transaction", "created": created, "amount": 5000,
                   "fee": 175, "net": 4825, "currency": "usd", "type": "charge", "available_on": created + 172_800}),
        );
    }
    s.insert(
        StripeObjectKind::CheckoutSession,
        json!({"id": "cs_DT7cAcme01", "object": "checkout.session", "created": ts("2026-08-14"),
               "customer": "cus_DT7cAcme01", "client_reference_id": "ws-example-1",
               "subscription": "sub_DT7cAcme01", "status": "complete", "mode": "subscription"}),
    );
}

async fn count(w: &World, table: &str) -> u64 {
    let ch = w.ch.as_ref().unwrap();
    ch.count(&format!("SELECT count() FROM {}.{table}", ch.raw()))
        .await
}

#[tokio::test]
async fn a_full_backfill_writes_every_object_kind_and_completes_the_run() {
    let Some(w) = World::with_clickhouse("backfill-full").await else {
        return;
    };
    account(&w);
    connect(&w).await;
    w.run_jobs(true).await;

    // One raw row per object; lines and items continued through their endpoints.
    for (table, rows) in [
        ("stripe_customers", 3),
        ("stripe_products", 1),
        ("stripe_prices", 2),
        ("stripe_subscriptions", 1),
        ("stripe_subscription_items", 3),
        ("stripe_invoices", 2),
        ("stripe_invoice_lines", 6),
        ("stripe_charges", 1),
        ("stripe_refunds", 1),
        ("stripe_credit_notes", 1),
        ("stripe_balance_transactions", 2),
        ("stripe_checkout_sessions", 1),
    ] {
        assert_eq!(count(&w, table).await, rows, "{table}");
    }
    let ch = w.ch.as_ref().unwrap();
    let reasons = ch
        .strings(&format!(
            "SELECT DISTINCT _fetch_reason FROM {}.stripe_invoices",
            ch.raw()
        ))
        .await;
    assert_eq!(reasons, ["backfill"]);
    let lines = ch
        .strings(&format!(
            "SELECT concat(id, ':', toString(line_order), ':', customer_id) FROM {}.stripe_invoice_lines WHERE invoice_id = 'in_DT7cAcme01' ORDER BY line_order",
            ch.raw()
        ))
        .await;
    assert_eq!(
        lines,
        (1..=5)
            .map(|n| format!("il_DT7cin01{n}:{n}:cus_DT7cAcme01"))
            .collect::<Vec<_>>()
    );
    let sessions = ch
        .strings(&format!(
            "SELECT concat(client_reference_id, '|', subscription_id, '|', mode) FROM {}.stripe_checkout_sessions",
            ch.raw()
        ))
        .await;
    assert_eq!(sessions, ["ws-example-1|sub_DT7cAcme01|subscription"]);
    // The continuation endpoints were used.
    let calls = w.stripe.calls();
    assert!(
        calls
            .iter()
            .any(|c| c.op == "invoice_lines" && c.starting_after.is_some())
    );
    assert!(calls.iter().any(|c| c.op == "subscription_items"));

    // Completion: the event, the source stamp, the dirty flag, every window done.
    let completed = w.events_of("revenue.backfill.completed").await;
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0]["key"], "toucan");
    // Listed objects; the embedded lines and items are rows of their parents.
    assert_eq!(completed[0]["objects"], 15);
    let kinds: Vec<&str> = completed[0]["object_kinds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k.as_str().unwrap())
        .collect();
    assert!(
        kinds.contains(&"invoice") && kinds.contains(&"checkout.session"),
        "{kinds:?}"
    );
    let (stamped, open, dirty, pending): (bool, bool, bool, i64) = sqlx::query_as(
        "SELECT s.last_backfill_at IS NOT NULL, s.backfill_started_at IS NOT NULL,
                (SELECT dirty_since IS NOT NULL FROM revenue.build_state),
                (SELECT count(*) FROM revenue.ingestion_job WHERE status <> 'done')
         FROM revenue.source s WHERE key = 'toucan'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert!((stamped, open, dirty, pending) == (true, false, true, 0));
    // The windows ran in parallel, never more than four at a time.
    assert!(
        w.stripe.max_in_flight() <= 4,
        "{}",
        w.stripe.max_in_flight()
    );
    assert!(
        w.stripe.max_in_flight() >= 2,
        "{}",
        w.stripe.max_in_flight()
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn an_interrupted_run_resumes_at_the_page_without_duplicates() {
    // A zero budget ends every round with a snooze: the run is interrupted after each page.
    let Some(w) = World::with_budget("backfill-resume", Duration::ZERO).await else {
        return;
    };
    for n in 0..230 {
        w.stripe.insert(
            StripeObjectKind::Customer,
            json!({"id": format!("cus_DT7cMany{n:03}"), "object": "customer", "created": ts("2026-10-03") + n,
                   "email": format!("person{n}@many.example"), "name": "Many"}),
        );
    }
    connect(&w).await;
    w.run_jobs(true).await;
    assert_eq!(count(&w, "stripe_customers").await, 230);
    let ch = w.ch.as_ref().unwrap();
    let distinct = ch
        .count(&format!(
            "SELECT uniqExact(id) FROM {}.stripe_customers",
            ch.raw()
        ))
        .await;
    assert_eq!(distinct, 230, "no object was written twice");
    // The October window was read in three pages, each resuming after the last id of the one before.
    let october: Vec<_> = w
        .stripe
        .calls()
        .into_iter()
        .filter(|c| {
            c.kind == Some(StripeObjectKind::Customer)
                && c.created_gte == Some(ts("2026-10-01") - 43_200)
        })
        .collect();
    assert_eq!(october.len(), 3, "{october:?}");
    assert!(october[0].starting_after.is_none());
    assert!(october[1].starting_after.is_some() && october[2].starting_after.is_some());
    assert_eq!(w.events_of("revenue.backfill.completed").await.len(), 1);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_rate_limit_snoozes_the_job_without_counting_a_failure() {
    let Some(w) = World::with_clickhouse("backfill-rate").await else {
        return;
    };
    account(&w);
    w.stripe.fail_next(
        Some(StripeObjectKind::Customer),
        StripeApiError::RateLimited {
            retry_after: Duration::from_secs(7),
        },
        1,
    );
    connect(&w).await;
    let started = w.clock_now();
    w.run_jobs(false).await;
    let jobs = wrapt_testkit::jobs::jobs_of_kind(&w.jobs, w.test.db(), "revenue.backfill")
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1);
    assert!(!jobs[0].state.is_final(), "{:?}", jobs[0].state);
    assert_eq!(
        jobs[0]
            .run_at
            .as_jiff()
            .duration_since(started.as_jiff())
            .as_secs(),
        7
    );
    let failures: i64 =
        sqlx::query_scalar("SELECT consecutive_failures FROM revenue.source WHERE key = 'toucan'")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(failures, 0);
    assert_eq!(count(&w, "stripe_customers").await, 0);
    w.run_jobs(true).await;
    assert_eq!(count(&w, "stripe_customers").await, 3);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_connection_made_by_the_connect_flow_backfills_in_the_night_window() {
    let Some(w) = World::with_clickhouse("backfill-night").await else {
        return;
    };
    account(&w);
    w.integrations.add_stripe(
        connection(),
        ACCOUNT,
        &json!({"account_id": ACCOUNT, "source_key": "toucan"}),
    );
    w.announce_connection(connection(), "stripe").await;
    // 13:06 UTC: nothing is read while the day lasts.
    w.run_jobs(false).await;
    assert!(w.stripe.calls().is_empty());
    assert_eq!(count(&w, "stripe_customers").await, 0);
    // The night comes; the run starts and finishes.
    w.run_jobs(true).await;
    assert_eq!(count(&w, "stripe_customers").await, 3);
    assert_eq!(w.clock_now().to_string()[..13], *"2026-10-21T00");
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn re_running_one_object_kind_reads_only_that_kind_again() {
    let Some(w) = World::with_clickhouse("backfill-kind").await else {
        return;
    };
    account(&w);
    connect(&w).await;
    w.run_jobs(true).await;
    let before = w.stripe.calls().len();
    wrapt_revenue::service(w.deps.clone())
        .backfill_source(
            &w.cx(admin(&[Revenue])),
            "toucan",
            BackfillSource {
                object_kind: Some("customer".to_owned()),
            },
        )
        .await
        .unwrap();
    w.run_jobs(true).await;
    // The customers were read again (a second version of each); nothing else was.
    assert_eq!(count(&w, "stripe_customers").await, 6);
    assert_eq!(count(&w, "stripe_invoices").await, 2);
    let again = &w.stripe.calls()[before..];
    assert!(
        again
            .iter()
            .all(|c| c.kind == Some(StripeObjectKind::Customer)
                || c.kind == Some(StripeObjectKind::Product)),
        "{again:?}"
    );
    assert_eq!(w.events_of("revenue.backfill.completed").await.len(), 2);
    w.test.close().await.unwrap();
}

// ---- the price catalog (CP0) ----------------------------------------------------------------

fn catalog_price(id: &str, created: i64) -> Value {
    let all: Vec<Value> = serde_json::from_str(include_str!(
        "../../../../../services/integrations/stripe/fixtures/acacia/prices.json"
    ))
    .unwrap();
    let mut price = all.into_iter().find(|p| p["id"] == id).unwrap();
    price["created"] = json!(created);
    price
}

#[tokio::test]
async fn the_backfill_stores_active_and_archived_prices_with_their_options_and_tiers() {
    let Some(w) = World::with_clickhouse("backfill-prices").await else {
        return;
    };
    account(&w);
    // Replace the account's two plain prices by catalog ones: per-unit with options, tiered
    // with options, and an archived one.
    w.stripe.remove(StripeObjectKind::Price, "price_DT7cTeam01");
    w.stripe.remove(StripeObjectKind::Price, "price_DT7cTeam02");
    for id in [
        "price_DT7aFixture0005",
        "price_DT7aFixture0006",
        "price_DT7aFixture0007",
    ] {
        w.stripe
            .insert(StripeObjectKind::Price, catalog_price(id, ts("2026-09-05")));
    }
    connect(&w).await;
    w.run_jobs(true).await;

    let ch = w.ch.as_ref().unwrap();
    let rows = ch
        .strings(&format!(
            "SELECT concat(id, '|', JSONExtractBool(payload, 'active')) FROM {}.stripe_prices ORDER BY id",
            ch.raw()
        ))
        .await;
    assert_eq!(
        rows,
        [
            "price_DT7aFixture0005|1",
            "price_DT7aFixture0006|1",
            "price_DT7aFixture0007|0"
        ]
    );
    // Both active states were listed, with the expansions.
    let lists: Vec<_> = w
        .stripe
        .calls()
        .into_iter()
        .filter(|c| c.op == "list" && c.kind == Some(StripeObjectKind::Price))
        .collect();
    for active in ["true", "false"] {
        assert!(
            lists
                .iter()
                .any(|c| c.extra.contains(&("active".to_owned(), active.to_owned()))),
            "no list with active={active}"
        );
    }
    assert!(
        lists
            .iter()
            .all(|c| c.expand == ["data.tiers", "data.currency_options"])
    );
    // The tiered price of a list page got its nested tiers by a second retrieve.
    let tiered = ch
        .strings(&format!(
            "SELECT toString(JSONExtractInt(payload, 'currency_options', 'eur', 'tiers', 1, 'unit_amount')) FROM {}.stripe_prices WHERE id = 'price_DT7aFixture0006'",
            ch.raw()
        ))
        .await;
    assert_eq!(tiered, ["800"]);
    let (done, pending): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE status = 'done'), count(*) FILTER (WHERE status <> 'done')
         FROM revenue.ingestion_job WHERE object_kind = 'price'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert!(done > 0 && pending == 0);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_page_of_tiered_prices_slower_than_the_write_bound_still_writes_and_advances() {
    let Some(w) = World::with_options(
        "backfill-slow-prices",
        crate::support::Options {
            // Every completion retrieve takes 13 s: five of them are over the 60 s
            // bound of the raw writer, so one write of the page would be rejected as stale.
            retrieve_advance: Some(jiff::SignedDuration::from_secs(13)),
            ..Default::default()
        },
    )
    .await
    else {
        return;
    };
    account(&w);
    w.stripe.remove(StripeObjectKind::Price, "price_DT7cTeam01");
    w.stripe.remove(StripeObjectKind::Price, "price_DT7cTeam02");
    for n in 0..5 {
        let mut p = catalog_price("price_DT7aFixture0006", ts("2026-09-05"));
        p["id"] = json!(format!("price_DT7cSlow{n}"));
        w.stripe.insert(StripeObjectKind::Price, p);
    }
    connect(&w).await;
    w.run_jobs(true).await;

    let ch = w.ch.as_ref().unwrap();
    let ids = ch
        .strings(&format!(
            "SELECT DISTINCT id FROM {}.stripe_prices ORDER BY id",
            ch.raw()
        ))
        .await;
    assert_eq!(ids.len(), 5, "{ids:?}");
    let pending: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM revenue.ingestion_job WHERE object_kind = 'price' AND status <> 'done'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(pending, 0);
    w.test.close().await.unwrap();
}
