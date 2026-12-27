//! The read contract of Revenue (plan DT7c D17): the figures the screens and the agent tools
//! show. Money is in minor units of the stated currency; rates are in basis points (1 bp =
//! 0.01 %); dates are `YYYY-MM-DD` in the build's reporting timezone; names, never raw ids (a
//! Stripe id is secondary detail). Customer emails appear only for callers holding `dc:crm.pii`.

use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use wrapt_core::Timestamp;

use crate::{CompanyChip, CustomerLink};

/// The width of a time bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Granularity {
    /// One day.
    Day,
    /// An ISO week (Monday).
    Week,
    /// A calendar month.
    #[default]
    Month,
    /// A calendar quarter.
    Quarter,
    /// A calendar year.
    Year,
}

impl Granularity {
    /// The word the SQL takes.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
            Self::Quarter => "quarter",
            Self::Year => "year",
        }
    }
}

/// The query every read takes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ReadQuery {
    /// The project (slug or id; ADR-0112) the read is narrowed to; `all` covers every project the
    /// caller reaches. Ignored while project isolation is off.
    pub project: Option<String>,
    /// A source key, or `all` (only when the sources share a currency, else `409
    /// currencies_differ`). With one source the reads default to it.
    pub source: Option<String>,
    /// First day of the period, `YYYY-MM-DD`. Default: the first day of the month of `to`.
    pub from: Option<String>,
    /// Last day of the period. Default: the day the published data runs through.
    pub to: Option<String>,
    /// Bucket width of the series. Default `month`.
    pub granularity: Option<Granularity>,
    /// CSV only: which table of a report with several (`cashflow`: `series`, `prepayments`,
    /// `windows`; `churn`: `series`, `churned`, `reactivated`).
    pub table: Option<String>,
}

/// Retention measured as revenue or as customers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum CohortMode {
    /// Share of the cohort's starting MRR still billed.
    #[default]
    Revenue,
    /// Share of the cohort's customers still paying.
    Logo,
}

/// The cohort period.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum CohortPeriod {
    /// Weekly cohorts.
    Week,
    /// Monthly cohorts.
    #[default]
    Month,
    /// Quarterly cohorts.
    Quarter,
    /// Yearly cohorts.
    Year,
}

impl CohortPeriod {
    /// The word of the period.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Week => "week",
            Self::Month => "month",
            Self::Quarter => "quarter",
            Self::Year => "year",
        }
    }
}

/// The query of the cohort matrix.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CohortQuery {
    /// The project (slug or id; ADR-0112) the read is narrowed to; `all` covers every project the
    /// caller reaches. Ignored while project isolation is off.
    pub project: Option<String>,
    /// A source key or `all`.
    pub source: Option<String>,
    /// `week`, `month` (default), `quarter` or `year`.
    pub period: Option<CohortPeriod>,
    /// `revenue` (default) or `logo`; both are in every cell, the mode picks the one the screen
    /// shows first.
    pub mode: Option<CohortMode>,
}

/// The query of the movement lists.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct MovementQuery {
    /// The project (slug or id; ADR-0112) the read is narrowed to; `all` covers every project the
    /// caller reaches. Ignored while project isolation is off.
    pub project: Option<String>,
    /// A source key or `all`.
    pub source: Option<String>,
    /// First day of the period.
    pub from: Option<String>,
    /// Last day of the period.
    pub to: Option<String>,
    /// Only this movement: `new`, `expansion`, `contraction`, `churn` or `reactivation`.
    pub kind: Option<String>,
    /// Only this customer (Stripe id).
    pub customer: Option<String>,
    /// At most this many rows (default 50 for the largest, 200 for activities; at most 5000).
    pub limit: Option<u32>,
    /// Only the customers of this saved segment (its id; `404` when unknown).
    pub segment: Option<String>,
}

/// The query of the customer list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CustomerQuery {
    /// The project (slug or id; ADR-0112) the read is narrowed to; `all` covers every project the
    /// caller reaches. Ignored while project isolation is off.
    pub project: Option<String>,
    /// A source key or `all`.
    pub source: Option<String>,
    /// Search by name, email domain or Stripe id.
    pub q: Option<String>,
    /// Only this plan.
    pub plan: Option<String>,
    /// `month`, `quarter` or `year`.
    pub interval: Option<String>,
    /// `active` (paying and past due, default), `paying`, `past_due`, `churned` or `all`.
    pub status: Option<String>,
    /// Smallest MRR in minor units.
    pub mrr_min: Option<i64>,
    /// Largest MRR in minor units.
    pub mrr_max: Option<i64>,
    /// Smallest seat count.
    pub seats_min: Option<i64>,
    /// Largest seat count.
    pub seats_max: Option<i64>,
    /// Only customers whose first payment fell in this cohort (its first day, `YYYY-MM-DD`, a
    /// month of the monthly matrix).
    pub cohort: Option<String>,
    /// Only linked (`true`) or unlinked (`false`) customers.
    pub mapped: Option<bool>,
    /// A saved segment (its id; `404` when unknown): its filters apply where the query sets none.
    pub segment: Option<String>,
    /// The `next_cursor` of the previous page.
    pub cursor: Option<String>,
    /// Page size (default 50, at most 500; CSV up to 5000).
    pub limit: Option<u32>,
}

/// A customer by name, with the company it is linked to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CustomerRef {
    /// The source key.
    pub source: String,
    /// The Stripe customer id (secondary detail).
    pub customer_id: String,
    /// The Stripe name, else the email's domain.
    pub name: String,
    /// The CRM company, when linked.
    pub company: Option<CompanyChip>,
}

/// One definition shown under a tile (PRD-09 section 5.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TileDefinition {
    /// The tile.
    pub key: String,
    /// The definition.
    pub text: String,
}

/// The tiles of the Overview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SummaryTiles {
    /// MRR at the end of the period.
    pub mrr_cents: i64,
    /// MRR at the end of the day before the period.
    pub previous_mrr_cents: i64,
    /// `mrr / previous - 1` in basis points; absent when there was no MRR before.
    pub mrr_change_bp: Option<i64>,
    /// ARR = MRR x 12 (never stored).
    pub arr_cents: i64,
    /// New, expansion and reactivation MRR minus contraction and churn.
    pub net_new_mrr_cents: i64,
    /// New, expansion and reactivation MRR.
    pub mrr_in_cents: i64,
    /// Contraction and churn MRR, as a positive amount.
    pub mrr_out_cents: i64,
    /// Customers with MRR above zero at the end of the period.
    pub active_customers: i64,
    /// Subscriptions with MRR above zero at the end of the period.
    pub active_subscriptions: i64,
    /// Seats of those subscriptions.
    pub seats: i64,
    /// Customers that churned in the period.
    pub churned_customers: i64,
    /// (churn + contraction) / MRR at the start, in basis points.
    pub gross_mrr_churn_bp: Option<i64>,
    /// Net MRR retention: 1 - (churn + contraction - expansion - reactivation) / MRR at the
    /// start, in basis points.
    pub net_mrr_retention_bp: Option<i64>,
    /// MRR / customers with MRR above zero.
    pub arpa_cents: Option<i64>,
    /// MRR / seats.
    pub arpa_per_seat_cents: Option<i64>,
}

/// One point of the MRR series.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MrrPoint {
    /// First day of the bucket.
    pub period: String,
    /// MRR at the end of the bucket.
    pub mrr_cents: i64,
    /// MRR x 12.
    pub arr_cents: i64,
}

/// The MRR series.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MrrSeries {
    /// The source key or `all`.
    pub source: String,
    /// The currency of the amounts.
    pub currency: String,
    /// The bucket width.
    pub granularity: Granularity,
    /// The points, oldest first.
    pub items: Vec<MrrPoint>,
}

/// One bucket of the movement series. Contraction and churn are negative.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MovementBucket {
    /// First day of the bucket.
    pub period: String,
    /// New business.
    pub new_cents: i64,
    /// Expansion.
    pub expansion_cents: i64,
    /// Reactivation.
    pub reactivation_cents: i64,
    /// Contraction (negative).
    pub contraction_cents: i64,
    /// Churn (negative).
    pub churn_cents: i64,
    /// The sum of the five.
    pub net_cents: i64,
}

/// MRR movements by type and net.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MovementSeries {
    /// The source key or `all`.
    pub source: String,
    /// The currency of the amounts.
    pub currency: String,
    /// The bucket width.
    pub granularity: Granularity,
    /// The buckets, oldest first.
    pub items: Vec<MovementBucket>,
}

/// One underlying movement of a customer's MRR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MovementRow {
    /// When it took effect.
    pub at: Timestamp,
    /// Whose it is.
    pub customer: CustomerRef,
    /// The subscription (secondary detail).
    pub subscription_id: String,
    /// `new`, `expansion`, `contraction`, `churn` or `reactivation`.
    pub kind: String,
    /// The change in MRR.
    pub mrr_delta_cents: i64,
    /// The customer's MRR before.
    pub mrr_before_cents: i64,
    /// The customer's MRR after.
    pub mrr_after_cents: i64,
    /// `month`, `quarter` or `year`.
    pub billing_interval: Option<String>,
    /// The plan (product) name.
    pub plan: Option<String>,
    /// The currency.
    pub currency: Option<String>,
    /// Churn inferred from revenue that stopped ("payment stopped").
    pub inferred: bool,
    /// The movement comes from a manual MRR override.
    pub mrr_override: bool,
    /// What to show next to it: "MRR override", "Payment stopped" or nothing.
    pub detail: Option<String>,
}

/// Movements, newest or largest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MovementList {
    /// The source key or `all`.
    pub source: String,
    /// The currency of the amounts.
    pub currency: String,
    /// First day of the period.
    pub from: String,
    /// Last day of the period.
    pub to: String,
    /// How many movements the period has in all.
    pub total: i64,
    /// The rows.
    pub items: Vec<MovementRow>,
}

/// One window of cash collected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CashWindow {
    /// `today`, `d7`, `d30`, `prev30` or `all`.
    pub key: String,
    /// The label ("Today", "Last 7 days", ...).
    pub label: String,
    /// First day of the window; absent for all time.
    pub from: Option<String>,
    /// Last day of the window.
    pub to: String,
    /// Charges collected.
    pub gross_cents: i64,
    /// Refunds.
    pub refunds_cents: i64,
    /// Stripe fees.
    pub fees_cents: i64,
    /// Collected minus refunds.
    pub net_cents: i64,
}

/// The Overview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RevenueSummary {
    /// The source key or `all`.
    pub source: String,
    /// The currency of the amounts.
    pub currency: String,
    /// First day of the period.
    pub from: String,
    /// Last day of the period.
    pub to: String,
    /// What the published build covers.
    pub data_through: Timestamp,
    /// The tiles.
    pub tiles: SummaryTiles,
    /// What each tile means.
    pub definitions: Vec<TileDefinition>,
    /// MRR by month, the twelve months to `to`.
    pub mrr_series: Vec<MrrPoint>,
    /// Movements by month, the same months.
    pub movement_series: Vec<MovementBucket>,
    /// The largest new and expansion movements of the period.
    pub top_wins: Vec<MovementRow>,
    /// Cash collected, the five windows.
    pub cash: Vec<CashWindow>,
    /// Share of the current MRR that comes from manual overrides instead of Stripe, in basis
    /// points (the footnote).
    pub non_stripe_mrr_bp: i64,
}

/// One cell of the cohort matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CohortCell {
    /// Periods since the first payment.
    pub offset: i64,
    /// Customers still paying.
    pub customers: i64,
    /// MRR still billed.
    pub mrr_cents: i64,
    /// `mrr / starting MRR` in basis points (above 10000 when expansion outgrew churn).
    pub revenue_retention_bp: i64,
    /// `customers / cohort size` in basis points.
    pub logo_retention_bp: i64,
}

/// One cohort.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = RevenueCohortRow)]
pub struct CohortRow {
    /// First day of the cohort's period.
    pub cohort: String,
    /// Customers in the cohort.
    pub size: i64,
    /// Their MRR at the start.
    pub initial_mrr_cents: i64,
    /// One cell per period since.
    pub cells: Vec<CohortCell>,
}

/// Retention by first-payment cohort.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CohortMatrix {
    /// The source key or `all`.
    pub source: String,
    /// The currency of the amounts.
    pub currency: String,
    /// The cohort period.
    pub period: CohortPeriod,
    /// The mode the screen shows first.
    pub mode: CohortMode,
    /// The cohorts, oldest first.
    pub cohorts: Vec<CohortRow>,
}

/// One row of the customer list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CustomerRow {
    /// Whose it is, with the linked company.
    pub customer: CustomerRef,
    /// The email; only for callers holding `dc:crm.pii`.
    pub email: Option<String>,
    /// The plan (product) name.
    pub plan: Option<String>,
    /// `month`, `quarter` or `year`.
    pub billing_interval: Option<String>,
    /// Seats.
    pub seats: i64,
    /// Current MRR.
    pub mrr_cents: i64,
    /// The currency.
    pub currency: String,
    /// First day of paying.
    pub paying_since: Option<String>,
    /// `paying`, `past_due` or `churned`.
    pub status: String,
    /// First day of the cohort (the month of the first payment).
    pub cohort: Option<String>,
}

/// Seats across the customers that pay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SeatsSummary {
    /// Paid plus free seats.
    pub total: i64,
    /// Paid seats.
    pub paid: i64,
    /// Free seats.
    pub free: i64,
    /// Customers with an unlimited line.
    pub unlimited_customers: i64,
    /// Paid seats per customer, customers with an unlimited line excluded.
    pub average_paid_per_customer: f64,
}

/// A page of customers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CustomerList {
    /// The source key or `all`.
    pub source: String,
    /// The currency of the amounts.
    pub currency: String,
    /// Customers matching the filters.
    pub total: i64,
    /// The page, largest MRR first.
    pub items: Vec<CustomerRow>,
    /// Seats of the paying customers that match the filters.
    pub seats: SeatsSummary,
    /// Pass as `cursor` for the next page.
    pub next_cursor: Option<String>,
}

/// An item of a subscription.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SubscriptionItemRow {
    /// The product name.
    pub product: String,
    /// `month`, `quarter`... as Stripe states it.
    pub interval: String,
    /// Quantity.
    pub quantity: i64,
    /// Unit amount.
    pub unit_amount_cents: i64,
    /// `seat`, `metered`, ... as classified.
    pub kind: String,
}

/// A subscription of a customer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SubscriptionRow {
    /// The subscription (secondary detail).
    pub subscription_id: String,
    /// Stripe's status.
    pub status: String,
    /// Its MRR.
    pub mrr_cents: i64,
    /// Seats counted.
    pub seats: i64,
    /// Paid seats.
    pub paid_seats: i64,
    /// Free seats.
    pub free_seats: i64,
    /// Its items.
    pub items: Vec<SubscriptionItemRow>,
}

/// An invoice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct InvoiceRow {
    /// The invoice (secondary detail).
    pub invoice_id: String,
    /// The day it was created.
    pub date: String,
    /// Stripe's status.
    pub status: String,
    /// Amount paid.
    pub amount_paid_cents: i64,
    /// The currency.
    pub currency: String,
}

/// A payment or a refund.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PaymentRow {
    /// When.
    pub at: Timestamp,
    /// What happened ("Payment: $40.00 USD").
    pub description: String,
    /// The amount.
    pub amount_cents: i64,
    /// The currency.
    pub currency: String,
}

/// A customer's page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CustomerDetail {
    /// The customer as in the list.
    pub customer: CustomerRow,
    /// How the customer is mapped to a product account and a CRM company, with the method.
    pub link: Option<CustomerLink>,
    /// MRR at each month end.
    pub mrr_history: Vec<MrrPoint>,
    /// Subscriptions with their items.
    pub subscriptions: Vec<SubscriptionRow>,
    /// Movements, newest first.
    pub movements: Vec<MovementRow>,
    /// Invoices, newest first.
    pub invoices: Vec<InvoiceRow>,
    /// Successful and failed payments, newest first.
    pub payments: Vec<PaymentRow>,
    /// Refunds, newest first.
    pub refunds: Vec<PaymentRow>,
}

/// One day of cash collected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CashDay {
    /// The day.
    pub date: String,
    /// Collected for monthly invoices (everything but prepayments).
    pub monthly_cents: i64,
    /// Collected for annual and quarterly invoices, paid up front.
    pub prepayments_cents: i64,
    /// Refunds.
    pub refunds_cents: i64,
    /// Stripe fees.
    pub fees_cents: i64,
}

/// A prepayment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PrepaymentRow {
    /// The day.
    pub date: String,
    /// Whose.
    pub customer: CustomerRef,
    /// What ("Business, billed yearly").
    pub what: String,
    /// The amount.
    pub amount_cents: i64,
}

/// Cash flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CashflowReport {
    /// The source key or `all`.
    pub source: String,
    /// The currency of the amounts.
    pub currency: String,
    /// The day the windows end on.
    pub as_of: String,
    /// Today, 7 days, 30 days, the previous 30 days, all time.
    pub windows: Vec<CashWindow>,
    /// Per day over the period (default the last 30 days).
    pub series: Vec<CashDay>,
    /// Prepayments over the period.
    pub prepayments: Vec<PrepaymentRow>,
}

/// One bucket of the churn series.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ChurnBucket {
    /// First day of the bucket.
    pub period: String,
    /// MRR at the start of the bucket.
    pub start_mrr_cents: i64,
    /// Customers that churned.
    pub churned_customers: i64,
    /// Churned MRR (positive).
    pub churn_cents: i64,
    /// Contraction (positive).
    pub contraction_cents: i64,
    /// Expansion.
    pub expansion_cents: i64,
    /// Reactivation.
    pub reactivation_cents: i64,
    /// (churn + contraction) / start, in basis points.
    pub gross_mrr_churn_bp: Option<i64>,
    /// (churn + contraction - expansion - reactivation) / start, in basis points.
    pub net_mrr_churn_bp: Option<i64>,
}

/// Churn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ChurnReport {
    /// The source key or `all`.
    pub source: String,
    /// The currency of the amounts.
    pub currency: String,
    /// The bucket width.
    pub granularity: Granularity,
    /// The series, oldest first.
    pub series: Vec<ChurnBucket>,
    /// Customers that churned in the period; inferred ones are labelled "payment stopped".
    pub churned: Vec<MovementRow>,
    /// Customers that came back in the period.
    pub reactivated: Vec<MovementRow>,
}

/// Metered revenue of one plan on one day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MeteredRow {
    /// The day.
    pub date: String,
    /// The plan key.
    pub plan_key: String,
    /// The product name.
    pub product_name: String,
    /// On paid invoices.
    pub paid_cents: i64,
    /// On open invoices.
    pub open_cents: i64,
    /// Invoice lines.
    pub lines: i64,
}

/// Metered revenue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MeteredReport {
    /// The source key or `all`.
    pub source: String,
    /// The currency of the amounts.
    pub currency: String,
    /// First day of the period.
    pub from: String,
    /// Last day of the period.
    pub to: String,
    /// Paid over the period.
    pub paid_cents: i64,
    /// Open over the period.
    pub open_cents: i64,
    /// Per day and plan, oldest first.
    pub items: Vec<MeteredRow>,
}
