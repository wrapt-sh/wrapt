//! The signal columns of `crm.company_summary` (CC5 D5), recomputed from stored rows in the
//! same transaction as every write that can change them: web numbers from the `web.day` items,
//! product numbers from the linked accounts' usage and health, revenue numbers from the
//! company's `revenue_customer` rows.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Date;
use wrapt_db::Tx;

use super::revenue::{CustomerRow, revenue_columns};
use crate::service::{Failure, Service, unavailable};

impl Service {
    /// Serializes the rebuilds of one company's weekly product item and summary columns until
    /// the transaction ends: every path that reads their inputs takes it first, so a later
    /// writer always sees what an earlier one committed.
    pub(crate) async fn lock_aggregates(&self, tx: &mut Tx, company: Uuid) -> Result<(), Failure> {
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended('crm.aggregate:' || $1::text, 0))",
        )
        .bind(company)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// Recomputes the web, product and revenue columns of the summary rows of `companies`
    /// (which must exist) in a constant number of statements: the advisory locks of all of them
    /// in id order (the key text is `lock_aggregates`' own, so the two conflict), one web
    /// update, one product update, one revenue select and one revenue update.
    pub(crate) async fn refresh_signal_columns_many(
        &self,
        tx: &mut Tx,
        companies: &[Uuid],
    ) -> Result<(), Failure> {
        let ids: Vec<Uuid> = companies
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        // Ascending id order, so two writers over overlapping sets cannot wait on each other.
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended('crm.aggregate:' || t.id::text, 0)) \
             FROM unnest($1::uuid[]) AS t(id) ORDER BY t.id",
        )
        .bind(&ids)
        .execute(&mut **tx)
        .await?;
        let today = Date::from_jiff(
            self.deps
                .clock
                .now()
                .as_jiff()
                .to_zoned(jiff::tz::TimeZone::UTC)
                .date(),
        )
        .map_err(unavailable)?;
        // The last seven calendar days including today. NULL means "no web data".
        sqlx::query(
            "UPDATE crm.company_summary s SET web_views_7d = w.views, web_people_7d = w.people \
             FROM (SELECT i.id, \
                     CASE WHEN count(t.id) = 0 THEN NULL ELSE COALESCE(sum( \
                       (t.payload->>'pageviews')::bigint) FILTER (WHERE (t.payload->>'date')::date \
                       BETWEEN $2::date - 6 AND $2::date), 0)::bigint END AS views, \
                     CASE WHEN count(t.id) = 0 THEN NULL ELSE COALESCE(sum( \
                       (t.payload->>'people')::bigint) FILTER (WHERE (t.payload->>'date')::date \
                       BETWEEN $2::date - 6 AND $2::date), 0)::bigint END AS people \
                   FROM unnest($1::uuid[]) AS i(id) LEFT JOIN crm.timeline_item t \
                     ON t.company_id = i.id AND t.kind = 'web.day' \
                   GROUP BY i.id) w \
             WHERE s.company_id = w.id",
        )
        .bind(&ids)
        .bind(today)
        .execute(&mut **tx)
        .await?;
        // Product: the sum over linked accounts on the newest date any of them reported, and the
        // worst health among them.
        sqlx::query(
            "WITH linked AS (SELECT company_id, namespace, account_id FROM crm.company_account \
                 WHERE company_id = ANY($1) AND status = 'linked'), \
             usage AS (SELECT l.company_id, u.date, u.active_users_7d FROM linked l \
                 JOIN crm.account_usage u ON u.namespace = l.namespace \
                   AND u.account_id = l.account_id), \
             newest AS (SELECT company_id, max(date) AS d FROM usage GROUP BY company_id), \
             users AS (SELECT n.company_id, COALESCE(sum(u.active_users_7d), 0)::bigint AS v \
                 FROM newest n JOIN usage u ON u.company_id = n.company_id AND u.date = n.d \
                 GROUP BY n.company_id), \
             worst AS (SELECT DISTINCT ON (l.company_id) l.company_id, p.health \
                 FROM linked l JOIN crm.product_account p \
                   ON p.namespace = l.namespace AND p.account_id = l.account_id \
                 WHERE p.health IS NOT NULL \
                 ORDER BY l.company_id, \
                   CASE p.health WHEN 'dormant' THEN 0 WHEN 'at_risk' THEN 1 ELSE 2 END) \
             UPDATE crm.company_summary s SET \
               product_active_users_7d = (SELECT v FROM users WHERE company_id = s.company_id), \
               product_health = (SELECT health FROM worst WHERE company_id = s.company_id) \
             WHERE s.company_id = ANY($1)",
        )
        .bind(&ids)
        .execute(&mut **tx)
        .await?;
        let rows = sqlx::query(
            "SELECT company_id, source_label, currency, mrr_cents, plan, seats, status, \
               paying_since FROM crm.revenue_customer WHERE company_id = ANY($1)",
        )
        .bind(&ids)
        .fetch_all(&mut **tx)
        .await?;
        let mut by_company: BTreeMap<Uuid, Vec<CustomerRow>> = BTreeMap::new();
        for row in &rows {
            by_company
                .entry(row.try_get("company_id")?)
                .or_default()
                .push(CustomerRow::from_row(row)?);
        }
        let mut mrr_cents: Vec<Option<i64>> = Vec::new();
        let mut mrr_currency: Vec<Option<String>> = Vec::new();
        let mut seats: Vec<Option<i64>> = Vec::new();
        let mut plan: Vec<Option<String>> = Vec::new();
        let mut billing_status: Vec<Option<String>> = Vec::new();
        let mut paying_since: Vec<Option<Date>> = Vec::new();
        let mut customer_of: Vec<serde_json::Value> = Vec::new();
        for id in &ids {
            let r = revenue_columns(by_company.get(id).map_or(&[][..], Vec::as_slice));
            mrr_cents.push(r.mrr_cents);
            mrr_currency.push(r.mrr_currency);
            seats.push(r.seats);
            plan.push(r.plan);
            billing_status.push(r.billing_status.map(str::to_owned));
            paying_since.push(r.paying_since);
            customer_of.push(json!(r.customer_of));
        }
        sqlx::query(
            "UPDATE crm.company_summary s SET mrr_cents = v.mrr_cents, \
               mrr_currency = v.mrr_currency, seats = v.seats, plan = v.plan, \
               billing_status = v.billing_status, paying_since = v.paying_since, \
               customer_of = v.customer_of \
             FROM UNNEST($1::uuid[], $2::bigint[], $3::text[], $4::bigint[], $5::text[], \
               $6::text[], $7::date[], $8::jsonb[]) AS v(id, mrr_cents, mrr_currency, seats, \
               plan, billing_status, paying_since, customer_of) \
             WHERE s.company_id = v.id",
        )
        .bind(&ids)
        .bind(&mrr_cents)
        .bind(&mrr_currency)
        .bind(&seats)
        .bind(&plan)
        .bind(&billing_status)
        .bind(&paying_since)
        .bind(&customer_of)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }
}
