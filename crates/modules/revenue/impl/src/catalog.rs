//! The price catalog (ADR-0111, CP0): the project's Stripe products and prices read from the
//! `price_catalog` view of `revenue_raw`, the offerability rules, the snapshot hash, and the
//! durable `revenue.price.changed` notification the raw writer records with every write.
//!
//! The view reads raw rows only, so a price is visible the moment it is written, with no build.
//! Authorization is `revenue:read` and no data class (2026-11-12).

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use clickhouse::Row;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_clickhouse::ClickHouse;
use wrapt_core::{Ctx, FieldError, Timestamp};
use wrapt_db::Tx;
use wrapt_events::Events;
use wrapt_revenue_api::{
    CatalogPage, CatalogPrice, CatalogProduct, CatalogQuery, CatalogSource, CatalogState,
    CatalogTier, NotOffered, PriceChange, PriceChangedV1, RevenueCatalog, RevenueError,
    TransformQuantity,
};

use crate::access::Need;
use crate::raw::{RawRow, SourceRef, WriteError};
use crate::service::{Service, unavailable};

/// The default page size and the largest one.
const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 200;

/// One row of `revenue_raw.price_catalog`.
#[derive(Debug, Clone, Row, Deserialize)]
pub(crate) struct CatalogSql {
    price_id: String,
    product_id: String,
    active: bool,
    billing_scheme: String,
    tiers_mode: String,
    unit_amount_decimal: String,
    currency: String,
    recurring_interval: String,
    recurring_interval_count: u64,
    price_type: String,
    usage_type: String,
    nickname: String,
    lookup_key: String,
    tiers: String,
    currency_options: String,
    transform_quantity: String,
    custom_unit_amount: String,
    product_known: u8,
    product_name: String,
    product_active: bool,
    product_unit_label: String,
}

const COLUMNS: &str = "price_id, product_id, active, billing_scheme, tiers_mode, \
    unit_amount_decimal, currency, recurring_interval, recurring_interval_count, price_type, \
    usage_type, nickname, lookup_key, tiers, currency_options, transform_quantity, \
    custom_unit_amount, product_known, product_name, product_active, product_unit_label";

/// A client on the database that holds `revenue_raw`.
pub(crate) fn raw_client(ch: &ClickHouse) -> clickhouse::Client {
    let database = ch
        .databases()
        .get("revenue_raw")
        .unwrap_or("revenue_raw")
        .to_owned();
    ch.client().with_database(&database)
}

fn json(text: &str) -> Value {
    if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(text).unwrap_or(Value::Null)
    }
}

fn opt(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}

/// Canonical JSON: object keys sorted, no whitespace.
fn canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<&String, &Value> = map.iter().collect();
            out.push('{');
            for (n, (key, v)) in sorted.into_iter().enumerate() {
                if n > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                canonical(v, out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (n, v) in items.iter().enumerate() {
                if n > 0 {
                    out.push(',');
                }
                canonical(v, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

impl CatalogSql {
    /// SHA-256 (hex) over the canonical JSON of the price's own fields and its product's name,
    /// active flag and unit label. Independent of key order and of `_fetched_at`.
    pub(crate) fn snapshot_hash(&self) -> String {
        let doc = serde_json::json!({
            "price_id": self.price_id,
            "product_id": self.product_id,
            "active": self.active,
            "billing_scheme": self.billing_scheme,
            "tiers_mode": self.tiers_mode,
            "unit_amount_decimal": self.unit_amount_decimal,
            "currency": self.currency,
            "recurring_interval": self.recurring_interval,
            "recurring_interval_count": self.recurring_interval_count,
            "price_type": self.price_type,
            "usage_type": self.usage_type,
            "nickname": self.nickname,
            "lookup_key": self.lookup_key,
            "tiers": json(&self.tiers),
            "currency_options": json(&self.currency_options),
            "transform_quantity": json(&self.transform_quantity),
            "custom_unit_amount": json(&self.custom_unit_amount),
            "product_name": self.product_name,
            "product_active": self.product_active,
            "product_unit_label": self.product_unit_label,
        });
        let mut text = String::new();
        canonical(&doc, &mut text);
        hex(&Sha256::digest(text.as_bytes()))
    }

    fn product_archived(&self) -> bool {
        self.product_known == 1 && !self.product_active
    }

    fn custom_amount(&self) -> bool {
        matches!(json(&self.custom_unit_amount), Value::Object(_))
    }

    fn options(&self) -> BTreeMap<String, Value> {
        match json(&self.currency_options) {
            Value::Object(map) => map.into_iter().collect(),
            _ => BTreeMap::new(),
        }
    }

    fn currencies(&self) -> Vec<String> {
        let mut all: BTreeSet<String> = self.options().into_keys().collect();
        all.insert(self.currency.clone());
        all.into_iter().collect()
    }

    /// The price in `asked` (its own currency when none), with the first failing rule.
    fn into_price(
        self,
        source: (Uuid, &str),
        asked: Option<&str>,
        include_one_time: bool,
    ) -> CatalogPrice {
        let hash = self.snapshot_hash();
        let currencies = self.currencies();
        let options = self.options();
        let used = asked.map_or_else(|| self.currency.clone(), str::to_lowercase);
        let own = used == self.currency;
        let entry = (!own).then(|| options.get(&used)).flatten();
        let priceable = own || entry.is_some();
        let (amount, tiers) = if own {
            (opt(&self.unit_amount_decimal), tiers_of(&json(&self.tiers)))
        } else if let Some(entry) = entry {
            (
                entry["unit_amount_decimal"].as_str().map(str::to_owned),
                tiers_of(&entry["tiers"]),
            )
        } else {
            (None, Vec::new())
        };
        let not_offered = if !self.active {
            Some(NotOffered::Archived)
        } else if self.product_archived() {
            Some(NotOffered::ProductArchived)
        } else if self.price_type != "recurring" && !include_one_time {
            Some(NotOffered::OneTimeExcluded)
        } else if self.usage_type == "metered" {
            Some(NotOffered::Metered)
        } else if self.custom_amount() {
            Some(NotOffered::CustomAmount)
        } else if !priceable {
            Some(NotOffered::NoPriceInCurrency)
        } else if self.billing_scheme == "tiered" && tiers.is_empty() {
            Some(NotOffered::TiersUnavailable)
        } else {
            None
        };
        let transform = match json(&self.transform_quantity) {
            Value::Object(t) => t["divide_by"].as_i64().map(|divide_by| TransformQuantity {
                divide_by,
                round: t["round"].as_str().unwrap_or("up").to_owned(),
            }),
            _ => None,
        };
        CatalogPrice {
            source_key: source.1.to_owned(),
            source_id: Some(source.0),
            price_id: self.price_id,
            product_id: self.product_id,
            product_name: self.product_name,
            nickname: opt(&self.nickname),
            lookup_key: opt(&self.lookup_key),
            currency: used,
            billing_scheme: self.billing_scheme,
            tiers_mode: opt(&self.tiers_mode),
            unit_amount_decimal: amount,
            tiers,
            transform_quantity: transform,
            interval: opt(&self.recurring_interval),
            interval_count: (self.recurring_interval_count > 0)
                .then(|| i64::try_from(self.recurring_interval_count).unwrap_or(i64::MAX)),
            price_type: self.price_type,
            usage_type: opt(&self.usage_type),
            active: self.active,
            currencies,
            snapshot_hash: hash,
            not_offered,
        }
    }
}

fn decimal(v: &Value, decimal_key: &str, int_key: &str) -> Option<String> {
    v[decimal_key]
        .as_str()
        .map(str::to_owned)
        .or_else(|| v[int_key].as_i64().map(|n| n.to_string()))
}

fn tiers_of(v: &Value) -> Vec<CatalogTier> {
    v.as_array()
        .map(|list| {
            list.iter()
                .map(|t| CatalogTier {
                    up_to: t["up_to"].as_i64(),
                    unit_amount_decimal: decimal(t, "unit_amount_decimal", "unit_amount"),
                    flat_amount_decimal: decimal(t, "flat_amount_decimal", "flat_amount"),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn invalid(pointer: &str, message: &str) -> RevenueError {
    RevenueError::Invalid(vec![FieldError::new(pointer, "invalid", message)])
}

impl Service {
    /// The source key a catalog read targets: the only source when none is named. ADR-0112
    /// (decision 7): "the only source" is the only source of the project (or of the projects the
    /// caller reaches while none is named), and `SourceAmbiguous` / `NoSource` are reported per
    /// project; a source of another project is `NotFound`.
    async fn catalog_source(
        &self,
        cx: &Ctx,
        requested: Option<&str>,
        project: Option<&str>,
    ) -> Result<(Uuid, String, String), RevenueError> {
        // `(row id, public key, warehouse id)`: the key names the source to the caller, the
        // warehouse identity selects its rows in ClickHouse (PJ8h).
        let sources: Vec<(Uuid, String, String)> = self
            .visible_sources(cx, project, false)
            .await?
            .list
            .into_iter()
            .map(|s| (s.id, s.key, s.warehouse_id))
            .collect();
        match requested {
            Some(key) => {
                let mut found = sources.into_iter().filter(|(_, k, _)| k == key);
                match (found.next(), found.next()) {
                    (Some(one), None) => Ok(one),
                    (Some(_), Some(_)) => Err(RevenueError::SourceKeyAmbiguous),
                    (None, _) => Err(RevenueError::NotFound),
                }
            }
            None => match sources.len() {
                0 => Err(RevenueError::NoSource),
                1 => Ok(sources.into_iter().next().unwrap_or_default()),
                _ => Err(RevenueError::SourceAmbiguous),
            },
        }
    }

    /// Whether the catalog can be read on this server, and the project's sources. It answers
    /// without the analytics store, so a screen can tell "not installed" from "not connected".
    ///
    /// # Errors
    /// `Forbidden`, `NotFound` (guests), `Disabled`, `Unavailable`, and the project errors.
    pub async fn catalog_state(
        &self,
        cx: &Ctx,
        project: Option<&str>,
    ) -> Result<CatalogState, RevenueError> {
        self.check(cx, Need::Catalog)?;
        let sources = self.visible_sources(cx, project, false).await?.list;
        Ok(CatalogState {
            available: self.deps.clickhouse.is_some(),
            sources: sources
                .into_iter()
                .map(|s| CatalogSource {
                    key: s.key,
                    label: s.label,
                })
                .collect(),
        })
    }

    fn catalog_client(&self) -> Result<clickhouse::Client, RevenueError> {
        let ch = self.deps.clickhouse.as_ref().ok_or_else(|| {
            tracing::error!("the price catalog needs [clickhouse]");
            RevenueError::Unavailable
        })?;
        Ok(raw_client(ch))
    }

    /// Gate, authorization, source and store, the start of every catalog read.
    async fn catalog_start(
        &self,
        cx: &Ctx,
        source: Option<&str>,
        project: Option<&str>,
    ) -> Result<((Uuid, String, String), clickhouse::Client), RevenueError> {
        self.check(cx, Need::Catalog)?;
        let source = self.catalog_source(cx, source, project).await?;
        Ok((source, self.catalog_client()?))
    }
}

async fn fetch_rows(
    client: &clickhouse::Client,
    source: &str,
) -> Result<Vec<CatalogSql>, RevenueError> {
    client
        .query(&format!(
            "SELECT {COLUMNS} FROM price_catalog WHERE source_id = ? ORDER BY price_id"
        ))
        .bind(source)
        .fetch_all::<CatalogSql>()
        .await
        .map_err(unavailable)
}

fn matches(row: &CatalogSql, q: &CatalogQuery) -> bool {
    if q.product.as_deref().is_some_and(|p| p != row.product_id) {
        return false;
    }
    if let Some(text) = q.q.as_deref().map(str::to_lowercase)
        && !text.is_empty()
    {
        let hit = [&row.product_name, &row.nickname, &row.lookup_key]
            .iter()
            .any(|f| f.to_lowercase().contains(&text));
        if !hit {
            return false;
        }
    }
    true
}

#[async_trait]
impl RevenueCatalog for Service {
    async fn catalog_prices(
        &self,
        cx: &Ctx,
        q: &CatalogQuery,
    ) -> Result<CatalogPage, RevenueError> {
        let ((id, key, wh), client) = self
            .catalog_start(cx, q.source.as_deref(), q.project.as_deref())
            .await?;
        let limit = match q.limit {
            None => DEFAULT_LIMIT,
            Some(0) => return Err(invalid("/limit", "limit must be at least 1")),
            Some(n) => n.min(MAX_LIMIT),
        } as usize;
        let rows = fetch_rows(&client, &wh).await?;
        let mut items = Vec::new();
        let mut more = false;
        for row in rows {
            if q.cursor
                .as_deref()
                .is_some_and(|c| row.price_id.as_str() <= c)
                || !matches(&row, q)
            {
                continue;
            }
            let price = row.into_price((id, &key), q.currency.as_deref(), q.include_one_time);
            if price.not_offered.is_some() && !q.include_inactive {
                continue;
            }
            if items.len() == limit {
                more = true;
                break;
            }
            items.push(price);
        }
        let next_cursor = if more {
            items.last().map(|p| p.price_id.clone())
        } else {
            None
        };
        Ok(CatalogPage { items, next_cursor })
    }

    async fn catalog_price(
        &self,
        cx: &Ctx,
        source: Option<&str>,
        price_id: &str,
        currency: Option<&str>,
    ) -> Result<CatalogPrice, RevenueError> {
        self.catalog_price_in_project(cx, None, source, price_id, currency)
            .await
    }

    async fn catalog_price_in_project(
        &self,
        cx: &Ctx,
        project: Option<&str>,
        source: Option<&str>,
        price_id: &str,
        currency: Option<&str>,
    ) -> Result<CatalogPrice, RevenueError> {
        let ((id, key, wh), client) = self.catalog_start(cx, source, project).await?;
        let row = client
            .query(&format!(
                "SELECT {COLUMNS} FROM price_catalog WHERE source_id = ? AND price_id = ?"
            ))
            .bind(&wh)
            .bind(price_id)
            .fetch_optional::<CatalogSql>()
            .await
            .map_err(unavailable)?
            .ok_or(RevenueError::NotFound)?;
        Ok(row.into_price((id, &key), currency, true))
    }

    async fn catalog_price_by_source_id(
        &self,
        cx: &Ctx,
        source_id: Uuid,
        price_id: &str,
        currency: Option<&str>,
    ) -> Result<CatalogPrice, RevenueError> {
        self.check(cx, Need::Catalog)?;
        // A source the caller does not reach is never confirmed: `NotFound`.
        let found = self
            .visible_sources(cx, None, false)
            .await?
            .list
            .into_iter()
            .find(|s| s.id == source_id)
            .ok_or(RevenueError::NotFound)?;
        let client = self.catalog_client()?;
        let row = client
            .query(&format!(
                "SELECT {COLUMNS} FROM price_catalog WHERE source_id = ? AND price_id = ?"
            ))
            .bind(&found.warehouse_id)
            .bind(price_id)
            .fetch_optional::<CatalogSql>()
            .await
            .map_err(unavailable)?
            .ok_or(RevenueError::NotFound)?;
        Ok(row.into_price((found.id, &found.key), currency, true))
    }

    async fn catalog_products(
        &self,
        cx: &Ctx,
        source: Option<&str>,
        q: Option<&str>,
    ) -> Result<Vec<CatalogProduct>, RevenueError> {
        self.catalog_products_in_project(cx, None, source, q).await
    }

    async fn catalog_products_in_project(
        &self,
        cx: &Ctx,
        project: Option<&str>,
        source: Option<&str>,
        q: Option<&str>,
    ) -> Result<Vec<CatalogProduct>, RevenueError> {
        let ((_, key, wh), client) = self.catalog_start(cx, source, project).await?;
        let rows: Vec<(String, String, u8, String)> = client
            .query(
                "SELECT id, JSONExtractString(argMax(payload, _fetched_at), 'name'),
                        toUInt8(JSONExtractBool(argMax(payload, _fetched_at), 'active')),
                        JSONExtractString(argMax(payload, _fetched_at), 'unit_label')
                 FROM stripe_products WHERE source_id = ? GROUP BY id
                 HAVING argMax(deleted, _fetched_at) = 0 ORDER BY id",
            )
            .bind(&wh)
            .fetch_all()
            .await
            .map_err(unavailable)?;
        let text = q.map(str::to_lowercase).filter(|t| !t.is_empty());
        Ok(rows
            .into_iter()
            .filter(|(_, name, _, _)| {
                text.as_deref()
                    .is_none_or(|t| name.to_lowercase().contains(t))
            })
            .map(|(product_id, name, active, label)| CatalogProduct {
                source_key: key.clone(),
                product_id,
                name,
                active: active == 1,
                unit_label: opt(&label),
            })
            .collect())
    }
}

/// Reads, from ClickHouse, the current catalog snapshot of the prices a batch names and of every
/// price of each product it names. The raw writer calls it inside the completion transaction,
/// after the `build_state` row lock and with a time bound. Empty when the batch has no price or
/// product.
pub(crate) async fn read(
    client: &clickhouse::Client,
    source: &SourceRef,
    rows: &[RawRow],
) -> Result<Vec<CatalogSql>, WriteError> {
    let mut prices = Vec::new();
    let mut products = Vec::new();
    for row in rows {
        match row {
            RawRow::Price(r) => prices.push(r.id.clone()),
            RawRow::Product(r) => products.push(r.id.clone()),
            _ => {}
        }
    }
    if prices.is_empty() && products.is_empty() {
        return Ok(Vec::new());
    }
    client
        .query(&format!(
            "SELECT {COLUMNS} FROM price_catalog
             WHERE source_id = ? AND (price_id IN ? OR product_id IN ?) ORDER BY price_id"
        ))
        .bind(&source.key)
        .bind(&prices)
        .bind(&products)
        .fetch_all()
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "revenue catalog notify: read");
            WriteError::Unavailable
        })
}

/// Records and announces what a batch changed in the catalog (T5): for each price of the snapshot
/// [`read`] returned, compares its hash with the checkpoint in `revenue.price_notified` and, on a
/// difference, updates the checkpoint and emits `revenue.price.changed` in the same transaction. A
/// price written again unchanged announces nothing.
pub(crate) async fn record(
    events: &Events,
    tx: &mut Tx,
    source: &SourceRef,
    current: Vec<CatalogSql>,
    now: Timestamp,
) -> Result<(), WriteError> {
    if current.is_empty() {
        return Ok(());
    }
    // The event names the source by its public key (the warehouse identity is the writer's).
    let public_key: String = sqlx::query_scalar("SELECT key FROM revenue.source WHERE id = $1")
        .bind(source.id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "revenue catalog notify: source key");
            WriteError::Unavailable
        })?
        .unwrap_or_else(|| source.key.clone());
    for row in current {
        let hash = row.snapshot_hash();
        let change = checkpoint(tx, source, &row, &hash, now).await?;
        let Some(change) = change else { continue };
        let payload = PriceChangedV1 {
            source_id: source.id,
            source_key: public_key.clone(),
            price_id: row.price_id.clone(),
            product_id: row.product_id.clone(),
            change,
            snapshot_hash: hash,
        };
        crate::events::emit(
            events,
            tx,
            "revenue.price.changed",
            "price",
            &row.price_id,
            // A stable subject: every change of one price (of one source) is about the same id.
            crate::ledger::stable_uuid(&format!("price\u{1f}{}\u{1f}{}", source.id, row.price_id)),
            &payload,
        )
        .await
        .map_err(|_| WriteError::Unavailable)?;
    }
    Ok(())
}

/// Moves the checkpoint of one price to `hash`; the change to announce, or `None` when the hash is
/// the one already announced. A concurrent writer that inserted first makes this one compare
/// against its row.
async fn checkpoint(
    tx: &mut Tx,
    source: &SourceRef,
    row: &CatalogSql,
    hash: &str,
    now: Timestamp,
) -> Result<Option<PriceChange>, WriteError> {
    let db = |e: sqlx::Error| {
        tracing::error!(error = %e, "revenue catalog notify: checkpoint");
        WriteError::Unavailable
    };
    let created = sqlx::query(
        "INSERT INTO revenue.price_notified (source_id, price_id, notified_hash, notified_active, notified_at)
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT (source_id, price_id) DO NOTHING",
    )
    .bind(source.id)
    .bind(&row.price_id)
    .bind(hash)
    .bind(row.active)
    .bind(now)
    .execute(&mut **tx)
    .await
    .map_err(db)?
    .rows_affected();
    if created == 1 {
        return Ok(Some(PriceChange::Created));
    }
    let (known, was_active): (String, bool) = sqlx::query_as(
        "SELECT notified_hash, notified_active FROM revenue.price_notified
         WHERE source_id = $1 AND price_id = $2 FOR UPDATE",
    )
    .bind(source.id)
    .bind(&row.price_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;
    if known == hash {
        return Ok(None);
    }
    sqlx::query(
        "UPDATE revenue.price_notified SET notified_hash = $3, notified_active = $4, notified_at = $5
         WHERE source_id = $1 AND price_id = $2",
    )
    .bind(source.id)
    .bind(&row.price_id)
    .bind(hash)
    .bind(row.active)
    .bind(now)
    .execute(&mut **tx)
    .await
    .map_err(db)?;
    Ok(Some(if was_active && !row.active {
        PriceChange::Archived
    } else {
        PriceChange::Updated
    }))
}
