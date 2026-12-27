//! Gap-fill and drift (plan DT7c D7, task D5): events the gap-fill read finds missing are
//! processed and the present ones skipped, an event gap beyond the Events API retention schedules
//! a partial backfill, and the nightly sweep re-reads what webhooks may have missed, writes only
//! what differs and alerts above the threshold. Needs `WRAPT_TEST_CLICKHOUSE_*`.

use serde_json::{Value, json};
use wrapt_integrations_api::StripeEvents;
use wrapt_integrations_api::stripe::{EventVia, StripeObjectKind, StripeRaw};
use wrapt_jobs::JobDraft;
use wrapt_revenue::DRIFT_SWEEP;
use wrapt_revenue::raw::objects::{provenance, rows_for};
use wrapt_revenue::raw::{FetchReason, SourceRef, Table};

use crate::fetch::{
    advance, connect, connection_id, deliver, event_of, events, generations, info, invoice,
    now_secs, webhook,
};
use crate::support::World;

macro_rules! world {
    ($name:literal) => {
        match World::with_clickhouse($name).await {
            Some(w) => w,
            None => return,
        }
    };
}

async fn source_ref(w: &World) -> SourceRef {
    let id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM revenue.source")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    SourceRef {
        id,
        key: "toucan".to_owned(),
    }
}

/// Puts an object in the fake and writes its current state to the raw store, as a fetch would
/// have (the sweep then finds no drift until the fake changes).
pub(crate) async fn seed(w: &World, kind: StripeObjectKind, object: &Value) {
    w.stripe.insert(kind, object.clone());
    let cx = w.system_cx();
    let raw: StripeRaw = w
        .deps
        .stripe
        .retrieve(
            &cx,
            wrapt_integrations_api::ConnectionId::from_uuid(connection_id()),
            kind,
            object["id"].as_str().unwrap(),
            &[],
        )
        .await
        .unwrap()
        .unwrap();
    let prov = provenance(&raw, FetchReason::Webhook, "");
    let rows = rows_for(kind, "toucan", &raw, &prov).unwrap().rows;
    w.deps
        .writer()
        .write(&cx, &source_ref(w).await, rows)
        .await
        .unwrap();
}

pub(crate) async fn sweep(w: &World) {
    let cx = w.system_cx();
    let mut tx = wrapt_db::Tx::begin(&w.deps.db, wrapt_revenue::SCHEMA, &cx)
        .await
        .unwrap();
    w.deps
        .jobs
        .get()
        .unwrap()
        .enqueue(&mut tx, JobDraft::new(DRIFT_SWEEP, &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    w.run_jobs(false).await;
}

async fn drift_rows(w: &World, table: Table) -> u64 {
    let ch = w.ch.as_ref().unwrap();
    ch.count(&format!(
        "SELECT count() FROM {}.{} WHERE _fetch_reason = 'drift'",
        ch.raw(),
        table.name()
    ))
    .await
}

fn dated_invoice(w: &World, n: u32, days_ago: i64, version: u32) -> Value {
    let mut v = invoice(&format!("in_DT7cSweep{n:02}"), version);
    v["created"] = json!(now_secs(w) - days_ago * 86_400);
    v
}

fn subscription(id: &str, status: &str, version: u32) -> Value {
    json!({"id": id, "object": "subscription", "created": 1_780_000_000, "customer": "cus_DT7cAcme01",
           "status": status, "description": format!("v{version}")})
}

/// Twenty recent invoices, one old one, an active and a canceled subscription, all in sync.
async fn account(w: &World) {
    for n in 0..20 {
        seed(
            w,
            StripeObjectKind::Invoice,
            &dated_invoice(w, n, i64::from(n) + 1, 1),
        )
        .await;
    }
    seed(w, StripeObjectKind::Invoice, &dated_invoice(w, 90, 60, 1)).await;
    seed(
        w,
        StripeObjectKind::Subscription,
        &subscription("sub_DT7cSweepA", "active", 1),
    )
    .await;
    seed(
        w,
        StripeObjectKind::Subscription,
        &subscription("sub_DT7cSweepC", "canceled", 1),
    )
    .await;
    advance(w, 5);
}

async fn set_alert_bp(w: &World, bp: u32) {
    sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('revenue.drift_alert_bp', $1, 1, $2, $3) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
        .bind(json!(bp))
        .bind(json!({"type":"user","user_id":crate::support::user(1)}))
        .bind(wrapt_core::time::Clock::now(w.clock.as_ref()))
        .execute(w.test.admin())
        .await
        .unwrap();
    w.deps.settings.load().await.unwrap();
}

#[tokio::test]
async fn the_sweep_writes_only_what_differs_and_alerts_above_the_threshold() {
    let w = world!("drift_sweep");
    connect(&w).await;
    account(&w).await;

    // Nothing changed: nothing is written, nothing is raised.
    sweep(&w).await;
    assert_eq!(drift_rows(&w, Table::Invoices).await, 0);
    assert_eq!(drift_rows(&w, Table::Subscriptions).await, 0);
    assert!(w.events_of("revenue.sync.failed").await.is_empty());

    // Webhooks missed an invoice change (recent), one of an old invoice and a canceled
    // subscription (neither is swept), and a change to the active subscription.
    w.stripe
        .insert(StripeObjectKind::Invoice, dated_invoice(&w, 3, 4, 2));
    w.stripe
        .insert(StripeObjectKind::Invoice, dated_invoice(&w, 90, 60, 2));
    w.stripe.insert(
        StripeObjectKind::Subscription,
        subscription("sub_DT7cSweepC", "canceled", 2),
    );
    w.stripe.insert(
        StripeObjectKind::Subscription,
        subscription("sub_DT7cSweepA", "past_due", 2),
    );
    advance(&w, 86_400);
    sweep(&w).await;
    assert_eq!(drift_rows(&w, Table::Invoices).await, 1);
    assert_eq!(drift_rows(&w, Table::Subscriptions).await, 1);
    let ch = w.ch.as_ref().unwrap();
    let old = ch
        .count(&format!(
            "SELECT count() FROM {}.{} WHERE id = 'in_DT7cSweep90' AND _fetch_reason = 'drift'",
            ch.raw(),
            Table::Invoices.name()
        ))
        .await;
    assert_eq!(old, 0, "invoices older than 45 days are not swept");
    // Two of the 21 swept objects differ: 952 basis points, above the default 50.
    let alerts = w.events_of("revenue.sync.failed").await;
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0]["kind"], "drift");
    assert!((alerts[0]["drift_ratio"].as_f64().unwrap() - 2.0 / 21.0).abs() < 1e-9);

    // The written rows are the new state: the next sweep finds nothing.
    advance(&w, 86_400);
    sweep(&w).await;
    assert_eq!(drift_rows(&w, Table::Invoices).await, 1);
    assert_eq!(drift_rows(&w, Table::Subscriptions).await, 1);
    assert_eq!(w.events_of("revenue.sync.failed").await.len(), 1);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn drift_below_the_threshold_is_written_without_an_alert() {
    let w = world!("drift_quiet");
    connect(&w).await;
    account(&w).await;
    set_alert_bp(&w, 2_000).await;
    w.stripe
        .insert(StripeObjectKind::Invoice, dated_invoice(&w, 3, 4, 2));
    advance(&w, 86_400);
    sweep(&w).await;
    assert_eq!(drift_rows(&w, Table::Invoices).await, 1);
    assert!(w.events_of("revenue.sync.failed").await.is_empty());
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn balance_transactions_of_the_last_three_days_are_listed_nightly() {
    let w = world!("drift_bt");
    connect(&w).await;
    let now = now_secs(&w);
    for (id, days) in [
        ("txn_DT7cNew01", 1),
        ("txn_DT7cNew02", 2),
        ("txn_DT7cOld01", 5),
    ] {
        w.stripe.insert(
            StripeObjectKind::BalanceTransaction,
            json!({"id": id, "object": "balance_transaction", "created": now - days * 86_400,
                   "amount": 5000, "fee": 175, "net": 4825, "currency": "usd", "type": "charge",
                   "available_on": now}),
        );
    }
    sweep(&w).await;
    let ch = w.ch.as_ref().unwrap();
    let ids = ch
        .strings(&format!(
            "SELECT id FROM {}.{} ORDER BY id",
            ch.raw(),
            Table::BalanceTransactions.name()
        ))
        .await;
    assert_eq!(ids, ["txn_DT7cNew01", "txn_DT7cNew02"]);
    // New transactions are not drift: they raise nothing, and the sweep does not count them.
    assert!(w.events_of("revenue.sync.failed").await.is_empty());
    // Listed again, they are unchanged and written once.
    advance(&w, 3_600);
    sweep(&w).await;
    assert_eq!(
        ch.count(&format!(
            "SELECT count() FROM {}.{}",
            ch.raw(),
            Table::BalanceTransactions.name()
        ))
        .await,
        2
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_paused_source_is_not_swept() {
    #[allow(non_upper_case_globals)]
    const Revenue: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
    use wrapt_revenue_api::{PauseSource, RevenueAdmin};
    let w = world!("drift_paused");
    connect(&w).await;
    wrapt_revenue::service(w.deps.clone())
        .pause_source(
            &w.cx(crate::support::admin(&[Revenue])),
            "toucan",
            PauseSource { reason: None },
        )
        .await
        .unwrap();
    sweep(&w).await;
    assert!(w.stripe.calls().is_empty());
    w.test.close().await.unwrap();
}

// ---- gap-fill -------------------------------------------------------------------------------

#[tokio::test]
async fn gap_fill_processes_missing_events_and_skips_present_ones() {
    let w = world!("gap_fill");
    connect(&w).await;
    w.stripe
        .insert(StripeObjectKind::Invoice, invoice("in_DT7cAcme01", 1));
    w.stripe
        .insert(StripeObjectKind::Invoice, invoice("in_DT7cAcme02", 1));
    let present = event_of(
        &w,
        "evt_DT7cGapA0001",
        "invoice.paid",
        &invoice("in_DT7cAcme01", 1),
    );
    let missing = event_of(
        &w,
        "evt_DT7cGapA0002",
        "invoice.paid",
        &invoice("in_DT7cAcme02", 1),
    );
    deliver(&w, &present, webhook("a")).await;
    // The gap-fill read finds both; only the missing one is processed.
    deliver(&w, &present, EventVia::GapFill).await;
    deliver(&w, &missing, EventVia::GapFill).await;
    let gens = generations(&w).await;
    assert_eq!(
        gens[&("invoice".to_owned(), "in_DT7cAcme01".to_owned())].0,
        1
    );
    assert_eq!(
        gens[&("invoice".to_owned(), "in_DT7cAcme02".to_owned())].0,
        1
    );
    let via: Vec<(String, String)> =
        sqlx::query_as("SELECT event_id, received_via FROM revenue.stripe_event ORDER BY event_id")
            .fetch_all(w.test.admin())
            .await
            .unwrap();
    assert_eq!(
        via,
        [
            ("evt_DT7cGapA0001".to_owned(), "webhook".to_owned()),
            ("evt_DT7cGapA0002".to_owned(), "events_pull".to_owned())
        ]
    );
    w.test.close().await.unwrap();
}

fn ts(date: &str) -> i64 {
    format!("{date}T12:00:00Z")
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_second()
}

#[tokio::test]
async fn an_event_gap_beyond_retention_schedules_a_partial_backfill_from_since() {
    let w = world!("gap_exceeded");
    connect(&w).await;
    for (id, created) in [
        ("cus_DT7cOld01", ts("2026-08-14")),
        ("cus_DT7cSep02", ts("2026-09-09")),
        ("cus_DT7cOct03", ts("2026-10-05")),
    ] {
        w.stripe.insert(
            StripeObjectKind::Customer,
            json!({"id": id, "object": "customer", "created": created, "email": "ops@acme.example"}),
        );
    }
    let since = "2026-09-10T00:00:00Z".parse().unwrap();
    events(&w)
        .gap_exceeded(&w.system_cx(), &info(), since)
        .await
        .unwrap();
    let (started, stored_since, replan): (
        Option<wrapt_core::Timestamp>,
        Option<wrapt_core::Timestamp>,
        Vec<String>,
    ) = sqlx::query_as(
        "SELECT backfill_started_at, backfill_since, backfill_replan FROM revenue.source",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert!(started.is_some());
    assert_eq!(stored_since, Some(since));
    assert_eq!(replan.len(), wrapt_revenue::BACKFILL_KINDS.len());
    // The run waits for the night; the clock is moved over the wait.
    w.run_jobs(true).await;
    // Monthly windows from the month of `since`, not from the account's first object.
    let first: wrapt_core::Timestamp =
        sqlx::query_scalar("SELECT min(window_from) FROM revenue.ingestion_job")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(first, "2026-09-01T00:00:00Z".parse().unwrap());
    let ch = w.ch.as_ref().unwrap();
    let ids = ch
        .strings(&format!(
            "SELECT id FROM {}.{} ORDER BY id",
            ch.raw(),
            Table::Customers.name()
        ))
        .await;
    assert_eq!(ids, ["cus_DT7cOct03", "cus_DT7cSep02"]);
    let done = w.events_of("revenue.backfill.completed").await;
    assert_eq!(done.len(), 1);
    let cleared: Option<wrapt_core::Timestamp> =
        sqlx::query_scalar("SELECT backfill_since FROM revenue.source")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert!(cleared.is_none());
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn an_event_gap_during_a_full_backfill_does_not_narrow_it() {
    let w = world!("gap_full");
    w.integrations
        .add_stripe(connection_id(), "acct_DT7cToucan01", &json!({}));
    w.announce_connection(connection_id(), "stripe").await;
    // The connect flow's full run waits for the night.
    events(&w)
        .gap_exceeded(
            &w.system_cx(),
            &info(),
            "2026-09-10T00:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
    let stored: Option<wrapt_core::Timestamp> =
        sqlx::query_scalar("SELECT backfill_since FROM revenue.source")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert!(stored.is_none());
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_drift_alert_names_the_sources_public_key_not_its_warehouse_id() {
    let w = world!("drift_key");
    connect(&w).await;
    account(&w).await;
    // A source whose key differs from its warehouse id (a same-key source of a later project).
    sqlx::query("UPDATE revenue.source SET key = 'public_key'")
        .execute(w.test.admin())
        .await
        .unwrap();
    w.stripe
        .insert(StripeObjectKind::Invoice, dated_invoice(&w, 3, 4, 2));
    w.stripe.insert(
        StripeObjectKind::Subscription,
        subscription("sub_DT7cSweepA", "past_due", 2),
    );
    advance(&w, 86_400);
    sweep(&w).await;
    let alerts = w.events_of("revenue.sync.failed").await;
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0]["key"], "public_key");
    w.test.close().await.unwrap();
}
