//! Fetch on notify (plan DT7c D7, task D4) against the in-memory Stripe, a real Postgres and the
//! lane ClickHouse: events are deduplicated and mapped to the objects they name, bursts coalesce
//! into one Stripe call, a request that arrives at any moment of a fetch leads to one more fetch
//! of the newer state, deletions are tombstones, and shuffled, duplicated deliveries end at the
//! latest state. Needs `WRAPT_TEST_CLICKHOUSE_*` (the tests skip without it, and fail under
//! `CI`).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};

use bytes::Bytes;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_integrations_api::StripeEvents;
use wrapt_integrations_api::dto::{ConnectionId, ScopeKind, Status};
use wrapt_integrations_api::sdk::ConnectionInfo;
use wrapt_integrations_api::stripe::{
    EventVia, StripeApiError, StripeEventEnvelope, StripeObjectKind,
};
use wrapt_revenue::RevenueStripeEvents;
use wrapt_revenue::raw::Table;

use crate::support::{Gate, Options, World};

const ACCOUNT: &str = "acct_DT7cToucan01";

pub(crate) fn connection_id() -> Uuid {
    Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_00c0_0004)
}

pub(crate) fn info() -> ConnectionInfo {
    ConnectionInfo {
        id: ConnectionId::from_uuid(connection_id()),
        provider: "stripe".to_owned(),
        scope_kind: ScopeKind::Org,
        external_account_id: ACCOUNT.to_owned(),
        owner_user_id: None,
        status: Status::Active,
        config: json!({}),
        metadata: json!({}),
        granted_scopes: vec![],
    }
}

/// A connected source whose backfill is not in the way.
pub(crate) async fn connect(w: &World) {
    w.integrations.add_stripe(
        connection_id(),
        ACCOUNT,
        &json!({"account_id": ACCOUNT, "source_key": "toucan"}),
    );
    w.announce_connection(connection_id(), "stripe").await;
    sqlx::query(
        "UPDATE revenue.source SET backfill_started_at = NULL, backfill_not_before = NULL, backfill_replan = '{}'",
    )
    .execute(w.test.admin())
    .await
    .unwrap();
    sqlx::query("DELETE FROM jobs.job WHERE kind = 'revenue.backfill'")
        .execute(w.test.admin())
        .await
        .unwrap();
}

pub(crate) fn events(w: &World) -> RevenueStripeEvents {
    RevenueStripeEvents::new(w.deps.clone())
}

pub(crate) fn advance(w: &World, seconds: i64) {
    w.clock.advance(jiff::SignedDuration::from_secs(seconds));
}

pub(crate) fn now_secs(w: &World) -> i64 {
    w.clock_now().as_jiff().as_second()
}

fn envelope(event: &Value) -> StripeEventEnvelope {
    let object = &event["data"]["object"];
    let kind = object["object"].as_str().unwrap().to_owned();
    StripeEventEnvelope {
        id: event["id"].as_str().unwrap().to_owned(),
        event_type: event["type"].as_str().unwrap().to_owned(),
        created: Timestamp::from_jiff(
            jiff::Timestamp::from_second(event["created"].as_i64().unwrap()).unwrap(),
        ),
        object_type: kind.clone(),
        object_id: object["id"].as_str().unwrap().to_owned(),
        customer_id: if kind == "customer" {
            object["id"].as_str().map(str::to_owned)
        } else {
            object["customer"].as_str().map(str::to_owned)
        },
        data_object: Bytes::from(serde_json::to_vec(object).unwrap()),
        raw: Bytes::from(serde_json::to_vec(event).unwrap()),
    }
}

pub(crate) fn webhook(id: &str) -> EventVia {
    EventVia::Webhook {
        delivery_id: format!("whd_{id}"),
    }
}

pub(crate) fn event_of(w: &World, id: &str, kind: &str, object: &Value) -> Value {
    json!({"id": id, "object": "event", "type": kind, "created": now_secs(w),
           "api_version": "2024-11-20.acacia", "data": {"object": object}})
}

pub(crate) async fn deliver(w: &World, event: &Value, via: EventVia) {
    deliver_to(w, &info(), event, via).await;
}

/// As [`deliver`], for the connection `info` (a second source).
pub(crate) async fn deliver_to(w: &World, info: &ConnectionInfo, event: &Value, via: EventVia) {
    events(w)
        .event(&w.system_cx(), info, envelope(event), via)
        .await
        .unwrap();
}

pub(crate) fn invoice(id: &str, version: u32) -> Value {
    json!({"id": id, "object": "invoice", "created": 1_790_000_000, "customer": "cus_DT7cAcme01",
           "status": "open", "total": 1000 * i64::from(version), "currency": "usd",
           "description": format!("v{version}")})
}

async fn raw(w: &World, table: Table, id: &str, select: &str) -> Vec<String> {
    let ch = w.ch.as_ref().unwrap();
    ch.strings(&format!(
        "SELECT {select} FROM {}.{} WHERE id = '{id}' ORDER BY _fetched_at DESC, deleted DESC LIMIT 1",
        ch.raw(),
        table.name()
    ))
    .await
}

pub(crate) async fn latest(w: &World, table: Table, id: &str) -> Option<Value> {
    raw(w, table, id, "payload")
        .await
        .first()
        .map(|p| serde_json::from_str(p).unwrap())
}

pub(crate) async fn marks(w: &World, table: Table, id: &str) -> Option<String> {
    raw(
        w,
        table,
        id,
        "concat(toString(deleted), '|', _fetch_reason, '|', _event_id)",
    )
    .await
    .into_iter()
    .next()
}

pub(crate) async fn row_count(w: &World, table: Table, id: &str) -> u64 {
    let ch = w.ch.as_ref().unwrap();
    ch.count(&format!(
        "SELECT count() FROM {}.{} WHERE id = '{id}'",
        ch.raw(),
        table.name()
    ))
    .await
}

pub(crate) async fn generations(w: &World) -> BTreeMap<(String, String), (i64, i64)> {
    let rows: Vec<(String, String, i64, i64)> = sqlx::query_as(
        "SELECT kind, object_id, requested_gen, served_gen FROM revenue.fetch_request",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    rows.into_iter()
        .map(|(k, i, r, s)| ((k, i), (r, s)))
        .collect()
}

async fn fetch_jobs(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM jobs.job WHERE kind = 'revenue.fetch'")
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

pub(crate) fn retrievals(w: &World) -> usize {
    w.stripe
        .calls()
        .iter()
        .filter(|c| c.op == "retrieve")
        .count()
}

macro_rules! world {
    ($name:literal) => {
        match World::with_clickhouse($name).await {
            Some(w) => w,
            None => return,
        }
    };
}

// ---- the event families ---------------------------------------------------------------------

fn fixture(text: &str) -> Vec<Value> {
    serde_json::from_str(text).unwrap()
}

const FIXTURES: [&str; 11] = [
    include_str!("../../../../../services/integrations/stripe/fixtures/events/charge.json"),
    include_str!(
        "../../../../../services/integrations/stripe/fixtures/events/checkout_session.json"
    ),
    include_str!("../../../../../services/integrations/stripe/fixtures/events/connect.json"),
    include_str!("../../../../../services/integrations/stripe/fixtures/events/credit_note.json"),
    include_str!("../../../../../services/integrations/stripe/fixtures/events/customer.json"),
    include_str!("../../../../../services/integrations/stripe/fixtures/events/invoice.json"),
    include_str!("../../../../../services/integrations/stripe/fixtures/events/invoiceitem.json"),
    include_str!("../../../../../services/integrations/stripe/fixtures/events/price.json"),
    include_str!("../../../../../services/integrations/stripe/fixtures/events/product.json"),
    include_str!("../../../../../services/integrations/stripe/fixtures/events/refund.json"),
    include_str!("../../../../../services/integrations/stripe/fixtures/events/subscription.json"),
];

/// What each of DT7a's 26 event fixtures asks Revenue to fetch: `(event id, [(kind, id)])`.
fn expected() -> Vec<(&'static str, Vec<(&'static str, &'static str)>)> {
    let c1 = ("customer", "cus_DT7aFixture0001");
    let inv2 = ("invoice", "in_DT7aFixture0002");
    let inv4 = ("invoice", "in_DT7aFixture0004");
    let ch3 = ("charge", "ch_DT7aFixture0003");
    vec![
        (
            "evt_DT7aFixture0017",
            vec![("charge", "ch_DT7aFixture0002")],
        ),
        (
            "evt_DT7aFixture0018",
            vec![("charge", "ch_DT7aFixture0004")],
        ),
        ("evt_DT7aFixture0019", vec![ch3]),
        (
            "evt_DT7aFixture0020",
            vec![("refund", "re_DT7aFixture0001"), ch3],
        ),
        (
            "evt_DT7aFixture0025",
            vec![("checkout.session", "cs_test_DT7aFixture0001")],
        ),
        ("evt_DT7aFixtureConnect01", vec![c1]),
        (
            "evt_DT7aFixture0023",
            vec![("credit_note", "cn_DT7aFixture0001")],
        ),
        (
            "evt_DT7aFixture0024",
            vec![("credit_note", "cn_DT7aFixture0002")],
        ),
        ("evt_DT7aFixture0001", vec![c1]),
        ("evt_DT7aFixture0002", vec![c1]),
        // A deleted customer is a tombstone; nothing is fetched.
        ("evt_DT7aFixture0003", vec![]),
        ("evt_DT7aFixture0011", vec![inv2]),
        ("evt_DT7aFixture0012", vec![inv2]),
        ("evt_DT7aFixture0013", vec![inv2]),
        ("evt_DT7aFixture0014", vec![inv4]),
        // Invoice items are fetched through their invoice.
        ("evt_DT7aFixture0015", vec![inv2]),
        ("evt_DT7aFixture0016", vec![inv2]),
        (
            "evt_DT7aFixture0006",
            vec![("price", "price_DT7aFixture0001")],
        ),
        (
            "evt_DT7aFixture0007",
            vec![("price", "price_DT7aFixture0003")],
        ),
        (
            "evt_DT7aFixture0004",
            vec![("product", "prod_DT7aFixture0001")],
        ),
        (
            "evt_DT7aFixture0005",
            vec![("product", "prod_DT7aFixture0002")],
        ),
        (
            "evt_DT7aFixture0021",
            vec![("refund", "re_DT7aFixture0001"), ch3],
        ),
        (
            "evt_DT7aFixture0022",
            vec![("refund", "re_DT7aFixture0002"), ch3],
        ),
        (
            "evt_DT7aFixture0008",
            vec![("subscription", "sub_DT7aFixture0001")],
        ),
        (
            "evt_DT7aFixture0009",
            vec![("subscription", "sub_DT7aFixture0001")],
        ),
        // A deleted subscription is a tombstone and is fetched once more: Stripe keeps it as
        // `canceled`, and that state is what the churn needs.
        (
            "evt_DT7aFixture0010",
            vec![("subscription", "sub_DT7aFixture0003")],
        ),
    ]
}

#[tokio::test]
async fn each_event_family_maps_to_the_expected_fetches() {
    let w = world!("fetch_families");
    connect(&w).await;
    let all: Vec<Value> = FIXTURES.iter().flat_map(|f| fixture(f)).collect();
    assert_eq!(all.len(), 26, "DT7a ships 26 event fixtures");
    let want = expected();
    assert_eq!(want.len(), 26);
    for (id, targets) in want {
        let event = all
            .iter()
            .find(|e| e["id"] == id)
            .unwrap_or_else(|| panic!("{id}"));
        let before = generations(&w).await;
        deliver(&w, event, webhook(id)).await;
        let after = generations(&w).await;
        let mut asked: Vec<(String, String)> = after
            .iter()
            .filter(|(k, v)| before.get(*k).is_none_or(|b| b.0 < v.0))
            .map(|(k, _)| k.clone())
            .collect();
        asked.sort();
        let mut targets: Vec<(String, String)> = targets
            .into_iter()
            .map(|(k, i)| (k.to_owned(), i.to_owned()))
            .collect();
        targets.sort();
        assert_eq!(asked, targets, "{id} ({})", event["type"]);
    }
    // The deleted customer was tombstoned from the event, not fetched.
    assert_eq!(
        marks(&w, Table::Customers, "cus_DT7aFixture0099")
            .await
            .as_deref(),
        Some("1|webhook|evt_DT7aFixture0003")
    );
    assert_eq!(retrievals(&w), 0);
    w.test.close().await.unwrap();
}

// ---- receiving events -----------------------------------------------------------------------

#[tokio::test]
async fn an_event_is_recorded_once_with_its_lag_and_path() {
    let w = world!("fetch_dedupe");
    connect(&w).await;
    w.stripe
        .insert(StripeObjectKind::Invoice, invoice("in_DT7cAcme01", 1));
    let e = event_of(
        &w,
        "evt_DT7cDup0001",
        "invoice.created",
        &invoice("in_DT7cAcme01", 1),
    );
    advance(&w, 3);
    deliver(&w, &e, webhook("a")).await;
    deliver(&w, &e, webhook("b")).await;
    // The same event through the gap-fill read is the same event.
    deliver(&w, &e, EventVia::GapFill).await;
    let rows: Vec<(String, String, Option<i64>)> =
        sqlx::query_as("SELECT event_id, received_via, lag_ms FROM revenue.stripe_event")
            .fetch_all(w.test.admin())
            .await
            .unwrap();
    assert_eq!(
        rows,
        [(
            "evt_DT7cDup0001".to_owned(),
            "webhook".to_owned(),
            Some(3000)
        )]
    );
    let gens = generations(&w).await;
    assert_eq!(
        gens[&("invoice".to_owned(), "in_DT7cAcme01".to_owned())],
        (1, 0)
    );
    assert_eq!(fetch_jobs(&w).await, 1);
    let (webhook_at, event_at): (Option<Timestamp>, Option<Timestamp>) =
        sqlx::query_as("SELECT last_webhook_at, last_event_at FROM revenue.source")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(webhook_at, Some(w.clock_now()));
    assert!(event_at.is_some());
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn an_event_for_an_unknown_connection_is_retried_later() {
    let w = world!("fetch_unknown");
    let e = event_of(
        &w,
        "evt_DT7cLost0001",
        "invoice.created",
        &invoice("in_DT7cAcme01", 1),
    );
    let result = events(&w)
        .event(&w.system_cx(), &info(), envelope(&e), webhook("a"))
        .await;
    assert!(result.is_err(), "nothing records an event without a source");
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn gap_fill_events_are_fetched_as_events_pull() {
    let w = world!("fetch_gapfill");
    connect(&w).await;
    w.stripe
        .insert(StripeObjectKind::Invoice, invoice("in_DT7cAcme01", 1));
    let e = event_of(
        &w,
        "evt_DT7cGap0001",
        "invoice.paid",
        &invoice("in_DT7cAcme01", 1),
    );
    deliver(&w, &e, EventVia::GapFill).await;
    advance(&w, 11);
    w.run_jobs(false).await;
    assert_eq!(
        marks(&w, Table::Invoices, "in_DT7cAcme01").await.as_deref(),
        Some("0|events_pull|evt_DT7cGap0001")
    );
    let via: String = sqlx::query_scalar("SELECT received_via FROM revenue.stripe_event")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(via, "events_pull");
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_burst_of_three_invoice_events_makes_one_stripe_call() {
    let w = world!("fetch_burst");
    connect(&w).await;
    w.stripe
        .insert(StripeObjectKind::Invoice, invoice("in_DT7cAcme01", 1));
    for (n, kind) in ["invoice.created", "invoice.finalized", "invoice.paid"]
        .into_iter()
        .enumerate()
    {
        let e = event_of(
            &w,
            &format!("evt_DT7cBurst000{n}"),
            kind,
            &invoice("in_DT7cAcme01", 1),
        );
        deliver(&w, &e, webhook(kind)).await;
        advance(&w, 2);
    }
    assert_eq!(fetch_jobs(&w).await, 3);
    // Nothing is due before ten seconds have passed since the first event.
    w.run_jobs(false).await;
    assert_eq!(retrievals(&w), 0);
    advance(&w, 10);
    w.run_jobs(false).await;
    assert_eq!(retrievals(&w), 1, "one Stripe call for the three events");
    let gens = generations(&w).await;
    assert_eq!(
        gens[&("invoice".to_owned(), "in_DT7cAcme01".to_owned())],
        (3, 3)
    );
    assert_eq!(row_count(&w, Table::Invoices, "in_DT7cAcme01").await, 1);
    assert_eq!(
        latest(&w, Table::Invoices, "in_DT7cAcme01").await.unwrap()["description"],
        "v1"
    );
    w.test.close().await.unwrap();
}

// ---- lost updates ---------------------------------------------------------------------------

/// Where, during the first fetch, the second request arrives.
#[derive(Clone, Copy)]
enum Window {
    /// While the HTTP response is in flight.
    DuringTheCall,
    /// After the job read its generation and retrieved, before it wrote `served_gen`.
    BeforeServedGen,
    /// After `served_gen` was written, before the job row completes.
    AfterServedGen,
}

async fn lost_update(window: Window, name: &str) {
    let gate = Gate::new();
    let options = match window {
        Window::DuringTheCall => Options {
            retrieve_gate: Some(gate.clone()),
            ..Options::default()
        },
        Window::BeforeServedGen => Options {
            write_gate: Some(gate.clone()),
            ..Options::default()
        },
        Window::AfterServedGen => Options {
            after_fetch_gate: Some(gate.clone()),
            ..Options::default()
        },
    };
    let Some(w) = World::with_options(name, options).await else {
        return;
    };
    connect(&w).await;
    let id = "in_DT7cAcme01";
    w.stripe.insert(StripeObjectKind::Invoice, invoice(id, 1));
    deliver(
        &w,
        &event_of(&w, "evt_DT7cLost0001", "invoice.created", &invoice(id, 1)),
        webhook("a"),
    )
    .await;
    advance(&w, 11);
    gate.arm();
    let first = w.run_jobs(false);
    let second_request = async {
        gate.wait_entered().await;
        // The object changes and its event arrives while the first fetch is held.
        w.stripe.insert(StripeObjectKind::Invoice, invoice(id, 2));
        deliver(
            &w,
            &event_of(&w, "evt_DT7cLost0002", "invoice.paid", &invoice(id, 2)),
            webhook("b"),
        )
        .await;
        gate.release();
    };
    let (_, ()) = tokio::join!(first, second_request);
    // The first fetch wrote the state it saw.
    assert_eq!(
        latest(&w, Table::Invoices, id).await.unwrap()["description"],
        "v1"
    );
    assert_eq!(retrievals(&w), 1);
    advance(&w, 11);
    w.run_jobs(false).await;
    assert_eq!(
        retrievals(&w),
        2,
        "the request that arrived mid-fetch is served by one more"
    );
    assert_eq!(
        latest(&w, Table::Invoices, id).await.unwrap()["description"],
        "v2"
    );
    let gens = generations(&w).await;
    assert_eq!(gens[&("invoice".to_owned(), id.to_owned())], (2, 2));
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_request_during_the_http_call_leads_to_one_more_fetch() {
    lost_update(Window::DuringTheCall, "fetch_lost_call").await;
}

#[tokio::test]
async fn a_request_before_served_gen_is_written_leads_to_one_more_fetch() {
    lost_update(Window::BeforeServedGen, "fetch_lost_write").await;
}

#[tokio::test]
async fn a_request_after_served_gen_before_the_job_completes_leads_to_one_more_fetch() {
    lost_update(Window::AfterServedGen, "fetch_lost_done").await;
}

// ---- tombstones and failures ----------------------------------------------------------------

#[tokio::test]
async fn a_404_on_fetch_writes_a_tombstone_with_the_last_known_payload() {
    let w = world!("fetch_404");
    connect(&w).await;
    let id = "in_DT7cAcme01";
    w.stripe.insert(StripeObjectKind::Invoice, invoice(id, 1));
    deliver(
        &w,
        &event_of(&w, "evt_DT7c4040001", "invoice.created", &invoice(id, 1)),
        webhook("a"),
    )
    .await;
    advance(&w, 11);
    w.run_jobs(false).await;
    let known = latest(&w, Table::Invoices, id).await.unwrap();
    // Stripe forgets the invoice (a deleted draft); the next event finds nothing.
    w.stripe.remove(StripeObjectKind::Invoice, id);
    deliver(
        &w,
        &event_of(&w, "evt_DT7c4040002", "invoice.updated", &invoice(id, 2)),
        webhook("b"),
    )
    .await;
    advance(&w, 11);
    w.run_jobs(false).await;
    assert_eq!(
        marks(&w, Table::Invoices, id).await.as_deref(),
        Some("1|webhook|evt_DT7c4040002")
    );
    assert_eq!(latest(&w, Table::Invoices, id).await.unwrap(), known);
    // A 404 for an object never seen writes nothing, and the request is served.
    deliver(
        &w,
        &event_of(
            &w,
            "evt_DT7c4040003",
            "invoice.updated",
            &invoice("in_DT7cNever01", 1),
        ),
        webhook("c"),
    )
    .await;
    advance(&w, 11);
    w.run_jobs(false).await;
    assert_eq!(row_count(&w, Table::Invoices, "in_DT7cNever01").await, 0);
    let gens = generations(&w).await;
    assert_eq!(
        gens[&("invoice".to_owned(), "in_DT7cNever01".to_owned())],
        (1, 1)
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_deleted_event_writes_the_event_object_as_the_tombstone() {
    let w = world!("fetch_deleted");
    connect(&w).await;
    let customer = json!({"id": "cus_DT7cGone01", "object": "customer", "deleted": true});
    deliver(
        &w,
        &event_of(&w, "evt_DT7cDel0001", "customer.deleted", &customer),
        webhook("a"),
    )
    .await;
    assert_eq!(
        marks(&w, Table::Customers, "cus_DT7cGone01")
            .await
            .as_deref(),
        Some("1|webhook|evt_DT7cDel0001")
    );
    assert_eq!(
        latest(&w, Table::Customers, "cus_DT7cGone01")
            .await
            .unwrap(),
        customer
    );
    // Redelivering it writes nothing more.
    deliver(
        &w,
        &event_of(&w, "evt_DT7cDel0001", "customer.deleted", &customer),
        webhook("b"),
    )
    .await;
    assert_eq!(row_count(&w, Table::Customers, "cus_DT7cGone01").await, 1);
    // A fetch that finds Stripe answering `deleted: true` is a tombstone as well.
    w.stripe
        .insert(StripeObjectKind::Customer, customer.clone());
    deliver(
        &w,
        &event_of(&w, "evt_DT7cDel0002", "customer.updated", &customer),
        webhook("c"),
    )
    .await;
    advance(&w, 11);
    w.run_jobs(false).await;
    assert_eq!(
        marks(&w, Table::Customers, "cus_DT7cGone01")
            .await
            .as_deref(),
        Some("1|webhook|evt_DT7cDel0002")
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_paused_source_records_events_and_resume_fetches_what_waited() {
    #[allow(non_upper_case_globals)]
    const Revenue: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
    use wrapt_revenue_api::{PauseSource, RevenueAdmin};
    let w = world!("fetch_paused");
    connect(&w).await;
    let id = "in_DT7cAcme01";
    w.stripe.insert(StripeObjectKind::Invoice, invoice(id, 1));
    let service = wrapt_revenue::service(w.deps.clone());
    let cx = w.cx(crate::support::admin(&[Revenue]));
    service
        .pause_source(&cx, "toucan", PauseSource { reason: None })
        .await
        .unwrap();
    deliver(
        &w,
        &event_of(&w, "evt_DT7cPause001", "invoice.created", &invoice(id, 1)),
        webhook("a"),
    )
    .await;
    assert_eq!(fetch_jobs(&w).await, 0, "a paused source enqueues no fetch");
    let gens = generations(&w).await;
    assert_eq!(gens[&("invoice".to_owned(), id.to_owned())], (1, 0));
    let recorded: i64 = sqlx::query_scalar("SELECT count(*) FROM revenue.stripe_event")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(recorded, 1);
    advance(&w, 11);
    w.run_jobs(false).await;
    assert_eq!(retrievals(&w), 0);
    service.resume_source(&cx, "toucan").await.unwrap();
    advance(&w, 11);
    w.run_jobs(false).await;
    assert_eq!(retrievals(&w), 1);
    assert_eq!(
        latest(&w, Table::Invoices, id).await.unwrap()["description"],
        "v1"
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_deletion_received_while_paused_is_written_when_the_source_resumes() {
    #[allow(non_upper_case_globals)]
    const Revenue: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
    use wrapt_revenue_api::{PauseSource, RevenueAdmin};
    let w = world!("fetch_del_paused");
    connect(&w).await;
    let customer = json!({"id": "cus_DT7cGone02", "object": "customer", "deleted": true});
    w.stripe
        .insert(StripeObjectKind::Customer, customer.clone());
    let service = wrapt_revenue::service(w.deps.clone());
    let cx = w.cx(crate::support::admin(&[Revenue]));
    service
        .pause_source(&cx, "toucan", PauseSource { reason: None })
        .await
        .unwrap();
    deliver(
        &w,
        &event_of(&w, "evt_DT7cDelP001", "customer.deleted", &customer),
        webhook("a"),
    )
    .await;
    advance(&w, 11);
    w.run_jobs(false).await;
    assert_eq!(row_count(&w, Table::Customers, "cus_DT7cGone02").await, 0);
    // Gap-fill delivering the same event again finds it recorded and changes nothing.
    deliver(
        &w,
        &event_of(&w, "evt_DT7cDelP001", "customer.deleted", &customer),
        EventVia::GapFill,
    )
    .await;
    service.resume_source(&cx, "toucan").await.unwrap();
    advance(&w, 11);
    w.run_jobs(false).await;
    let mark = marks(&w, Table::Customers, "cus_DT7cGone02").await;
    assert!(
        mark.as_deref().is_some_and(|m| m.starts_with("1|")),
        "the deletion waited for the resume and is a tombstone now: {mark:?}"
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_deletion_received_with_the_module_off_is_written_when_it_is_turned_on() {
    let w = world!("fetch_del_gate");
    connect(&w).await;
    let customer = json!({"id": "cus_DT7cGone03", "object": "customer", "deleted": true});
    w.stripe
        .insert(StripeObjectKind::Customer, customer.clone());
    w.gate(false).await;
    deliver(
        &w,
        &event_of(&w, "evt_DT7cDelG001", "customer.deleted", &customer),
        webhook("a"),
    )
    .await;
    advance(&w, 11);
    w.run_jobs(false).await;
    assert_eq!(row_count(&w, Table::Customers, "cus_DT7cGone03").await, 0);
    w.gate(true).await;
    w.run_jobs(true).await;
    let mark = marks(&w, Table::Customers, "cus_DT7cGone03").await;
    assert!(
        mark.as_deref().is_some_and(|m| m.starts_with("1|")),
        "the deletion waited for the gate and is a tombstone now: {mark:?}"
    );
    w.test.close().await.unwrap();
}

/// The ids of the children of one parent that are live at their newest raw row.
async fn live_children(w: &World, table: Table, parent_column: &str, parent: &str) -> Vec<String> {
    let ch = w.ch.as_ref().unwrap();
    ch.strings(&format!(
        "SELECT id FROM {}.{} WHERE {parent_column} = '{parent}' GROUP BY id \
         HAVING argMax(deleted, _fetched_at) = 0 ORDER BY id",
        ch.raw(),
        table.name()
    ))
    .await
}

fn subscription_with(items: &[&str]) -> Value {
    json!({"id": "sub_DT7cKids01", "object": "subscription", "created": 1_790_000_000,
           "customer": "cus_DT7cAcme01", "status": "active",
           "items": {"object": "list", "has_more": false, "data": items.iter().map(|id| json!({
               "id": id, "object": "subscription_item", "subscription": "sub_DT7cKids01",
               "quantity": 2, "price": {"id": "price_DT7cPro"}})).collect::<Vec<_>>()}})
}

fn invoice_with(lines: &[&str]) -> Value {
    json!({"id": "in_DT7cKids01", "object": "invoice", "created": 1_790_000_000,
           "customer": "cus_DT7cAcme01", "status": "draft", "total": 1000, "currency": "usd",
           "lines": {"object": "list", "has_more": false, "data": lines.iter().map(|id| json!({
               "id": id, "object": "line_item", "amount": 500, "currency": "usd", "quantity": 1,
               "price": {"id": "price_DT7cPro"}})).collect::<Vec<_>>()}})
}

async fn refetch(w: &World, kind: StripeObjectKind, object: &Value, event: &str) {
    w.stripe.insert(kind, object.clone());
    let kind_name = if kind == StripeObjectKind::Invoice {
        "invoice.updated"
    } else {
        "customer.subscription.updated"
    };
    deliver(w, &event_of(w, event, kind_name, object), webhook(event)).await;
    advance(w, 11);
    w.run_jobs(true).await;
}

#[tokio::test]
async fn a_subscription_item_removed_upstream_is_tombstoned_by_the_next_complete_fetch() {
    let w = world!("fetch_items_removed");
    connect(&w).await;
    let both = subscription_with(&["si_DT7cA", "si_DT7cB"]);
    refetch(&w, StripeObjectKind::Subscription, &both, "evt_DT7cKid001").await;
    let live = |w| {
        live_children(
            w,
            Table::SubscriptionItems,
            "subscription_id",
            "sub_DT7cKids01",
        )
    };
    assert_eq!(live(&w).await, ["si_DT7cA", "si_DT7cB"]);
    advance(&w, 5);
    let one = subscription_with(&["si_DT7cA"]);
    refetch(&w, StripeObjectKind::Subscription, &one, "evt_DT7cKid002").await;
    assert_eq!(live(&w).await, ["si_DT7cA"], "the removed item is retired");
    assert_eq!(
        marks(&w, Table::SubscriptionItems, "si_DT7cB")
            .await
            .as_deref(),
        Some("1|webhook|evt_DT7cKid002")
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn an_invoice_line_removed_upstream_is_tombstoned_by_the_next_complete_fetch() {
    let w = world!("fetch_lines_removed");
    connect(&w).await;
    let both = invoice_with(&["il_DT7cA", "il_DT7cB"]);
    refetch(&w, StripeObjectKind::Invoice, &both, "evt_DT7cLin001").await;
    let live = |w| live_children(w, Table::InvoiceLines, "invoice_id", "in_DT7cKids01");
    assert_eq!(live(&w).await, ["il_DT7cA", "il_DT7cB"]);
    advance(&w, 5);
    let one = invoice_with(&["il_DT7cB"]);
    refetch(&w, StripeObjectKind::Invoice, &one, "evt_DT7cLin002").await;
    assert_eq!(live(&w).await, ["il_DT7cB"], "the removed line is retired");
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn an_interrupted_pagination_retires_no_child() {
    let w = world!("fetch_items_interrupted");
    connect(&w).await;
    let live = |w| {
        live_children(
            w,
            Table::SubscriptionItems,
            "subscription_id",
            "sub_DT7cKids01",
        )
    };
    let all = subscription_with(&["si_DT7cA", "si_DT7cB", "si_DT7cC"]);
    refetch(&w, StripeObjectKind::Subscription, &all, "evt_DT7cInt001").await;
    assert_eq!(live(&w).await.len(), 3);
    // Now the first page names only the first item, and the page behind it fails.
    advance(&w, 5);
    w.stripe.set_embedded_page(1);
    w.stripe
        .fail_next_page(StripeApiError::Transient("down".to_owned()), 1);
    let two = subscription_with(&["si_DT7cA", "si_DT7cB"]);
    w.stripe.insert(StripeObjectKind::Subscription, two.clone());
    deliver(
        &w,
        &event_of(&w, "evt_DT7cInt002", "customer.subscription.updated", &two),
        webhook("evt_DT7cInt002"),
    )
    .await;
    advance(&w, 11);
    w.run_jobs(false).await;
    assert_eq!(live(&w).await.len(), 3, "a partial list retires nothing");
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_rejected_key_on_fetch_pauses_the_source_and_keeps_the_request() {
    let w = world!("fetch_auth");
    connect(&w).await;
    let id = "in_DT7cAcme01";
    w.stripe.insert(StripeObjectKind::Invoice, invoice(id, 1));
    w.stripe.fail_next(None, StripeApiError::InvalidGrant, 1);
    deliver(
        &w,
        &event_of(&w, "evt_DT7cAuth0001", "invoice.created", &invoice(id, 1)),
        webhook("a"),
    )
    .await;
    advance(&w, 11);
    w.run_jobs(false).await;
    let status: String = sqlx::query_scalar("SELECT status FROM revenue.source")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "invalid_credentials");
    assert_eq!(row_count(&w, Table::Invoices, id).await, 0);
    let gens = generations(&w).await;
    assert_eq!(gens[&("invoice".to_owned(), id.to_owned())], (1, 0));
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_failing_fetch_is_marked_and_a_served_one_is_cleared() {
    let w = world!("fetch_marked");
    connect(&w).await;
    let id = "in_DT7cAcme01";
    w.stripe.insert(StripeObjectKind::Invoice, invoice(id, 1));
    w.stripe.fail_next(
        None,
        StripeApiError::Transient("upstream down".to_owned()),
        1,
    );
    deliver(
        &w,
        &event_of(&w, "evt_DT7cMark0001", "invoice.created", &invoice(id, 1)),
        webhook("a"),
    )
    .await;
    advance(&w, 11);
    w.run_jobs(false).await;
    let failing: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM revenue.fetch_request WHERE first_failed_at IS NOT NULL AND served_gen < requested_gen",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(failing, 1, "the failed fetch is marked");

    w.run_jobs(true).await;
    assert_eq!(row_count(&w, Table::Invoices, id).await, 1);
    let failing: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM revenue.fetch_request WHERE first_failed_at IS NOT NULL",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(failing, 0, "serving the request clears the mark");
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_fetched_charge_brings_its_refunds_and_expanded_balance_transaction() {
    let w = world!("fetch_charge");
    connect(&w).await;
    w.stripe.insert(
        StripeObjectKind::Charge,
        json!({"id": "ch_DT7cAcme01", "object": "charge", "created": 1_790_000_000,
               "customer": "cus_DT7cAcme01", "amount": 5000, "currency": "usd", "status": "succeeded",
               "balance_transaction": {"id": "txn_DT7cAcme01", "object": "balance_transaction",
                                       "amount": 5000, "fee": 175, "net": 4825, "currency": "usd",
                                       "type": "charge", "created": 1_790_000_000}}),
    );
    w.stripe.insert(
        StripeObjectKind::Refund,
        json!({"id": "re_DT7cAcme01", "object": "refund", "created": 1_790_000_100,
               "charge": "ch_DT7cAcme01", "amount": 500, "currency": "usd", "status": "succeeded"}),
    );
    let e = event_of(
        &w,
        "evt_DT7cCharge01",
        "charge.refunded",
        &json!({"id": "ch_DT7cAcme01", "object": "charge", "customer": "cus_DT7cAcme01"}),
    );
    deliver(&w, &e, webhook("a")).await;
    advance(&w, 11);
    w.run_jobs(false).await;
    assert_eq!(row_count(&w, Table::Charges, "ch_DT7cAcme01").await, 1);
    assert_eq!(row_count(&w, Table::Refunds, "re_DT7cAcme01").await, 1);
    assert_eq!(
        row_count(&w, Table::BalanceTransactions, "txn_DT7cAcme01").await,
        1
    );
    let expanded = w
        .stripe
        .calls()
        .iter()
        .any(|c| c.op == "retrieve" && c.kind == Some(StripeObjectKind::Charge));
    assert!(expanded);
    w.test.close().await.unwrap();
}

// ---- the property ---------------------------------------------------------------------------

/// A deterministic shuffle (xorshift), so a failing case replays from its seed.
fn shuffle<T>(items: &mut [T], mut seed: u64) {
    seed |= 1;
    for i in (1..items.len()).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        items.swap(i, usize::try_from(seed % (i as u64 + 1)).unwrap());
    }
}

static CASE: AtomicU32 = AtomicU32::new(0);

/// One scripted history: three objects change three times; after each change the events of every
/// version so far are (re)delivered in a shuffled order, with duplicates, and the jobs run at the
/// points the case says. The latest raw row of every object ends equal to the fake's final state.
async fn scenario(w: &World, steps: &[(u64, bool)]) {
    let case = CASE.fetch_add(1, Ordering::SeqCst);
    let objects = [
        (
            StripeObjectKind::Customer,
            Table::Customers,
            format!("cus_DT7cProp{case}"),
            "customer",
            "customer.updated",
        ),
        (
            StripeObjectKind::Invoice,
            Table::Invoices,
            format!("in_DT7cProp{case}"),
            "invoice",
            "invoice.updated",
        ),
        (
            StripeObjectKind::Subscription,
            Table::Subscriptions,
            format!("sub_DT7cProp{case}"),
            "subscription",
            "customer.subscription.updated",
        ),
    ];
    let versioned = |object: &str, id: &str, version: usize| {
        json!({"id": id, "object": object, "created": 1_790_000_000, "customer": "cus_DT7cAcme01",
               "status": "active", "description": format!("v{version}")})
    };
    let mut delivered: Vec<Value> = Vec::new();
    for (step, (seed, run_now)) in steps.iter().enumerate() {
        let version = step + 1;
        for (kind, _, id, object, event_type) in &objects {
            w.stripe.insert(*kind, versioned(object, id, version));
            delivered.push(event_of(
                w,
                &format!("evt_DT7cProp{case}{object}{version}"),
                event_type,
                &versioned(object, id, version),
            ));
        }
        // Everything so far, again, in another order, some of it twice.
        let mut round = delivered.clone();
        round.extend(delivered.iter().step_by(2).cloned());
        shuffle(&mut round, *seed);
        for event in &round {
            deliver(w, event, webhook("p")).await;
        }
        advance(w, 3);
        if *run_now {
            advance(w, 11);
            w.run_jobs(false).await;
        }
    }
    advance(w, 11);
    w.run_jobs(false).await;
    let last = steps.len();
    for (_, table, id, _, _) in &objects {
        let payload = latest(w, *table, id)
            .await
            .unwrap_or_else(|| panic!("{id} was never written"));
        assert_eq!(payload["description"], format!("v{last}"), "{id}");
    }
}

#[test]
fn shuffled_and_duplicated_deliveries_end_at_the_latest_state() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let Some(w) = runtime.block_on(async {
        let w = World::with_clickhouse("fetch_prop").await?;
        connect(&w).await;
        Some(w)
    }) else {
        return;
    };
    let mut runner = TestRunner::new(Config {
        cases: 12,
        failure_persistence: None,
        ..Config::default()
    });
    runner
        .run(
            &proptest::collection::vec((any::<u64>(), any::<bool>()), 3),
            |steps| {
                runtime.block_on(scenario(&w, &steps));
                Ok(())
            },
        )
        .unwrap();
    runtime.block_on(async { w.test.close().await.unwrap() });
}

// ---- price expansions (CP0) -----------------------------------------------------------------

const PRICES: &str =
    include_str!("../../../../../services/integrations/stripe/fixtures/acacia/prices.json");

fn catalog_price(id: &str) -> Value {
    fixture(PRICES).into_iter().find(|p| p["id"] == id).unwrap()
}

/// Delivers a `price.updated` event for the price and runs the fetch it asks for.
async fn fetch_price(w: &World, price: &Value, event: &str) {
    deliver(
        w,
        &event_of(w, event, "price.updated", price),
        webhook(event),
    )
    .await;
    advance(w, 11);
    w.run_jobs(false).await;
}

fn price_retrievals(w: &World) -> Vec<Vec<String>> {
    w.stripe
        .calls()
        .iter()
        .filter(|c| c.op == "retrieve" && c.kind == Some(StripeObjectKind::Price))
        .map(|c| c.expand.clone())
        .collect()
}

#[tokio::test]
async fn a_price_fetch_asks_for_tiers_and_currency_options() {
    let w = world!("fetch_price_expand");
    connect(&w).await;
    let price = catalog_price("price_DT7aFixture0005");
    w.stripe.insert(StripeObjectKind::Price, price.clone());
    fetch_price(&w, &price, "evt_DT7cPriceExp01").await;
    // A per-unit price needs no second retrieve.
    assert_eq!(
        price_retrievals(&w),
        [["tiers", "currency_options"].map(str::to_owned).to_vec()]
    );
    let stored = latest(&w, Table::Prices, "price_DT7aFixture0005")
        .await
        .unwrap();
    assert_eq!(stored["currency_options"]["eur"]["unit_amount"], 5400);
    // Other kinds ask for what they did before.
    w.stripe
        .insert(StripeObjectKind::Invoice, invoice("in_DT7cAcme01", 1));
    deliver(
        &w,
        &event_of(
            &w,
            "evt_DT7cInvExp01",
            "invoice.created",
            &invoice("in_DT7cAcme01", 1),
        ),
        webhook("inv"),
    )
    .await;
    advance(&w, 11);
    w.run_jobs(false).await;
    assert!(w.stripe.calls().iter().any(|c| c.op == "retrieve"
        && c.kind == Some(StripeObjectKind::Invoice)
        && c.expand.is_empty()));
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_tiered_price_discovers_the_nested_tiers_of_every_listed_currency() {
    let w = world!("fetch_price_tiers");
    connect(&w).await;
    let price = catalog_price("price_DT7aFixture0006");
    w.stripe.insert(StripeObjectKind::Price, price.clone());
    fetch_price(&w, &price, "evt_DT7cPriceTier1").await;
    let asked = price_retrievals(&w);
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert_eq!(asked[0], ["tiers", "currency_options"]);
    assert_eq!(
        asked[1],
        [
            "tiers",
            "currency_options",
            "currency_options.eur.tiers",
            "currency_options.gbp.tiers"
        ]
    );
    // The eur tiers carry the eur amounts, which differ from the usd ones.
    let stored = latest(&w, Table::Prices, "price_DT7aFixture0006")
        .await
        .unwrap();
    assert_eq!(stored["tiers"][0]["unit_amount"], 900);
    assert_eq!(
        stored["currency_options"]["eur"]["tiers"][0]["unit_amount"],
        800
    );
    assert_eq!(
        stored["currency_options"]["gbp"]["tiers"][0]["unit_amount"],
        700
    );
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_eur_source_still_gets_the_tiers_of_a_usd_option() {
    let w = world!("fetch_price_usd_option");
    connect(&w).await;
    sqlx::query("UPDATE revenue.source SET currency = 'eur'")
        .execute(w.test.admin())
        .await
        .unwrap();
    let mut price = catalog_price("price_DT7aFixture0006");
    // A EUR price that lists a USD option (the codes come from the price, not from the source).
    price["id"] = json!("price_DT7cEurBase01");
    price["currency"] = json!("eur");
    let options = price["currency_options"].as_object_mut().unwrap();
    let eur = options.remove("eur").unwrap();
    options.remove("gbp");
    options.insert("usd".to_owned(), eur);
    w.stripe.insert(StripeObjectKind::Price, price.clone());
    fetch_price(&w, &price, "evt_DT7cPriceUsd01").await;
    let stored = latest(&w, Table::Prices, "price_DT7cEurBase01")
        .await
        .unwrap();
    assert_eq!(
        stored["currency_options"]["usd"]["tiers"][0]["unit_amount"],
        800
    );
    assert!(price_retrievals(&w)[1].contains(&"currency_options.usd.tiers".to_owned()));
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn an_archived_price_is_stored_as_inactive_by_the_next_fetch() {
    let w = world!("fetch_price_archived");
    connect(&w).await;
    let mut price = catalog_price("price_DT7aFixture0005");
    w.stripe.insert(StripeObjectKind::Price, price.clone());
    fetch_price(&w, &price, "evt_DT7cArch0001").await;
    assert_eq!(
        latest(&w, Table::Prices, "price_DT7aFixture0005")
            .await
            .unwrap()["active"],
        true
    );
    price["active"] = json!(false);
    w.stripe.insert(StripeObjectKind::Price, price.clone());
    fetch_price(&w, &price, "evt_DT7cArch0002").await;
    assert_eq!(
        latest(&w, Table::Prices, "price_DT7aFixture0005")
            .await
            .unwrap()["active"],
        false
    );
    w.test.close().await.unwrap();
}
