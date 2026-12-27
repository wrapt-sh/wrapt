//! Pricing in the service (ADR-0111): a pipeline's rule, a deal's Stripe price snapshot, the value
//! a deal gets from them, and everything that recomputes it (a rule change, a reopen, a price
//! reported as changed). The evaluator itself is the pure `crate::pricing` module; nothing here
//! touches floating point.
//!
//! A deal's value never needs the catalog: it is evaluated from the snapshot in `crm.deal_price`.
//! The catalog is read only to pick a price, to link deals and by the `crm.prices` consumer, always
//! under the per-price advisory lock below, so a refresh cannot be overwritten by an older read.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::{Ctx, FieldError, Timestamp};
use wrapt_crm_api::{
    CountedField, CrmError, DealUpdatedV1, FieldChange, FieldEntity, LinkDeals, LinkDealsResult,
    LinkSkipped, PricingMode, PricingOffer, PricingPreview, PricingRule, ValueSource,
};
use wrapt_db::Tx;
use wrapt_revenue_api::{CatalogPrice, NotOffered, RevenueCatalog, RevenueError};

use super::{Failure, Service, acl_snapshot, diff, in_tx, is_agent, next_version, unavailable};
use crate::pricing::{
    EvalError, Evaluation, PriceSnapshot, SnapshotTier, SnapshotTransform, evaluate, weighted,
};
use crate::repo::{self, DealRow};

const CODE_NOT_OFFERED: &str = "crm.price_not_offered";
const CODE_RULE_INVALID: &str = "crm.pricing_invalid";
const MAX_OFFER: usize = 500;

/// `422 crm.price_not_offered`.
pub(crate) fn not_offered(message: &str) -> CrmError {
    CrmError::Invalid(vec![FieldError::new(
        "/price_id",
        CODE_NOT_OFFERED,
        message,
    )])
}

/// The `422` of a deal value that cannot be evaluated, for a user's write.
pub(crate) fn eval_failure(e: EvalError) -> Failure {
    let message = match e {
        EvalError::Overflow => "The deal value is too large.".to_owned(),
        other => format!("The deal value cannot be computed: {other}."),
    };
    super::invalid("/value_cents", &message).into()
}

/// `422 crm.pricing_invalid`.
fn bad_rule(pointer: &str, message: &str) -> CrmError {
    CrmError::Invalid(vec![FieldError::new(pointer, CODE_RULE_INVALID, message)])
}

// ------------------------------------------------------------------------------- the rule

/// The stored pricing columns of a pipeline.
#[derive(Debug, Clone)]
pub(crate) struct PipelineRule {
    pub(crate) id: Uuid,
    /// `manual` or `stripe`.
    pub(crate) mode: String,
    /// The counted field key.
    pub(crate) unit_field_key: Option<String>,
    /// `company` or `deal`.
    pub(crate) unit_field_entity: String,
    pub(crate) include_one_time: bool,
    pub(crate) currency: String,
}

impl PipelineRule {
    pub(crate) fn manual(&self) -> bool {
        self.mode == "manual"
    }
}

/// The one place the CRM reads its currency from (ADR-0111 (f), ADR-0112 "Currency"): the rule's
/// currency is the pipeline's project's, set by [`load_rule`]. Lower case, as the catalog and the
/// snapshots write it.
pub(crate) fn pipeline_currency(rule: &PipelineRule) -> String {
    rule.currency.to_ascii_lowercase()
}

/// The pipeline's pricing columns with the currency of its project (`pipeline.currency` is no
/// longer read; ADR-0112 "Currency", PJ6 B1).
pub(crate) async fn load_rule(
    tx: &mut Tx,
    currencies: &super::project::Currencies,
    pipeline_id: Uuid,
) -> Result<PipelineRule, Failure> {
    let r = sqlx::query(
        "SELECT id, value_mode, unit_field_key, unit_field_entity, \
         include_one_time, project_id FROM crm.pipeline WHERE id = $1",
    )
    .bind(pipeline_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(PipelineRule {
        id: r.try_get("id")?,
        mode: r.try_get("value_mode")?,
        unit_field_key: r.try_get("unit_field_key")?,
        unit_field_entity: r.try_get("unit_field_entity")?,
        include_one_time: r.try_get("include_one_time")?,
        currency: currencies.of(r.try_get("project_id")?).await?,
    })
}

/// The rule as the API shows it.
pub(crate) async fn read_rule(tx: &mut Tx, pipeline_id: Uuid) -> Result<PricingRule, Failure> {
    let r = sqlx::query(
        "SELECT value_mode, unit_field_key, unit_field_entity, unit_label, unit_label_plural, \
         include_one_time FROM crm.pipeline WHERE id = $1",
    )
    .bind(pipeline_id)
    .fetch_one(&mut **tx)
    .await?;
    let mode: String = r.try_get("value_mode")?;
    let key: Option<String> = r.try_get("unit_field_key")?;
    let entity: String = r.try_get("unit_field_entity")?;
    let offer = sqlx::query(
        "SELECT product_id, price_id, quantity_one FROM crm.pipeline_offer WHERE pipeline_id = $1 \
         ORDER BY product_id, price_id NULLS FIRST",
    )
    .bind(pipeline_id)
    .fetch_all(&mut **tx)
    .await?
    .iter()
    .map(|o| {
        Ok(PricingOffer {
            product_id: o.try_get("product_id")?,
            price_id: o.try_get("price_id")?,
            quantity_one: o.try_get("quantity_one")?,
        })
    })
    .collect::<Result<Vec<_>, sqlx::Error>>()?;
    let stage_probabilities = sqlx::query(
        "SELECT key, win_probability_pct FROM crm.stage WHERE pipeline_id = $1 AND kind = 'open' \
         ORDER BY position",
    )
    .bind(pipeline_id)
    .fetch_all(&mut **tx)
    .await?
    .iter()
    .map(|s| Ok((s.try_get("key")?, s.try_get("win_probability_pct")?)))
    .collect::<Result<BTreeMap<String, i32>, sqlx::Error>>()?;
    Ok(PricingRule {
        mode: if mode == "manual" {
            PricingMode::Manual
        } else {
            PricingMode::Stripe
        },
        counted_field: key.and_then(|key| {
            Some(CountedField {
                entity: FieldEntity::parse(&entity)?,
                key,
            })
        }),
        unit_label: r.try_get("unit_label")?,
        unit_label_plural: r.try_get("unit_label_plural")?,
        include_one_time: r.try_get("include_one_time")?,
        offer,
        stage_probabilities,
    })
}

// ---------------------------------------------------------------------------- the snapshot

/// A deal's stored price snapshot.
#[derive(Debug, Clone)]
pub(crate) struct StoredPrice {
    pub(crate) source_key: String,
    /// Row id of the Revenue source; none on a snapshot that predates PJ8h and is not backfilled
    /// yet.
    pub(crate) source_id: Option<Uuid>,
    pub(crate) price_id: String,
    pub(crate) product_id: String,
    pub(crate) product_name: String,
    pub(crate) nickname: Option<String>,
    pub(crate) quantity_one: bool,
    pub(crate) active_in_stripe: bool,
    pub(crate) snapshot_hash: String,
    pub(crate) snapshotted_at: Timestamp,
    pub(crate) snapshot: PriceSnapshot,
}

impl StoredPrice {
    /// The snapshot of a catalog price.
    pub(crate) fn of_catalog(p: &CatalogPrice, quantity_one: bool, now: Timestamp) -> Self {
        Self {
            source_key: p.source_key.clone(),
            source_id: p.source_id,
            price_id: p.price_id.clone(),
            product_id: p.product_id.clone(),
            product_name: p.product_name.clone(),
            nickname: p.nickname.clone(),
            quantity_one,
            active_in_stripe: p.active,
            snapshot_hash: p.snapshot_hash.clone(),
            snapshotted_at: now,
            snapshot: PriceSnapshot::from(p),
        }
    }
}

fn tiers_json(tiers: &[SnapshotTier]) -> Value {
    Value::Array(
        tiers
            .iter()
            .map(|t| {
                json!({
                    "up_to": t.up_to,
                    "unit_amount_decimal": t.unit_amount_decimal,
                    "flat_amount_decimal": t.flat_amount_decimal,
                })
            })
            .collect(),
    )
}

fn tiers_of(v: &Value) -> Vec<SnapshotTier> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|t| SnapshotTier {
            up_to: t.get("up_to").and_then(Value::as_i64),
            unit_amount_decimal: t
                .get("unit_amount_decimal")
                .and_then(Value::as_str)
                .map(str::to_owned),
            flat_amount_decimal: t
                .get("flat_amount_decimal")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
        .collect()
}

const PRICE_COLUMNS: &str = "deal_id, source_key, source_id, stripe_price_id, stripe_product_id, product_name, \
    nickname, currency, billing_scheme, tiers_mode, unit_amount_decimal, tiers, transform_quantity, \
    price_interval, interval_count, price_type, quantity_one, active_in_stripe, snapshot_hash, \
    snapshotted_at";

fn price_of(r: &PgRow) -> Result<StoredPrice, sqlx::Error> {
    let tiers: Value = r.try_get("tiers")?;
    let transform: Option<Value> = r.try_get("transform_quantity")?;
    Ok(StoredPrice {
        source_key: r.try_get("source_key")?,
        source_id: r.try_get("source_id")?,
        price_id: r.try_get("stripe_price_id")?,
        product_id: r.try_get("stripe_product_id")?,
        product_name: r.try_get("product_name")?,
        nickname: r.try_get("nickname")?,
        quantity_one: r.try_get("quantity_one")?,
        active_in_stripe: r.try_get("active_in_stripe")?,
        snapshot_hash: r.try_get("snapshot_hash")?,
        snapshotted_at: r.try_get("snapshotted_at")?,
        snapshot: PriceSnapshot {
            currency: r.try_get("currency")?,
            billing_scheme: r.try_get("billing_scheme")?,
            tiers_mode: r.try_get("tiers_mode")?,
            unit_amount_decimal: r.try_get("unit_amount_decimal")?,
            tiers: tiers_of(&tiers),
            transform_quantity: transform.and_then(|t| {
                Some(SnapshotTransform {
                    divide_by: t.get("divide_by")?.as_i64()?,
                    round: t.get("round")?.as_str()?.to_owned(),
                })
            }),
            interval: r.try_get("price_interval")?,
            interval_count: r
                .try_get::<Option<i32>, _>("interval_count")?
                .map(i64::from),
            price_type: r.try_get("price_type")?,
        },
    })
}

/// The snapshot of one deal.
pub(crate) async fn load_price(tx: &mut Tx, deal_id: Uuid) -> Result<Option<StoredPrice>, Failure> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {PRICE_COLUMNS} FROM crm.deal_price WHERE deal_id = $1"
    )))
    .bind(deal_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.as_ref().map(price_of).transpose()?)
}

/// The snapshots of several deals, by deal id.
async fn load_prices(
    tx: &mut Tx,
    deal_ids: &[Uuid],
) -> Result<HashMap<Uuid, StoredPrice>, Failure> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {PRICE_COLUMNS} FROM crm.deal_price WHERE deal_id = ANY($1)"
    )))
    .bind(deal_ids)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| Ok((r.try_get("deal_id")?, price_of(r)?)))
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Failure::from)
}

/// Stores (or replaces) the snapshot of a deal.
pub(crate) async fn save_price(tx: &mut Tx, deal_id: Uuid, p: &StoredPrice) -> Result<(), Failure> {
    let s = &p.snapshot;
    let transform = s
        .transform_quantity
        .as_ref()
        .map(|t| json!({"divide_by": t.divide_by, "round": t.round}));
    sqlx::query(
        "INSERT INTO crm.deal_price (deal_id, source_key, stripe_price_id, stripe_product_id, \
         product_name, nickname, currency, billing_scheme, tiers_mode, unit_amount_decimal, tiers, \
         transform_quantity, price_interval, interval_count, price_type, quantity_one, \
         active_in_stripe, snapshot_hash, snapshotted_at, source_id) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20) \
         ON CONFLICT (deal_id) DO UPDATE SET source_key = EXCLUDED.source_key, \
         source_id = EXCLUDED.source_id, \
         stripe_price_id = EXCLUDED.stripe_price_id, stripe_product_id = EXCLUDED.stripe_product_id, \
         product_name = EXCLUDED.product_name, nickname = EXCLUDED.nickname, \
         currency = EXCLUDED.currency, billing_scheme = EXCLUDED.billing_scheme, \
         tiers_mode = EXCLUDED.tiers_mode, unit_amount_decimal = EXCLUDED.unit_amount_decimal, \
         tiers = EXCLUDED.tiers, transform_quantity = EXCLUDED.transform_quantity, \
         price_interval = EXCLUDED.price_interval, interval_count = EXCLUDED.interval_count, \
         price_type = EXCLUDED.price_type, quantity_one = EXCLUDED.quantity_one, \
         active_in_stripe = EXCLUDED.active_in_stripe, snapshot_hash = EXCLUDED.snapshot_hash, \
         snapshotted_at = EXCLUDED.snapshotted_at",
    )
    .bind(deal_id)
    .bind(&p.source_key)
    .bind(&p.price_id)
    .bind(&p.product_id)
    .bind(&p.product_name)
    .bind(&p.nickname)
    .bind(&s.currency)
    .bind(&s.billing_scheme)
    .bind(&s.tiers_mode)
    .bind(&s.unit_amount_decimal)
    .bind(tiers_json(&s.tiers))
    .bind(transform)
    .bind(&s.interval)
    .bind(s.interval_count.and_then(|n| i32::try_from(n).ok()))
    .bind(&s.price_type)
    .bind(p.quantity_one)
    .bind(p.active_in_stripe)
    .bind(&p.snapshot_hash)
    .bind(p.snapshotted_at)
    .bind(p.source_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn delete_price(tx: &mut Tx, deal_id: Uuid) -> Result<(), Failure> {
    sqlx::query("DELETE FROM crm.deal_price WHERE deal_id = $1")
        .bind(deal_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

// ------------------------------------------------------------------------------ the value

/// What a pipeline's rule gives a deal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Computed {
    /// Monthly value in minor units; none for a one-time price or an unknown size.
    pub(crate) mrr: Option<i64>,
    /// The amount of a one-time price.
    pub(crate) one_time: Option<i64>,
    pub(crate) source: ValueSource,
    /// The quantity the value was evaluated at (none when the size is unknown).
    pub(crate) quantity: Option<i64>,
    /// What Stripe bills per interval (or once) at that quantity; none without a snapshot.
    pub(crate) billed: Option<i64>,
}

impl Computed {
    fn nothing(source: ValueSource, quantity: Option<i64>) -> Self {
        Self {
            mrr: None,
            one_time: None,
            source,
            quantity,
            billed: None,
        }
    }
}

/// The counted field's value for a deal, when it is a non-negative integer.
pub(crate) fn counted(
    rule: &PipelineRule,
    company_custom: &Value,
    deal_custom: &Value,
) -> Option<i64> {
    let key = rule.unit_field_key.as_deref()?;
    let source = if rule.unit_field_entity == "deal" {
        deal_custom
    } else {
        company_custom
    };
    source.get(key).and_then(Value::as_i64).filter(|n| *n >= 0)
}

/// The quantity a deal is valued at: 1 for a plan (an offer that counts one unit), else the typed
/// one, else the counted field. A plan wins over a typed quantity (ADR-0111).
pub(crate) fn quantity_of(
    rule: &PipelineRule,
    company_custom: &Value,
    deal_custom: &Value,
    typed: Option<i32>,
    price: Option<&StoredPrice>,
) -> Option<i64> {
    if price.is_some_and(|p| p.quantity_one) {
        return Some(1);
    }
    typed
        .map(i64::from)
        .or_else(|| counted(rule, company_custom, deal_custom))
}

/// What the rule gives a deal. `Ok(None)` on a manual pipeline (the value is typed) and for a deal
/// with no price (CP3c: the legacy per-unit rate is no longer used). A deal with a snapshot is
/// evaluated from it.
pub(crate) fn computed(
    rule: &PipelineRule,
    company_custom: &Value,
    deal_custom: &Value,
    typed: Option<i32>,
    price: Option<&StoredPrice>,
) -> Result<Option<Computed>, EvalError> {
    if rule.manual() {
        return Ok(None);
    }
    let Some(p) = price else {
        return Ok(None);
    };
    let Some(q) = quantity_of(rule, company_custom, deal_custom, typed, price) else {
        return Ok(Some(Computed::nothing(ValueSource::Stripe, None)));
    };
    let Evaluation {
        billed_cents,
        mrr_cents,
        one_time_cents,
    } = evaluate(&p.snapshot, q, &pipeline_currency(rule))?;
    Ok(Some(Computed {
        mrr: mrr_cents,
        one_time: one_time_cents,
        source: ValueSource::Stripe,
        quantity: Some(q),
        billed: Some(billed_cents),
    }))
}

/// Whether a typed amount on this deal is one-time: the kind of the deal's price, or, with no
/// price, the kind it already has.
pub(crate) fn typed_is_one_time(row: &DealRow, price: Option<&StoredPrice>) -> bool {
    match price {
        Some(p) => p.snapshot.price_type == "one_time",
        None => row.value_is_manual && row.value_one_time_cents.is_some(),
    }
}

/// Puts a computed value on a row.
pub(crate) fn set_value(row: &mut DealRow, c: &Computed) {
    row.value_cents = c.mrr;
    row.value_one_time_cents = c.one_time;
}

fn has_value(row: &DealRow) -> bool {
    row.value_cents.is_some() || row.value_one_time_cents.is_some()
}

// ------------------------------------------------------------------------------ the catalog

/// A per-price lock, held to the end of the transaction. Every writer of a snapshot of a price
/// (a pick, `:linkDeals`, the `crm.prices` consumer) takes it before it reads the catalog and
/// keeps it through persistence, so a stale read cannot land after a newer refresh. Stripe price
/// ids are unique across accounts, so the lock is keyed by the price id alone (one key per
/// (source, price), coarser only if two sources shared an id, which Stripe does not allow).
pub(crate) async fn lock_price(tx: &mut Tx, price_id: &str) -> Result<(), Failure> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("crm.price:{price_id}"))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

fn catalog_failure(e: &RevenueError) -> CrmError {
    match e {
        RevenueError::NotFound | RevenueError::Invalid(_) => {
            not_offered("The Stripe price does not exist in the catalog.")
        }
        RevenueError::Forbidden | RevenueError::DataClassRequired => CrmError::Forbidden,
        other => {
            tracing::warn!(reason = other.reason(), "the price catalog is unavailable");
            CrmError::Unavailable
        }
    }
}

/// The result of settling a patch's `price_id`.
pub(crate) enum PriceStep {
    Keep,
    Remove,
    Set(Box<StoredPrice>),
}

impl Service {
    fn catalog(&self) -> Result<std::sync::Arc<dyn RevenueCatalog>, CrmError> {
        self.deps
            .revenue
            .get()
            .cloned()
            .ok_or(CrmError::Unavailable)
    }

    /// Reads one catalog price in the pipeline's currency. `lock` held by the caller.
    async fn read_price(
        &self,
        cx: &Ctx,
        source: Option<&str>,
        price_id: &str,
        currency: &str,
    ) -> Result<CatalogPrice, CrmError> {
        self.catalog()?
            .catalog_price(cx, source, price_id, Some(currency))
            .await
            .map_err(|e| catalog_failure(&e))
    }

    /// Reads one catalog price of the source with row id `source_id` (PJ8h): the key-free read of
    /// a snapshot that kept the id.
    async fn read_price_of_source(
        &self,
        cx: &Ctx,
        source_id: Uuid,
        price_id: &str,
        currency: &str,
    ) -> Result<CatalogPrice, CrmError> {
        self.catalog()?
            .catalog_price_by_source_id(cx, source_id, price_id, Some(currency))
            .await
            .map_err(|e| catalog_failure(&e))
    }

    /// Reads one catalog price by the source key within `project` (PJ8h): the key is unique per
    /// project only, so a snapshot that kept no id resolves it in its deal's own project.
    pub(crate) async fn read_price_in_project(
        &self,
        cx: &Ctx,
        project: Uuid,
        source: &str,
        price_id: &str,
        currency: &str,
    ) -> Result<CatalogPrice, CrmError> {
        self.catalog()?
            .catalog_price_in_project(
                cx,
                Some(&project.to_string()),
                Some(source),
                price_id,
                Some(currency),
            )
            .await
            .map_err(|e| catalog_failure(&e))
    }

    /// Whether the pipeline offers a catalog price, and whether it counts one unit. `None`
    /// refuses it.
    async fn offered(
        &self,
        tx: &mut Tx,
        rule: &PipelineRule,
        price: &CatalogPrice,
    ) -> Result<Option<bool>, Failure> {
        if rule.manual() || price.not_offered.is_some() {
            return Ok(None);
        }
        if price.price_type == "one_time" && !rule.include_one_time {
            return Ok(None);
        }
        if !price
            .currency
            .eq_ignore_ascii_case(&pipeline_currency(rule))
        {
            return Ok(None);
        }
        let row: Option<bool> = sqlx::query_scalar(
            "SELECT quantity_one FROM crm.pipeline_offer WHERE pipeline_id = $1 AND product_id = $2 \
             AND (price_id IS NULL OR price_id = $3) ORDER BY (price_id IS NULL) LIMIT 1",
        )
        .bind(rule.id)
        .bind(&price.product_id)
        .bind(&price.price_id)
        .fetch_optional(&mut **tx)
        .await?;
        Ok(row)
    }

    /// Settles `price_id` of a deal patch in the caller's transaction. Picking a price the deal
    /// does not carry takes the price lock, reads the catalog, and refuses a price that is not
    /// offered, archived or not priceable in the currency (`422 crm.price_not_offered`); the
    /// price the deal already carries is always accepted and left as it is.
    pub(crate) async fn settle_price(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        rule: &PipelineRule,
        current: Option<&StoredPrice>,
        wanted: Option<&Option<String>>,
    ) -> Result<PriceStep, Failure> {
        let Some(wanted) = wanted else {
            return Ok(PriceStep::Keep);
        };
        let Some(id) = wanted else {
            return Ok(if current.is_some() {
                PriceStep::Remove
            } else {
                PriceStep::Keep
            });
        };
        if current.is_some_and(|c| &c.price_id == id) {
            return Ok(PriceStep::Keep);
        }
        lock_price(tx, id).await?;
        let price = self
            .read_price(cx, None, id, &pipeline_currency(rule))
            .await?;
        let Some(quantity_one) = self.offered(tx, rule, &price).await? else {
            return Err(not_offered("The pipeline does not offer this Stripe price.").into());
        };
        let stored = StoredPrice::of_catalog(&price, quantity_one, cx.now());
        // A price that cannot be evaluated at all (a malformed tier table) is not priceable.
        if let Err(e) = evaluate(&stored.snapshot, 1, &pipeline_currency(rule)) {
            tracing::warn!(error = %e, "an offered price cannot be evaluated");
            return Err(not_offered("The Stripe price cannot be priced in this currency.").into());
        }
        Ok(PriceStep::Set(Box::new(stored)))
    }

    /// Emits `crm.deal.updated` for a derived change (a recompute, a link) and saves the row.
    async fn save_derived(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        old: &DealRow,
        mut new: DealRow,
        mut changes: BTreeMap<String, FieldChange>,
    ) -> Result<(), Failure> {
        diff(
            &mut changes,
            "value_cents",
            &old.value_cents,
            &new.value_cents,
        )?;
        diff(
            &mut changes,
            "value_one_time_cents",
            &old.value_one_time_cents,
            &new.value_one_time_cents,
        )?;
        diff(
            &mut changes,
            "value_is_manual",
            &old.value_is_manual,
            &new.value_is_manual,
        )?;
        if changes.is_empty() {
            return Ok(());
        }
        new.version = next_version(old.version)?;
        new.updated_at = cx.now();
        new.updated_by = cx.actor().user_id().as_uuid();
        new.updated_via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        repo::save_deal(tx, &new).await?;
        self.emit(
            tx,
            "crm.deal.updated",
            &new.key(),
            new.id,
            new.version,
            &DealUpdatedV1 {
                company_id: new.company_id,
                changes,
            },
            acl_snapshot(&new.guard())?,
            super::deals::facets(&new),
        )
        .await
    }

    /// What the pipeline's current rule gives a deal (`company_custom` is its company's custom
    /// values); `None` on a manual pipeline or an unknown size. A value that cannot be evaluated
    /// (an overflow, a malformed snapshot) is a `422` that rolls the user's write back.
    pub(crate) async fn recompute_value(
        &self,
        tx: &mut Tx,
        row: &DealRow,
        company_custom: &Value,
    ) -> Result<Option<Computed>, Failure> {
        Self::lock_money(tx, row.pipeline_id).await?;
        let rule = load_rule(tx, &self.money_currencies(), row.pipeline_id).await?;
        let price = load_price(tx, row.id).await?;
        computed(
            &rule,
            company_custom,
            &row.custom,
            row.quantity,
            price.as_ref(),
        )
        .map_err(eval_failure)
    }

    /// Recomputes a deal that is being reopened under its pipeline's current rule; an overridden
    /// deal keeps its value. The caller saves the returned row with the rest of its change.
    pub(crate) async fn recomputed(
        &self,
        tx: &mut Tx,
        row: &DealRow,
    ) -> Result<Option<DealRow>, Failure> {
        if row.value_is_manual {
            return Ok(None);
        }
        let company: Value = sqlx::query_scalar("SELECT custom FROM crm.company WHERE id = $1")
            .bind(row.company_id)
            .fetch_one(&mut **tx)
            .await?;
        let Some(c) = self.recompute_value(tx, row, &company).await? else {
            return Ok(None);
        };
        let mut r = row.clone();
        set_value(&mut r, &c);
        Ok(Some(r))
    }

    /// The legacy value of a new deal: what the pipeline rule gives a company's unit count, or
    /// none on a manual pipeline.
    pub(crate) async fn rule_value(
        &self,
        tx: &mut Tx,
        pipeline_id: Uuid,
        company_custom: &Value,
        deal_custom: &Value,
    ) -> Result<Option<Computed>, Failure> {
        Self::lock_money(tx, pipeline_id).await?;
        let rule = load_rule(tx, &self.money_currencies(), pipeline_id).await?;
        computed(&rule, company_custom, deal_custom, None, None)
            .map_err(|_| super::invalid("/custom", "The deal value is too large.").into())
    }
}

// ------------------------------------------------------------------------- saving a rule

fn shape(rule: &PricingRule) -> Result<(), CrmError> {
    let mut errors = Vec::new();
    let mut check_label = |pointer: &str, label: &str| {
        let n = label.trim().chars().count();
        if !(1..=40).contains(&n) {
            errors.push(FieldError::new(
                pointer,
                CODE_RULE_INVALID,
                "The unit name has 1 to 40 characters.",
            ));
        }
    };
    check_label("/pricing/unit_label", &rule.unit_label);
    check_label("/pricing/unit_label_plural", &rule.unit_label_plural);
    if rule.mode == PricingMode::Stripe && rule.offer.is_empty() {
        errors.push(FieldError::new(
            "/pricing/offer",
            CODE_RULE_INVALID,
            "Offer at least one Stripe price, or switch the pipeline to Manual.",
        ));
    }
    if rule.offer.len() > MAX_OFFER {
        errors.push(FieldError::new(
            "/pricing/offer",
            CODE_RULE_INVALID,
            "A pipeline offers at most 500 products and prices.",
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for (i, o) in rule.offer.iter().enumerate() {
        let id_ok = |s: &str| (1..=255).contains(&s.chars().count());
        if !id_ok(&o.product_id) || o.price_id.as_deref().is_some_and(|p| !id_ok(p)) {
            errors.push(FieldError::new(
                format!("/pricing/offer/{i}"),
                CODE_RULE_INVALID,
                "A Stripe id has 1 to 255 characters.",
            ));
        } else if !seen.insert((o.product_id.clone(), o.price_id.clone().unwrap_or_default())) {
            errors.push(FieldError::new(
                format!("/pricing/offer/{i}"),
                CODE_RULE_INVALID,
                "Each product or price is offered once.",
            ));
        }
    }
    for (stage, pct) in &rule.stage_probabilities {
        if !(0..=100).contains(pct) {
            errors.push(FieldError::new(
                format!("/pricing/stage_probabilities/{stage}"),
                CODE_RULE_INVALID,
                "A win probability is 0 to 100 percent.",
            ));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(CrmError::Invalid(errors))
    }
}

/// Checks what needs the database: the counted field is an integer field of its entity and the
/// probabilities name open stages.
async fn check_rule(tx: &mut Tx, pipeline_id: Uuid, rule: &PricingRule) -> Result<(), Failure> {
    shape(rule)?;
    if let Some(field) = &rule.counted_field {
        let row = sqlx::query(
            "SELECT type, options FROM crm.custom_field_def WHERE entity_type = $1 AND key = $2 \
             AND archived_at IS NULL \
             AND project_id = (SELECT project_id FROM crm.pipeline WHERE id = $3)",
        )
        .bind(field.entity.as_str())
        .bind(&field.key)
        .bind(pipeline_id)
        .fetch_optional(&mut **tx)
        .await?;
        let integer = match row {
            Some(r) => {
                let kind: String = r.try_get("type")?;
                let options: Value = r.try_get("options")?;
                kind == "number" && options.get("integer").and_then(Value::as_bool) == Some(true)
            }
            None => false,
        };
        if !integer || !matches!(field.entity, FieldEntity::Company | FieldEntity::Deal) {
            return Err(bad_rule(
                "/pricing/counted_field",
                "The counted field must be an integer field of the company or the deal.",
            )
            .into());
        }
    }
    let open: Vec<String> =
        sqlx::query_scalar("SELECT key FROM crm.stage WHERE pipeline_id = $1 AND kind = 'open'")
            .bind(pipeline_id)
            .fetch_all(&mut **tx)
            .await?;
    for stage in rule.stage_probabilities.keys() {
        if !open.contains(stage) {
            return Err(bad_rule(
                &format!("/pricing/stage_probabilities/{stage}"),
                "Only open stages have a win probability; won is 100 and lost 0.",
            )
            .into());
        }
    }
    Ok(())
}

/// The rule a saved draft would make, for evaluation.
fn draft_rule(old: &PipelineRule, rule: &PricingRule) -> PipelineRule {
    PipelineRule {
        id: old.id,
        mode: match rule.mode {
            PricingMode::Manual => "manual".to_owned(),
            PricingMode::Stripe => "stripe".to_owned(),
        },
        unit_field_key: rule.counted_field.as_ref().map(|f| f.key.clone()),
        unit_field_entity: rule
            .counted_field
            .as_ref()
            .map_or_else(|| "company".to_owned(), |f| f.entity.as_str().to_owned()),
        include_one_time: rule.include_one_time,
        currency: old.currency.clone(),
    }
}

/// An open deal with what its value depends on.
struct Priced {
    row: DealRow,
    company_custom: Value,
    price: Option<StoredPrice>,
}

async fn with_context(tx: &mut Tx, rows: Vec<DealRow>) -> Result<Vec<Priced>, Failure> {
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let companies: Vec<Uuid> = rows.iter().map(|r| r.company_id).collect();
    let mut prices = load_prices(tx, &ids).await?;
    let customs: HashMap<Uuid, Value> =
        sqlx::query("SELECT id, custom FROM crm.company WHERE id = ANY($1)")
            .bind(&companies)
            .fetch_all(&mut **tx)
            .await?
            .iter()
            .map(|r| Ok((r.try_get("id")?, r.try_get("custom")?)))
            .collect::<Result<_, sqlx::Error>>()?;
    Ok(rows
        .into_iter()
        .map(|row| Priced {
            company_custom: customs.get(&row.company_id).cloned().unwrap_or(Value::Null),
            price: prices.remove(&row.id),
            row,
        })
        .collect())
}

/// What saving a rule does to one open deal (ADR-0111 "Changing the rule", the mockup's
/// `crmAfter`): closed deals never come here; switching to manual freezes values; switching away
/// from manual keeps every value as an override; an overridden deal keeps its value; the rest are
/// recomputed.
enum After {
    /// Value and flag stay.
    Frozen,
    /// The value stays; `becomes_override` marks a value kept over from a manual rule.
    Kept { becomes_override: bool },
    /// The new computed value.
    Recalc(Computed),
}

fn after(old_manual: bool, new: &PipelineRule, p: &Priced) -> After {
    if new.manual() {
        return After::Frozen;
    }
    if old_manual && has_value(&p.row) {
        return After::Kept {
            becomes_override: !p.row.value_is_manual,
        };
    }
    if !old_manual && p.row.value_is_manual {
        return After::Kept {
            becomes_override: false,
        };
    }
    match computed(
        new,
        &p.company_custom,
        &p.row.custom,
        p.row.quantity,
        p.price.as_ref(),
    ) {
        Ok(Some(c)) => After::Recalc(c),
        // A rule that cannot price this deal leaves it as it is.
        _ => After::Frozen,
    }
}

/// The quantity basis a draft offer gives a deal's price: the price's own entry first, else the
/// product's; `None` when the draft does not offer it (the deal keeps what it has).
fn draft_quantity_one(offer: &[PricingOffer], price: &StoredPrice) -> Option<bool> {
    let hit = |o: &&PricingOffer| {
        o.product_id == price.product_id && o.price_id.as_deref() == Some(price.price_id.as_str())
    };
    offer
        .iter()
        .find(hit)
        .or_else(|| {
            offer
                .iter()
                .find(|o| o.product_id == price.product_id && o.price_id.is_none())
        })
        .map(|o| o.quantity_one)
}

/// Whether the draft still offers the price a deal carries.
fn still_offered(rule: &PricingRule, price: &StoredPrice) -> bool {
    rule.mode == PricingMode::Stripe
        && (price.snapshot.price_type != "one_time" || rule.include_one_time)
        && rule.offer.iter().any(|o| {
            o.product_id == price.product_id
                && o.price_id.as_deref().is_none_or(|p| p == price.price_id)
        })
}

impl Service {
    /// Saves a pricing rule in the caller's transaction and recomputes the pipeline's open deals;
    /// returns the audit details (the rule before and after, the counts).
    pub(crate) async fn save_rule(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        pipeline_id: Uuid,
        rule: &PricingRule,
    ) -> Result<Value, Failure> {
        check_rule(tx, pipeline_id, rule).await?;
        let before = read_rule(tx, pipeline_id).await?;
        Self::lock_money(tx, pipeline_id).await?;
        let old = load_rule(tx, &self.money_currencies(), pipeline_id).await?;
        let new = draft_rule(&old, rule);
        sqlx::query(
            "UPDATE crm.pipeline SET value_mode = $2, unit_field_key = $3, unit_field_entity = $4, \
             unit_label = $5, unit_label_plural = $6, include_one_time = $7 WHERE id = $1",
        )
        .bind(pipeline_id)
        .bind(&new.mode)
        .bind(&new.unit_field_key)
        .bind(&new.unit_field_entity)
        .bind(rule.unit_label.trim())
        .bind(rule.unit_label_plural.trim())
        .bind(rule.include_one_time)
        .execute(&mut **tx)
        .await?;
        sqlx::query("DELETE FROM crm.pipeline_offer WHERE pipeline_id = $1")
            .bind(pipeline_id)
            .execute(&mut **tx)
            .await?;
        for o in &rule.offer {
            sqlx::query(
                "INSERT INTO crm.pipeline_offer (id, pipeline_id, product_id, price_id, quantity_one) \
                 VALUES ($1,$2,$3,$4,$5)",
            )
            .bind(Uuid::now_v7())
            .bind(pipeline_id)
            .bind(&o.product_id)
            .bind(&o.price_id)
            .bind(o.quantity_one)
            .execute(&mut **tx)
            .await?;
        }
        // The snapshots follow the saved offer's quantity basis (a plan counts one unit).
        sqlx::query(
            "UPDATE crm.deal_price dp SET quantity_one = COALESCE((SELECT o.quantity_one \
               FROM crm.pipeline_offer o WHERE o.pipeline_id = $1 \
                 AND o.product_id = dp.stripe_product_id \
                 AND (o.price_id IS NULL OR o.price_id = dp.stripe_price_id) \
               ORDER BY (o.price_id IS NULL) LIMIT 1), dp.quantity_one) \
             WHERE dp.deal_id IN (SELECT id FROM crm.deal WHERE pipeline_id = $1) \
               AND dp.quantity_one IS DISTINCT FROM COALESCE((SELECT o.quantity_one \
               FROM crm.pipeline_offer o WHERE o.pipeline_id = $1 \
                 AND o.product_id = dp.stripe_product_id \
                 AND (o.price_id IS NULL OR o.price_id = dp.stripe_price_id) \
               ORDER BY (o.price_id IS NULL) LIMIT 1), dp.quantity_one)",
        )
        .bind(pipeline_id)
        .execute(&mut **tx)
        .await?;
        for (stage, pct) in &rule.stage_probabilities {
            sqlx::query(
                "UPDATE crm.stage SET win_probability_pct = $3 WHERE pipeline_id = $1 AND key = $2",
            )
            .bind(pipeline_id)
            .bind(stage)
            .bind(pct)
            .execute(&mut **tx)
            .await?;
        }
        // Recompute the whole pipeline's open deals, whatever the caller may read.
        let mut q =
            sqlx::QueryBuilder::new(format!("{} WHERE d.pipeline_id = ", repo::DEAL_SELECT));
        q.push_bind(pipeline_id).push(
            " AND d.status = 'open' AND d.deleted_at IS NULL AND d.merged_into_id IS NULL \
             ORDER BY d.id FOR UPDATE OF d",
        );
        let rows = q
            .build()
            .fetch_all(&mut **tx)
            .await?
            .iter()
            .map(repo::deal_of)
            .collect::<Result<Vec<_>, _>>()?;
        let old_manual = old.manual();
        let (mut changed, mut kept) = (0_u64, 0_u64);
        for p in with_context(tx, rows).await? {
            let mut row = p.row.clone();
            match after(old_manual, &new, &p) {
                After::Frozen => continue,
                After::Kept { becomes_override } => {
                    kept += 1;
                    if !becomes_override {
                        continue;
                    }
                    row.value_is_manual = true;
                }
                After::Recalc(c) => {
                    if c.mrr == row.value_cents && c.one_time == row.value_one_time_cents {
                        continue;
                    }
                    changed += 1;
                    set_value(&mut row, &c);
                }
            }
            self.save_derived(tx, cx, &p.row, row, BTreeMap::new())
                .await?;
        }
        let after_rule = read_rule(tx, pipeline_id).await?;
        Ok(json!({
            "old": before,
            "new": after_rule,
            "changed": changed,
            "kept": kept,
        }))
    }

    /// What saving `rule` would change over the open deals the caller can read; writes nothing.
    pub(crate) async fn preview_pricing_in(
        &self,
        cx: &Ctx,
        slug: &str,
        rule: PricingRule,
    ) -> Result<PricingPreview, Failure> {
        self.module_access(cx, Action::Admin)?;
        if is_agent(cx) {
            return Err(CrmError::Forbidden.into());
        }
        wrapt_authz::require_admin(cx.principal()).map_err(|_| CrmError::Forbidden)?;
        let project = self.project(cx, false).await?;
        let mut tx = self.begin(cx).await?;
        let id = super::pipelines::pipeline_id(&mut tx, project, slug, false).await?;
        check_rule(&mut tx, id, &rule).await?;
        let old = load_rule(&mut tx, &self.currencies(), id).await?;
        let new = draft_rule(&old, &rule);
        // The caller's content-visibility, as the board applies it.
        let mut q =
            sqlx::QueryBuilder::new(format!("{} WHERE d.pipeline_id = ", repo::DEAL_SELECT));
        q.push_bind(id)
            .push(" AND d.status = 'open' AND d.deleted_at IS NULL AND c.deleted_at IS NULL AND ");
        repo::visible_deal(&mut q, cx.principal(), "d")?;
        q.push(" AND ");
        repo::visible(&mut q, cx.principal(), "c")?;
        q.push(" ORDER BY d.id");
        let rows = q
            .build()
            .fetch_all(&mut *tx)
            .await?
            .iter()
            .map(repo::deal_of)
            .collect::<Result<Vec<_>, _>>()?;
        let old_probs = read_rule(&mut tx, id).await?.stage_probabilities;
        let pct =
            |probs: &BTreeMap<String, i32>, stage: &str| probs.get(stage).copied().unwrap_or(0);
        let mut new_probs = old_probs.clone();
        new_probs.extend(rule.stage_probabilities.clone());
        let old_manual = old.manual();
        let mut out = PricingPreview::default();
        for mut p in with_context(&mut tx, rows).await? {
            out.open += 1;
            // The draft's own quantity basis, as saving it would leave the snapshot.
            if let Some(price) = p.price.as_mut()
                && let Some(one) = draft_quantity_one(&rule.offer, price)
            {
                price.quantity_one = one;
            }
            let (old_mrr, old_one) = (
                p.row.value_cents.unwrap_or(0),
                p.row.value_one_time_cents.unwrap_or(0),
            );
            let (new_mrr, new_one) = match after(old_manual, &new, &p) {
                After::Frozen => (old_mrr, old_one),
                After::Kept { .. } => {
                    out.kept += 1;
                    (old_mrr, old_one)
                }
                After::Recalc(c) => {
                    if c.mrr != p.row.value_cents || c.one_time != p.row.value_one_time_cents {
                        out.changed += 1;
                    }
                    (c.mrr.unwrap_or(0), c.one_time.unwrap_or(0))
                }
            };
            if p.price
                .as_ref()
                .is_some_and(|price| !still_offered(&rule, price))
            {
                out.gone += 1;
            }
            out.old_total_cents += old_mrr;
            out.new_total_cents += new_mrr;
            out.old_one_time_cents += old_one;
            out.new_one_time_cents += new_one;
            out.old_weighted_cents +=
                weighted(old_mrr, pct(&old_probs, &p.row.stage_key), true).unwrap_or(0);
            out.new_weighted_cents +=
                weighted(new_mrr, pct(&new_probs, &p.row.stage_key), true).unwrap_or(0);
        }
        Ok(out)
    }

    /// Links deals to a Stripe price without changing any value (ADR-0111 "Link existing deals").
    pub(crate) async fn link_deals_in(
        &self,
        cx: &Ctx,
        slug: &str,
        input: LinkDeals,
    ) -> Result<LinkDealsResult, Failure> {
        self.module_access(cx, Action::Admin)?;
        if is_agent(cx) {
            return Err(CrmError::Forbidden.into());
        }
        wrapt_authz::require_admin(cx.principal()).map_err(|_| CrmError::Forbidden)?;
        if input.deals.len() > 500 {
            return Err(super::invalid("/deals", "Link at most 500 deals at a time.").into());
        }
        let project = self.project(cx, true).await?;
        let (s, caller, slug) = (self.clone(), cx.clone(), slug.to_owned());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, slug, input) = (s.clone(), caller.clone(), slug.clone(), input.clone());
            Box::pin(async move { s.link_deals_tx(tx, &cx, project, &slug, &input).await })
        })
        .await
    }

    async fn link_deals_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        project: Uuid,
        slug: &str,
        input: &LinkDeals,
    ) -> Result<LinkDealsResult, Failure> {
        let pipeline_id = super::pipelines::pipeline_id(tx, project, slug, false).await?;
        Self::lock_money(tx, pipeline_id).await?;
        let rule = load_rule(tx, &self.money_currencies(), pipeline_id).await?;
        lock_price(tx, &input.price_id).await?;
        let price = self
            .read_price(cx, None, &input.price_id, &pipeline_currency(&rule))
            .await?;
        let Some(quantity_one) = self.offered(tx, &rule, &price).await? else {
            return Err(not_offered("The pipeline does not offer this Stripe price.").into());
        };
        let stored = StoredPrice::of_catalog(&price, quantity_one, cx.now());
        let mut out = LinkDealsResult::default();
        let skip = |out: &mut LinkDealsResult, deal: &str, reason: &str| {
            out.skipped.push(LinkSkipped {
                deal: deal.to_owned(),
                reason: reason.to_owned(),
            });
        };
        for key in &input.deals {
            let Some(which) = repo::parse_key(wrapt_crm_api::DEAL, key) else {
                skip(&mut out, key, "not_found");
                continue;
            };
            let row = match repo::read_deal(tx, cx.principal(), which, false, true).await {
                Ok(r) if r.pipeline_id == pipeline_id => r,
                Ok(_)
                | Err(Failure::Error(CrmError::NotFound | CrmError::AlreadyMerged { .. })) => {
                    skip(&mut out, key, "not_found");
                    continue;
                }
                Err(e) => return Err(e),
            };
            if super::require_row(cx, Action::Write, &row.guard()).is_err() {
                skip(&mut out, key, "not_found");
                continue;
            }
            if row.price_id.is_some() {
                skip(&mut out, key, "already_priced");
                continue;
            }
            let company: Value = sqlx::query_scalar("SELECT custom FROM crm.company WHERE id = $1")
                .bind(row.company_id)
                .fetch_one(&mut **tx)
                .await?;
            let Some(q) = quantity_of(&rule, &company, &row.custom, row.quantity, Some(&stored))
            else {
                skip(&mut out, key, "no_quantity");
                continue;
            };
            let Ok(e) = evaluate(&stored.snapshot, q, &pipeline_currency(&rule)) else {
                skip(&mut out, key, "value_differs");
                continue;
            };
            if e.mrr_cents != row.value_cents || e.one_time_cents != row.value_one_time_cents {
                skip(&mut out, key, "value_differs");
                continue;
            }
            out.linked.push(row.key());
            if input.dry_run {
                continue;
            }
            save_price(tx, row.id, &stored).await?;
            let mut changes = BTreeMap::new();
            changes.insert(
                "price_id".to_owned(),
                FieldChange {
                    from: Value::Null,
                    to: json!(stored.price_id),
                },
            );
            // The value does not change; the update says only that the price was linked.
            self.save_derived(tx, cx, &row, row.clone(), changes)
                .await?;
        }
        if !input.dry_run {
            wrapt_events::audit::record(
                tx,
                wrapt_events::audit::AuditDraft::new(
                    wrapt_events::audit::AuditCategory::DomainWrite,
                    "crm.deals_linked",
                    wrapt_events::audit::AuditOutcome::Success,
                )
                .details(json!({
                    "pipeline": slug,
                    "price_id": input.price_id,
                    "linked": out.linked.len(),
                    "skipped": out.skipped.len(),
                })),
            )
            .await?;
        }
        Ok(out)
    }
}

// --------------------------------------------------------------------- the price consumer

/// Whether the pipeline's offer still covers the price a deal carries.
async fn offered(tx: &mut Tx, rule: &PipelineRule, price: &StoredPrice) -> Result<bool, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM crm.pipeline_offer WHERE pipeline_id = $1 AND product_id = $2 \
         AND (price_id IS NULL OR price_id = $3))",
    )
    .bind(rule.id)
    .bind(&price.product_id)
    .bind(&price.price_id)
    .fetch_one(&mut **tx)
    .await?)
}

impl Service {
    /// Refreshes the snapshots of every deal that carries `price_id` of the source with row id
    /// `source_id` after Revenue reported the price changed (the `crm.prices` consumer), in the
    /// consumer's transaction. Takes the price lock first, whether or not a deal carries the
    /// price, so a pick that has read the catalog and not yet inserted is never overtaken.
    ///
    /// A snapshot that kept the source id matches on it and is read by it. An old one (the key
    /// only, PJ8h) matches on `source_key` and is read through its deal's project: it belongs to
    /// this change only when that project's source of the key has this id, and the refresh then
    /// fills the id in.
    pub(crate) async fn refresh_price(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        source_id: Uuid,
        source_key: &str,
        price_id: &str,
    ) -> Result<(), Failure> {
        lock_price(tx, price_id).await?;
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT deal_id FROM crm.deal_price WHERE stripe_price_id = $1 \
             AND (source_id = $2 OR (source_id IS NULL AND source_key = $3)) ORDER BY deal_id",
        )
        .bind(price_id)
        .bind(source_id)
        .bind(source_key)
        .fetch_all(&mut **tx)
        .await?;
        if ids.is_empty() {
            return Ok(());
        }
        // Lock the deals in id order, then read their snapshots.
        let mut q = sqlx::QueryBuilder::new(format!("{} WHERE d.id = ANY(", repo::DEAL_SELECT));
        q.push_bind(ids.clone())
            .push(") AND d.deleted_at IS NULL ORDER BY d.id FOR UPDATE OF d");
        let rows = q
            .build()
            .fetch_all(&mut **tx)
            .await?
            .iter()
            .map(repo::deal_of)
            .collect::<Result<Vec<_>, _>>()?;
        // The fresh read per (project of an old snapshot, currency); a snapshot with the id shares
        // one read per currency.
        let mut fresh: HashMap<(Option<Uuid>, String), Option<CatalogPrice>> = HashMap::new();
        for p in with_context(tx, rows).await? {
            let Some(current) = &p.price else { continue };
            // A concurrent edit may have moved the deal to another price while this refresh
            // waited for the deal lock: that deal is no longer this price's to refresh.
            let ours = match current.source_id {
                Some(id) => id == source_id,
                None => current.source_key == source_key,
            };
            if current.price_id != price_id || !ours {
                continue;
            }
            Self::lock_money(tx, p.row.pipeline_id).await?;
            let rule = load_rule(tx, &self.money_currencies(), p.row.pipeline_id).await?;
            let currency = current.snapshot.currency.clone();
            let project: Option<Uuid> = match current.source_id {
                Some(_) => None,
                None => Some(
                    sqlx::query_scalar("SELECT project_id FROM crm.pipeline WHERE id = $1")
                        .bind(p.row.pipeline_id)
                        .fetch_one(&mut **tx)
                        .await?,
                ),
            };
            let slot = (project, currency.clone());
            if !fresh.contains_key(&slot) {
                let read = match project {
                    Some(project) => {
                        self.read_price_in_project(cx, project, source_key, price_id, &currency)
                            .await
                    }
                    None => {
                        self.read_price_of_source(cx, source_id, price_id, &currency)
                            .await
                    }
                };
                let read = match read {
                    Ok(price) => Some(price),
                    // The catalog no longer lists it: leave the snapshot, mark it archived.
                    Err(CrmError::Invalid(_)) => None,
                    Err(e) => return Err(e.into()),
                };
                fresh.insert(slot.clone(), read);
            }
            let read = fresh.get(&slot).and_then(Option::as_ref);
            // An old snapshot whose project's source of the key is another one is not this
            // change's: it belongs to a same-key source of another project.
            if project.is_some()
                && let Some(price) = read
                && price.source_id.is_some_and(|id| id != source_id)
            {
                continue;
            }
            // An old snapshot's price the project's source does not list cannot be shown to be
            // this change's: leave it to the backfill.
            if project.is_some() && read.is_none() {
                continue;
            }
            let mut next = current.clone();
            match read {
                None => next.active_in_stripe = false,
                Some(price) => match price.not_offered {
                    // Archived: only the flag changes; the deal keeps its value.
                    Some(NotOffered::Archived | NotOffered::ProductArchived) => {
                        next.active_in_stripe = false;
                        next.source_id = price.source_id.or(next.source_id);
                    }
                    // Not priceable in the currency any more: keep what the deal has.
                    Some(_) => continue,
                    None => {
                        // A price the pipeline no longer offers stays as the deal has it.
                        if !rule.manual() && !offered(tx, &rule, current).await? {
                            continue;
                        }
                        next = StoredPrice::of_catalog(price, current.quantity_one, cx.now());
                        next.source_key = price.source_key.clone();
                    }
                },
            }
            if next.snapshot_hash == current.snapshot_hash
                && next.active_in_stripe == current.active_in_stripe
                && next.source_id == current.source_id
            {
                continue;
            }
            save_price(tx, p.row.id, &next).await?;
            // The value follows only a refreshed snapshot, never an archive flag.
            if next.active_in_stripe
                && p.row.status == "open"
                && !p.row.value_is_manual
                && let Ok(Some(c)) = computed(
                    &rule,
                    &p.company_custom,
                    &p.row.custom,
                    p.row.quantity,
                    Some(&next),
                )
                && (c.mrr != p.row.value_cents || c.one_time != p.row.value_one_time_cents)
            {
                let mut row = p.row.clone();
                set_value(&mut row, &c);
                self.save_derived(tx, cx, &p.row, row, BTreeMap::new())
                    .await?;
            }
        }
        Ok(())
    }
}

// ------------------------------------------------------------------------------ the read shape

/// Fills the pricing parts of cards (the one-time amount, the computed value, the override flag,
/// the typed quantity, the price and the weighted value) from the deals' rows and snapshots, in a
/// constant number of statements, and returns each deal's effective quantity (the typed one, one
/// for a plan, or the counted field) for the CSV. Never reads the catalog.
pub(crate) async fn price_cards(
    tx: &mut Tx,
    currencies: &super::project::Currencies,
    cards: Vec<&mut wrapt_crm_api::DealCard>,
) -> Result<HashMap<Uuid, Option<i64>>, Failure> {
    let mut quantities = HashMap::new();
    if cards.is_empty() {
        return Ok(quantities);
    }
    let ids: Vec<Uuid> = cards.iter().map(|c| c.id.as_uuid()).collect();
    let rows = sqlx::query(
        "SELECT d.id, d.pipeline_id, d.quantity, d.value_is_manual, d.value_one_time_cents, \
         d.custom, c.custom AS company_custom, s.win_probability_pct \
         FROM crm.deal d JOIN crm.company c ON c.id = d.company_id \
         JOIN crm.stage s ON s.id = d.stage_id WHERE d.id = ANY($1)",
    )
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?;
    let mut prices = load_prices(tx, &ids).await?;
    let mut rules: HashMap<Uuid, PipelineRule> = HashMap::new();
    let mut by_id: HashMap<Uuid, PgRow> = HashMap::new();
    for row in rows {
        let pipeline: Uuid = row.try_get("pipeline_id")?;
        if let std::collections::hash_map::Entry::Vacant(slot) = rules.entry(pipeline) {
            slot.insert(load_rule(tx, currencies, pipeline).await?);
        }
        by_id.insert(row.try_get("id")?, row);
    }
    for card in cards {
        let id = card.id.as_uuid();
        let Some(row) = by_id.get(&id) else { continue };
        let rule = &rules[&row.try_get::<Uuid, _>("pipeline_id")?];
        let (company_custom, deal_custom): (Value, Value) =
            (row.try_get("company_custom")?, row.try_get("custom")?);
        let typed: Option<i32> = row.try_get("quantity")?;
        let price = prices.remove(&id);
        let value = computed(rule, &company_custom, &deal_custom, typed, price.as_ref())
            .ok()
            .flatten();
        card.value_one_time_cents = row.try_get("value_one_time_cents")?;
        card.computed_value_cents = value.as_ref().and_then(|c| c.mrr);
        card.computed_one_time_cents = value.as_ref().and_then(|c| c.one_time);
        let quantity = quantity_of(rule, &company_custom, &deal_custom, typed, price.as_ref());
        card.effective_quantity = if rule.manual() { None } else { quantity };
        card.billed_cents = value.as_ref().and_then(|c| c.billed);
        card.value_overridden =
            row.try_get::<bool, _>("value_is_manual")? && price.is_some() && !rule.manual();
        card.quantity = typed.map(i64::from);
        card.weighted_value_cents = card.value_cents.and_then(|v| {
            weighted(
                v,
                row.try_get("win_probability_pct").unwrap_or(0),
                card.status == wrapt_crm_api::DealStatus::Open,
            )
        });
        quantities.insert(id, quantity);
        card.price = price.as_ref().map(super::view::deal_price);
    }
    Ok(quantities)
}

// ------------------------------------------------------------------------------ stage hints

/// The sample a suggested percent needs (ADR-0111 amendment 2026-11-12); a constant, not a
/// setting.
pub(crate) const HINT_MIN_CLOSED: u32 = 20;
/// The trailing window of the history, in months.
pub(crate) const HINT_WINDOW_MONTHS: u32 = 12;

/// `round(100 x won / closed)` half up, or none below the sample.
pub(crate) fn suggested_pct(won: u64, closed: u64) -> Option<i32> {
    if closed < u64::from(HINT_MIN_CLOSED) {
        return None;
    }
    i32::try_from((won * 200 + closed) / (closed * 2)).ok()
}

impl Service {
    /// Access to the hints. A grant limited to named CRM entities cannot pass the row-free module
    /// check; it still reads the hints, counted over exactly its entities by the row predicates.
    fn hints_access(&self, cx: &Ctx) -> Result<(), CrmError> {
        let limited = cx
            .principal()
            .agent
            .as_ref()
            .and_then(|a| a.resource_limit.as_ref())
            .is_some_and(|l| l.limits(wrapt_crm_api::MODULE));
        if limited {
            self.enabled(cx)
        } else {
            self.module_access(cx, Action::Read)
        }
    }

    /// The slug of the first pipeline, for the agent view of the hints; reachable by a
    /// resource-limited grant too (a pipeline is not a row of the grant).
    pub(crate) async fn first_pipeline_slug_for_hints(&self, cx: &Ctx) -> Result<String, Failure> {
        self.hints_access(cx)?;
        let project = self.project(cx, false).await?;
        let mut tx = self.begin(cx).await?;
        let mut q =
            sqlx::QueryBuilder::new("SELECT slug FROM crm.pipeline WHERE archived_at IS NULL AND ");
        repo::push_in_project(&mut q, "project_id", project);
        q.push(" ORDER BY slug LIMIT 1");
        let slug: Option<String> = q.build_query_scalar().fetch_optional(&mut *tx).await?;
        slug.ok_or_else(|| CrmError::NotFound.into())
    }

    /// The history hint of each open stage: for the deals the caller can read (the content
    /// predicates and deletion filters of the board and the CSV, applied before anything is
    /// counted), the closed ones that entered the stage in the trailing window, and how many won.
    /// Counts only; no deal is named. Agents may read it.
    pub(crate) async fn stage_hints_in(
        &self,
        cx: &Ctx,
        slug: &str,
    ) -> Result<wrapt_crm_api::StageHints, Failure> {
        self.hints_access(cx)?;
        let project = self.project(cx, false).await?;
        let mut tx = self.begin(cx).await?;
        let id = super::pipelines::pipeline_id(&mut tx, project, slug, false).await?;
        let mut q = sqlx::QueryBuilder::new(
            "SELECT s.key, COALESCE(x.closed, 0) AS closed, COALESCE(x.won, 0) AS won \
             FROM crm.stage s LEFT JOIN (\
               SELECT e.stage_id, count(DISTINCT d.id) AS closed, \
                      count(DISTINCT d.id) FILTER (WHERE d.status = 'won') AS won \
               FROM crm.deal_stage_entry e JOIN crm.deal d ON d.id = e.deal_id \
               JOIN crm.company c ON c.id = d.company_id \
               WHERE d.pipeline_id = ",
        );
        q.push_bind(id)
            .push(" AND d.status IN ('won', 'lost') AND d.deleted_at IS NULL AND c.deleted_at IS NULL AND e.entered_at >= ")
            .push_bind(cx.now())
            .push(format!(
                "::timestamptz - interval '{HINT_WINDOW_MONTHS} months' AND "
            ));
        repo::visible_deal(&mut q, cx.principal(), "d")?;
        q.push(" AND ");
        repo::visible(&mut q, cx.principal(), "c")?;
        q.push(" GROUP BY e.stage_id) x ON x.stage_id = s.id WHERE s.pipeline_id = ")
            .push_bind(id)
            .push(" AND s.kind = 'open' ORDER BY s.position");
        let items = q
            .build()
            .fetch_all(&mut *tx)
            .await?
            .iter()
            .map(|r| {
                let closed = u64::try_from(r.try_get::<i64, _>("closed")?).unwrap_or(0);
                let won = u64::try_from(r.try_get::<i64, _>("won")?).unwrap_or(0);
                Ok(wrapt_crm_api::StageHint {
                    stage: r.try_get("key")?,
                    suggested_pct: suggested_pct(won, closed),
                    closed,
                    won,
                    min_closed: HINT_MIN_CLOSED,
                    window_months: HINT_WINDOW_MONTHS,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
        Ok(wrapt_crm_api::StageHints {
            pipeline: slug.to_owned(),
            items,
        })
    }
}
