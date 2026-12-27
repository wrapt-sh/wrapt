//! The raw archive, crypto-shredding and replay (plan DT7c D8, task D6) against the in-memory
//! archive and key wrapper, a real Postgres and the lane ClickHouse. Needs
//! `WRAPT_TEST_CLICKHOUSE_*` (the tests skip without it, and fail under `CI`).

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_integrations_api::stripe::StripeObjectKind;
use wrapt_revenue::raw::Table;
use wrapt_revenue::{ArchiveLine, KeyWrapper};
use wrapt_revenue_api::{ReplaySource, RevenueAdmin};

use crate::fetch::{advance, connect, deliver, event_of, invoice as bare_invoice, webhook};
use crate::support::{World, admin};

pub(crate) const CUS: &str = "cus_DT7cAcme01";
const EMAIL: &str = "ana@acme.example";
const NAME: &str = "Ana Example";

pub(crate) fn customer(version: u32) -> Value {
    json!({"id": CUS, "object": "customer", "created": 1_790_000_000,
           "email": EMAIL, "name": NAME, "phone": "+44 20 7946 0000",
           "address": {"city": "Leeds", "country": "GB"},
           "description": format!("v{version}"), "metadata": {}})
}

pub(crate) fn invoice(id: &str, version: u32) -> Value {
    let mut invoice = bare_invoice(id, version);
    invoice["customer_email"] = json!(EMAIL);
    invoice["customer_name"] = json!(NAME);
    invoice["customer_address"] = json!({"city": "Leeds"});
    invoice
}

macro_rules! world_inner {
    ($name:literal) => {
        match World::with_clickhouse($name).await {
            Some(w) => w,
            None => return,
        }
    };
}
pub(crate) use world_inner as world;

/// Delivers the customer and an invoice by webhook and lets the fetch jobs write them.
pub(crate) async fn ingest(w: &World, version: u32) {
    w.stripe
        .insert(StripeObjectKind::Customer, customer(version));
    w.stripe
        .insert(StripeObjectKind::Invoice, invoice("in_DT7cAcme01", version));
    let id = format!("evt_DT7cArc{version:04}");
    for (suffix, kind, object) in [
        ("c", "customer.updated", customer(version)),
        ("i", "invoice.updated", invoice("in_DT7cAcme01", version)),
    ] {
        let event = event_of(w, &format!("{id}{suffix}"), kind, &object);
        deliver(w, &event, webhook(&format!("{id}{suffix}"))).await;
    }
    w.run_jobs(true).await;
}

pub(crate) async fn source(w: &World) -> (Uuid, String) {
    sqlx::query_as("SELECT id, key FROM revenue.source")
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

async fn outbox(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM revenue.archive_outbox")
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

pub(crate) async fn flush(w: &World) -> usize {
    wrapt_revenue::service(w.deps.clone())
        .flush_archive(&w.system_cx())
        .await
        .unwrap()
}

/// Every line of every archive object of a kind, in key order.
pub(crate) async fn lines(w: &World, kind: &str) -> Vec<ArchiveLine> {
    let mut out = Vec::new();
    for key in w.archive.keys() {
        if key
            .rsplit('/')
            .next()
            .unwrap()
            .starts_with(&format!("{kind}-"))
        {
            out.extend(wrapt_revenue::read_object(&w.archive, &key).await.unwrap());
        }
    }
    out
}

/// One JSON object per raw row, ordered, with the payload parsed and the replay mark dropped.
async fn snapshot(w: &World) -> Vec<(String, Vec<Value>)> {
    let ch = w.ch.as_ref().unwrap();
    let mut out = Vec::new();
    for table in Table::ALL {
        let rows = ch
            .strings(&format!(
                "SELECT formatRowNoNewline('JSONEachRow', *) FROM {}.{} ORDER BY id, _fetched_at",
                ch.raw(),
                table.name()
            ))
            .await;
        let rows = rows
            .iter()
            .map(|r| {
                let mut row: Value = serde_json::from_str(r).unwrap();
                row.as_object_mut().unwrap().remove("_fetch_reason");
                let payload: Value =
                    serde_json::from_str(row["payload"].as_str().unwrap()).unwrap();
                row["payload"] = payload;
                row
            })
            .collect();
        out.push((table.name().to_owned(), rows));
    }
    out
}

async fn truncate_raw(w: &World) {
    let ch = w.ch.as_ref().unwrap();
    for table in Table::ALL {
        ch.handle
            .client()
            .query_raw(&format!("TRUNCATE TABLE {}.{}", ch.raw(), table.name()))
            .execute()
            .await
            .unwrap();
    }
}

async fn replay_all(w: &World) {
    let (_, key) = source(w).await;
    let cx = w.cx(admin(&[DataClass::Revenue]));
    wrapt_revenue::service(w.deps.clone())
        .replay_source(
            &cx,
            &key,
            ReplaySource {
                from: "2000-01-01T00:00:00Z".parse().unwrap(),
                to: "2100-01-01T00:00:00Z".parse().unwrap(),
            },
        )
        .await
        .unwrap();
    w.run_jobs(false).await;
}

#[tokio::test]
async fn the_flush_writes_one_zstd_object_per_source_kind_and_minute_and_deletes_the_rows() {
    let w = world!("archive_flush");
    connect(&w).await;
    ingest(&w, 1).await;
    // A customer, an invoice and two event bodies are queued, none written yet.
    assert!(outbox(&w).await >= 4);
    assert!(w.archive.keys().is_empty());
    assert!(flush(&w).await >= 4);
    assert_eq!(outbox(&w).await, 0);
    let (_, key) = source(&w).await;
    let mut kinds: Vec<String> = w
        .archive
        .keys()
        .iter()
        .map(|k| {
            let file = k.rsplit('/').next().unwrap();
            assert!(file.ends_with(".ndjson.zst"), "{k}");
            assert!(
                k.starts_with(&format!("stripe/{key}/2026/"))
                    || k.starts_with(&format!("stripe/{key}/20")),
                "{k}"
            );
            file.split('-').next().unwrap().to_owned()
        })
        .collect();
    kinds.sort();
    assert_eq!(kinds, ["customers", "events", "invoices"]);
    // The next minute's lines are a second object of the kind.
    advance(&w, 61);
    ingest(&w, 2).await;
    assert!(flush(&w).await >= 4);
    let customers = w
        .archive
        .keys()
        .into_iter()
        .filter(|k| k.rsplit('/').next().unwrap().starts_with("customers-"))
        .count();
    assert_eq!(customers, 2);
    assert_eq!(flush(&w).await, 0, "nothing is left to write");
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn a_failed_archive_write_keeps_the_rows_queued() {
    let w = world!("archive_flush_fail");
    connect(&w).await;
    ingest(&w, 1).await;
    let queued = outbox(&w).await;
    w.archive.fail_writes(true);
    let cx = w.system_cx();
    // The upload task keeps retrying; the run ends with its short budget and the claim stays.
    let quick = wrapt_revenue::FlushTiming {
        budget: std::time::Duration::from_millis(500),
        renew_every: std::time::Duration::from_millis(100),
        retry_min: std::time::Duration::from_millis(50),
        retry_max: std::time::Duration::from_millis(200),
        ..wrapt_revenue::FlushTiming::default()
    };
    assert!(
        wrapt_revenue::service(w.deps.clone())
            .flush_archive_with(&cx, quick)
            .await
            .is_err()
    );
    assert_eq!(outbox(&w).await, queued);
    w.archive.fail_writes(false);
    // The task's own retry writes the objects once the store works again (the claim design,
    // audit P4); no lease has to expire.
    let mut left = queued;
    for _ in 0..100 {
        left = outbox(&w).await;
        if left == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(left, 0, "the retry did not archive the rows");
    assert_eq!(flush(&w).await, 0);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn archived_lines_carry_no_plaintext_pii_and_pii_opens_with_the_customers_key() {
    let w = world!("archive_pii");
    connect(&w).await;
    ingest(&w, 1).await;
    flush(&w).await;
    // No object holds a personal value in the clear, in any kind (event bodies included).
    for key in w.archive.keys() {
        let plain = zstd::stream::decode_all(w.archive.bytes(&key).unwrap().as_slice()).unwrap();
        let text = String::from_utf8(plain).unwrap();
        for secret in [EMAIL, NAME, "Leeds", "7946"] {
            assert!(!text.contains(secret), "{key} holds {secret}");
        }
    }
    let customers = lines(&w, "customers").await;
    assert_eq!(customers.len(), 1);
    let line = &customers[0];
    assert_eq!(line.id, CUS);
    assert_eq!(line.customer_id, CUS);
    assert_eq!(line.reason, "webhook");
    assert_eq!(line.payload["description"], "v1");
    assert!(line.payload.get("email").is_none());
    let sealed = line.pii.as_ref().expect("sealed fields");
    assert_eq!(sealed.fields, ["address", "email", "name", "phone"]);
    // The customer's own key opens them.
    let (source_id, key) = source(&w).await;
    let (key_ref, blob): (String, Vec<u8>) = sqlx::query_as(
        "SELECT key_ref, wrapped_key FROM revenue.pii_key WHERE stripe_customer_id = $1",
    )
    .bind(CUS)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    let aad = format!("harness.revenue.pii_key|{source_id}|{CUS}").into_bytes();
    let dek = w.keys.unwrap(&key_ref, &blob, &aad).await.unwrap();
    let line_aad = format!("harness.revenue.pii|{key}|{CUS}|customers|{CUS}").into_bytes();
    let fields = wrapt_revenue::open_fields(&dek, &line_aad, sealed).unwrap();
    assert_eq!(fields["email"], EMAIL);
    assert_eq!(fields["name"], NAME);
    assert_eq!(fields["address"]["city"], "Leeds");
    // Moved to another object, the ciphertext does not authenticate.
    let other = format!("harness.revenue.pii|{key}|{CUS}|customers|cus_other").into_bytes();
    assert!(wrapt_revenue::open_fields(&dek, &other, sealed).is_err());
    // The invoice's personal fields are sealed under the same customer key; its amounts stay.
    let invoices = lines(&w, "invoices").await;
    assert_eq!(invoices[0].payload["total"], 1000);
    assert!(invoices[0].payload.get("customer_email").is_none());
    assert!(invoices[0].pii.is_some());
    // One key per customer, created once; the raw ClickHouse row keeps the full payload.
    assert_eq!(w.keys.wraps(), 1);
    let ch = w.ch.as_ref().unwrap();
    let payload = ch
        .strings(&format!(
            "SELECT payload FROM {}.stripe_customers WHERE id = '{CUS}'",
            ch.raw()
        ))
        .await;
    assert!(payload[0].contains(EMAIL));
    // The event body is archived with the object's personal fields sealed too.
    let events = lines(&w, "events").await;
    assert!(events.len() >= 2);
    let body = events
        .iter()
        .find(|e| e.payload["type"] == "customer.updated")
        .unwrap();
    assert_eq!(body.object_type, "event");
    assert_eq!(body.payload["data"]["object"]["id"], CUS);
    assert!(body.payload["data"]["object"].get("email").is_none());
    assert!(body.pii.is_some());
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn replay_restores_the_raw_rows_equal_to_the_originals() {
    let w = world!("archive_replay");
    connect(&w).await;
    ingest(&w, 1).await;
    advance(&w, 120);
    ingest(&w, 2).await;
    flush(&w).await;
    let before = snapshot(&w).await;
    assert!(before.iter().map(|(_, r)| r.len()).sum::<usize>() >= 4);
    truncate_raw(&w).await;
    assert_eq!(
        snapshot(&w)
            .await
            .iter()
            .map(|(_, r)| r.len())
            .sum::<usize>(),
        0
    );
    replay_all(&w).await;
    assert_eq!(snapshot(&w).await, before);
    let ch = w.ch.as_ref().unwrap();
    let reasons = ch
        .strings(&format!(
            "SELECT DISTINCT _fetch_reason FROM {}.stripe_customers",
            ch.raw()
        ))
        .await;
    assert_eq!(reasons, ["replay"]);
    // Replaying does not archive what it reads: the outbox stays empty.
    assert_eq!(outbox(&w).await, 0);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn after_the_key_is_deleted_replay_writes_pseudonyms_never_plaintext() {
    let w = world!("archive_replay_shred");
    connect(&w).await;
    ingest(&w, 1).await;
    flush(&w).await;
    sqlx::query("DELETE FROM revenue.pii_key")
        .execute(w.test.admin())
        .await
        .unwrap();
    truncate_raw(&w).await;
    replay_all(&w).await;
    let ch = w.ch.as_ref().unwrap();
    for table in ["stripe_customers", "stripe_invoices"] {
        for row in ch
            .strings(&format!("SELECT payload FROM {}.{table}", ch.raw()))
            .await
        {
            for secret in [EMAIL, NAME, "Leeds", "7946"] {
                assert!(!row.contains(secret), "{table} holds {secret}");
            }
            assert!(row.contains("erased:"), "{table}: {row}");
        }
    }
    let typed = ch
        .strings(&format!(
            "SELECT concat(email, '|', name) FROM {}.stripe_customers",
            ch.raw()
        ))
        .await;
    assert!(typed[0].starts_with("erased:") && !typed[0].contains(EMAIL));
    // The monetary fields are still there.
    let total = ch
        .count(&format!(
            "SELECT toUInt64(total) FROM {}.stripe_invoices WHERE id = 'in_DT7cAcme01'",
            ch.raw()
        ))
        .await;
    assert_eq!(total, 1000);
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn replay_is_for_revenue_admins_and_needs_a_window() {
    let w = world!("archive_replay_auth");
    connect(&w).await;
    let (_, key) = source(&w).await;
    let service = wrapt_revenue::service(w.deps.clone());
    let window = ReplaySource {
        from: "2026-01-01T00:00:00Z".parse().unwrap(),
        to: "2026-01-02T00:00:00Z".parse().unwrap(),
    };
    let member = w.cx(crate::support::member(&[DataClass::Revenue]));
    assert!(
        service
            .replay_source(&member, &key, window.clone())
            .await
            .is_err()
    );
    let admin = w.cx(admin(&[DataClass::Revenue]));
    let backwards = ReplaySource {
        from: window.to,
        to: window.from,
    };
    assert!(
        service
            .replay_source(&admin, &key, backwards)
            .await
            .is_err()
    );
    assert!(
        service
            .replay_source(&admin, "nope_source", window)
            .await
            .is_err()
    );
    w.test.close().await.unwrap();
}
