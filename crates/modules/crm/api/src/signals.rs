//! The signals feed (C5, ADR-0081, CC5 D1 to D12). Web, Product, Revenue and A/B each map their
//! events to [`CompanyFact`]s in a thin consumer and call [`SignalFeed::apply`]; the CRM
//! resolves the company, writes timeline items and the company summary, and (later) fires the
//! fixed signal rules. The CRM depends on none of those modules.
//!
//! No fact carries a person's name or email: only company, account, experiment and path data.

use std::{fmt, str::FromStr};

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Ctx, Date, Timestamp, Version};

use crate::{
    AccountLinkStatus, Attribution, BillingStatus, Confidence, CrmError, FeedOutcome, LinkSource,
    MovementType, NextActionKind, ProductHealth, SignalModule, SignalRuleKey, SignalSeverity,
    SignalState, TimelineItem, WebSource,
};

// ------------------------------------------------------------------------------------ identity

/// A product account, written `namespace:account_id`.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema, ToSchema,
)]
#[serde(deny_unknown_fields)]
pub struct AccountRef {
    /// The product namespace, for example `acme`.
    pub namespace: String,
    /// The account id inside the namespace.
    pub account_id: String,
}

/// An account reference that is not `namespace:id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("an account reference must read namespace:id")]
pub struct AccountRefError;

impl AccountRef {
    /// Parses `namespace:id`. The namespace is 1 to 40 characters of `a-z`, `0-9`, `_`, `-`; the id
    /// is 1 to 200 printable characters without spaces.
    ///
    /// # Errors
    /// [`AccountRefError`] for any other shape.
    pub fn parse(value: &str) -> Result<Self, AccountRefError> {
        let (namespace, account_id) = value.split_once(':').ok_or(AccountRefError)?;
        let ns_ok = !namespace.is_empty()
            && namespace.len() <= 40
            && namespace
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
        let id_ok = !account_id.is_empty()
            && account_id.len() <= 200
            && account_id
                .chars()
                .all(|c| !c.is_whitespace() && !c.is_control());
        if ns_ok && id_ok {
            Ok(Self {
                namespace: namespace.to_owned(),
                account_id: account_id.to_owned(),
            })
        } else {
            Err(AccountRefError)
        }
    }
}

impl FromStr for AccountRef {
    type Err = AccountRefError;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

impl fmt::Display for AccountRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.namespace, self.account_id)
    }
}

/// How a provider names the company of a fact (D3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CompanyKey {
    /// The provider knows the CRM company id.
    #[schemars(with = "String")]
    Company(Uuid),
    /// A business domain; normalised and matched against the company domains.
    Domain(String),
    /// A product account that is linked to a company.
    Account(AccountRef),
}

/// The identity of one fact: the provider event, and the projection when one event fans out to
/// several facts (the company of each exposed company of one decision). Seen pairs are dropped.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FactId {
    /// The provider event.
    #[schemars(with = "String")]
    pub event_id: Uuid,
    /// Empty for a one-to-one mapping.
    #[serde(default)]
    pub part: String,
}

impl FactId {
    /// A fact id for a one-to-one mapping.
    #[must_use]
    pub fn new(event_id: Uuid) -> Self {
        Self {
            event_id,
            part: String::new(),
        }
    }
}

/// A link to the evidence in the provider's screen (CRM-FR-30): an application path or an entity
/// reference, never an external address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    /// The module whose screen shows the evidence.
    pub module: SignalModule,
    /// `/web/companies/C-1?date=2026-10-27` or `AB-14`.
    pub target: String,
    /// A short label.
    pub label: String,
}

/// Whether `target` is an application path (`/…`, one leading slash) or an entity reference
/// (`AB-14`). Schemes, `//`, backslashes, spaces and control characters are refused.
#[must_use]
pub fn valid_evidence_target(target: &str) -> bool {
    if target.is_empty() || target.len() > 300 {
        return false;
    }
    if target
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return false;
    }
    if let Some(rest) = target.strip_prefix('/') {
        return !rest.starts_with('/') && !target.contains("//");
    }
    match target.split_once('-') {
        Some((prefix, number)) => {
            (1..=6).contains(&prefix.len())
                && prefix.bytes().all(|b| b.is_ascii_uppercase())
                && !number.is_empty()
                && number.bytes().all(|b| b.is_ascii_digit())
        }
        None => false,
    }
}

/// A number of admins per member domain on a product account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DomainAdmins {
    /// The member email domain, never an address.
    pub domain: String,
    /// How many of the account's admins belong to the domain.
    pub admins: u32,
}

/// The revenue source, for example `acme`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RevenueSource {
    /// The stable source id.
    pub id: String,
    /// The label shown for the source, for example "Acme".
    pub label: String,
}

/// An experiment, as the CRM shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExperimentRef {
    /// The entity reference, `AB-14`.
    #[serde(rename = "ref")]
    pub reference: String,
    /// The experiment id.
    #[schemars(with = "String")]
    pub id: Uuid,
    /// The title.
    pub title: String,
}

// ---------------------------------------------------------------------------------------- facts

/// A day of web activity of one company (`web.company.visited`, WEB-FR-42).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WebDayFact {
    /// The fact id.
    pub fact_id: FactId,
    /// The company.
    pub company: CompanyKey,
    /// The day.
    #[schemars(with = "String")]
    pub date: Date,
    /// Distinct people seen (a count).
    pub people: u32,
    /// Page views.
    pub pageviews: u32,
    /// The main page paths, at most ten; query strings and fragments are dropped.
    #[serde(default)]
    pub key_pages: Vec<String>,
    /// How the visits were attributed.
    #[serde(default)]
    pub sources: Vec<WebSource>,
    /// When the provider computed the day.
    #[schemars(with = "String")]
    pub as_of: Timestamp,
    /// Where to look.
    #[serde(default)]
    pub evidence: Option<Evidence>,
}

/// A company reads buying pages (`web.company.buying_signal`, WEB-FR-40).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WebBuyingSignalFact {
    /// The fact id.
    pub fact_id: FactId,
    /// The company.
    pub company: CompanyKey,
    /// When the rule matched.
    #[schemars(with = "String")]
    pub detected_at: Timestamp,
    /// The pages read.
    #[serde(default)]
    pub pages: Vec<String>,
    /// Distinct people (a count).
    pub people: u32,
    /// Page views.
    pub views: u32,
    /// The window in days.
    pub period_days: u32,
    /// How the company was attributed.
    pub source: WebSource,
    /// The provider's confidence.
    #[serde(default)]
    pub confidence: Option<Confidence>,
    /// Where to look.
    #[serde(default)]
    pub evidence: Option<Evidence>,
}

/// A product account was created or changed (`product.account.created|updated`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProductAccountFact {
    /// The fact id.
    pub fact_id: FactId,
    /// The account.
    pub account: AccountRef,
    /// The account name.
    pub name: String,
    /// True for `created`.
    pub created: bool,
    /// Member domains with their admin counts (ADR-0082).
    #[serde(default)]
    pub admin_domains: Vec<DomainAdmins>,
    /// The member count.
    pub members: u32,
    /// When it happened.
    #[schemars(with = "String")]
    pub occurred_at: Timestamp,
}

/// Daily active users of an account (`product.account.usage_summarized`). The company comes from
/// the CRM's own account links.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProductUsageFact {
    /// The fact id.
    pub fact_id: FactId,
    /// The account.
    pub account: AccountRef,
    /// The day.
    #[schemars(with = "String")]
    pub date: Date,
    /// Active users over the last seven days.
    pub active_users_7d: u32,
    /// When the provider computed it.
    #[schemars(with = "String")]
    pub as_of: Timestamp,
    /// Where to look.
    #[serde(default)]
    pub evidence: Option<Evidence>,
}

/// An account's health changed (`product.account.health_changed`, PA-FR-40).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProductHealthFact {
    /// The fact id.
    pub fact_id: FactId,
    /// The account.
    pub account: AccountRef,
    /// The previous state, when known.
    #[serde(default)]
    pub from: Option<ProductHealth>,
    /// The new state.
    pub to: ProductHealth,
    /// When it changed.
    #[schemars(with = "String")]
    pub occurred_at: Timestamp,
    /// When the provider computed it.
    #[schemars(with = "String")]
    pub as_of: Timestamp,
    /// Where to look.
    #[serde(default)]
    pub evidence: Option<Evidence>,
}

/// The state of one paying customer (`revenue.customer.mapped|mrr_changed`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevenueCustomerFact {
    /// The fact id.
    pub fact_id: FactId,
    /// The revenue source.
    pub source: RevenueSource,
    /// The customer in the source, for example a Stripe id.
    pub customer_ref: String,
    /// The company; `None` means the customer is unmapped.
    #[serde(default)]
    pub company: Option<CompanyKey>,
    /// ISO currency.
    pub currency: String,
    /// Monthly recurring revenue in minor units.
    pub mrr_cents: i64,
    /// The plan.
    #[serde(default)]
    pub plan: Option<String>,
    /// `month` or `year`.
    #[serde(default)]
    pub billing_interval: Option<String>,
    /// Paid seats.
    #[serde(default)]
    pub seats: Option<u32>,
    /// The billing status.
    pub status: BillingStatus,
    /// Since when the customer pays.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub paying_since: Option<Date>,
    /// When Revenue computed it.
    #[schemars(with = "String")]
    pub as_of: Timestamp,
    /// Where to look.
    #[serde(default)]
    pub evidence: Option<Evidence>,
}

/// An MRR movement (`revenue.movement.recorded|restated`, REV-FR-29).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevenueMovementFact {
    /// The fact id.
    pub fact_id: FactId,
    /// The stable movement id.
    pub movement_id: String,
    /// The revenue source.
    pub source: RevenueSource,
    /// The customer in the source.
    pub customer_ref: String,
    /// The company; `None` drops the fact.
    #[serde(default)]
    pub company: Option<CompanyKey>,
    /// The kind.
    pub movement_type: MovementType,
    /// The change, negative for contraction and churn.
    pub mrr_delta_cents: i64,
    /// MRR before.
    pub mrr_before_cents: i64,
    /// MRR after.
    pub mrr_after_cents: i64,
    /// ISO currency.
    pub currency: String,
    /// When it took effect.
    #[schemars(with = "String")]
    pub effective_at: Timestamp,
    /// True when Revenue inferred it (payment stopped).
    #[serde(default)]
    pub inferred: bool,
    /// True for a restatement: it updates the item and never fires a rule.
    #[serde(default)]
    pub restated: bool,
    /// A detail such as "130 → 150 seats".
    #[serde(default)]
    pub detail: Option<String>,
    /// When Revenue computed it.
    #[schemars(with = "String")]
    pub as_of: Timestamp,
    /// Where to look.
    #[serde(default)]
    pub evidence: Option<Evidence>,
}

/// A company was exposed to an experiment variant (`ab.exposure.company_seen`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AbExposureFact {
    /// The fact id.
    pub fact_id: FactId,
    /// The company.
    pub company: CompanyKey,
    /// The experiment.
    pub experiment: ExperimentRef,
    /// The variant key.
    pub variant: String,
    /// The latest day seen.
    #[schemars(with = "String")]
    pub date: Date,
    /// Exposed units, cumulative.
    pub units: u32,
    /// When A/B computed it.
    #[schemars(with = "String")]
    pub as_of: Timestamp,
}

/// An experiment that exposed the company was decided (`ab.experiment.decided`); one fact per
/// exposed company, with the company as `fact_id.part`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AbDecisionFact {
    /// The fact id.
    pub fact_id: FactId,
    /// The company.
    pub company: CompanyKey,
    /// The experiment.
    pub experiment: ExperimentRef,
    /// The decision, for example `ship` or `stop`.
    pub decision: String,
    /// The winning variant, if any.
    #[serde(default)]
    pub variant: Option<String>,
    /// When it was decided.
    #[schemars(with = "String")]
    pub occurred_at: Timestamp,
}

/// One typed fact about a company (D2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CompanyFact {
    /// A day of web activity.
    WebDay(WebDayFact),
    /// A buying signal from the web.
    WebBuyingSignal(WebBuyingSignalFact),
    /// A product account.
    ProductAccount(ProductAccountFact),
    /// Account usage.
    ProductUsage(ProductUsageFact),
    /// Account health.
    ProductHealth(ProductHealthFact),
    /// A paying customer.
    RevenueCustomer(RevenueCustomerFact),
    /// An MRR movement.
    RevenueMovement(RevenueMovementFact),
    /// An experiment exposure.
    AbExposure(AbExposureFact),
    /// An experiment decision.
    AbDecision(AbDecisionFact),
}

impl CompanyFact {
    /// The fact id.
    #[must_use]
    pub fn fact_id(&self) -> &FactId {
        match self {
            Self::WebDay(f) => &f.fact_id,
            Self::WebBuyingSignal(f) => &f.fact_id,
            Self::ProductAccount(f) => &f.fact_id,
            Self::ProductUsage(f) => &f.fact_id,
            Self::ProductHealth(f) => &f.fact_id,
            Self::RevenueCustomer(f) => &f.fact_id,
            Self::RevenueMovement(f) => &f.fact_id,
            Self::AbExposure(f) => &f.fact_id,
            Self::AbDecision(f) => &f.fact_id,
        }
    }
}

// ------------------------------------------------------------------------------------- ports

/// The CRM side of the signals feed (C5). Runs as the system actor and still records items while
/// the module is off.
#[wrapt_core::contract]
#[async_trait]
pub trait SignalFeed: Send + Sync {
    /// Applies one fact in a CRM transaction.
    ///
    /// # Errors
    /// `Invalid` for a refused fact (an evidence target that is not a path or reference);
    /// `Unavailable` when the store fails; the caller retries (the fact is idempotent).
    async fn apply(&self, cx: &Ctx, fact: CompanyFact) -> Result<FeedOutcome, CrmError>;
}

/// A company and the days to re-read, for [`SignalSource::web_days`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanyRange {
    /// The company, by key.
    pub company: CompanyKey,
    /// First day, inclusive.
    pub from: Date,
    /// Last day, inclusive.
    pub to: Date,
}

/// An account and the days to re-read, for [`SignalSource::product_usage`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRange {
    /// The account.
    pub account: AccountRef,
    /// First day, inclusive.
    pub from: Date,
    /// Last day, inclusive.
    pub to: Date,
}

/// What the nightly restatement and the 90-day back-fill read from a provider (D12). DT5 and DT6
/// implement it; each method returns an empty list where it has nothing.
#[wrapt_core::contract]
#[async_trait]
pub trait SignalSource: Send + Sync {
    /// The source name, for logs.
    fn name(&self) -> &'static str;
    /// Web days of the given companies.
    ///
    /// # Errors
    /// `Unavailable` when the provider cannot answer.
    async fn web_days(
        &self,
        cx: &Ctx,
        companies: &[CompanyRange],
    ) -> Result<Vec<CompanyFact>, CrmError>;
    /// Usage days of the given accounts.
    ///
    /// # Errors
    /// `Unavailable` when the provider cannot answer.
    async fn product_usage(
        &self,
        cx: &Ctx,
        accounts: &[AccountRange],
    ) -> Result<Vec<CompanyFact>, CrmError>;
}

/// The sources the composition root registered; empty until DT5 and DT6 exist.
#[derive(Clone, Default)]
pub struct SignalSources(Vec<std::sync::Arc<dyn SignalSource>>);

impl SignalSources {
    /// No sources.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a source.
    #[must_use]
    pub fn with(mut self, source: std::sync::Arc<dyn SignalSource>) -> Self {
        self.0.push(source);
        self
    }

    /// The registered sources.
    #[must_use]
    pub fn all(&self) -> &[std::sync::Arc<dyn SignalSource>] {
        &self.0
    }

    /// True when no source is registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SignalSources {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignalSources")
            .field("count", &self.0.len())
            .finish()
    }
}

// -------------------------------------------------------------------------------------- DTOs

/// The company of a signal row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SignalCompany {
    /// The key, `C-n`.
    pub key: String,
    /// The name.
    pub name: String,
    /// The open deal's stage key.
    pub stage: Option<String>,
}

/// A fired signal (D8).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Signal {
    /// The id (the timeline item id).
    pub id: Uuid,
    /// The company.
    pub company: SignalCompany,
    /// The rule that fired.
    pub rule: SignalRuleKey,
    /// The source module.
    pub source: SignalModule,
    /// How loud.
    pub severity: SignalSeverity,
    /// The text, rendered by the CRM.
    pub text: String,
    /// When it happened.
    pub occurred_at: Timestamp,
    /// When it was acknowledged.
    pub acknowledged_at: Option<Timestamp>,
    /// Who acknowledged it.
    pub acknowledged_by: Option<Attribution>,
    /// Where to look.
    pub evidence: Option<Evidence>,
}

/// A page of signals the viewer may read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SignalPage {
    /// Signals, newest first.
    pub items: Vec<Signal>,
    /// Signals the viewer may not read.
    pub hidden_count: u64,
    /// Continuation, opaque.
    pub next_cursor: Option<String>,
}

/// Filters and paging of the Signals list (`GET /crm/signals`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalQuery {
    /// Only companies owned by this user: a user id or `@me` (the caller).
    pub owner: Option<String>,
    /// `new` (the default) or `all`.
    pub state: Option<SignalState>,
    /// One company, `C-n`.
    pub company: Option<String>,
    /// One source module.
    pub source: Option<SignalModule>,
    /// The opaque continuation of the previous page.
    pub cursor: Option<String>,
    /// The page size, 1 to 200 (default 50).
    pub limit: Option<u32>,
}

/// The number of signals in a state, for the tab badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SignalCount {
    /// Signals the viewer may read in the asked state.
    pub count: u64,
}

/// A signal rule and its settings (D6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SignalRule {
    /// The rule.
    pub key: SignalRuleKey,
    /// Whether it fires.
    pub enabled: bool,
    /// The parameters, validated per rule.
    pub params: Value,
    /// Days before the rule may fire again for a company.
    pub cooldown_days: u32,
    /// Optimistic-concurrency version.
    pub version: Version,
}

/// The newest unacknowledged signal on a card or row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SignalLine {
    /// The signal id.
    pub id: Uuid,
    /// The source.
    pub source: SignalModule,
    /// The text.
    pub text: String,
}

/// MRR on a card or row, for holders of `dc:revenue`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RevenueLine {
    /// MRR in minor units.
    pub mrr_cents: i64,
    /// ISO currency.
    pub currency: String,
    /// Paid seats.
    pub seats: Option<u32>,
}

/// New and total signals of a company for the viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SignalCounts {
    /// Not yet acknowledged.
    pub new: u32,
    /// All.
    pub total: u32,
}

/// A company's totals in one currency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RevenueTotal {
    /// ISO currency.
    pub currency: String,
    /// MRR in minor units.
    pub mrr_cents: i64,
    /// ARR, 12 x MRR.
    pub arr_cents: i64,
    /// Paid seats.
    pub seats: u32,
    /// Distinct plans.
    pub plans: Vec<String>,
    /// Distinct billing intervals.
    pub intervals: Vec<String>,
    /// The best billing status among the customers.
    pub status: BillingStatus,
    /// The earliest paying-since date.
    pub paying_since: Option<Date>,
}

/// One paying customer of a company.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RevenueCustomerRow {
    /// The source label.
    pub source_label: String,
    /// The customer in the source.
    pub customer_ref: String,
    /// ISO currency.
    pub currency: String,
    /// MRR in minor units.
    pub mrr_cents: i64,
    /// The plan.
    pub plan: Option<String>,
    /// `month` or `year`.
    pub billing_interval: Option<String>,
    /// Paid seats.
    pub seats: Option<u32>,
    /// The billing status.
    pub status: BillingStatus,
    /// Since when it pays.
    pub paying_since: Option<Date>,
}

/// The revenue panel of a company (D11): absent, hidden from this viewer, or shown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CompanyRevenue {
    /// The company has no revenue rows.
    None,
    /// It has, and the viewer lacks `dc:revenue`.
    Hidden,
    /// The panel.
    Shown {
        /// Totals per currency.
        totals: Vec<RevenueTotal>,
        /// The customers.
        customers: Vec<RevenueCustomerRow>,
        /// The five newest movements.
        movements: Vec<TimelineItem>,
        /// Set while the Revenue plugin is off: the newest `as_of` of the figures shown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stale_since: Option<Timestamp>,
    },
}

/// A product account linked, or once linked, to a company.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AccountLink {
    /// `namespace:id`.
    pub account_ref: String,
    /// The account name, when the CRM has heard of it.
    pub name: Option<String>,
    /// Who made the link.
    pub link_source: LinkSource,
    /// The state.
    pub status: AccountLinkStatus,
    /// When it was linked.
    pub linked_at: Timestamp,
}

// ----------------------------------------------------------------------------------- commands

/// `POST /signals/{id}:followUp`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FollowUpSignal {
    /// Follow-up or meeting.
    pub kind: NextActionKind,
    /// The due date.
    pub due: Date,
    /// Makes the call idempotent.
    pub request_id: String,
}

/// `PATCH /signal-rules/{key}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PatchSignalRule {
    /// Turns the rule on or off.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// New parameters, validated per rule.
    #[serde(default)]
    pub params: Option<Value>,
    /// New cooldown in days.
    #[serde(default)]
    pub cooldown_days: Option<u32>,
}

/// `POST /companies/{key}/accounts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkAccount {
    /// `namespace:id`.
    pub account_ref: String,
}

// -------------------------------------------------------------------------------------- events

/// Payload of `crm.signal.fired`. A `revenue` signal carries no rule, severity or text, so the
/// event feed and realtime reveal no movement type or amount.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SignalFiredV1 {
    /// The signal id.
    #[schemars(with = "String")]
    pub signal_id: Uuid,
    /// The company key.
    pub company: String,
    /// The source module.
    pub source: SignalModule,
    /// Who gets the Inbox notice, when anyone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub recipient: Option<Uuid>,
    /// The rule; absent for a revenue signal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<SignalRuleKey>,
    /// The severity; absent for a revenue signal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<SignalSeverity>,
    /// The text; absent for a revenue signal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// Payload of `crm.signal.acknowledged`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SignalAcknowledgedV1 {
    /// The signal id.
    #[schemars(with = "String")]
    pub signal_id: Uuid,
    /// The company key.
    pub company: String,
}

/// Payload of `crm.company_account.linked`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CompanyAccountLinkedV1 {
    /// The company key.
    pub company: String,
    /// `namespace:id`.
    pub account_ref: String,
    /// Automatic or manual.
    pub link_source: LinkSource,
}

/// Payload of `crm.company_account.unlinked`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CompanyAccountUnlinkedV1 {
    /// The company key.
    pub company: String,
    /// `namespace:id`.
    pub account_ref: String,
    /// Automatic or manual.
    pub link_source: LinkSource,
}
