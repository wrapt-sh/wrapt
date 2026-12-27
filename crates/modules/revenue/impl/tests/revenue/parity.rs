//! The raw writer against the SQL loaders of DT7b's synthetic seed (plan DT7c D8, task D2): the
//! same seed loaded through the loaders into one database and through the Rust writer into
//! another gives identical rows per table, apart from `_fetch_reason` and `_event_id`. Plus the
//! provenance columns per fetch reason, the 60 s write bound and the dirty flag. Needs
//! `WRAPT_TEST_CLICKHOUSE_*` (the ClickHouse tests skip without it, and fail under `CI`).

use bytes::Bytes;
use serde::Deserialize;
use serde_json::value::RawValue;
use wrapt_revenue::raw::columns::{FetchReason, Provenance, Table, extract, invoice_line};
use wrapt_revenue::raw::{RawRow, SourceRef, WriteError};

use crate::support::{World, clickhouse};

macro_rules! seed {
    ($table:literal) => {
        (
            $table,
            include_str!(concat!("../../../dbt/synthetic/load/", $table, ".sql")),
            include_str!(concat!("../../../dbt/synthetic/stripe/", $table, ".ndjson")),
        )
    };
}

/// Table, SQL loader, ndjson envelopes. Credit notes and checkout sessions have no seed.
const SEED: [(&str, &str, &str); 10] = [
    seed!("stripe_customers"),
    seed!("stripe_products"),
    seed!("stripe_prices"),
    seed!("stripe_subscriptions"),
    seed!("stripe_subscription_items"),
    seed!("stripe_invoices"),
    seed!("stripe_invoice_lines"),
    seed!("stripe_charges"),
    seed!("stripe_refunds"),
    seed!("stripe_balance_transactions"),
];

#[derive(Deserialize)]
struct Envelope<'a> {
    fetched_at: String,
    #[serde(borrow)]
    object: &'a RawValue,
    invoice_id: Option<String>,
    customer_id: Option<String>,
    line_order: Option<u32>,
}

fn table_of(name: &str) -> Table {
    Table::ALL
        .into_iter()
        .find(|t| t.name() == name)
        .expect("a raw table")
}

fn fetched_ms(text: &str) -> i64 {
    let civil: jiff::civil::DateTime = text.replace(' ', "T").parse().unwrap();
    civil
        .to_zoned(jiff::tz::TimeZone::UTC)
        .unwrap()
        .timestamp()
        .as_millisecond()
}

fn rows_of(table: &str, data: &str) -> Vec<RawRow> {
    data.lines()
        .map(|line| {
            let envelope: Envelope<'_> = serde_json::from_str(line).unwrap();
            let prov = Provenance {
                fetched_at_ms: fetched_ms(&envelope.fetched_at),
                // Replay is exempt from the 60 s write bound; the comparison ignores the reason.
                reason: FetchReason::Replay,
                event_id: String::new(),
                api_version: "2024-11-20.acacia".to_owned(),
            };
            let payload = envelope.object.get();
            if table == "stripe_invoice_lines" {
                invoice_line(
                    "demo",
                    payload,
                    envelope.invoice_id.as_deref().unwrap(),
                    envelope.customer_id.as_deref().unwrap(),
                    envelope.line_order.unwrap(),
                    &prov,
                )
                .unwrap()
            } else {
                extract(table_of(table), "demo", payload, &prov, false).unwrap()
            }
        })
        .collect()
}

async fn dump(ch: &crate::support::Ch, table: &str) -> Vec<String> {
    ch.strings(&format!(
        "SELECT formatRow('JSONEachRow', * EXCEPT (_fetch_reason, _event_id)) FROM {}.{table} ORDER BY id, _fetched_at, payload",
        ch.raw()
    ))
    .await
}

#[tokio::test]
async fn the_rust_writer_and_the_sql_loaders_produce_identical_rows_for_the_seed() {
    let Some(w) = World::with_clickhouse("parity-writer").await else {
        return;
    };
    let Some(loaded) = clickhouse("parity-loaders").await else {
        return;
    };
    let written = w.ch.as_ref().unwrap();
    let demo = w.bare_source("demo").await;

    for (table, loader, data) in SEED {
        // A: the documented SQL loader, data on the request body.
        let sql = loader.replace("${revenue_raw}", &loaded.raw());
        let mut insert = loaded.handle.client().insert_formatted_with(sql);
        insert.send(Bytes::from(data.to_owned())).await.unwrap();
        insert.end().await.unwrap();

        // B: the Rust writer, in batches as a backfill would send them.
        let rows = rows_of(table, data);
        let source = SourceRef {
            id: demo.id,
            key: demo.key.clone(),
        };
        for batch in rows.chunks(250) {
            w.deps
                .writer()
                .write(&w.system_cx(), &source, batch.to_vec())
                .await
                .unwrap();
        }

        let (a, b) = (dump(&loaded, table).await, dump(written, table).await);
        assert_eq!(
            a.len(),
            data.lines().count(),
            "{table}: every envelope loaded"
        );
        assert!(!a.is_empty(), "{table}");
        assert_eq!(a, b, "{table}: the writer drifted from the loader");
    }
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn provenance_follows_the_fetch_reason_and_the_write_marks_the_environment_dirty() {
    let Some(w) = World::with_clickhouse("provenance").await else {
        return;
    };
    let ch = w.ch.as_ref().unwrap();
    let source = w.bare_source("toucan").await;
    let now_ms = w.clock_now().as_jiff().as_millisecond();
    let customer = |n: usize| {
        format!(
            r#"{{"id":"cus_DT7cReason{n:02}","object":"customer","created":1790000000,"email":"person{n}@acme.example","name":"Acme {n}"}}"#
        )
    };
    let reasons = [
        (FetchReason::Backfill, ""),
        (FetchReason::Webhook, "evt_DT7cOne"),
        (FetchReason::EventsPull, "evt_DT7cTwo"),
        (FetchReason::Drift, ""),
        (FetchReason::Replay, ""),
    ];
    for (n, (reason, event_id)) in reasons.into_iter().enumerate() {
        let prov = Provenance {
            fetched_at_ms: now_ms - 1_500,
            reason,
            event_id: event_id.to_owned(),
            api_version: "2024-11-20.acacia".to_owned(),
        };
        let row = extract(Table::Customers, "toucan", &customer(n), &prov, false).unwrap();
        w.deps
            .writer()
            .write(&w.system_cx(), &source, vec![row])
            .await
            .unwrap();
    }
    let rows = ch
        .strings(&format!(
            "SELECT concat(source_id, '|', id, '|', _fetch_reason, '|', _event_id, '|', _api_version, '|', toString(toUnixTimestamp64Milli(_fetched_at))) FROM {}.stripe_customers ORDER BY id",
            ch.raw()
        ))
        .await;
    let at = now_ms - 1_500;
    assert_eq!(
        rows,
        [
            format!("toucan|cus_DT7cReason00|backfill||2024-11-20.acacia|{at}"),
            format!("toucan|cus_DT7cReason01|webhook|evt_DT7cOne|2024-11-20.acacia|{at}"),
            format!("toucan|cus_DT7cReason02|events_pull|evt_DT7cTwo|2024-11-20.acacia|{at}"),
            format!("toucan|cus_DT7cReason03|drift||2024-11-20.acacia|{at}"),
            format!("toucan|cus_DT7cReason04|replay||2024-11-20.acacia|{at}"),
        ]
    );
    // Typed columns come from the payload; the payload is stored as sent.
    let typed = ch
        .strings(&format!(
            "SELECT concat(email, '|', name, '|', toString(toUnixTimestamp(created_ts)), '|', toString(deleted), '|', payload) FROM {}.stripe_customers WHERE id = 'cus_DT7cReason01'",
            ch.raw()
        ))
        .await;
    assert_eq!(
        typed,
        [format!(
            "person1@acme.example|Acme 1|1790000000|0|{}",
            customer(1)
        )]
    );
    // The first write marked the environment dirty at the moment it happened.
    let dirty: String = sqlx::query_scalar("SELECT dirty_since::text FROM revenue.build_state")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert!(dirty.starts_with("2026-10-20 13:06:11"), "{dirty}");
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_response_older_than_sixty_seconds_is_discarded() {
    let Some(w) = World::with_clickhouse("write-bound").await else {
        return;
    };
    let ch = w.ch.as_ref().unwrap();
    let source = w.bare_source("toucan").await;
    let now_ms = w.clock_now().as_jiff().as_millisecond();
    let row = |age_ms: i64, id: &str| {
        let prov = Provenance {
            fetched_at_ms: now_ms - age_ms,
            reason: FetchReason::Webhook,
            event_id: String::new(),
            api_version: "2024-11-20.acacia".to_owned(),
        };
        extract(
            Table::Products,
            "toucan",
            &format!(r#"{{"id":"{id}","object":"product","name":"Team"}}"#),
            &prov,
            false,
        )
        .unwrap()
    };
    // Exactly at the bound is written; a batch with one older response is refused as a whole.
    w.deps
        .writer()
        .write(
            &w.system_cx(),
            &source,
            vec![row(60_000, "prod_DT7cAtBound")],
        )
        .await
        .unwrap();
    let stale = w
        .deps
        .writer()
        .write(
            &w.system_cx(),
            &source,
            vec![row(1_000, "prod_DT7cFresh"), row(60_001, "prod_DT7cStale")],
        )
        .await
        .unwrap_err();
    assert_eq!(stale, WriteError::Stale);
    let ids = ch
        .strings(&format!(
            "SELECT id FROM {}.stripe_products ORDER BY id",
            ch.raw()
        ))
        .await;
    assert_eq!(ids, ["prod_DT7cAtBound"]);
    w.test.close().await.unwrap();
}

#[test]
fn extraction_follows_clickhouse_json_semantics_for_missing_and_nested_fields() {
    let prov = Provenance {
        fetched_at_ms: 1_790_000_000_000,
        reason: FetchReason::Backfill,
        event_id: String::new(),
        api_version: "2024-11-20.acacia".to_owned(),
    };
    // An expanded customer is not a string: the typed column is empty (as the loader's is).
    let charge = extract(
        Table::Charges,
        "toucan",
        r#"{"id":"ch_DT7cOne","object":"charge","customer":{"id":"cus_DT7cX"},"invoice":null,"amount":4200}"#,
        &prov,
        false,
    )
    .unwrap();
    let RawRow::Charge(charge) = charge else {
        panic!("a charge row")
    };
    assert_eq!(
        (
            charge.customer_id.as_str(),
            charge.invoice_id.as_str(),
            charge.amount,
            charge.currency.as_str()
        ),
        ("", "", 4200, "")
    );
    // Zero or missing timestamps are NULL in the nullable columns, 0 in the others.
    let sub = extract(
        Table::Subscriptions,
        "toucan",
        r#"{"id":"sub_DT7cOne","object":"subscription","customer":"cus_DT7cOne","status":"active","cancel_at":0,"canceled_at":1790000100,"created":1790000000}"#,
        &prov,
        false,
    )
    .unwrap();
    let RawRow::Subscription(sub) = sub else {
        panic!("a subscription row")
    };
    assert_eq!(
        (sub.cancel_at, sub.canceled_at),
        (None, Some(1_790_000_100))
    );
    assert_eq!(sub.current_period_start, 0);
    // The two tables the seed does not cover.
    let note = extract(
        Table::CreditNotes,
        "toucan",
        r#"{"id":"cn_DT7cOne","object":"credit_note","invoice":"in_DT7cOne","customer":"cus_DT7cOne","status":"issued","type":"post_payment","reason":"duplicate","amount":500,"total":500,"currency":"usd","created":1790000000}"#,
        &prov,
        false,
    )
    .unwrap();
    let RawRow::CreditNote(note) = note else {
        panic!("a credit note row")
    };
    assert_eq!(
        (
            note.invoice_id.as_str(),
            note.r#type.as_str(),
            note.total,
            note.created_ts
        ),
        ("in_DT7cOne", "post_payment", 500, 1_790_000_000)
    );
    let session = extract(
        Table::CheckoutSessions,
        "toucan",
        r#"{"id":"cs_DT7cOne","object":"checkout.session","customer":"cus_DT7cOne","client_reference_id":"ws-example-1","subscription":"sub_DT7cOne","status":"complete","mode":"subscription","created":1790000000}"#,
        &prov,
        false,
    )
    .unwrap();
    let RawRow::CheckoutSession(session) = session else {
        panic!("a checkout session row")
    };
    assert_eq!(
        (
            session.client_reference_id.as_str(),
            session.mode.as_str(),
            session.status.as_str()
        ),
        ("ws-example-1", "subscription", "complete")
    );
    // A payload that is not an object is an error, not a row.
    assert!(extract(Table::Customers, "toucan", "[1]", &prov, false).is_err());
    assert!(extract(Table::InvoiceLines, "toucan", "{}", &prov, false).is_err());
}
