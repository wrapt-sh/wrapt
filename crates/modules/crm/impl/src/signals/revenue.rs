//! Revenue facts (CC5 D4, D11): `crm.revenue_customer` holds each customer's latest state
//! (a row without a company is an ordering tombstone), and `revenue.movement` items carry the
//! `revenue` data class. Both are ordered by `as_of`.

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_crm_api::{FeedOutcome, RevenueCustomerFact, RevenueMovementFact};
use wrapt_db::Tx;

use super::REVENUE_CLASS;
use super::items::{FeedItem, Mode, Put};
use super::resolve::Resolved;
use super::rules::Change;
use crate::service::{Failure, Service};

impl Service {
    /// A `revenue_customer` fact. A later fact without a company clears the mapping; a delayed
    /// older fact cannot bring it back.
    pub(super) async fn revenue_customer(
        &self,
        tx: &mut Tx,
        _cx: &Ctx,
        f: &RevenueCustomerFact,
    ) -> Result<FeedOutcome, Failure> {
        let stored: Option<Option<Uuid>> = sqlx::query_scalar(
            "SELECT company_id FROM crm.revenue_customer \
             WHERE source_id = $1 AND customer_ref = $2 FOR UPDATE",
        )
        .bind(&f.source.id)
        .bind(&f.customer_ref)
        .fetch_optional(&mut **tx)
        .await?;
        let target = match &f.company {
            Some(key) => self.resolve(tx, key).await?,
            None => None,
        };
        // A company the CRM does not have is dropped, unless the customer was mapped before: then
        // the fact unmaps it.
        if f.company.is_some() && target.is_none() && stored.is_none() {
            return Ok(FeedOutcome::Unmatched);
        }
        if !self.fresh(tx, &f.fact_id).await? {
            return Ok(FeedOutcome::Duplicate);
        }
        let done = sqlx::query(
            "INSERT INTO crm.revenue_customer (source_id, customer_ref, company_id, source_label, \
             currency, mrr_cents, plan, billing_interval, seats, status, paying_since, as_of) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) \
             ON CONFLICT (source_id, customer_ref) DO UPDATE SET company_id = EXCLUDED.company_id, \
               source_label = EXCLUDED.source_label, currency = EXCLUDED.currency, \
               mrr_cents = EXCLUDED.mrr_cents, plan = EXCLUDED.plan, \
               billing_interval = EXCLUDED.billing_interval, seats = EXCLUDED.seats, \
               status = EXCLUDED.status, paying_since = EXCLUDED.paying_since, \
               as_of = EXCLUDED.as_of \
             WHERE revenue_customer.as_of < EXCLUDED.as_of",
        )
        .bind(&f.source.id)
        .bind(&f.customer_ref)
        .bind(target.as_ref().map(|c| c.id))
        .bind(&f.source.label)
        .bind(&f.currency)
        .bind(f.mrr_cents)
        .bind(&f.plan)
        .bind(&f.billing_interval)
        .bind(f.seats.map(i64::from))
        .bind(f.status.as_str())
        .bind(f.paying_since)
        .bind(f.as_of)
        .execute(&mut **tx)
        .await?;
        if done.rows_affected() == 0 {
            return Ok(FeedOutcome::Stale);
        }
        let mut touched: Vec<Uuid> = stored.flatten().into_iter().collect();
        touched.extend(target.map(|c| c.id));
        touched.sort();
        touched.dedup();
        self.refresh_summaries(tx, &touched).await?;
        Ok(FeedOutcome::Applied)
    }

    /// A `revenue_movement` fact: one `revenue.movement` item of class `revenue`. A restatement
    /// updates it and never fires a rule.
    pub(super) async fn revenue_movement(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        company: &Resolved,
        f: &RevenueMovementFact,
    ) -> Result<FeedOutcome, Failure> {
        let item = FeedItem {
            kind: "revenue.movement",
            source_module: "revenue",
            occurred_at: f.effective_at,
            dedupe_key: format!("revenue.movement:{}", f.movement_id),
            visibility_ref: company.key.clone(),
            visibility_entity_id: company.id,
            subject_ref: None,
            data_class: Some(REVENUE_CLASS),
            payload: json!({
                "v": 1, "movement_type": f.movement_type, "mrr_delta_cents": f.mrr_delta_cents,
                "mrr_before_cents": f.mrr_before_cents, "mrr_after_cents": f.mrr_after_cents,
                "currency": f.currency, "inferred": f.inferred, "restated": f.restated,
                "detail": f.detail, "source": f.source, "evidence": f.evidence,
            }),
            as_of: Some(f.as_of),
        };
        match self.put_item(tx, company, &item, Mode::Newer).await? {
            Put::Stale => Ok(FeedOutcome::Stale),
            Put::Inserted(id) => {
                if !f.restated {
                    self.after_fact(
                        tx,
                        cx,
                        Change::RevenueMovement {
                            company,
                            fact: f,
                            item: id,
                        },
                    )
                    .await?;
                }
                Ok(FeedOutcome::Applied)
            }
            Put::Updated(_) => Ok(FeedOutcome::Applied),
        }
    }
}

/// One customer row, as the summary needs it.
pub(super) struct CustomerRow {
    pub(super) source_label: String,
    pub(super) currency: String,
    pub(super) mrr_cents: i64,
    pub(super) plan: Option<String>,
    pub(super) seats: Option<i64>,
    pub(super) status: String,
    pub(super) paying_since: Option<wrapt_core::Date>,
}

impl CustomerRow {
    pub(super) fn from_row(row: &sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            source_label: row.try_get("source_label")?,
            currency: row.try_get("currency")?,
            mrr_cents: row.try_get("mrr_cents")?,
            plan: row.try_get("plan")?,
            seats: row.try_get("seats")?,
            status: row.try_get("status")?,
            paying_since: row.try_get("paying_since")?,
        })
    }

    fn active(&self) -> bool {
        matches!(self.status.as_str(), "paying" | "past_due")
    }
}

/// The revenue columns of the summary (D5).
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct RevenueColumns {
    pub(super) mrr_cents: Option<i64>,
    pub(super) mrr_currency: Option<String>,
    pub(super) seats: Option<i64>,
    pub(super) plan: Option<String>,
    pub(super) billing_status: Option<&'static str>,
    pub(super) paying_since: Option<wrapt_core::Date>,
    pub(super) customer_of: Vec<String>,
}

/// Totals over the customers in the company's largest-MRR currency. A company whose customers
/// all stopped shows `churned` (or `never_paid`) with zero MRR.
pub(super) fn revenue_columns(customers: &[CustomerRow]) -> RevenueColumns {
    let active: Vec<&CustomerRow> = customers.iter().filter(|c| c.active()).collect();
    if active.is_empty() {
        let status = if customers.is_empty() {
            return RevenueColumns::default();
        } else if customers.iter().any(|c| c.status == "churned") {
            "churned"
        } else {
            "never_paid"
        };
        let mut currencies: Vec<&str> = customers.iter().map(|c| c.currency.as_str()).collect();
        currencies.sort_unstable();
        return RevenueColumns {
            mrr_cents: Some(0),
            mrr_currency: currencies.first().map(|c| (*c).to_owned()),
            billing_status: Some(status),
            ..RevenueColumns::default()
        };
    }
    let mut totals: std::collections::BTreeMap<&str, i64> = std::collections::BTreeMap::new();
    for c in &active {
        *totals.entry(c.currency.as_str()).or_default() += c.mrr_cents;
    }
    let top = totals
        .iter()
        .max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))
        .map(|(currency, _)| *currency)
        .unwrap_or_default();
    let in_top: Vec<&&CustomerRow> = active.iter().filter(|c| c.currency == top).collect();
    let seats: Vec<i64> = in_top.iter().filter_map(|c| c.seats).collect();
    let biggest = in_top.iter().max_by(|a, b| {
        a.mrr_cents
            .cmp(&b.mrr_cents)
            .then_with(|| b.source_label.cmp(&a.source_label))
    });
    let mut labels: Vec<String> = active.iter().map(|c| c.source_label.clone()).collect();
    labels.sort();
    labels.dedup();
    RevenueColumns {
        mrr_cents: Some(totals[top]),
        mrr_currency: Some(top.to_owned()),
        seats: (!seats.is_empty()).then(|| seats.iter().sum()),
        plan: biggest.and_then(|c| c.plan.clone()),
        billing_status: Some(if in_top.iter().any(|c| c.status == "paying") {
            "paying"
        } else {
            "past_due"
        }),
        paying_since: in_top.iter().filter_map(|c| c.paying_since).min(),
        customer_of: labels,
    }
}
