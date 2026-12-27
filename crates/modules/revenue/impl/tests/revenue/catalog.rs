//! The price catalog read and the price-changed checkpoint (ADR-0111, CP0). The rows are written
//! through the raw writer, so the `price_catalog` view reads what the module really stores.
//! Needs `WRAPT_TEST_CLICKHOUSE_*` (skipped without it).

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
#[allow(non_upper_case_globals)]
const Revenue: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
use wrapt_db::Tx;
use wrapt_revenue::raw::columns::{FetchReason, Provenance, RawRow, extract};
use wrapt_revenue::raw::{RawWriter, SourceRef, Table, WriteError, WriteHooks};
use wrapt_revenue_api::{
    CatalogQuery, CustomerQuery, NotOffered, ReadQuery, RevenueCatalog, RevenueError, RevenueReads,
};

use crate::mapping::put;
use crate::support::{World, member};

const PRICES: &str =
    include_str!("../../../../../services/integrations/stripe/fixtures/acacia/prices.json");
const PRODUCTS: &str =
    include_str!("../../../../../services/integrations/stripe/fixtures/acacia/products.json");

fn fixture(list: &str, id: &str) -> Value {
    serde_json::from_str::<Vec<Value>>(list)
        .unwrap()
        .into_iter()
        .find(|p| p["id"] == id)
        .unwrap()
}

pub(crate) fn price(n: u32) -> Value {
    fixture(PRICES, &format!("price_DT7aFixture{n:04}"))
}

fn product(n: u32) -> Value {
    fixture(PRODUCTS, &format!("prod_DT7aFixture{n:04}"))
}

pub(crate) fn pid(n: u32) -> String {
    format!("price_DT7aFixture{n:04}")
}

/// A world with one source `toucan` and all the fixture products and prices written.
async fn catalog(name: &str) -> Option<(World, SourceRef)> {
    let w = World::with_clickhouse(name).await?;
    w.gate(true).await;
    let source = w.bare_source("toucan").await;
    for n in 1..=3 {
        put(&w, &source, Table::Products, &product(n)).await;
    }
    for n in 1..=9 {
        put(&w, &source, Table::Prices, &price(n)).await;
    }
    Some((w, source))
}

fn svc(w: &World) -> wrapt_revenue::Service {
    wrapt_revenue::service(w.deps.clone())
}

async fn list(w: &World, q: CatalogQuery) -> Vec<(String, Option<NotOffered>)> {
    let cx = w.system_cx();
    svc(w)
        .catalog_prices(&cx, &q)
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|p| (p.price_id, p.not_offered))
        .collect()
}

fn usd() -> CatalogQuery {
    CatalogQuery {
        currency: Some("usd".to_owned()),
        ..CatalogQuery::default()
    }
}

fn ids(items: &[(String, Option<NotOffered>)]) -> Vec<String> {
    items.iter().map(|(id, _)| id.clone()).collect()
}

#[tokio::test]
async fn a_price_written_after_the_last_build_is_visible_with_no_build() {
    let Some((w, _)) = catalog("cat_nobuild").await else {
        return;
    };
    // No build exists at all: the catalog does not need one.
    let builds: i64 = sqlx::query_scalar("SELECT count(*) FROM revenue.build")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(builds, 0);
    let got = list(&w, usd()).await;
    assert!(ids(&got).contains(&pid(1)));
}

#[tokio::test]
async fn the_latest_row_wins_and_a_tombstone_hides_the_price() {
    let Some((w, source)) = catalog("cat_latest").await else {
        return;
    };
    let mut edited = price(1);
    edited["nickname"] = json!("Team monthly (renamed)");
    put(&w, &source, Table::Prices, &edited).await;
    let cx = w.system_cx();
    let one = svc(&w)
        .catalog_price(&cx, None, &pid(1), None)
        .await
        .unwrap();
    assert_eq!(one.nickname.as_deref(), Some("Team monthly (renamed)"));
    // A tombstone as the latest row.
    let prov = Provenance {
        fetched_at_ms: w.clock_now().as_jiff().as_millisecond() + 1_000,
        reason: FetchReason::Webhook,
        event_id: String::new(),
        api_version: "2024-11-20.acacia".to_owned(),
    };
    let row = extract(Table::Prices, &source.key, &edited.to_string(), &prov, true).unwrap();
    w.deps
        .writer()
        .write(&w.system_cx(), &source, vec![row])
        .await
        .unwrap();
    let got = list(
        &w,
        CatalogQuery {
            include_inactive: true,
            ..usd()
        },
    )
    .await;
    assert!(!ids(&got).contains(&pid(1)));
    assert_eq!(
        svc(&w).catalog_price(&cx, None, &pid(1), None).await,
        Err(RevenueError::NotFound)
    );
}

#[tokio::test]
async fn fields_come_from_the_payload_and_the_product() {
    let Some((w, source)) = catalog("cat_fields").await else {
        return;
    };
    let mut seats = product(2);
    seats["unit_label"] = json!("seat");
    put(&w, &source, Table::Products, &seats).await;
    let cx = w.system_cx();
    let p = svc(&w)
        .catalog_price(&cx, None, &pid(6), Some("usd"))
        .await
        .unwrap();
    assert_eq!(p.source_key, "toucan");
    assert_eq!(p.product_id, "prod_DT7aFixture0002");
    assert_eq!(p.product_name, "Fixture Seats");
    assert_eq!(p.billing_scheme, "tiered");
    assert_eq!(p.tiers_mode.as_deref(), Some("graduated"));
    assert_eq!(p.price_type, "recurring");
    assert_eq!(p.usage_type.as_deref(), Some("licensed"));
    assert_eq!(p.interval.as_deref(), Some("month"));
    assert_eq!(p.interval_count, Some(1));
    assert!(p.active);
    assert_eq!(p.lookup_key.as_deref(), Some("seats_monthly_multi"));
    assert_eq!(p.currencies, vec!["eur", "gbp", "usd"]);
    assert_eq!(p.tiers.len(), 3);
    assert!(!p.snapshot_hash.is_empty());
    let products = svc(&w).catalog_products(&cx, None, None).await.unwrap();
    let seats = products
        .iter()
        .find(|p| p.product_id == "prod_DT7aFixture0002")
        .unwrap();
    assert_eq!(seats.unit_label.as_deref(), Some("seat"));
    assert!(seats.active);
}

#[tokio::test]
async fn currency_selects_the_option_with_its_own_nested_tiers() {
    let Some((w, _)) = catalog("cat_currency").await else {
        return;
    };
    let cx = w.system_cx();
    let usd = svc(&w)
        .catalog_price(&cx, None, &pid(6), Some("usd"))
        .await
        .unwrap();
    let eur = svc(&w)
        .catalog_price(&cx, None, &pid(6), Some("eur"))
        .await
        .unwrap();
    assert_eq!(eur.currency, "eur");
    assert_eq!(eur.tiers.len(), 3);
    assert_eq!(eur.tiers[0].unit_amount_decimal.as_deref(), Some("800"));
    assert_ne!(
        usd.tiers[0].unit_amount_decimal,
        eur.tiers[0].unit_amount_decimal
    );
    let flat = svc(&w)
        .catalog_price(&cx, None, &pid(5), Some("eur"))
        .await
        .unwrap();
    assert_eq!(flat.currency, "eur");
    assert_eq!(flat.unit_amount_decimal.as_deref(), Some("5400"));
    let own = svc(&w)
        .catalog_price(&cx, None, &pid(5), None)
        .await
        .unwrap();
    assert_eq!(own.currency, "usd");
    assert_eq!(own.unit_amount_decimal.as_deref(), Some("5900"));
}

#[tokio::test]
async fn the_default_list_offers_only_what_a_deal_can_use() {
    let Some((w, _)) = catalog("cat_default").await else {
        return;
    };
    let got = list(&w, usd()).await;
    assert_eq!(
        ids(&got),
        vec![pid(1), pid(2), pid(3), pid(5), pid(6)],
        "active, recurring, licensed, not custom-amount"
    );
    assert!(got.iter().all(|(_, why)| why.is_none()));
    let with_one_time = list(
        &w,
        CatalogQuery {
            include_one_time: true,
            ..usd()
        },
    )
    .await;
    assert_eq!(
        ids(&with_one_time),
        vec![pid(1), pid(2), pid(3), pid(4), pid(5), pid(6)]
    );
}

#[tokio::test]
async fn include_inactive_returns_everything_with_the_first_failing_reason() {
    let Some((w, source)) = catalog("cat_reasons").await else {
        return;
    };
    // An active price of an archived product.
    let mut archived_product = product(3);
    archived_product["active"] = json!(false);
    put(&w, &source, Table::Products, &archived_product).await;
    let got = list(
        &w,
        CatalogQuery {
            include_inactive: true,
            ..usd()
        },
    )
    .await;
    let why = |n: u32| got.iter().find(|(id, _)| *id == pid(n)).unwrap().1;
    assert_eq!(got.len(), 9);
    assert_eq!(why(1), None);
    assert_eq!(why(4), Some(NotOffered::OneTimeExcluded));
    assert_eq!(why(7), Some(NotOffered::Archived));
    assert_eq!(why(8), Some(NotOffered::ProductArchived));
    assert_eq!(why(9), Some(NotOffered::CustomAmount));
}

#[tokio::test]
async fn a_metered_price_is_not_offered() {
    let Some((w, _)) = catalog("cat_metered").await else {
        return;
    };
    let got = list(
        &w,
        CatalogQuery {
            include_inactive: true,
            ..usd()
        },
    )
    .await;
    let why = got.iter().find(|(id, _)| *id == pid(8)).unwrap().1;
    assert_eq!(why, Some(NotOffered::Metered));
}

#[tokio::test]
async fn a_price_without_an_entry_for_the_asked_currency_is_not_priceable() {
    let Some((w, _)) = catalog("cat_nocurrency").await else {
        return;
    };
    let q = CatalogQuery {
        currency: Some("jpy".to_owned()),
        ..CatalogQuery::default()
    };
    assert!(list(&w, q.clone()).await.is_empty());
    let got = list(
        &w,
        CatalogQuery {
            include_inactive: true,
            ..q
        },
    )
    .await;
    let why = got.iter().find(|(id, _)| *id == pid(5)).unwrap().1;
    assert_eq!(why, Some(NotOffered::NoPriceInCurrency));
}

#[tokio::test]
async fn a_tiered_option_without_tiers_is_unavailable() {
    let Some((w, source)) = catalog("cat_notiers").await else {
        return;
    };
    let mut bare = price(6);
    bare["currency_options"]["eur"]
        .as_object_mut()
        .unwrap()
        .remove("tiers");
    put(&w, &source, Table::Prices, &bare).await;
    let got = list(
        &w,
        CatalogQuery {
            currency: Some("eur".to_owned()),
            include_inactive: true,
            ..CatalogQuery::default()
        },
    )
    .await;
    let why = got.iter().find(|(id, _)| *id == pid(6)).unwrap().1;
    assert_eq!(why, Some(NotOffered::TiersUnavailable));
}

#[tokio::test]
async fn product_and_text_filters_narrow_the_list() {
    let Some((w, _)) = catalog("cat_filters").await else {
        return;
    };
    let by_product = list(
        &w,
        CatalogQuery {
            product: Some("prod_DT7aFixture0002".to_owned()),
            ..usd()
        },
    )
    .await;
    assert_eq!(ids(&by_product), vec![pid(2), pid(6)]);
    let by_text = list(
        &w,
        CatalogQuery {
            q: Some("SEATS_monthly_MULTI".to_owned()),
            ..usd()
        },
    )
    .await;
    assert_eq!(ids(&by_text), vec![pid(6)]);
    let by_name = list(
        &w,
        CatalogQuery {
            q: Some("fixture seats".to_owned()),
            ..usd()
        },
    )
    .await;
    assert_eq!(ids(&by_name), vec![pid(2), pid(6)]);
}

#[tokio::test]
async fn pages_follow_price_id_order_and_the_last_has_no_cursor() {
    let Some((w, _)) = catalog("cat_pages").await else {
        return;
    };
    let cx = w.system_cx();
    let first = svc(&w)
        .catalog_prices(
            &cx,
            &CatalogQuery {
                limit: Some(3),
                ..usd()
            },
        )
        .await
        .unwrap();
    let first_ids: Vec<_> = first.items.iter().map(|p| p.price_id.clone()).collect();
    assert_eq!(first_ids, vec![pid(1), pid(2), pid(3)]);
    assert!(first.next_cursor.is_some());
    let second = svc(&w)
        .catalog_prices(
            &cx,
            &CatalogQuery {
                limit: Some(3),
                cursor: first.next_cursor,
                ..usd()
            },
        )
        .await
        .unwrap();
    let second_ids: Vec<_> = second.items.iter().map(|p| p.price_id.clone()).collect();
    assert_eq!(second_ids, vec![pid(5), pid(6)]);
    assert_eq!(second.next_cursor, None);
}

#[tokio::test]
async fn the_source_is_resolved_or_refused() {
    let Some((w, _)) = catalog("cat_source").await else {
        return;
    };
    let cx = w.system_cx();
    let s = svc(&w);
    // The only source by default; an unknown key is not found.
    assert!(s.catalog_prices(&cx, &usd()).await.is_ok());
    let unknown = CatalogQuery {
        source: Some("nope".to_owned()),
        ..usd()
    };
    assert_eq!(
        s.catalog_prices(&cx, &unknown).await,
        Err(RevenueError::NotFound)
    );
    w.bare_source("second").await;
    assert_eq!(
        s.catalog_prices(&cx, &usd()).await,
        Err(RevenueError::SourceAmbiguous)
    );
    let named = CatalogQuery {
        source: Some("toucan".to_owned()),
        ..usd()
    };
    assert!(
        !s.catalog_prices(&cx, &named)
            .await
            .unwrap()
            .items
            .is_empty()
    );
    let empty = World::with_clickhouse("cat_source_none").await;
    if let Some(e) = empty {
        e.gate(true).await;
        assert_eq!(
            svc(&e).catalog_prices(&e.system_cx(), &usd()).await,
            Err(RevenueError::NoSource)
        );
    }
}

#[tokio::test]
async fn without_clickhouse_the_catalog_is_unavailable() {
    let Some((w, _)) = catalog("cat_down").await else {
        return;
    };
    let mut deps = w.deps.clone();
    deps.clickhouse = None;
    let s = wrapt_revenue::service(deps);
    assert_eq!(
        s.catalog_prices(&w.system_cx(), &usd()).await,
        Err(RevenueError::Unavailable)
    );
    let state = s.catalog_state(&w.system_cx(), None).await.unwrap();
    assert!(!state.available);
    assert_eq!(state.sources.len(), 1, "the source is still named");
}

#[tokio::test]
async fn a_member_with_revenue_read_and_no_data_class_may_read_the_catalog() {
    let Some((w, _)) = catalog("cat_authz").await else {
        return;
    };
    let cx = w.cx(member(&[]));
    let s = svc(&w);
    assert!(s.catalog_prices(&cx, &usd()).await.is_ok());
    assert!(s.catalog_price(&cx, None, &pid(1), None).await.is_ok());
    assert!(s.catalog_products(&cx, None, None).await.is_ok());
    // The same caller gets the data-class answer from every revenue-figure read.
    assert_eq!(
        s.summary(&cx, &ReadQuery::default()).await.map(|_| ()),
        Err(RevenueError::DataClassRequired)
    );
    assert_eq!(
        s.customers(&cx, &CustomerQuery::default())
            .await
            .map(|_| ()),
        Err(RevenueError::DataClassRequired)
    );
    // A guest does not see the module at all.
    let guest = w.cx(crate::support::guest(&[Revenue]));
    assert_eq!(
        s.catalog_prices(&guest, &usd()).await.map(|_| ()),
        Err(RevenueError::NotFound)
    );
    assert_eq!(
        s.catalog_products(&guest, None, None).await.map(|_| ()),
        Err(RevenueError::NotFound)
    );
}

#[tokio::test]
async fn the_snapshot_hash_ignores_key_order_and_fetch_time() {
    let Some((w, source)) = catalog("cat_hash").await else {
        return;
    };
    let cx = w.system_cx();
    let before = svc(&w)
        .catalog_price(&cx, None, &pid(6), Some("usd"))
        .await
        .unwrap();
    // The same price with its keys in reverse order, fetched later.
    let original = price(6);
    let obj = original.as_object().unwrap();
    let parts: Vec<String> = obj
        .keys()
        .rev()
        .map(|k| format!("{}:{}", Value::String(k.clone()), obj[k]))
        .collect();
    let text = format!("{{{}}}", parts.join(","));
    assert_ne!(text, original.to_string());
    let prov = Provenance {
        fetched_at_ms: w.clock_now().as_jiff().as_millisecond() + 5_000,
        reason: FetchReason::Webhook,
        event_id: String::new(),
        api_version: "2024-11-20.acacia".to_owned(),
    };
    let row = extract(Table::Prices, &source.key, &text, &prov, false).unwrap();
    w.deps
        .writer()
        .write(&cx, &source, vec![row])
        .await
        .unwrap();
    let after = svc(&w)
        .catalog_price(&cx, None, &pid(6), Some("usd"))
        .await
        .unwrap();
    assert_eq!(before.snapshot_hash, after.snapshot_hash);
    // A real edit changes it.
    let mut edited = price(6);
    edited["nickname"] = json!("Seats (edited)");
    let later = Provenance {
        fetched_at_ms: prov.fetched_at_ms + 5_000,
        ..prov
    };
    let row = extract(
        Table::Prices,
        &source.key,
        &edited.to_string(),
        &later,
        false,
    )
    .unwrap();
    w.deps
        .writer()
        .write(&cx, &source, vec![row])
        .await
        .unwrap();
    let changed = svc(&w)
        .catalog_price(&cx, None, &pid(6), Some("usd"))
        .await
        .unwrap();
    assert_ne!(before.snapshot_hash, changed.snapshot_hash);
}

// ---- T5: the checkpoint and the event ----

pub(crate) const CHANGED: &str = "revenue.price.changed";

pub(crate) async fn changes(w: &World, price_id: &str) -> Vec<String> {
    w.events_of(CHANGED)
        .await
        .into_iter()
        .filter(|e| e["price_id"] == price_id)
        .map(|e| e["change"].as_str().unwrap().to_owned())
        .collect()
}

async fn checkpoint(w: &World, price_id: &str) -> Option<String> {
    sqlx::query_scalar("SELECT notified_hash FROM revenue.price_notified WHERE price_id = $1")
        .bind(price_id)
        .fetch_optional(w.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_new_price_is_announced_created_exactly_once() {
    let Some((w, source)) = catalog("cat_created").await else {
        return;
    };
    assert_eq!(changes(&w, &pid(1)).await, vec!["created"]);
    // The same raw row written again, unchanged.
    put(&w, &source, Table::Prices, &price(1)).await;
    put(&w, &source, Table::Prices, &price(1)).await;
    assert_eq!(changes(&w, &pid(1)).await, vec!["created"]);
    let events = w.events_of(CHANGED).await;
    let e = events.iter().find(|e| e["price_id"] == pid(1)).unwrap();
    assert_eq!(e["source_key"], "toucan");
    assert_eq!(e["product_id"], "prod_DT7aFixture0001");
    let hash = svc(&w)
        .catalog_price(&w.system_cx(), None, &pid(1), None)
        .await
        .unwrap()
        .snapshot_hash;
    assert_eq!(e["snapshot_hash"], hash);
    assert_eq!(checkpoint(&w, &pid(1)).await, Some(hash));
}

#[tokio::test]
async fn an_edit_is_announced_updated_once_and_an_archive_once() {
    let Some((w, source)) = catalog("cat_updated").await else {
        return;
    };
    let mut edited = price(5);
    edited["currency_options"]["eur"]["unit_amount_decimal"] = json!("5500");
    edited["currency_options"]["eur"]["unit_amount"] = json!(5500);
    put(&w, &source, Table::Prices, &edited).await;
    put(&w, &source, Table::Prices, &edited).await;
    assert_eq!(changes(&w, &pid(5)).await, vec!["created", "updated"]);
    let mut renamed = edited.clone();
    renamed["nickname"] = json!("Team monthly, new name");
    put(&w, &source, Table::Prices, &renamed).await;
    assert_eq!(
        changes(&w, &pid(5)).await,
        vec!["created", "updated", "updated"]
    );
    let mut archived = renamed.clone();
    archived["active"] = json!(false);
    put(&w, &source, Table::Prices, &archived).await;
    put(&w, &source, Table::Prices, &archived).await;
    assert_eq!(
        changes(&w, &pid(5)).await,
        vec!["created", "updated", "updated", "archived"]
    );
}

#[tokio::test]
async fn a_product_rename_re_evaluates_every_price_of_the_product() {
    let Some((w, source)) = catalog("cat_product").await else {
        return;
    };
    let mut renamed = product(2);
    renamed["name"] = json!("Fixture Seats Plus");
    put(&w, &source, Table::Products, &renamed).await;
    // Product 2 owns prices 2 and 6; nothing else changes.
    assert_eq!(changes(&w, &pid(2)).await, vec!["created", "updated"]);
    assert_eq!(changes(&w, &pid(6)).await, vec!["created", "updated"]);
    assert_eq!(changes(&w, &pid(1)).await, vec!["created"]);
    assert_eq!(changes(&w, &pid(3)).await, vec!["created"]);
}

/// Fails once after the insert, then lets writes through.
struct FailAfterInsert(std::sync::atomic::AtomicBool);

#[async_trait]
impl WriteHooks for FailAfterInsert {
    async fn before_write(
        &self,
        _tx: &mut Tx,
        _source: &SourceRef,
        _batch: uuid::Uuid,
        _rows: &mut Vec<RawRow>,
    ) -> Result<Vec<String>, WriteError> {
        Ok(Vec::new())
    }

    async fn after_insert(&self, _tx: &mut Tx, _source: &SourceRef) -> Result<(), WriteError> {
        if self.0.swap(false, std::sync::atomic::Ordering::SeqCst) {
            Err(WriteError::Unavailable)
        } else {
            Ok(())
        }
    }
}

#[tokio::test]
async fn the_checkpoint_is_durable_a_failed_write_announces_nothing_and_the_retry_once() {
    let Some(w) = World::with_clickhouse("cat_durable").await else {
        return;
    };
    w.gate(true).await;
    let source = w.bare_source("toucan").await;
    let writer = RawWriter::new(
        w.deps.db.clone(),
        w.deps.clickhouse.clone(),
        w.deps.clock.clone(),
        Arc::new(FailAfterInsert(true.into())),
    )
    .with_events(w.deps.events.clone());
    let prov = Provenance {
        fetched_at_ms: w.clock_now().as_jiff().as_millisecond(),
        reason: FetchReason::Webhook,
        event_id: String::new(),
        api_version: "2024-11-20.acacia".to_owned(),
    };
    let rows =
        || vec![extract(Table::Prices, "toucan", &price(1).to_string(), &prov, false).unwrap()];
    let cx = w.system_cx();
    assert!(writer.write(&cx, &source, rows()).await.is_err());
    // The insert reached ClickHouse (the price is readable) but nothing was announced.
    assert_eq!(checkpoint(&w, &pid(1)).await, None);
    assert!(w.events_of(CHANGED).await.is_empty());
    // The retry (the same rows again) announces it once.
    writer.write(&cx, &source, rows()).await.unwrap();
    writer.write(&cx, &source, rows()).await.unwrap();
    assert_eq!(changes(&w, &pid(1)).await, vec!["created"]);
}

#[tokio::test]
async fn a_failing_emit_leaves_the_checkpoint_unchanged() {
    let Some(w) = World::with_clickhouse("cat_atomic").await else {
        return;
    };
    w.gate(true).await;
    let source = w.bare_source("toucan").await;
    // The outbox refuses every insert: the emit fails inside the transaction.
    sqlx::raw_sql(
        "CREATE FUNCTION events.cp0_refuse() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN RAISE EXCEPTION 'the outbox is closed'; END $$;
         CREATE TRIGGER cp0_refuse BEFORE INSERT ON events.outbox
         FOR EACH ROW EXECUTE FUNCTION events.cp0_refuse();",
    )
    .execute(w.test.admin())
    .await
    .unwrap();
    let prov = Provenance {
        fetched_at_ms: w.clock_now().as_jiff().as_millisecond(),
        reason: FetchReason::Webhook,
        event_id: String::new(),
        api_version: "2024-11-20.acacia".to_owned(),
    };
    let row = extract(Table::Prices, "toucan", &price(1).to_string(), &prov, false).unwrap();
    let result = w
        .deps
        .writer()
        .write(&w.system_cx(), &source, vec![row])
        .await;
    assert!(result.is_err());
    assert_eq!(checkpoint(&w, &pid(1)).await, None);
}

#[tokio::test]
async fn the_event_carries_no_customer_data_and_has_the_revenue_class() {
    let Some((w, _)) = catalog("cat_payload").await else {
        return;
    };
    let events = w.events_of(CHANGED).await;
    assert!(!events.is_empty());
    for e in &events {
        let keys: std::collections::BTreeSet<_> = e.as_object().unwrap().keys().cloned().collect();
        let expected: std::collections::BTreeSet<String> = [
            "source_id",
            "source_key",
            "price_id",
            "product_id",
            "change",
            "snapshot_hash",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert_eq!(keys, expected);
    }
    let classes: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(o)->'acl' FROM events.outbox o WHERE type = $1 LIMIT 1",
    )
    .bind(CHANGED)
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    assert!(classes[0].to_string().contains("revenue"), "{classes:?}");
}

#[tokio::test]
async fn successive_changes_of_one_price_share_a_stable_subject_id() {
    let Some((w, source)) = catalog("cat_subject").await else {
        return;
    };
    let mut edited = price(5);
    edited["currency_options"]["eur"]["unit_amount_decimal"] = json!("5500");
    edited["currency_options"]["eur"]["unit_amount"] = json!(5500);
    put(&w, &source, Table::Prices, &edited).await;
    assert_eq!(changes(&w, &pid(5)).await, vec!["created", "updated"]);
    let subjects: Vec<(String, uuid::Uuid)> = sqlx::query_as(
        "SELECT payload->>'price_id', subject_id FROM events.outbox
         WHERE type = $1 AND payload->>'price_id' = ANY($2) ORDER BY occurred_at, id",
    )
    .bind(CHANGED)
    .bind(vec![pid(5), pid(1)])
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    let of = |id: &str| -> Vec<uuid::Uuid> {
        subjects
            .iter()
            .filter(|(p, _)| p == id)
            .map(|(_, s)| *s)
            .collect()
    };
    let five = of(&pid(5));
    assert_eq!(five.len(), 2);
    assert_eq!(five[0], five[1], "one price, one subject id");
    assert_ne!(five[0], of(&pid(1))[0], "another price, another subject id");
}
