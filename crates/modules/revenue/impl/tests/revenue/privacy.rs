//! Revenue's C15 handler (plan DT7c D9, task D7): erasure by pseudonymisation with tombstones,
//! build copies, find and export. Needs `WRAPT_TEST_CLICKHOUSE_*` (the tests skip without it,
//! and fail under `CI`).

use serde_json::Value;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_core::principal::DataClass;
use wrapt_privacy_api::{
    EraseAction, EraseMode, EraseReport, ExportBundle, LegalHolds, PrivacyCtx, PrivacyError,
    PrivacyHandler, SubjectIdentifiers, SubjectKind,
};
use wrapt_revenue::RevenuePrivacy;
use wrapt_revenue::raw::Table;
use wrapt_revenue_api::{BackfillSource, ReplaySource, RevenueAdmin};

use crate::archive::{CUS, customer, flush, ingest, source, world};
use crate::fetch::{advance, connect};
use crate::support::{World, admin, member};

const EMAIL: &str = "ana@acme.example";
const NAME: &str = "Ana Example";
const OTHER: &str = "cus_DT7cOther01";

pub(crate) fn handler(w: &World) -> RevenuePrivacy {
    RevenuePrivacy::new(w.deps.clone())
}

pub(crate) fn pcx(w: &World) -> PrivacyCtx {
    PrivacyCtx::system("revenue", w.clock.clone(), LegalHolds::empty(), None)
}

pub(crate) fn subject(ids: &[&str]) -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    s.stripe_customer_ids = ids.iter().map(|i| (*i).to_owned()).collect();
    s
}

/// Erases and waits for the ClickHouse mutations (the report is `pending` until they finish).
async fn erase(w: &World, ids: &[&str]) -> EraseReport {
    let h = handler(w);
    let first = h
        .erase(&pcx(w), &subject(ids), EraseMode::Pseudonymize)
        .await
        .unwrap();
    let mut report = first.clone();
    for _ in 0..100 {
        if !report.has_pending() {
            return first;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        report = h
            .erase(&pcx(w), &subject(ids), EraseMode::Pseudonymize)
            .await
            .unwrap();
        // A re-run changes nothing.
        assert_eq!(report.total_changed(), 0, "{report:?}");
    }
    panic!("the mutations did not finish: {report:?}");
}

/// Reloads `customer_links_dict` and asks whether it maps the customer.
async fn link_in_dictionary(w: &World) -> bool {
    let ch = w.ch.as_ref().unwrap();
    let db = ch.dbs.get("revenue_dict").unwrap().to_owned();
    ch.handle
        .client()
        .query_raw(&format!(
            "SYSTEM RELOAD DICTIONARY {db}.customer_links_dict"
        ))
        .execute()
        .await
        .unwrap();
    let has = ch
        .strings(&format!(
            "SELECT toString(dictHas('{db}.customer_links_dict', ('{}', '{CUS}')))",
            source(w).await.1
        ))
        .await;
    has == ["1"]
}

async fn count(w: &World, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

/// A published-looking build row for the foreign keys of the ledger.
async fn build_row(w: &World) -> Uuid {
    let id = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_00c0_0b01);
    sqlx::query(
        "INSERT INTO revenue.build (id, number, database, kind, status, trigger, is_current)
         VALUES ($1, 1, 'revenue_b1', 'incremental', 'published', 'test', true)",
    )
    .bind(id)
    .execute(w.test.admin())
    .await
    .unwrap();
    id
}

/// Mapping, ledger and state rows for a customer.
async fn money_rows(w: &World, customer: &str) {
    let (source_id, _) = source(w).await;
    let build = build_row_once(w).await;
    sqlx::query(
        "INSERT INTO revenue.customer_link (id, source_id, stripe_customer_id, account_ref, account_method, company_id, company_key, company_method)
         VALUES ($1, $2, $3, 'acct:DT7c-acme', 'manual', $4, 'C-7', 'manual')",
    )
    .bind(Uuid::now_v7())
    .bind(source_id)
    .bind(customer)
    .bind(Uuid::from_u128(7))
    .execute(w.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO revenue.movement_ledger (source_id, movement_id, stripe_customer_id, kind, mrr_delta_cents, mrr_before_cents, mrr_after_cents, currency, effective_at, content_hash, first_build, last_build)
         VALUES ($1, $2, $3, 'new', 4900, 0, 4900, 'usd', now(), 'h', $4, $4)",
    )
    .bind(source_id)
    .bind(format!("mv_{customer}"))
    .bind(customer)
    .bind(build)
    .execute(w.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO revenue.customer_state (source_id, stripe_customer_id, mrr_cents, status, currency)
         VALUES ($1, $2, 4900, 'paying', 'usd')",
    )
    .bind(source_id)
    .bind(customer)
    .execute(w.test.admin())
    .await
    .unwrap();
}

async fn build_row_once(w: &World) -> Uuid {
    let existing: Option<Uuid> = sqlx::query_scalar("SELECT id FROM revenue.build LIMIT 1")
        .fetch_optional(w.test.admin())
        .await
        .unwrap();
    match existing {
        Some(id) => id,
        None => build_row(w).await,
    }
}

async fn raw_text(
    w: &World,
    select: &str,
    table: &str,
    customer_col: &str,
    id: &str,
) -> Vec<String> {
    let ch = w.ch.as_ref().unwrap();
    ch.strings(&format!(
        "SELECT {select} FROM {}.{table} WHERE {customer_col} = '{id}' ORDER BY _fetched_at",
        ch.raw()
    ))
    .await
}

fn no_plaintext(text: &str) {
    for secret in [EMAIL, NAME, "Leeds", "7946"] {
        assert!(!text.contains(secret), "{secret} survives in {text}");
    }
}

// ---- erase ------------------------------------------------------------------------------------

#[tokio::test]
async fn erase_deletes_the_key_pseudonymises_raw_pii_removes_links_and_keeps_amounts() {
    let w = world!("privacy_erase");
    connect(&w).await;
    ingest(&w, 1).await;
    money_rows(&w, CUS).await;
    assert_eq!(count(&w, "SELECT count(*) FROM revenue.pii_key").await, 1);
    // The link is in the dictionary before the erasure.
    wrapt_revenue::dict::push_all(&w.deps).await.unwrap();
    assert!(link_in_dictionary(&w).await);
    let revision_before: Timestamp =
        sqlx::query_scalar("SELECT revision_at FROM revenue.customer_state")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    let report = erase(&w, &[CUS]).await;
    // The erasure writes no dictionary rows itself: it enqueues the push, which closes the link
    // there with `is_deleted = 1`.
    assert!(
        report
            .entries
            .iter()
            .all(|e| e.store != "clickhouse:revenue_dict.customer_links")
    );
    w.run_jobs(false).await;
    assert!(
        !link_in_dictionary(&w).await,
        "the dictionary still maps the erased customer"
    );
    let deleted = |store: &str| {
        report
            .entries
            .iter()
            .find(|e| e.store == store && e.action == EraseAction::Deleted)
            .map(|e| e.count)
    };
    assert_eq!(deleted("revenue.pii_key"), Some(1));
    assert_eq!(deleted("revenue.customer_link"), Some(1));
    assert!(
        report
            .entries
            .iter()
            .any(|e| e.store == "clickhouse:revenue_raw.stripe_customers"
                && e.action == EraseAction::Pseudonymized
                && e.count == 1)
    );
    assert!(report.entries.iter().any(|e| e.store == "revenue.movement_ledger"
        && matches!(&e.action, EraseAction::Retained { reason } if reason == "financial records")
        && e.count == 1));
    // The key and the links are gone, the tombstone is there.
    assert_eq!(count(&w, "SELECT count(*) FROM revenue.pii_key").await, 0);
    assert_eq!(
        count(&w, "SELECT count(*) FROM revenue.customer_link").await,
        0
    );
    assert_eq!(
        count(&w, "SELECT count(*) FROM revenue.privacy_tombstone").await,
        1
    );
    let mapped = w.events_of("revenue.customer.mapped").await;
    assert_eq!(mapped.len(), 1);
    assert_eq!(mapped[0]["old_account_ref"], "acct:DT7c-acme");
    assert!(mapped[0]["new_account_ref"].is_null() && mapped[0]["new_company_ref"].is_null());
    // The company is named by its CRM id (ADR-0075 section 5), and the unlink is a newer revision
    // of the customer than anything published before it (D15 `as_of`).
    assert_eq!(mapped[0]["old_company_ref"], Uuid::from_u128(7).to_string());
    let revision_after: Timestamp =
        sqlx::query_scalar("SELECT revision_at FROM revenue.customer_state")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert!(revision_after > revision_before);
    assert_eq!(
        mapped[0]["revision_at"]
            .as_str()
            .unwrap()
            .parse::<Timestamp>()
            .unwrap(),
        revision_after
    );
    // The raw rows hold pseudonyms in the typed columns and the payload; amounts and ids stay.
    let typed = raw_text(
        &w,
        "concat(email, '|', name)",
        "stripe_customers",
        "id",
        CUS,
    )
    .await;
    assert!(typed[0].matches("erased:").count() == 2, "{typed:?}");
    for table in ["stripe_customers", "stripe_invoices"] {
        let col = if table == "stripe_customers" {
            "id"
        } else {
            "customer_id"
        };
        for payload in raw_text(&w, "payload", table, col, CUS).await {
            no_plaintext(&payload);
            let v: Value = serde_json::from_str(&payload).unwrap();
            assert!(
                v["email"]
                    .as_str()
                    .or(v["customer_email"].as_str())
                    .unwrap()
                    .starts_with("erased:")
            );
            assert!(v["id"].as_str().is_some());
        }
    }
    let total = raw_text(&w, "toString(total)", "stripe_invoices", "customer_id", CUS).await;
    assert_eq!(total, ["1000"]);
    let description = raw_text(
        &w,
        "JSONExtractString(payload, 'description')",
        "stripe_customers",
        "id",
        CUS,
    )
    .await;
    assert_eq!(description, ["v1"]);
    // Money stays.
    assert_eq!(
        count(&w, "SELECT count(*) FROM revenue.movement_ledger").await,
        1
    );
    assert_eq!(
        count(&w, "SELECT count(*) FROM revenue.customer_state").await,
        1
    );
    w.test.close().await.unwrap();
}

fn checkout_session() -> Value {
    serde_json::json!({"id": "cs_DT7cAcme01", "object": "checkout.session", "created": 1_790_000_000,
        "customer": CUS, "client_reference_id": "ws-example-1", "subscription": "sub_DT7cAcme01",
        "status": "complete", "mode": "subscription", "customer_email": EMAIL,
        "customer_details": {"email": EMAIL, "name": NAME, "phone": "+44 20 7946 0000",
            "address": {"city": "Leeds", "country": "GB"},
            "tax_ids": [{"type": "eu_vat", "value": "DT7C123456"}]},
        "shipping_details": {"name": NAME, "address": {"city": "Leeds"}}})
}

async fn ingest_checkout(w: &World) {
    let session = checkout_session();
    w.stripe.insert(
        wrapt_integrations_api::stripe::StripeObjectKind::CheckoutSession,
        session.clone(),
    );
    let event = crate::fetch::event_of(
        w,
        "evt_DT7cCheckout01",
        "checkout.session.completed",
        &session,
    );
    crate::fetch::deliver(w, &event, crate::fetch::webhook("cs")).await;
    w.run_jobs(true).await;
}

#[tokio::test]
async fn a_checkout_sessions_personal_fields_are_sealed_in_the_archive_and_erased_in_raw() {
    let w = world!("privacy_checkout");
    connect(&w).await;
    ingest(&w, 1).await;
    ingest_checkout(&w).await;
    flush(&w).await;
    // No archive object holds the session's personal values in the clear, event bodies included.
    for key in w.archive.keys() {
        let plain = zstd::stream::decode_all(w.archive.bytes(&key).unwrap().as_slice()).unwrap();
        let text = String::from_utf8(plain).unwrap();
        for secret in [EMAIL, NAME, "Leeds", "7946", "DT7C123456"] {
            assert!(!text.contains(secret), "{key} holds {secret}");
        }
    }
    let sessions = crate::archive::lines(&w, "checkout_sessions").await;
    assert_eq!(sessions.len(), 1);
    assert!(sessions[0].pii.is_some());
    assert!(sessions[0].payload.get("customer_details").is_none());
    assert_eq!(sessions[0].payload["client_reference_id"], "ws-example-1");
    // Raw keeps the object until the customer is erased, then holds pseudonyms.
    let before = raw_text(
        &w,
        "payload",
        "stripe_checkout_sessions",
        "customer_id",
        CUS,
    )
    .await;
    assert!(before[0].contains(EMAIL));
    erase(&w, &[CUS]).await;
    for payload in raw_text(
        &w,
        "payload",
        "stripe_checkout_sessions",
        "customer_id",
        CUS,
    )
    .await
    {
        for secret in [EMAIL, NAME, "Leeds", "7946", "DT7C123456"] {
            assert!(!payload.contains(secret), "{secret} survives in {payload}");
        }
        let v: Value = serde_json::from_str(&payload).unwrap();
        assert!(v["customer_email"].as_str().unwrap().starts_with("erased:"));
        assert!(
            v["customer_details"]
                .as_str()
                .unwrap()
                .starts_with("erased:")
        );
        assert_eq!(v["client_reference_id"], "ws-example-1");
    }
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn erase_by_email_finds_the_customer_and_other_customers_are_untouched() {
    let w = world!("privacy_erase_email");
    connect(&w).await;
    ingest(&w, 1).await;
    // Another customer with an email of its own.
    let mut other = customer(1);
    other["id"] = OTHER.into();
    other["email"] = "bo@other.example".into();
    other["name"] = "Bo Other".into();
    w.stripe.insert(
        wrapt_integrations_api::stripe::StripeObjectKind::Customer,
        other.clone(),
    );
    let event = crate::fetch::event_of(&w, "evt_DT7cOther01", "customer.updated", &other);
    crate::fetch::deliver(&w, &event, crate::fetch::webhook("o")).await;
    w.run_jobs(true).await;
    let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    s.emails = vec!["ANA@acme.example".to_owned()];
    let h = handler(&w);
    h.erase(&pcx(&w), &s, EraseMode::Pseudonymize)
        .await
        .unwrap();
    for _ in 0..100 {
        if !h
            .erase(&pcx(&w), &s, EraseMode::Delete)
            .await
            .unwrap()
            .has_pending()
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let ana = raw_text(&w, "email", "stripe_customers", "id", CUS).await;
    assert!(ana[0].starts_with("erased:"));
    let bo = raw_text(&w, "email", "stripe_customers", "id", OTHER).await;
    assert_eq!(bo, ["bo@other.example"]);
    assert_eq!(count(&w, "SELECT count(*) FROM revenue.pii_key").await, 1);
    w.test.close().await.unwrap();
}

/// A3-1: an email-only erasure whose first attempt got as far as the customer row (its email is
/// now a pseudonym) must still finish the invoices, charges and build copies on the retry.
#[tokio::test]
async fn an_email_only_retry_finishes_every_copy_after_the_customer_row_was_pseudonymised() {
    let w = world!("privacy_email_retry");
    connect(&w).await;
    ingest(&w, 1).await;
    let stem =
        w.ch.as_ref()
            .unwrap()
            .raw()
            .strip_suffix("_raw")
            .unwrap()
            .to_owned();
    let build = make(&w, &stem, 1).await;
    // The state a crash leaves after the first attempt's customer mutation: the tombstone is
    // committed, the customer's email is a pseudonym, nothing else was mutated and
    // `mutations_issued_at` was never recorded.
    let (source_id, _) = source(&w).await;
    sqlx::query(
        "INSERT INTO revenue.privacy_tombstone (source_id, stripe_customer_id, erased_at, salt)
         VALUES ($1, $2, now(), $3)",
    )
    .bind(source_id)
    .bind(CUS)
    .bind(vec![7u8; 16])
    .execute(w.test.admin())
    .await
    .unwrap();
    let ch = w.ch.as_ref().unwrap();
    ch.handle
        .client()
        .query_raw(&format!(
            "ALTER TABLE {}.stripe_customers UPDATE email = 'erased:gone' WHERE id = '{CUS}' SETTINGS mutations_sync = 2",
            ch.raw()
        ))
        .execute()
        .await
        .unwrap();
    let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    s.emails = vec![EMAIL.to_owned()];
    let h = handler(&w);
    let mut done = false;
    for _ in 0..100 {
        if !h
            .erase(&pcx(&w), &s, EraseMode::Pseudonymize)
            .await
            .unwrap()
            .has_pending()
        {
            done = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(done, "the mutations did not finish");
    for payload in raw_text(&w, "payload", "stripe_invoices", "customer_id", CUS).await {
        no_plaintext(&payload);
    }
    let rows = read(&w, &build).await;
    assert!(
        rows[0].starts_with(&format!("{CUS}|erased:")) && !rows[0].contains(EMAIL),
        "{rows:?}"
    );
    w.test.close().await.unwrap();
}

/// Recovering an unfinished erasure must not leak its customer into another subject's find or
/// export.
#[tokio::test]
async fn an_unfinished_tombstone_is_not_part_of_another_subjects_find_or_export() {
    let w = world!("privacy_unfinished_other_subject");
    connect(&w).await;
    ingest(&w, 1).await;
    let (source_id, _) = source(&w).await;
    sqlx::query(
        "INSERT INTO revenue.privacy_tombstone (source_id, stripe_customer_id, erased_at, salt)
         VALUES ($1, $2, now(), $3)",
    )
    .bind(source_id)
    .bind(CUS)
    .bind(vec![7u8; 16])
    .execute(w.test.admin())
    .await
    .unwrap();
    let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    s.emails = vec!["bo@other.example".to_owned()];
    let bundle = handler(&w).export(&pcx(&w), &s).await.unwrap();
    assert!(
        !format!("{bundle:?}").contains(CUS),
        "another subject's customer is in the export"
    );
    assert!(handler(&w).find(&pcx(&w), &s).await.unwrap().is_empty());
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn after_an_erasure_a_webhook_fetch_a_backfill_page_and_a_replay_write_hashed_pii() {
    let w = world!("privacy_reingest");
    connect(&w).await;
    ingest(&w, 1).await;
    flush(&w).await;
    erase(&w, &[CUS]).await;
    let flushed_before = w.archive.keys().len();
    // (a) a webhook fetch of the newer state.
    advance(&w, 120);
    ingest(&w, 2).await;
    // (b) a backfill page of customers.
    let service = wrapt_revenue::service(w.deps.clone());
    let (_, key) = source(&w).await;
    service
        .backfill_source(
            &w.cx(admin(&[DataClass::Revenue])),
            &key,
            BackfillSource {
                object_kind: Some("customer".to_owned()),
            },
        )
        .await
        .unwrap();
    w.run_jobs(true).await;
    // (c) a replay of the archive written before the erasure.
    service
        .replay_source(
            &w.cx(admin(&[DataClass::Revenue])),
            &key,
            ReplaySource {
                from: "2000-01-01T00:00:00Z".parse().unwrap(),
                to: "2100-01-01T00:00:00Z".parse().unwrap(),
            },
        )
        .await
        .unwrap();
    w.run_jobs(false).await;
    let reasons = raw_text(&w, "_fetch_reason", "stripe_customers", "id", CUS).await;
    for reason in ["webhook", "backfill", "replay"] {
        assert!(reasons.iter().any(|r| r == reason), "{reasons:?}");
    }
    // Every row of the customer, whichever path wrote it, holds pseudonyms only.
    for table in ["stripe_customers", "stripe_invoices"] {
        let col = if table == "stripe_customers" {
            "id"
        } else {
            "customer_id"
        };
        for payload in raw_text(&w, "payload", table, col, CUS).await {
            no_plaintext(&payload);
        }
    }
    for typed in raw_text(&w, "concat(email, name)", "stripe_customers", "id", CUS).await {
        assert!(!typed.contains(EMAIL) && !typed.contains(NAME), "{typed}");
    }
    // No key was created, no line carries `pii`, and amounts were ingested as usual.
    assert_eq!(count(&w, "SELECT count(*) FROM revenue.pii_key").await, 0);
    flush(&w).await;
    assert!(w.archive.keys().len() > flushed_before);
    for kind in ["customers", "invoices"] {
        for line in crate::archive::lines(&w, kind).await {
            if line.fetched_at > 0
                && line.event_id != "evt_DT7cArc0001c"
                && line.event_id != "evt_DT7cArc0001i"
            {
                assert!(line.pii.is_none(), "{line:?}");
                no_plaintext(&line.payload.to_string());
            }
        }
    }
    let totals = raw_text(&w, "toString(total)", "stripe_invoices", "customer_id", CUS).await;
    assert!(totals.contains(&"2000".to_owned()), "{totals:?}");
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn erase_pseudonymises_the_pii_columns_of_every_build_copy_and_publish_covers_a_running_build()
 {
    let w = world!("privacy_builds");
    connect(&w).await;
    ingest(&w, 1).await;
    let stem =
        w.ch.as_ref()
            .unwrap()
            .raw()
            .strip_suffix("_raw")
            .unwrap()
            .to_owned();
    let current = make(&w, &stem, 1).await;
    let previous = make(&w, &stem, 2).await;
    let t0 = w.clock_now();
    advance(&w, 30);
    erase(&w, &[CUS]).await;
    for db in [&current, &previous] {
        let rows = read(&w, db).await;
        assert_eq!(rows.len(), 2);
        assert!(
            rows[0].starts_with(&format!("{CUS}|erased:")) && rows[0].ends_with("|4900"),
            "{rows:?}"
        );
        assert!(!rows[0].contains(EMAIL) && !rows[0].contains(NAME));
        assert_eq!(rows[1], format!("{OTHER}|bo@other.example|Bo Other|100"));
    }
    // A build that started before the erasure read the raw rows before the mutation: its copy
    // holds plaintext until the publish step applies the pending erasures.
    let running = make(&w, &stem, 3).await;
    assert!(read(&w, &running).await[0].contains(EMAIL));
    let covered = wrapt_revenue::apply_pending_erasures(&w.deps, &running, t0)
        .await
        .unwrap();
    assert_eq!(covered, 1);
    let rows = read(&w, &running).await;
    assert!(rows[0].starts_with(&format!("{CUS}|erased:")) && !rows[0].contains(EMAIL));
    assert!(rows[1].contains("bo@other.example"));
    // An erasure older than the build's start (less the five minutes) is not applied again.
    advance(&w, 3600);
    let late = make(&w, &stem, 4).await;
    let covered = wrapt_revenue::apply_pending_erasures(&w.deps, &late, w.clock_now())
        .await
        .unwrap();
    assert_eq!(covered, 0);
    assert!(read(&w, &late).await[0].contains(EMAIL));
    w.test.close().await.unwrap();
}

async fn make(w: &World, stem: &str, n: u32) -> String {
    let db = format!("{stem}_b{n}");
    let ch = w.ch.as_ref().unwrap();
    for sql in [
        format!("CREATE DATABASE `{db}`"),
        format!(
            "CREATE TABLE `{db}`.customer_snapshot (source_id String, customer_id String, email String, customer_name String, current_mrr Int64) ENGINE = MergeTree ORDER BY source_id"
        ),
        format!(
            "INSERT INTO `{db}`.customer_snapshot VALUES ('toucan', '{CUS}', '{EMAIL}', '{NAME}', 4900), ('toucan', '{OTHER}', 'bo@other.example', 'Bo Other', 100)"
        ),
    ] {
        ch.handle.client().query_raw(&sql).execute().await.unwrap();
    }
    db
}

async fn read(w: &World, db: &str) -> Vec<String> {
    let ch = w.ch.as_ref().unwrap();
    ch.strings(&format!(
        "SELECT concat(customer_id, '|', email, '|', customer_name, '|', toString(current_mrr)) FROM `{db}`.customer_snapshot ORDER BY customer_id"
    ))
    .await
}

// ---- find, export -----------------------------------------------------------------------------

#[tokio::test]
async fn find_counts_per_store() {
    let w = world!("privacy_find");
    connect(&w).await;
    ingest(&w, 1).await;
    money_rows(&w, CUS).await;
    let found = handler(&w).find(&pcx(&w), &subject(&[CUS])).await.unwrap();
    let n = |store: &str| found.iter().find(|f| f.store == store).map(|f| f.count);
    assert_eq!(n("revenue.customer_link"), Some(1));
    assert_eq!(n("revenue.pii_key"), Some(1));
    assert_eq!(n("revenue.movement_ledger"), Some(1));
    assert_eq!(n("clickhouse:revenue_raw.stripe_customers"), Some(1));
    assert_eq!(n("clickhouse:revenue_raw.stripe_invoices"), Some(1));
    assert_eq!(n("s3:revenue-raw"), Some(1));
    assert!(n("revenue.archive_outbox").unwrap() >= 2);
    assert!(
        handler(&w)
            .find(&pcx(&w), &subject(&[]))
            .await
            .unwrap()
            .is_empty()
    );
    w.test.close().await.unwrap();
}

fn section<'a>(bundle: &'a ExportBundle, store: &str) -> &'a wrapt_privacy_api::ExportSection {
    bundle
        .sections
        .iter()
        .find(|s| s.store == store)
        .unwrap_or_else(|| {
            panic!(
                "no section {store}: {:?}",
                bundle.sections.iter().map(|s| &s.store).collect::<Vec<_>>()
            )
        })
}

#[tokio::test]
async fn export_holds_the_subjects_records_and_no_key_material() {
    let w = world!("privacy_export");
    connect(&w).await;
    ingest(&w, 1).await;
    // Another customer's records must not appear.
    let mut other = customer(1);
    other["id"] = OTHER.into();
    other["email"] = "bo@other.example".into();
    w.stripe.insert(
        wrapt_integrations_api::stripe::StripeObjectKind::Customer,
        other.clone(),
    );
    let event = crate::fetch::event_of(&w, "evt_DT7cOther02", "customer.updated", &other);
    crate::fetch::deliver(&w, &event, crate::fetch::webhook("o2")).await;
    w.run_jobs(true).await;
    money_rows(&w, CUS).await;
    money_rows(&w, OTHER).await;
    flush(&w).await;
    let bundle = handler(&w)
        .export(&pcx(&w), &subject(&[CUS]))
        .await
        .unwrap();
    let customers = section(&bundle, "clickhouse:revenue_raw.stripe_customers");
    assert_eq!(customers.rows.len(), 1);
    assert_eq!(customers.rows[0].data["payload"]["email"], EMAIL);
    assert_eq!(
        customers.rows[0].data["payload"]["address"]["city"],
        "Leeds"
    );
    let invoices = section(&bundle, "clickhouse:revenue_raw.stripe_invoices");
    assert_eq!(invoices.rows[0].data["payload"]["total"], 1000);
    assert_eq!(section(&bundle, "revenue.customer_link").rows.len(), 1);
    assert_eq!(section(&bundle, "revenue.movement_ledger").rows.len(), 1);
    // The archive's sealed fields come back opened where the key exists.
    let archive = section(&bundle, "s3:revenue-raw");
    assert!(
        archive
            .rows
            .iter()
            .any(|r| r.data["object_type"] == "customers" && r.data["fields"]["email"] == EMAIL)
    );
    let text = serde_json::to_string(&bundle).unwrap();
    for forbidden in [
        "wrapped_key",
        "key_ref",
        "local:",
        OTHER,
        "bo@other.example",
    ] {
        assert!(!text.contains(forbidden), "the bundle holds {forbidden}");
    }
    // After the erasure the same export holds pseudonyms and nothing from the archive.
    erase(&w, &[CUS]).await;
    let after = handler(&w)
        .export(&pcx(&w), &subject(&[CUS]))
        .await
        .unwrap();
    let text = serde_json::to_string(&after).unwrap();
    no_plaintext(&text);
    assert!(after.sections.iter().all(|s| s.store != "s3:revenue-raw"));
    w.test.close().await.unwrap();
}

#[tokio::test]
async fn the_handler_serves_the_privacy_system_only() {
    let w = world!("privacy_system_only");
    connect(&w).await;
    let h = handler(&w);
    let not_system = PrivacyCtx {
        ctx: w.cx(member(&[DataClass::Revenue, DataClass::CrmPii])),
        holds: LegalHolds::empty(),
        request: None,
    };
    let s = subject(&[CUS]);
    assert_eq!(
        h.find(&not_system, &s).await.unwrap_err(),
        PrivacyError::Forbidden
    );
    assert_eq!(
        h.export(&not_system, &s).await.unwrap_err(),
        PrivacyError::Forbidden
    );
    assert_eq!(
        h.erase(&not_system, &s, EraseMode::Pseudonymize)
            .await
            .unwrap_err(),
        PrivacyError::Forbidden
    );
    w.test.close().await.unwrap();
}

#[test]
fn the_pii_mart_columns_are_listed_in_one_constant() {
    // customer_snapshot carries the email and the name (plan D9); a column in a mart that is not
    // in the list would keep a personal value after an erasure.
    assert!(wrapt_revenue::pii::PII_MART_COLUMNS.contains(&(
        "customer_snapshot",
        "email",
        "email"
    )));
    assert!(wrapt_revenue::pii::PII_MART_COLUMNS.contains(&(
        "customer_snapshot",
        "customer_name",
        "name"
    )));
    let _ = Table::Customers;
}
