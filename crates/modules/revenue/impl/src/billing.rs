//! The Billing section of an organization's record (ADR-0126 section 7): what the Stripe
//! customers linked to it pay, from the state the last published build left in Postgres.

use std::collections::{BTreeMap, BTreeSet};

use uuid::Uuid;
use wrapt_core::{Ctx, Date, Timestamp};
use wrapt_directory_api::{DirectoryError, SectionField, SectionProvider, SectionValue};
use wrapt_revenue_api::{MODULE, RevenueError};

use crate::Service;
use crate::access::Need;

/// The section of the manifest.
const BILLING: &str = "revenue.billing";

#[derive(sqlx::FromRow)]
struct CustomerRow {
    company_id: Uuid,
    /// None until a published build knows the customer.
    mrr_cents: Option<i64>,
    currency: Option<String>,
    status: Option<String>,
    plan: Option<String>,
    paying_since: Option<Timestamp>,
}

/// The provider of Revenue's section. A caller without `dc:revenue`, and everyone while Revenue
/// is switched off, sees no section.
#[derive(Clone)]
pub struct BillingSection(Service);

impl BillingSection {
    /// A provider over the service.
    #[must_use]
    pub const fn new(service: Service) -> Self {
        Self(service)
    }

    async fn customers(
        &self,
        cx: &Ctx,
        companies: &[Uuid],
    ) -> Result<Vec<CustomerRow>, RevenueError> {
        let sources: Vec<Uuid> = self
            .0
            .visible_sources(cx, None, false)
            .await?
            .list
            .into_iter()
            .map(|s| s.id)
            .collect();
        let mut tx = self.0.begin(cx).await?;
        let rows = sqlx::query_as(
            "SELECT l.company_id, c.mrr_cents, c.currency, c.status, c.plan, c.paying_since
             FROM revenue.customer_link l
             LEFT JOIN revenue.customer_state c
               ON c.source_id = l.source_id AND c.stripe_customer_id = l.stripe_customer_id
             WHERE l.valid_to IS NULL AND l.company_id = ANY($1) AND l.source_id = ANY($2)",
        )
        .bind(companies)
        .bind(&sources)
        .fetch_all(&mut *tx)
        .await
        .map_err(crate::service::unavailable)?;
        tx.rollback().await.map_err(crate::service::unavailable)?;
        Ok(rows)
    }
}

/// `past_due` as people read it.
fn status_label(status: &str) -> String {
    let text = status.replace('_', " ");
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().collect::<String>() + chars.as_str()
    })
}

fn joined(values: &BTreeSet<String>) -> SectionValue {
    SectionValue::Text(values.iter().cloned().collect::<Vec<_>>().join(", "))
}

/// The lines of one company: its customers, the MRR per currency, the plans, the statuses and
/// the earliest start of a customer that pays.
fn lines(customers: &[&CustomerRow]) -> Vec<SectionField> {
    let field = |id: &str, label: &str, value: SectionValue| SectionField {
        id: id.to_owned(),
        label: label.to_owned(),
        value,
    };
    let count = i64::try_from(customers.len()).unwrap_or(i64::MAX);
    let mut out = vec![field(
        "customers",
        "Stripe customers",
        SectionValue::Number(count),
    )];
    let mut mrr: BTreeMap<String, i64> = BTreeMap::new();
    for c in customers {
        if let (Some(cents), Some(currency)) = (c.mrr_cents, &c.currency) {
            *mrr.entry(currency.to_lowercase()).or_default() += cents;
        }
    }
    for (currency, minor) in mrr {
        let id = format!("mrr_{currency}");
        out.push(field(&id, "MRR", SectionValue::Money { minor, currency }));
    }
    let plans: BTreeSet<String> = customers.iter().filter_map(|c| c.plan.clone()).collect();
    if !plans.is_empty() {
        out.push(field("plan", "Plan", joined(&plans)));
    }
    let statuses: BTreeSet<String> = customers
        .iter()
        .filter_map(|c| c.status.as_deref().map(status_label))
        .collect();
    if !statuses.is_empty() {
        out.push(field("status", "Status", joined(&statuses)));
    }
    let since: Option<Date> = customers
        .iter()
        .filter_map(|c| c.paying_since)
        .min()
        .and_then(|at| Date::from_jiff(at.as_jiff().to_zoned(jiff::tz::TimeZone::UTC).date()).ok());
    if let Some(since) = since {
        out.push(field(
            "paying_since",
            "Paying since",
            SectionValue::Date(since),
        ));
    }
    out
}

#[async_trait::async_trait]
impl SectionProvider for BillingSection {
    fn plugin(&self) -> &str {
        MODULE
    }

    async fn facets_for_many(
        &self,
        cx: &Ctx,
        section: &str,
        entities: &[Uuid],
    ) -> Result<BTreeMap<Uuid, Vec<SectionField>>, DirectoryError> {
        if section != BILLING || self.0.check(cx, Need::Read).is_err() {
            return Ok(BTreeMap::new());
        }
        let rows = self
            .customers(cx, entities)
            .await
            .map_err(|e| DirectoryError::Internal(e.to_string()))?;
        let mut by_company: BTreeMap<Uuid, Vec<&CustomerRow>> = BTreeMap::new();
        for row in &rows {
            by_company.entry(row.company_id).or_default().push(row);
        }
        Ok(by_company
            .into_iter()
            .map(|(id, customers)| (id, lines(&customers)))
            .collect())
    }
}
