//! [`AccountDirectory`] over the analytics service (DT6b I3, PA-FR-37/38): accounts from the
//! Postgres identity graph (`analytics.account`), the CRM company of each from the account
//! mapping the CRM pushes (`dim.account_company`), and MRR and plan from the views Revenue
//! publishes (`revenue_api.account_revenue_summary` and `account_revenue_facts`, ADR-0075).
//!
//! Without a configured ClickHouse the company and the revenue are absent, never "none linked".

use async_trait::async_trait;
use serde::Deserialize;
use sqlx::Row;
use uuid::Uuid;
use wrapt_analytics_api::{
    ACCOUNT_USAGE_SUMMARIZED, ACCOUNTS_MAX, AccountCard, AccountDirectory, AccountRevenue,
    AccountUsage, AccountUsageSummarizedV1, AnalyticsError, SqlValue, UsagePublished,
    UsagePublisher,
};
use wrapt_authz::Action;
use wrapt_core::principal::DataClass;
use wrapt_core::{Ctx, Timestamp};
use wrapt_events::{AclSnapshot, EventDraft};

use crate::compile::sql::{Dbs, SqlBuilder};
use crate::project::ANALYTICS;
use crate::service::{Service, unavailable};

#[derive(Debug, clickhouse::Row, Deserialize)]
struct CompanyRow {
    namespace: String,
    account_id: String,
    company_id: String,
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct SummaryRow {
    account_ref: String,
    mrr: i64,
    status: String,
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct PlanRow {
    account_ref: String,
    plan: String,
    currency: String,
}

impl Service {
    fn revenue_class(&self, cx: &Ctx) -> Result<(), AnalyticsError> {
        self.enabled(cx)?;
        let p = cx.principal();
        if p.is_system() || p.data_classes.contains(DataClass::Revenue) {
            Ok(())
        } else {
            Err(AnalyticsError::Forbidden)
        }
    }

    /// Fills `company_id` of `cards` from `dim.account_company`.
    async fn link_companies(
        &self,
        cx: &Ctx,
        cards: &mut [AccountCard],
    ) -> Result<(), AnalyticsError> {
        let Some(handle) = self.exec.clickhouse() else {
            return Ok(());
        };
        if cards.is_empty() {
            return Ok(());
        }
        let dbs = Dbs::from_handle(handle).map_err(|e| AnalyticsError::Invalid(vec![e]))?;
        let mut b = SqlBuilder::new();
        let ids = b.param(SqlValue::StringArray(
            cards.iter().map(|c| c.account_id.clone()).collect(),
        ));
        let compiled = b.finish_with(format!(
            "SELECT namespace, account_id, toString(any(company_id)) AS company_id \
               FROM {}.account_company FINAL \
              WHERE is_deleted = 0 AND account_id IN {ids} \
              GROUP BY namespace, account_id",
            dbs.dim
        ));
        let caller = self.exec.caller(cx);
        let out = self
            .rows_fresh::<CompanyRow>(caller, "account_companies", &compiled)
            .await?;
        for row in out.rows {
            let Ok(company) = row.company_id.parse::<Uuid>() else {
                continue;
            };
            if company.is_nil() {
                continue;
            }
            for card in cards
                .iter_mut()
                .filter(|c| c.namespace == row.namespace && c.account_id == row.account_id)
            {
                card.company_id = Some(company);
            }
        }
        Ok(())
    }
}

fn card(row: &sqlx::postgres::PgRow) -> Result<AccountCard, AnalyticsError> {
    Ok(AccountCard {
        namespace: row.try_get("namespace").map_err(unavailable)?,
        account_id: row.try_get("account_id").map_err(unavailable)?,
        name: row.try_get("name").map_err(unavailable)?,
        created_at: row
            .try_get::<Timestamp, _>("created_at")
            .map_err(unavailable)?,
        company_id: None,
    })
}

#[async_trait]
impl AccountDirectory for Service {
    async fn accounts(
        &self,
        cx: &Ctx,
        namespace: Option<&str>,
        search: Option<&str>,
        limit: u32,
    ) -> Result<Vec<AccountCard>, AnalyticsError> {
        self.may_ad_hoc(cx)?;
        let limit = i64::from(limit.clamp(1, ACCOUNTS_MAX));
        let pattern = search.map(str::trim).filter(|s| !s.is_empty()).map(|s| {
            format!(
                "%{}%",
                s.replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_")
            )
        });
        let mut tx = self.begin(cx).await?;
        // Decision 12: accounts are scoped by namespace, so by the namespace's project.
        let term = Self::read_term(cx, ANALYTICS);
        if let Some(namespace) = namespace {
            self.authorize_namespace(cx, &mut tx, ANALYTICS, Action::Read, namespace)
                .await?;
        }
        let scoped = term
            .namespace_clause("namespace", 4)
            .map_or_else(String::new, |c| format!("AND {c} "));
        let sql = format!(
            "SELECT namespace, account_id, name, created_at
               FROM analytics.account
              WHERE ($1::text IS NULL OR namespace = $1)
                AND ($2::text IS NULL OR name ILIKE $2 OR account_id ILIKE $2)
                {scoped}ORDER BY lower(COALESCE(name, account_id)), namespace, account_id
              LIMIT $3"
        );
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(namespace)
            .bind(pattern)
            .bind(limit);
        if term.namespace_clause("namespace", 4).is_some() {
            query = query.bind(term.ids());
        }
        let rows = query.fetch_all(&mut *tx).await.map_err(unavailable)?;
        drop(tx);
        let mut cards = rows.iter().map(card).collect::<Result<Vec<_>, _>>()?;
        self.link_companies(cx, &mut cards).await?;
        Ok(cards)
    }

    async fn account(
        &self,
        cx: &Ctx,
        namespace: &str,
        account_id: &str,
    ) -> Result<Option<AccountCard>, AnalyticsError> {
        self.may_ad_hoc(cx)?;
        let mut tx = self.begin(cx).await?;
        match self
            .authorize_namespace(cx, &mut tx, ANALYTICS, Action::Read, namespace)
            .await
        {
            Ok(()) => {}
            // An account of another project is as absent as an unknown one.
            Err(AnalyticsError::NotFound) => return Ok(None),
            Err(other) => return Err(other),
        }
        let row = sqlx::query(
            "SELECT namespace, account_id, name, created_at
               FROM analytics.account WHERE namespace = $1 AND account_id = $2",
        )
        .bind(namespace)
        .bind(account_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        drop(tx);
        let Some(row) = row else {
            return Ok(None);
        };
        let mut cards = vec![card(&row)?];
        self.link_companies(cx, &mut cards).await?;
        Ok(cards.pop())
    }

    async fn account_revenue(
        &self,
        cx: &Ctx,
        accounts: &[(String, String)],
    ) -> Result<Vec<AccountRevenue>, AnalyticsError> {
        self.revenue_class(cx)?;
        let Some(handle) = self.exec.clickhouse() else {
            return Ok(Vec::new());
        };
        if accounts.is_empty() {
            return Ok(Vec::new());
        }
        let dbs = Dbs::from_handle(handle).map_err(|e| AnalyticsError::Invalid(vec![e]))?;
        let refs: Vec<String> = accounts.iter().map(|(n, a)| format!("{n}:{a}")).collect();
        let caller = self.exec.caller(cx);

        let mut b = SqlBuilder::new();
        let list = b.param(SqlValue::StringArray(refs.clone()));
        let summary = b.finish_with(format!(
            "SELECT account_ref, sum(current_mrr_cents) AS mrr, \
                    argMax(toString(status), last_movement_at) AS status \
               FROM {}.account_revenue_summary WHERE account_ref IN {list} GROUP BY account_ref",
            dbs.revenue_api
        ));
        let summaries = self
            .rows_fresh::<SummaryRow>(caller, "account_revenue_summary", &summary)
            .await?
            .rows;

        let mut b = SqlBuilder::new();
        let list = b.param(SqlValue::StringArray(refs));
        let facts = b.finish_with(format!(
            "SELECT account_ref, argMax(toString(plan_key), event_ts) AS plan, \
                    argMax(toString(currency), event_ts) AS currency \
               FROM {}.account_revenue_facts WHERE account_ref IN {list} GROUP BY account_ref",
            dbs.revenue_api
        ));
        let plans = self
            .rows_fresh::<PlanRow>(caller, "account_revenue_plans", &facts)
            .await?
            .rows;

        let mut out = Vec::new();
        for (namespace, account_id) in accounts {
            let key = format!("{namespace}:{account_id}");
            let Some(s) = summaries.iter().find(|s| s.account_ref == key) else {
                continue;
            };
            let plan = plans.iter().find(|p| p.account_ref == key);
            out.push(AccountRevenue {
                namespace: namespace.clone(),
                account_id: account_id.clone(),
                mrr_cents: s.mrr,
                currency: plan.map(|p| p.currency.clone()).unwrap_or_default(),
                plan: plan.map(|p| p.plan.clone()).filter(|p| !p.is_empty()),
                status: s.status.clone(),
            });
        }
        Ok(out)
    }
}

/// The account directory over the analytics service.
#[must_use]
pub fn account_directory(
    deps: crate::service::AnalyticsDeps,
) -> std::sync::Arc<dyn AccountDirectory> {
    std::sync::Arc::new(crate::service::service(deps))
}

/// Usage events written per `emit_many` statement.
const USAGE_EMIT_CHUNK: usize = 500;

#[async_trait]
impl UsagePublisher for Service {
    async fn publish_usage(
        &self,
        cx: &Ctx,
        day: wrapt_core::Date,
        rows: Vec<AccountUsage>,
    ) -> Result<UsagePublished, AnalyticsError> {
        self.enabled(cx)?;
        if !cx.principal().is_system() {
            return Err(AnalyticsError::Forbidden);
        }
        let mut tx = self.begin_write(cx).await?;
        // The ledger first: a concurrent run that already recorded the day inserts nothing.
        let inserted = sqlx::query(
            "INSERT INTO analytics.usage_summary_day (day, accounts, emitted_at)
             VALUES ($1, $2, $3) ON CONFLICT (day) DO NOTHING",
        )
        .bind(day)
        .bind(i64::try_from(rows.len()).map_err(unavailable)?)
        .bind(cx.now())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        if inserted == 0 {
            return Ok(UsagePublished {
                emitted: 0,
                skipped: true,
            });
        }
        let names: std::collections::HashMap<(String, String), String> = {
            let namespaces: Vec<String> = rows
                .iter()
                .map(|r| r.namespace.clone())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            let found: Vec<(String, String, Option<String>)> = sqlx::query_as(
                "SELECT namespace, account_id, name FROM analytics.account
                  WHERE namespace = ANY($1) AND name IS NOT NULL",
            )
            .bind(&namespaces)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            found
                .into_iter()
                .filter_map(|(n, a, name)| Some(((n, a), name?)))
                .collect()
        };
        let namespaces: Vec<String> = rows
            .iter()
            .map(|r| r.namespace.clone())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let projects = crate::project::namespace_projects(&mut tx, &namespaces).await?;
        let mut drafts = Vec::with_capacity(rows.len());
        for row in &rows {
            let payload = AccountUsageSummarizedV1 {
                namespace: row.namespace.clone(),
                account_id: row.account_id.clone(),
                name: names
                    .get(&(row.namespace.clone(), row.account_id.clone()))
                    .cloned(),
                date: day.to_string(),
                active_users_7d: row.active_users_7d,
            };
            let subject = crate::identity::events::subject(&row.namespace, &row.account_id, 0)?;
            drafts.push(
                EventDraft::new(
                    ACCOUNT_USAGE_SUMMARIZED,
                    subject,
                    &payload,
                    AclSnapshot::org(),
                )
                .map_err(unavailable)?
                .in_project(projects.get(&row.namespace).copied()),
            );
        }
        // Chunks keep each statement bounded; the day transaction spans them all.
        while !drafts.is_empty() {
            let rest = drafts.split_off(drafts.len().min(USAGE_EMIT_CHUNK));
            self.deps
                .events
                .emit_many(&mut tx, std::mem::replace(&mut drafts, rest))
                .await
                .map_err(unavailable)?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(UsagePublished {
            emitted: rows.len(),
            skipped: false,
        })
    }
}

/// The usage publisher over the analytics service.
#[must_use]
pub fn usage_publisher(deps: crate::service::AnalyticsDeps) -> std::sync::Arc<dyn UsagePublisher> {
    std::sync::Arc::new(crate::service::service(deps))
}
