//! The read services of D17: figures over the published build's marts.
//!
//! Every request resolves the current build database (from Postgres, cached ten seconds), the
//! source scope (a key, or `all` over sources that share a currency) and then runs the queries of
//! `sql/read/*.sql` with ClickHouse query parameters; no value is ever spliced into the SQL (the
//! only substituted names are the build database, checked to be an identifier, and the cohort
//! table, picked from a fixed list). Customer names come from the marts, company chips from the
//! mapping and the CRM, and emails only for callers holding `dc:crm.pii`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use clickhouse::{Row, RowOwned, RowRead};
use jiff::ToSpan;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row as _;
use wrapt_clickhouse::ClickHouse;
use wrapt_core::{Ctx, FieldError, Timestamp};
use wrapt_revenue_api::{
    CashDay, CashWindow, CashflowReport, ChurnBucket, ChurnReport, CohortCell, CohortMatrix,
    CohortMode, CohortPeriod, CohortQuery, CohortRow, CompanyChip, CustomerDetail, CustomerLink,
    CustomerList, CustomerQuery, CustomerRef, CustomerRow, Granularity, InvoiceRow, MeteredReport,
    MeteredRow, MovementBucket, MovementList, MovementQuery, MovementRow, MovementSeries, MrrPoint,
    MrrSeries, PaymentRow, PrepaymentRow, ReadQuery, RevenueError, RevenueReads, RevenueSummary,
    SeatsSummary, SegmentFilter, SubscriptionItemRow, SubscriptionRow, SummaryTiles,
    TileDefinition,
};

use crate::access::{Need, can_see_customer_pii};
use crate::project::{KeyScope, source_id_by_key};
use crate::publish::code;
use crate::service::{Service, unavailable};

const PLAN: &str = include_str!("../sql/read/_plan.sql");
const SUMMARY_TILES: &str = include_str!("../sql/read/summary_tiles.sql");
const MRR_SERIES: &str = include_str!("../sql/read/mrr_series.sql");
const MOVEMENT_SERIES: &str = include_str!("../sql/read/movement_series.sql");
const MOVEMENTS: &str = include_str!("../sql/read/movements.sql");
const COHORTS: &str = include_str!("../sql/read/cohorts.sql");
const CUSTOMERS: &str = include_str!("../sql/read/customers.sql");
const SEATS_SUMMARY: &str = include_str!("../sql/read/seats_summary.sql");
const CUSTOMER_HEAD: &str = include_str!("../sql/read/customer_head.sql");
const CUSTOMER_HISTORY: &str = include_str!("../sql/read/customer_mrr_history.sql");
const CUSTOMER_SUBSCRIPTIONS: &str = include_str!("../sql/read/customer_subscriptions.sql");
const CUSTOMER_INVOICES: &str = include_str!("../sql/read/customer_invoices.sql");
const CUSTOMER_PAYMENTS: &str = include_str!("../sql/read/customer_payments.sql");
const CASHFLOW_WINDOWS: &str = include_str!("../sql/read/cashflow_windows.sql");
const CASHFLOW_DAILY: &str = include_str!("../sql/read/cashflow_daily.sql");
const PREPAYMENTS: &str = include_str!("../sql/read/prepayments.sql");
const CHURN_SERIES: &str = include_str!("../sql/read/churn_series.sql");
const METERED: &str = include_str!("../sql/read/metered.sql");

/// How long the resolved build database is reused.
const CACHE_SECONDS: i128 = 10;
/// The largest page any read returns (CSV exports use it).
const MAX_ROWS: u32 = 5000;

/// The published build the reads go to.
#[derive(Clone)]
pub(crate) struct Current {
    database: String,
    data_through: Timestamp,
    /// The reporting time zone the build was made with (ADR-0073), not the current setting.
    timezone: TimeZone,
}

/// The resolved current build, kept for a few seconds.
#[derive(Clone, Default)]
pub(crate) struct CurrentCache(Arc<Mutex<Option<(Timestamp, Current)>>>);

/// The sources a read covers.
struct Scope {
    /// The warehouse id of the source (the ClickHouse `source_id`), or `all`. Internal: it never
    /// reaches a DTO or a route (PJ8h, M3); only the opaque customer cursor carries it.
    source: String,
    /// The public, project-local key of the source, or `all`: what every answer names.
    public: String,
    currency: String,
    /// ADR-0112: the warehouse ids of the sources the caller reaches, when some source of the
    /// workspace is hidden from them. The queries then match `source_id` against this list
    /// instead of `all`.
    restrict: Option<Vec<String>>,
    /// `(warehouse id, public key)` of every source the read covers.
    names: Arc<Vec<(String, String)>>,
}

impl Scope {
    /// The public key of the source with `warehouse_id`.
    fn key_of(&self, warehouse_id: &str) -> String {
        self.names
            .iter()
            .find(|(w, _)| w == warehouse_id)
            .map_or_else(|| warehouse_id.to_owned(), |(_, k)| k.clone())
    }

    /// The warehouse id of the source with the public `key`.
    fn warehouse_of(&self, key: &str) -> String {
        self.names
            .iter()
            .find(|(_, k)| k == key)
            .map_or_else(|| key.to_owned(), |(w, _)| w.clone())
    }
}

/// The project-restricted form of a read query: every `all`-or-this-source condition becomes a
/// membership test on the `sources` parameter. Only used when some source is hidden from the
/// caller; otherwise the legacy text runs.
pub(crate) fn restrict_sources(sql: &str) -> String {
    const HEAD: &str = "{source:String} = 'all' OR ";
    const TAIL: &str = "source_id = {source:String}";
    let mut out = String::with_capacity(sql.len());
    let mut rest = sql;
    while let Some(at) = rest.find(HEAD) {
        out.push_str(&rest[..at]);
        let after = &rest[at + HEAD.len()..];
        // The column is an optional alias and `source_id`.
        match after.find(TAIL) {
            Some(end)
                if after[..end]
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.') =>
            {
                out.push_str("has({sources:Array(String)}, ");
                out.push_str(&after[..end]);
                out.push_str("source_id)");
                rest = &after[end + TAIL.len()..];
            }
            _ => {
                out.push_str(HEAD);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// What one request reads: the store, the build database, the scope and the caller's rights.
struct Read {
    ch: ClickHouse,
    database: String,
    scope: Scope,
    through: Timestamp,
    /// The published build's reporting time zone.
    timezone: TimeZone,
    pii: bool,
}

type Params = Vec<(&'static str, Value)>;
type Chips = HashMap<(String, String), CompanyChip>;

#[derive(Debug, Row, Deserialize)]
struct TilesRow {
    mrr: i64,
    previous_mrr: i64,
    customers: i64,
    subscriptions: i64,
    seats: i64,
    new_mrr: i64,
    expansion_mrr: i64,
    reactivation_mrr: i64,
    contraction_mrr: i64,
    churn_mrr: i64,
    churned_customers: i64,
}

#[derive(Debug, Row, Deserialize)]
struct MrrRow {
    period: String,
    mrr: i64,
}

#[derive(Debug, Row, Deserialize)]
struct BucketRow {
    period: String,
    new_mrr: i64,
    expansion_mrr: i64,
    reactivation_mrr: i64,
    contraction_mrr: i64,
    churn_mrr: i64,
}

#[derive(Debug, Row, Deserialize)]
struct MovementSql {
    source_key: String,
    customer_id: String,
    subscription_id: String,
    at: String,
    kind: String,
    mrr_delta: i64,
    mrr_before: i64,
    mrr_after: i64,
    billing_interval: String,
    plan: String,
    currency: String,
    inferred: u8,
    mrr_override: u8,
    customer_name: String,
    email: String,
    total: i64,
}

#[derive(Debug, Row, Deserialize)]
struct CohortSql {
    cohort: String,
    period_offset: i64,
    cohort_size: i64,
    initial_mrr: i64,
    retained_customers: i64,
    retained_mrr: i64,
}

#[derive(Debug, Row, Deserialize)]
struct CustomerSql {
    source_key: String,
    customer_id: String,
    customer_name: String,
    email: String,
    mrr: i64,
    seats: i64,
    currency: String,
    status: String,
    plan: String,
    billing_interval: String,
    paying_since: String,
    cohort: String,
    total: i64,
}

#[derive(Debug, Row, Deserialize)]
struct SeatsSql {
    paid: i64,
    free: i64,
    unlimited_customers: i64,
    paid_without_unlimited: i64,
    customers_without_unlimited: i64,
}

#[derive(Debug, Row, Deserialize)]
struct SubscriptionSql {
    subscription_id: String,
    status: String,
    mrr: i64,
    seats: i64,
    paid_seats: i64,
    free_seats: i64,
    product: String,
    item_interval: String,
    item_quantity: i64,
    unit_amount: i64,
    item_kind: String,
    has_item: u8,
}

#[derive(Debug, Row, Deserialize)]
struct InvoiceSql {
    invoice_id: String,
    date: String,
    status: String,
    amount_paid: i64,
    currency: String,
}

#[derive(Debug, Row, Deserialize)]
struct PaymentSql {
    at: String,
    kind: String,
    description: String,
    amount: i64,
    currency: String,
}

#[derive(Debug, Row, Deserialize)]
struct WindowsSql {
    today_gross: i64,
    today_refunds: i64,
    today_fees: i64,
    d7_gross: i64,
    d7_refunds: i64,
    d7_fees: i64,
    d30_gross: i64,
    d30_refunds: i64,
    d30_fees: i64,
    prev30_gross: i64,
    prev30_refunds: i64,
    prev30_fees: i64,
    all_gross: i64,
    all_refunds: i64,
    all_fees: i64,
}

#[derive(Debug, Row, Deserialize)]
struct CashDaySql {
    date: String,
    gross: i64,
    prepayments: i64,
    refunds: i64,
    fees: i64,
}

#[derive(Debug, Row, Deserialize)]
struct PrepaymentSql {
    date: String,
    source_key: String,
    customer_id: String,
    customer_name: String,
    email: String,
    plan: String,
    billing_interval: String,
    amount: i64,
}

#[derive(Debug, Row, Deserialize)]
struct ChurnSql {
    period: String,
    start_mrr: i64,
    churn: i64,
    contraction: i64,
    expansion: i64,
    reactivation: i64,
    churned_customers: i64,
}

#[derive(Debug, Row, Deserialize)]
struct MeteredSql {
    date: String,
    plan_key: String,
    product_name: String,
    paid: i64,
    open: i64,
    line_count: i64,
}

/// A rejected input with its JSON pointer.
fn invalid(pointer: &str, code: &str, message: &str) -> RevenueError {
    RevenueError::Invalid(vec![FieldError::new(pointer, code, message)])
}

/// `a / b` rounded half away from zero, for a positive `b`.
fn round_div(a: i128, b: i128) -> i128 {
    let half = b / 2;
    if a >= 0 {
        (a + half) / b
    } else {
        -((-a + half) / b)
    }
}

/// `num / den` in basis points; `None` without a base.
fn bp(num: i64, den: i64) -> Option<i64> {
    if den <= 0 {
        return None;
    }
    i64::try_from(round_div(i128::from(num) * 10_000, i128::from(den))).ok()
}

fn ratio(num: i64, den: i64) -> Option<i64> {
    if den <= 0 {
        return None;
    }
    i64::try_from(round_div(i128::from(num), i128::from(den))).ok()
}

fn non_empty(text: String) -> Option<String> {
    (!text.is_empty()).then_some(text)
}

/// The Stripe name, else the email's domain, else a placeholder; never a raw id.
fn display_name(name: &str, email: &str) -> String {
    if !name.trim().is_empty() {
        return name.trim().to_owned();
    }
    match email.rsplit_once('@') {
        Some((_, domain)) if !domain.is_empty() => domain.to_owned(),
        _ => "Unnamed customer".to_owned(),
    }
}

fn parse_day(pointer: &str, text: &str) -> Result<Date, RevenueError> {
    text.parse::<Date>()
        .map_err(|_| invalid(pointer, "invalid_date", "A day is written YYYY-MM-DD."))
}

fn timestamp(text: &str) -> Result<Timestamp, RevenueError> {
    text.parse::<Timestamp>().map_err(unavailable)
}

/// Substitutes the placeholders of a read query: the plan fragment, the build database (backticked)
/// and, for the cohorts, the table.
pub(crate) fn render(sql: &str, database: &str, cohort_table: Option<&str>) -> String {
    let mut text = code(sql)
        .replace("${plan}", &code(PLAN))
        .replace("${build}", &format!("`{database}`"));
    if let Some(table) = cohort_table {
        text = text.replace("${cohort_table}", table);
    }
    text
}

/// A period of days.
struct Period {
    from: Date,
    to: Date,
}

impl Read {
    /// The last day the data runs through, in the build's reporting time zone.
    fn data_day(&self) -> Date {
        self.through
            .as_jiff()
            .to_zoned(self.timezone.clone())
            .date()
    }

    fn to_day(&self, to: Option<&str>) -> Result<Date, RevenueError> {
        match to {
            Some(text) => parse_day("/to", text),
            None => Ok(self.data_day()),
        }
    }

    /// `[first of the month of to, to]` (the Overview's default).
    fn month_period(&self, from: Option<&str>, to: Option<&str>) -> Result<Period, RevenueError> {
        let to = self.to_day(to)?;
        let from = match from {
            Some(text) => parse_day("/from", text)?,
            None => to.first_of_month(),
        };
        Self::ordered(from, to)
    }

    /// `[11 months before the month of to, to]` (the series' default).
    fn year_period(&self, from: Option<&str>, to: Option<&str>) -> Result<Period, RevenueError> {
        let to = self.to_day(to)?;
        let from = match from {
            Some(text) => parse_day("/from", text)?,
            None => to
                .first_of_month()
                .checked_sub(11.months())
                .map_err(unavailable)?,
        };
        Self::ordered(from, to)
    }

    fn ordered(from: Date, to: Date) -> Result<Period, RevenueError> {
        if from > to {
            return Err(invalid("/from", "after_to", "`from` is after `to`."));
        }
        Ok(Period { from, to })
    }

    fn base(&self) -> Params {
        vec![
            ("source", json!(self.scope.source)),
            // The calendar of the published build: event dates in the SQL follow its zone.
            ("tz", json!(self.timezone.iana_name().unwrap_or("UTC"))),
        ]
    }

    fn with_period(&self, period: &Period) -> Params {
        let mut params = self.base();
        params.push(("from", json!(period.from.to_string())));
        params.push(("to", json!(period.to.to_string())));
        params
    }

    async fn fetch<T: RowOwned + RowRead>(
        &self,
        sql: &str,
        params: &Params,
    ) -> Result<Vec<T>, RevenueError> {
        self.fetch_from(sql, None, params).await
    }

    async fn fetch_from<T: RowOwned + RowRead>(
        &self,
        sql: &str,
        table: Option<&str>,
        params: &Params,
    ) -> Result<Vec<T>, RevenueError> {
        let mut text = render(sql, &self.database, table);
        if self.scope.restrict.is_some() {
            text = restrict_sources(&text);
        }
        let mut query = self.ch.client().query_raw(&text);
        for (name, value) in params {
            query = query.param(name, value);
        }
        if let Some(keys) = &self.scope.restrict {
            query = query.param("sources", json!(keys));
        }
        query
            .fetch_all::<T>()
            .await
            .map_err(|e| unavailable(self.ch.map_error(&e)))
    }

    async fn one<T: RowOwned + RowRead>(
        &self,
        sql: &str,
        params: &Params,
    ) -> Result<T, RevenueError> {
        self.fetch::<T>(sql, params)
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| unavailable("a read query returned no row"))
    }
}

impl Service {
    /// The current build database, at most ten seconds old.
    async fn current_build(&self, cx: &Ctx) -> Result<Current, RevenueError> {
        let now = self.deps.clock.now();
        let cached = self
            .current
            .0
            .lock()
            .map_err(|_| unavailable("read cache"))?
            .clone();
        if let Some((at, current)) = cached
            && now.as_nanosecond() - at.as_nanosecond() < CACHE_SECONDS * 1_000_000_000
        {
            return Ok(current);
        }
        let mut tx = self.begin(cx).await?;
        let row: Option<(String, Option<Timestamp>, Option<String>)> = sqlx::query_as(
            "SELECT database, data_through, reporting_timezone FROM revenue.build WHERE is_current",
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let (database, data_through, timezone) = row.ok_or(RevenueError::NotPublished)?;
        let data_through = data_through.ok_or(RevenueError::NotPublished)?;
        if database.is_empty()
            || !database
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(unavailable("build database name"));
        }
        // A build made before the zone was recorded keeps the UTC calendar it was read with.
        let timezone = timezone
            .and_then(|name| TimeZone::get(&name).ok())
            .unwrap_or(TimeZone::UTC);
        let current = Current {
            database,
            data_through,
            timezone,
        };
        *self
            .current
            .0
            .lock()
            .map_err(|_| unavailable("read cache"))? = Some((now, current.clone()));
        Ok(current)
    }

    /// The scope of `requested`: one source, or `all` when the sources share a currency; with one
    /// source the default is that source (plan section 2.4). ADR-0112: the sources are those of
    /// the projects the caller reaches, narrowed by `project` (a request that names a source is
    /// checked against the caller's projects instead); a source of another project is `404`.
    async fn scope(
        &self,
        cx: &Ctx,
        requested: Option<&str>,
        project: Option<&str>,
    ) -> Result<Scope, RevenueError> {
        let named = requested.is_some_and(|r| r != "all");
        let visible = self.visible_sources(cx, project, !named).await?;
        // `(public key, warehouse id, currency)`.
        let sources: Vec<(String, String, String)> = visible
            .list
            .into_iter()
            .map(|v| (v.key, v.warehouse_id, v.currency))
            .collect();
        let names = Arc::new(
            sources
                .iter()
                .map(|(k, w, _)| (w.clone(), k.clone()))
                .collect::<Vec<_>>(),
        );
        let restrict = visible.restricted.then(|| {
            sources
                .iter()
                .map(|(_, w, _)| w.clone())
                .collect::<Vec<_>>()
        });
        let Some(first) = sources.first() else {
            return Err(RevenueError::NotPublished);
        };
        let all = || -> Result<Scope, RevenueError> {
            if sources.iter().any(|(_, _, c)| c != &first.2) {
                return Err(RevenueError::CurrenciesDiffer);
            }
            Ok(Scope {
                source: "all".to_owned(),
                public: "all".to_owned(),
                currency: first.2.clone(),
                restrict: restrict.clone(),
                names: names.clone(),
            })
        };
        let one = |(k, w, c): &(String, String, String)| Scope {
            source: w.clone(),
            public: k.clone(),
            currency: c.clone(),
            restrict: None,
            names: names.clone(),
        };
        match requested {
            None if sources.len() == 1 => Ok(one(first)),
            None | Some("all") => all(),
            Some(key) => {
                // A key that two reachable sources share needs a project (409, never a silent pick).
                let mut found = sources.iter().filter(|(k, _, _)| k == key);
                match (found.next(), found.next()) {
                    (Some(s), None) => Ok(one(s)),
                    (Some(_), Some(_)) => Err(RevenueError::SourceKeyAmbiguous),
                    (None, _) => Err(RevenueError::NotFound),
                }
            }
        }
    }

    /// Authorization, scope and build: what every read starts with.
    async fn reader(
        &self,
        cx: &Ctx,
        source: Option<&str>,
        project: Option<&str>,
    ) -> Result<Read, RevenueError> {
        self.check(cx, Need::Read)?;
        let scope = self.scope(cx, source, project).await?;
        let current = self.current_build(cx).await?;
        let ch = self.deps.clickhouse.clone().ok_or_else(|| {
            tracing::error!("the revenue reads need [clickhouse]");
            RevenueError::Unavailable
        })?;
        Ok(Read {
            ch,
            database: current.database,
            scope,
            through: current.data_through,
            timezone: current.timezone,
            pii: can_see_customer_pii(cx.principal()),
        })
    }

    /// The company chips of customers, by `(public source key, customer id)`: the current link's company
    /// key with the CRM's name for it (the key when the CRM does not show it to the caller). The
    /// names of all distinct companies are one CRM call whatever their number (PF-14).
    ///
    /// # Errors
    /// The module gate and the read authorization, as every Revenue read; and
    /// [`RevenueError::Unavailable`] when the store or the CRM fails.
    pub async fn company_chips(
        &self,
        cx: &Ctx,
        customers: &[(String, String)],
    ) -> Result<HashMap<(String, String), CompanyChip>, RevenueError> {
        self.check(cx, Need::Read)?;
        // The caller's keys name sources of the projects it reaches; the join is on the warehouse
        // identity, and the answer is keyed by the key the caller used.
        let visible = self.visible_sources(cx, None, false).await?;
        let mut asked: Vec<(String, String)> = Vec::new();
        let mut back: HashMap<String, String> = HashMap::new();
        for (key, customer) in customers {
            for v in visible.list.iter().filter(|v| &v.key == key) {
                asked.push((v.warehouse_id.clone(), customer.clone()));
                back.insert(v.warehouse_id.clone(), v.key.clone());
            }
        }
        Ok(self
            .chips(cx, &asked)
            .await?
            .into_iter()
            .map(|((wh, customer), chip)| ((back.get(&wh).cloned().unwrap_or(wh), customer), chip))
            .collect())
    }

    /// The chips of customers named by `(warehouse id, customer id)`; the answer is keyed the same.
    async fn chips(&self, cx: &Ctx, customers: &[(String, String)]) -> Result<Chips, RevenueError> {
        if customers.is_empty() {
            return Ok(HashMap::new());
        }
        let wanted: Vec<String> = customers.iter().map(|(s, c)| format!("{s}/{c}")).collect();
        let mut tx = self.begin(cx).await?;
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT s.warehouse_id, l.stripe_customer_id, l.company_key
             FROM revenue.customer_link l JOIN revenue.source s ON s.id = l.source_id
             WHERE l.valid_to IS NULL AND l.company_key IS NOT NULL
               AND s.warehouse_id || '/' || l.stripe_customer_id = ANY($1)",
        )
        .bind(&wanted)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let mut keys: Vec<String> = Vec::new();
        for (_, _, key) in &rows {
            if !keys.contains(key) {
                keys.push(key.clone());
            }
        }
        let names: HashMap<String, String> = self
            .deps
            .crm
            .by_keys(cx, &keys)
            .await?
            .into_iter()
            .map(|c| (c.key, c.name))
            .collect();
        Ok(rows
            .into_iter()
            .map(|(source, customer, key)| {
                let name = names.get(&key).cloned().unwrap_or_else(|| key.clone());
                ((source, customer), CompanyChip { key, name })
            })
            .collect())
    }

    /// The keys `source/customer` of the customers that have an account or a company.
    async fn linked_customers(&self, cx: &Ctx) -> Result<Vec<String>, RevenueError> {
        let mut tx = self.begin(cx).await?;
        let keys: Vec<String> = sqlx::query_scalar(
            "SELECT s.warehouse_id || '/' || l.stripe_customer_id
             FROM revenue.customer_link l JOIN revenue.source s ON s.id = l.source_id
             WHERE l.valid_to IS NULL AND (l.account_ref IS NOT NULL OR l.company_id IS NOT NULL)",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(keys)
    }

    /// The keys `source/customer` of the customers a saved segment matches (any status), at most
    /// [`MAX_ROWS`].
    async fn segment_customers(
        &self,
        cx: &Ctx,
        read: &Read,
        filter: &SegmentFilter,
    ) -> Result<Vec<String>, RevenueError> {
        let q = with_segment(&CustomerQuery::default(), filter);
        let linked = match q.mapped {
            Some(_) => self.linked_customers(cx).await?,
            None => Vec::new(),
        };
        let mut params = customer_params(read, &q, "all", &linked, None, MAX_ROWS);
        if let Some(source) = q.source.as_deref() {
            for (name, value) in &mut params {
                if *name == "source" {
                    *value = json!(read.scope.warehouse_of(source));
                }
            }
        }
        let rows: Vec<CustomerSql> = read.fetch(CUSTOMERS, &params).await?;
        Ok(rows
            .into_iter()
            .map(|r| format!("{}/{}", r.source_key, r.customer_id))
            .collect())
    }

    /// The mapping of one customer, with the method of each side.
    async fn mapping_of(
        &self,
        cx: &Ctx,
        source: &str,
        customer: &str,
        scope: &KeyScope,
    ) -> Result<Option<CustomerLink>, RevenueError> {
        let mut tx = self.begin(cx).await?;
        let source_id = source_id_by_key(&mut tx, source, scope).await?;
        let row = sqlx::query(
            "SELECT l.account_ref, l.account_method, l.company_key, l.company_method, l.valid_from
             FROM revenue.customer_link l
             WHERE l.valid_to IS NULL AND l.source_id = $1 AND l.stripe_customer_id = $2",
        )
        .bind(source_id)
        .bind(customer)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let Some(row) = row else { return Ok(None) };
        let account_ref: Option<String> = row.try_get("account_ref").map_err(unavailable)?;
        let company_key: Option<String> = row.try_get("company_key").map_err(unavailable)?;
        if account_ref.is_none() && company_key.is_none() {
            return Ok(None);
        }
        let company = match company_key {
            Some(key) => {
                let name = self
                    .deps
                    .crm
                    .by_key(cx, &key)
                    .await?
                    .map_or_else(|| key.clone(), |c| c.name);
                Some(CompanyChip { key, name })
            }
            None => None,
        };
        Ok(Some(CustomerLink {
            source: source.to_owned(),
            customer_id: customer.to_owned(),
            account_ref,
            account_method: row.try_get("account_method").map_err(unavailable)?,
            company,
            company_method: row.try_get("company_method").map_err(unavailable)?,
            valid_from: row.try_get("valid_from").map_err(unavailable)?,
        }))
    }

    /// MRR on subscriptions with a live manual override at `at`, for the footnote.
    async fn override_mrr(
        &self,
        cx: &Ctx,
        source: &str,
        restrict: Option<&[String]>,
        at: Timestamp,
    ) -> Result<i64, RevenueError> {
        macro_rules! sum_sql {
            ($extra:literal) => {
                concat!(
                    "SELECT COALESCE(SUM(o.mrr_cents), 0)::bigint
                     FROM revenue.mrr_override o JOIN revenue.source s ON s.id = o.source_id
                     WHERE o.deleted_at IS NULL AND o.effective_from <= $1
                       AND (o.effective_to IS NULL OR o.effective_to > $1)
                       AND ($2 = 'all' OR s.warehouse_id = $2)",
                    $extra
                )
            };
        }
        let mut tx = self.begin(cx).await?;
        // ADR-0112: only the sources the caller reaches, when some are hidden.
        let sum: i64 = match restrict {
            None => sqlx::query_scalar(sum_sql!("")).bind(at).bind(source),
            Some(keys) => sqlx::query_scalar(sum_sql!(" AND s.warehouse_id = ANY($3)"))
                .bind(at)
                .bind(source)
                .bind(keys),
        }
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(sum)
    }

    async fn movement_rows(
        &self,
        cx: &Ctx,
        read: &Read,
        period: &Period,
        filter: (&str, &str, Option<&[String]>),
        order: &str,
        limit: u32,
    ) -> Result<(Vec<MovementRow>, i64), RevenueError> {
        let mut params = read.with_period(period);
        params.push(("kind", json!(filter.0)));
        params.push(("customer", json!(filter.1)));
        params.push(("use_customers", json!(u8::from(filter.2.is_some()))));
        params.push(("customers", json!(filter.2.unwrap_or_default())));
        params.push(("order", json!(order)));
        params.push(("limit", json!(limit)));
        let rows: Vec<MovementSql> = read.fetch(MOVEMENTS, &params).await?;
        let total = rows.first().map_or(0, |r| r.total);
        let pairs: Vec<(String, String)> = rows
            .iter()
            .map(|r| (r.source_key.clone(), r.customer_id.clone()))
            .collect();
        let chips = self.chips(cx, &pairs).await?;
        let items = rows
            .into_iter()
            .map(|r| movement_row(r, &chips, &read.scope))
            .collect::<Result<Vec<_>, _>>()?;
        Ok((items, total))
    }

    async fn cash_windows(
        &self,
        read: &Read,
        as_of: Date,
    ) -> Result<Vec<CashWindow>, RevenueError> {
        let mut params = read.base();
        params.push(("as_of", json!(as_of.to_string())));
        let w: WindowsSql = read.one(CASHFLOW_WINDOWS, &params).await?;
        let day = |back: i64| as_of.checked_sub(back.days()).map_err(unavailable);
        let window = |key: &str,
                      label: &str,
                      from: Option<Date>,
                      to: Date,
                      (gross, refunds, fees): (i64, i64, i64)| CashWindow {
            key: key.to_owned(),
            label: label.to_owned(),
            from: from.map(|d| d.to_string()),
            to: to.to_string(),
            gross_cents: gross,
            refunds_cents: refunds,
            fees_cents: fees,
            net_cents: gross - refunds,
        };
        Ok(vec![
            window(
                "today",
                "Today",
                Some(as_of),
                as_of,
                (w.today_gross, w.today_refunds, w.today_fees),
            ),
            window(
                "d7",
                "Last 7 days",
                Some(day(6)?),
                as_of,
                (w.d7_gross, w.d7_refunds, w.d7_fees),
            ),
            window(
                "d30",
                "Last 30 days",
                Some(day(29)?),
                as_of,
                (w.d30_gross, w.d30_refunds, w.d30_fees),
            ),
            window(
                "prev30",
                "Previous 30 days",
                Some(day(59)?),
                day(30)?,
                (w.prev30_gross, w.prev30_refunds, w.prev30_fees),
            ),
            window(
                "all",
                "All time",
                None,
                as_of,
                (w.all_gross, w.all_refunds, w.all_fees),
            ),
        ])
    }

    async fn movement_list(
        &self,
        cx: &Ctx,
        q: &MovementQuery,
        order: &str,
        default_limit: u32,
    ) -> Result<MovementList, RevenueError> {
        // An unknown segment is 404 before anything else is looked at.
        let segment = match q.segment.as_deref() {
            Some(id) => Some(self.segment_filter(cx, id).await?),
            None => None,
        };
        let read = self
            .reader(cx, q.source.as_deref(), q.project.as_deref())
            .await?;
        let period = read.month_period(q.from.as_deref(), q.to.as_deref())?;
        let kind = q.kind.clone().unwrap_or_default();
        if !kind.is_empty()
            && !["new", "expansion", "contraction", "churn", "reactivation"]
                .contains(&kind.as_str())
        {
            return Err(invalid("/kind", "unknown_kind", "Unknown movement kind."));
        }
        let customer = q.customer.clone().unwrap_or_default();
        let only = match &segment {
            Some(filter) => Some(self.segment_customers(cx, &read, filter).await?),
            None => None,
        };
        let (items, total) = self
            .movement_rows(
                cx,
                &read,
                &period,
                (&kind, &customer, only.as_deref()),
                order,
                limit_of(q.limit, default_limit),
            )
            .await?;
        Ok(MovementList {
            source: read.scope.public,
            currency: read.scope.currency,
            from: period.from.to_string(),
            to: period.to.to_string(),
            total,
            items,
        })
    }
}

/// `warehouse_id` is the source's ClickHouse identity; the reference names the public key.
fn customer_ref(
    scope: &Scope,
    warehouse_id: &str,
    customer_id: String,
    name: &str,
    email: &str,
    chips: &Chips,
) -> CustomerRef {
    let company = chips
        .get(&(warehouse_id.to_owned(), customer_id.clone()))
        .cloned();
    CustomerRef {
        source: scope.key_of(warehouse_id),
        customer_id,
        name: display_name(name, email),
        company,
    }
}

fn movement_row(r: MovementSql, chips: &Chips, scope: &Scope) -> Result<MovementRow, RevenueError> {
    let detail = if r.mrr_override == 1 {
        Some("MRR override".to_owned())
    } else if r.inferred == 1 {
        Some("Payment stopped".to_owned())
    } else {
        None
    };
    Ok(MovementRow {
        at: timestamp(&r.at)?,
        customer: customer_ref(
            scope,
            &r.source_key,
            r.customer_id,
            &r.customer_name,
            &r.email,
            chips,
        ),
        subscription_id: r.subscription_id,
        kind: r.kind,
        mrr_delta_cents: r.mrr_delta,
        mrr_before_cents: r.mrr_before,
        mrr_after_cents: r.mrr_after,
        billing_interval: non_empty(r.billing_interval),
        plan: non_empty(r.plan),
        currency: non_empty(r.currency),
        inferred: r.inferred == 1,
        mrr_override: r.mrr_override == 1,
        detail,
    })
}

fn bucket(r: BucketRow) -> MovementBucket {
    MovementBucket {
        period: r.period,
        new_cents: r.new_mrr,
        expansion_cents: r.expansion_mrr,
        reactivation_cents: r.reactivation_mrr,
        contraction_cents: -r.contraction_mrr,
        churn_cents: -r.churn_mrr,
        net_cents: r.new_mrr + r.expansion_mrr + r.reactivation_mrr
            - r.contraction_mrr
            - r.churn_mrr,
    }
}

fn mrr_point(r: MrrRow) -> MrrPoint {
    MrrPoint {
        period: r.period,
        mrr_cents: r.mrr,
        arr_cents: r.mrr * 12,
    }
}

fn definitions() -> Vec<TileDefinition> {
    [
        ("mrr", "Monthly recurring revenue at the end of the period, after discounts. Trials do not count until the first paid invoice. ARR is MRR x 12."),
        ("net_new_mrr", "New, expansion and reactivation MRR minus contraction and churn MRR in the period."),
        ("active_customers", "Customers with MRR above zero at the end of the period."),
        ("gross_mrr_churn", "(Churn + contraction) / MRR at the start of the period."),
        ("net_mrr_retention", "1 - (churn + contraction - expansion - reactivation) / MRR at the start of the period; new business is not counted."),
        ("arpa", "MRR / customers with MRR above zero; per seat it is MRR / seats."),
    ]
    .into_iter()
    .map(|(key, text)| TileDefinition {
        key: key.to_owned(),
        text: text.to_owned(),
    })
    .collect()
}

/// The customer-list parameters of `q` (the SQL's own contract, see `customers.sql`).
fn customer_params(
    read: &Read,
    q: &CustomerQuery,
    status: &str,
    linked: &[String],
    cursor: Option<&(i64, String, String)>,
    limit: u32,
) -> Params {
    let mut params = read.base();
    params.extend([
        ("q", json!(q.q.clone().unwrap_or_default())),
        ("plan", json!(q.plan.clone().unwrap_or_default())),
        ("interval", json!(q.interval.clone().unwrap_or_default())),
        ("status", json!(status)),
        ("mrr_min", json!(q.mrr_min.unwrap_or(0))),
        ("mrr_max", json!(q.mrr_max.unwrap_or(-1))),
        ("seats_min", json!(q.seats_min.unwrap_or(0))),
        ("seats_max", json!(q.seats_max.unwrap_or(-1))),
        ("cohort", json!(q.cohort.clone().unwrap_or_default())),
        ("mapped", json!(q.mapped.map_or(-1, i8::from))),
        ("linked", json!(linked)),
        ("has_after", json!(u8::from(cursor.is_some()))),
        ("after_mrr", json!(cursor.map_or(0, |c| c.0))),
        (
            "after_source",
            json!(cursor.map(|c| c.1.clone()).unwrap_or_default()),
        ),
        (
            "after_customer",
            json!(cursor.map(|c| c.2.clone()).unwrap_or_default()),
        ),
        ("limit", json!(limit)),
    ]);
    params
}

/// `q` with the filters of a saved segment where `q` sets none (the query's own filters win).
fn with_segment(q: &CustomerQuery, f: &SegmentFilter) -> CustomerQuery {
    let mut merged = q.clone();
    merged.source = merged.source.or_else(|| f.source.clone());
    merged.plan = merged.plan.or_else(|| f.plan.clone());
    merged.interval = merged.interval.or_else(|| f.interval.clone());
    merged.seats_min = merged.seats_min.or(f.seats_min);
    merged.seats_max = merged.seats_max.or(f.seats_max);
    merged.mrr_min = merged.mrr_min.or(f.mrr_min);
    merged.mrr_max = merged.mrr_max.or(f.mrr_max);
    merged.cohort = merged.cohort.or_else(|| f.cohort.clone());
    merged.mapped = merged.mapped.or(f.mapped);
    merged
}

fn limit_of(requested: Option<u32>, default: u32) -> u32 {
    requested.unwrap_or(default).clamp(1, MAX_ROWS)
}

fn encode_cursor(mrr: i64, source: &str, customer: &str) -> String {
    let text = format!("{mrr}\u{1f}{source}\u{1f}{customer}");
    text.bytes().map(|b| format!("{b:02x}")).collect()
}

fn decode_cursor(cursor: &str) -> Option<(i64, String, String)> {
    if !cursor.len().is_multiple_of(2) || !cursor.is_ascii() {
        return None;
    }
    let bytes: Vec<u8> = (0..cursor.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&cursor[i..i + 2], 16).ok())
        .collect::<Option<_>>()?;
    let text = String::from_utf8(bytes).ok()?;
    let mut parts = text.split('\u{1f}');
    let mrr = parts.next()?.parse().ok()?;
    let source = parts.next()?.to_owned();
    let customer = parts.next()?.to_owned();
    parts.next().is_none().then_some((mrr, source, customer))
}

fn customer_row(r: CustomerSql, pii: bool, chips: &Chips, scope: &Scope) -> CustomerRow {
    CustomerRow {
        email: (pii && !r.email.is_empty()).then(|| r.email.clone()),
        plan: non_empty(r.plan),
        billing_interval: non_empty(r.billing_interval),
        seats: r.seats,
        mrr_cents: r.mrr,
        currency: r.currency,
        paying_since: non_empty(r.paying_since),
        status: r.status,
        cohort: non_empty(r.cohort),
        customer: customer_ref(
            scope,
            &r.source_key,
            r.customer_id,
            &r.customer_name,
            &r.email,
            chips,
        ),
    }
}

impl Service {
    /// One customer; `project` names the project of the source key (the `project` query
    /// parameter; see `KeyScope` for what none means).
    ///
    /// # Errors
    /// `NotFound` for an unknown or hidden source or customer, `SourceKeyAmbiguous`, the read
    /// errors of every Revenue read.
    pub async fn customer_in_project(
        &self,
        cx: &Ctx,
        source: &str,
        customer_id: &str,
        project: Option<&str>,
    ) -> Result<CustomerDetail, RevenueError> {
        if source == "all" {
            self.check(cx, Need::Read)?;
            return Err(RevenueError::NotFound);
        }
        // A reference made by a proposal names the warehouse id (`stripe:<warehouse id>:<customer>`).
        // The segment is a key first; when no visible source of the project has it, the source
        // with that warehouse id decides, in its own project, if the caller reaches it. A key
        // that several sources share stays `409` (never a silent pick): name the project.
        let mut by_warehouse: Option<(String, String)> = None;
        let read = match self.reader(cx, Some(source), project).await {
            Ok(read) => read,
            Err(RevenueError::NotFound) => {
                let (key, project_id) = self
                    .source_of_warehouse(cx, source, project)
                    .await?
                    .ok_or(RevenueError::NotFound)?;
                let read = self.reader(cx, Some(&key), Some(&project_id)).await?;
                by_warehouse = Some((key, project_id));
                read
            }
            Err(e) => return Err(e),
        };
        let (source, project) = match &by_warehouse {
            Some((key, project_id)) => (key.as_str(), Some(project_id.as_str())),
            None => (source, project),
        };
        let mut key: Params = read.base();
        key.push(("customer", json!(customer_id)));
        let head: CustomerSql = read
            .fetch::<CustomerSql>(CUSTOMER_HEAD, &key)
            .await?
            .into_iter()
            .next()
            .ok_or(RevenueError::NotFound)?;
        let chips = self
            .chips(cx, &[(read.scope.source.clone(), customer_id.to_owned())])
            .await?;
        let customer = customer_row(head, read.pii, &chips, &read.scope);
        let scope = self.key_scope(cx, project).await?;
        let link = self.mapping_of(cx, source, customer_id, &scope).await?;
        let mrr_history = read
            .fetch::<MrrRow>(CUSTOMER_HISTORY, &key)
            .await?
            .into_iter()
            .map(mrr_point)
            .collect();

        let mut subscriptions: Vec<SubscriptionRow> = Vec::new();
        for r in read
            .fetch::<SubscriptionSql>(CUSTOMER_SUBSCRIPTIONS, &key)
            .await?
        {
            if subscriptions
                .last()
                .is_none_or(|s| s.subscription_id != r.subscription_id)
            {
                subscriptions.push(SubscriptionRow {
                    subscription_id: r.subscription_id.clone(),
                    status: r.status.clone(),
                    mrr_cents: r.mrr,
                    seats: r.seats,
                    paid_seats: r.paid_seats,
                    free_seats: r.free_seats,
                    items: Vec::new(),
                });
            }
            if r.has_item == 1
                && let Some(last) = subscriptions.last_mut()
            {
                last.items.push(SubscriptionItemRow {
                    product: r.product,
                    interval: r.item_interval,
                    quantity: r.item_quantity,
                    unit_amount_cents: r.unit_amount,
                    kind: r.item_kind,
                });
            }
        }

        let everything = Period {
            from: "1970-01-01".parse().map_err(unavailable)?,
            to: read.data_day(),
        };
        let (movements, _) = self
            .movement_rows(
                cx,
                &read,
                &everything,
                ("", customer_id, None),
                "newest",
                200,
            )
            .await?;
        let invoices = read
            .fetch::<InvoiceSql>(CUSTOMER_INVOICES, &key)
            .await?
            .into_iter()
            .map(|r| InvoiceRow {
                invoice_id: r.invoice_id,
                date: r.date,
                status: r.status,
                amount_paid_cents: r.amount_paid,
                currency: r.currency,
            })
            .collect();
        let mut payments = Vec::new();
        let mut refunds = Vec::new();
        for r in read.fetch::<PaymentSql>(CUSTOMER_PAYMENTS, &key).await? {
            let row = PaymentRow {
                at: timestamp(&r.at)?,
                description: r.description,
                amount_cents: r.amount,
                currency: r.currency,
            };
            if r.kind == "refund" {
                refunds.push(row);
            } else {
                payments.push(row);
            }
        }
        Ok(CustomerDetail {
            customer,
            link,
            mrr_history,
            subscriptions,
            movements,
            invoices,
            payments,
            refunds,
        })
    }
}

#[async_trait]
impl RevenueReads for Service {
    async fn summary(&self, cx: &Ctx, q: &ReadQuery) -> Result<RevenueSummary, RevenueError> {
        let read = self
            .reader(cx, q.source.as_deref(), q.project.as_deref())
            .await?;
        let period = read.month_period(q.from.as_deref(), q.to.as_deref())?;
        let tiles: TilesRow = read.one(SUMMARY_TILES, &read.with_period(&period)).await?;
        let months = Period {
            from: period
                .to
                .first_of_month()
                .checked_sub(11.months())
                .map_err(unavailable)?,
            to: period.to,
        };
        let mut series = read.with_period(&months);
        series.push(("granularity", json!("month")));
        let mrr_series = read
            .fetch::<MrrRow>(MRR_SERIES, &series)
            .await?
            .into_iter()
            .map(mrr_point)
            .collect();
        let movement_series = read
            .fetch::<BucketRow>(MOVEMENT_SERIES, &series)
            .await?
            .into_iter()
            .map(bucket)
            .collect();
        let mut top_wins = Vec::new();
        for kind in ["new", "expansion"] {
            let (rows, _) = self
                .movement_rows(cx, &read, &period, (kind, "", None), "largest", 5)
                .await?;
            top_wins.extend(rows);
        }
        top_wins.sort_by_key(|a| std::cmp::Reverse(a.mrr_delta_cents));
        top_wins.truncate(5);
        let cash = self.cash_windows(&read, period.to).await?;

        let mrr_in = tiles.new_mrr + tiles.expansion_mrr + tiles.reactivation_mrr;
        let mrr_out = tiles.contraction_mrr + tiles.churn_mrr;
        let end_of_day = period
            .to
            .at(23, 59, 59, 0)
            .to_zoned(read.timezone.clone())
            .map_err(unavailable)?
            .timestamp();
        let override_at = Timestamp::from_jiff(end_of_day).min(read.through);
        let overridden = self
            .override_mrr(
                cx,
                &read.scope.source,
                read.scope.restrict.as_deref(),
                override_at,
            )
            .await?;
        Ok(RevenueSummary {
            source: read.scope.public.clone(),
            currency: read.scope.currency.clone(),
            from: period.from.to_string(),
            to: period.to.to_string(),
            data_through: read.through,
            tiles: SummaryTiles {
                mrr_cents: tiles.mrr,
                previous_mrr_cents: tiles.previous_mrr,
                mrr_change_bp: bp(tiles.mrr - tiles.previous_mrr, tiles.previous_mrr),
                arr_cents: tiles.mrr * 12,
                net_new_mrr_cents: mrr_in - mrr_out,
                mrr_in_cents: mrr_in,
                mrr_out_cents: mrr_out,
                active_customers: tiles.customers,
                active_subscriptions: tiles.subscriptions,
                seats: tiles.seats,
                churned_customers: tiles.churned_customers,
                gross_mrr_churn_bp: bp(mrr_out, tiles.previous_mrr),
                net_mrr_retention_bp: bp(
                    tiles.previous_mrr + tiles.expansion_mrr + tiles.reactivation_mrr - mrr_out,
                    tiles.previous_mrr,
                ),
                arpa_cents: ratio(tiles.mrr, tiles.customers),
                arpa_per_seat_cents: ratio(tiles.mrr, tiles.seats),
            },
            definitions: definitions(),
            mrr_series,
            movement_series,
            top_wins,
            cash,
            non_stripe_mrr_bp: bp(overridden, tiles.mrr).unwrap_or(0),
        })
    }

    async fn mrr_series(&self, cx: &Ctx, q: &ReadQuery) -> Result<MrrSeries, RevenueError> {
        let read = self
            .reader(cx, q.source.as_deref(), q.project.as_deref())
            .await?;
        let period = read.year_period(q.from.as_deref(), q.to.as_deref())?;
        let granularity = q.granularity.unwrap_or_default();
        let mut params = read.with_period(&period);
        params.push(("granularity", json!(granularity.as_str())));
        let items = read
            .fetch::<MrrRow>(MRR_SERIES, &params)
            .await?
            .into_iter()
            .map(mrr_point)
            .collect();
        Ok(MrrSeries {
            source: read.scope.public,
            currency: read.scope.currency,
            granularity,
            items,
        })
    }

    async fn movement_series(
        &self,
        cx: &Ctx,
        q: &ReadQuery,
    ) -> Result<MovementSeries, RevenueError> {
        let read = self
            .reader(cx, q.source.as_deref(), q.project.as_deref())
            .await?;
        let period = read.year_period(q.from.as_deref(), q.to.as_deref())?;
        let granularity = q.granularity.unwrap_or_default();
        let mut params = read.with_period(&period);
        params.push(("granularity", json!(granularity.as_str())));
        let items = read
            .fetch::<BucketRow>(MOVEMENT_SERIES, &params)
            .await?
            .into_iter()
            .map(bucket)
            .collect();
        Ok(MovementSeries {
            source: read.scope.public,
            currency: read.scope.currency,
            granularity,
            items,
        })
    }

    async fn largest_movements(
        &self,
        cx: &Ctx,
        q: &MovementQuery,
    ) -> Result<MovementList, RevenueError> {
        self.movement_list(cx, q, "largest", 50).await
    }

    async fn activities(&self, cx: &Ctx, q: &MovementQuery) -> Result<MovementList, RevenueError> {
        self.movement_list(cx, q, "newest", 200).await
    }

    async fn cohorts(&self, cx: &Ctx, q: &CohortQuery) -> Result<CohortMatrix, RevenueError> {
        let read = self
            .reader(cx, q.source.as_deref(), q.project.as_deref())
            .await?;
        let period = q.period.unwrap_or_default();
        let table = match period {
            CohortPeriod::Week => "cohort_matrix_weekly",
            CohortPeriod::Month => "cohort_matrix",
            CohortPeriod::Quarter => "cohort_matrix_quarterly",
            CohortPeriod::Year => "cohort_matrix_yearly",
        };
        let rows: Vec<CohortSql> = read.fetch_from(COHORTS, Some(table), &read.base()).await?;
        let mut cohorts: Vec<CohortRow> = Vec::new();
        for r in rows {
            let cell = CohortCell {
                offset: r.period_offset,
                customers: r.retained_customers,
                mrr_cents: r.retained_mrr,
                revenue_retention_bp: bp(r.retained_mrr, r.initial_mrr).unwrap_or(0),
                logo_retention_bp: bp(r.retained_customers, r.cohort_size).unwrap_or(0),
            };
            match cohorts.last_mut() {
                Some(last) if last.cohort == r.cohort => last.cells.push(cell),
                _ => cohorts.push(CohortRow {
                    cohort: r.cohort,
                    size: r.cohort_size,
                    initial_mrr_cents: r.initial_mrr,
                    cells: vec![cell],
                }),
            }
        }
        Ok(CohortMatrix {
            source: read.scope.public,
            currency: read.scope.currency,
            period,
            mode: q.mode.unwrap_or(CohortMode::Revenue),
            cohorts,
        })
    }

    async fn customers(&self, cx: &Ctx, q: &CustomerQuery) -> Result<CustomerList, RevenueError> {
        let merged;
        let q = if let Some(id) = q.segment.as_deref() {
            merged = with_segment(q, &self.segment_filter(cx, id).await?);
            &merged
        } else {
            q
        };
        let read = self
            .reader(cx, q.source.as_deref(), q.project.as_deref())
            .await?;
        let status = q.status.as_deref().unwrap_or("active");
        if !["active", "paying", "past_due", "churned", "all"].contains(&status) {
            return Err(invalid("/status", "unknown_status", "Unknown status."));
        }
        if let Some(interval) = q.interval.as_deref()
            && !["month", "quarter", "year"].contains(&interval)
        {
            return Err(invalid(
                "/interval",
                "unknown_interval",
                "Unknown interval.",
            ));
        }
        if let Some(cohort) = q.cohort.as_deref() {
            parse_day("/cohort", cohort)?;
        }
        let limit = limit_of(q.limit, 50);
        // The cursor carries the warehouse id of the last row (two sources of two projects may
        // share a key); a cursor of the previous release named the public key.
        let cursor = match q.cursor.as_deref() {
            Some(text) => {
                let (mrr, source, customer) = decode_cursor(text)
                    .ok_or_else(|| invalid("/cursor", "invalid_cursor", "Unknown cursor."))?;
                let known = read.scope.names.iter().any(|(w, _)| *w == source);
                let source = if known {
                    source
                } else {
                    read.scope.warehouse_of(&source)
                };
                Some((mrr, source, customer))
            }
            None => None,
        };
        let linked = match q.mapped {
            Some(_) => self.linked_customers(cx).await?,
            None => Vec::new(),
        };
        let params = customer_params(&read, q, status, &linked, cursor.as_ref(), limit + 1);
        let mut rows: Vec<CustomerSql> = read.fetch(CUSTOMERS, &params).await?;
        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        // Every row carries the size of the filtered set, before the cursor cut it.
        let total = rows.first().map_or(0, |r| r.total);
        // The cursor follows the raw last row: its `source_key` is the warehouse id.
        let last = rows
            .last()
            .map(|r| (r.mrr, r.source_key.clone(), r.customer_id.clone()));
        let pairs: Vec<(String, String)> = rows
            .iter()
            .map(|r| (r.source_key.clone(), r.customer_id.clone()))
            .collect();
        let chips = self.chips(cx, &pairs).await?;
        let items: Vec<CustomerRow> = rows
            .into_iter()
            .map(|r| customer_row(r, read.pii, &chips, &read.scope))
            .collect();
        let next_cursor = if more {
            last.map(|(mrr, source, customer)| encode_cursor(mrr, &source, &customer))
        } else {
            None
        };
        let seats: SeatsSql = read.one(SEATS_SUMMARY, &read.base()).await?;
        let average = ratio(
            seats.paid_without_unlimited * 100,
            seats.customers_without_unlimited,
        )
        .map_or(0.0, |x| x as f64 / 100.0);
        Ok(CustomerList {
            source: read.scope.public,
            currency: read.scope.currency,
            total,
            items,
            seats: SeatsSummary {
                total: seats.paid + seats.free,
                paid: seats.paid,
                free: seats.free,
                unlimited_customers: seats.unlimited_customers,
                average_paid_per_customer: average,
            },
            next_cursor,
        })
    }

    async fn customer(
        &self,
        cx: &Ctx,
        source: &str,
        customer_id: &str,
    ) -> Result<CustomerDetail, RevenueError> {
        self.customer_in_project(cx, source, customer_id, None)
            .await
    }

    async fn cashflow(&self, cx: &Ctx, q: &ReadQuery) -> Result<CashflowReport, RevenueError> {
        let read = self
            .reader(cx, q.source.as_deref(), q.project.as_deref())
            .await?;
        let as_of = read.to_day(q.to.as_deref())?;
        let from = match q.from.as_deref() {
            Some(text) => parse_day("/from", text)?,
            None => as_of.checked_sub(29.days()).map_err(unavailable)?,
        };
        let period = Read::ordered(from, as_of)?;
        let windows = self.cash_windows(&read, as_of).await?;
        let params = read.with_period(&period);
        let series = read
            .fetch::<CashDaySql>(CASHFLOW_DAILY, &params)
            .await?
            .into_iter()
            .map(|d| CashDay {
                date: d.date,
                monthly_cents: d.gross - d.prepayments,
                prepayments_cents: d.prepayments,
                refunds_cents: d.refunds,
                fees_cents: d.fees,
            })
            .collect();
        let rows: Vec<PrepaymentSql> = read.fetch(PREPAYMENTS, &params).await?;
        let pairs: Vec<(String, String)> = rows
            .iter()
            .map(|r| (r.source_key.clone(), r.customer_id.clone()))
            .collect();
        let chips = self.chips(cx, &pairs).await?;
        let prepayments = rows
            .into_iter()
            .map(|r| {
                let billed = if r.billing_interval == "year" {
                    "yearly"
                } else {
                    "quarterly"
                };
                PrepaymentRow {
                    date: r.date,
                    what: if r.plan.is_empty() {
                        format!("Billed {billed}")
                    } else {
                        format!("{}, billed {billed}", r.plan)
                    },
                    amount_cents: r.amount,
                    customer: customer_ref(
                        &read.scope,
                        &r.source_key,
                        r.customer_id,
                        &r.customer_name,
                        &r.email,
                        &chips,
                    ),
                }
            })
            .collect();
        Ok(CashflowReport {
            source: read.scope.public,
            currency: read.scope.currency,
            as_of: as_of.to_string(),
            windows,
            series,
            prepayments,
        })
    }

    async fn churn(&self, cx: &Ctx, q: &ReadQuery) -> Result<ChurnReport, RevenueError> {
        let read = self
            .reader(cx, q.source.as_deref(), q.project.as_deref())
            .await?;
        let period = read.year_period(q.from.as_deref(), q.to.as_deref())?;
        let granularity = q.granularity.unwrap_or(Granularity::Month);
        let mut params = read.with_period(&period);
        params.push(("granularity", json!(granularity.as_str())));
        let series = read
            .fetch::<ChurnSql>(CHURN_SERIES, &params)
            .await?
            .into_iter()
            .map(|r| ChurnBucket {
                gross_mrr_churn_bp: bp(r.churn + r.contraction, r.start_mrr),
                net_mrr_churn_bp: bp(
                    r.churn + r.contraction - r.expansion - r.reactivation,
                    r.start_mrr,
                ),
                period: r.period,
                start_mrr_cents: r.start_mrr,
                churned_customers: r.churned_customers,
                churn_cents: r.churn,
                contraction_cents: r.contraction,
                expansion_cents: r.expansion,
                reactivation_cents: r.reactivation,
            })
            .collect();
        let (churned, _) = self
            .movement_rows(cx, &read, &period, ("churn", "", None), "newest", 200)
            .await?;
        let (reactivated, _) = self
            .movement_rows(
                cx,
                &read,
                &period,
                ("reactivation", "", None),
                "newest",
                200,
            )
            .await?;
        Ok(ChurnReport {
            source: read.scope.public,
            currency: read.scope.currency,
            granularity,
            series,
            churned,
            reactivated,
        })
    }

    async fn metered(&self, cx: &Ctx, q: &ReadQuery) -> Result<MeteredReport, RevenueError> {
        let read = self
            .reader(cx, q.source.as_deref(), q.project.as_deref())
            .await?;
        let period = read.month_period(q.from.as_deref(), q.to.as_deref())?;
        let items: Vec<MeteredRow> = read
            .fetch::<MeteredSql>(METERED, &read.with_period(&period))
            .await?
            .into_iter()
            .map(|r| MeteredRow {
                date: r.date,
                plan_key: r.plan_key,
                product_name: r.product_name,
                paid_cents: r.paid,
                open_cents: r.open,
                lines: r.line_count,
            })
            .collect();
        Ok(MeteredReport {
            source: read.scope.public,
            currency: read.scope.currency,
            from: period.from.to_string(),
            to: period.to.to_string(),
            paid_cents: items.iter().map(|r| r.paid_cents).sum(),
            open_cents: items.iter().map(|r| r.open_cents).sum(),
            items,
        })
    }
}
