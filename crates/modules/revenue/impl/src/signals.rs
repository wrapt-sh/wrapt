//! The C5 provider (plan DT7c D15, task G2): a consumer of `revenue.movement.recorded|restated`,
//! `revenue.customer.mrr_changed` and `revenue.customer.mapped` that maps each event to a CRM
//! [`CompanyFact`] and applies it through the injected [`SignalFeed`] (ADR-0081).
//!
//! - **Company.** `CompanyKey::Company(id)` when the customer is linked to a company,
//!   `CompanyKey::Account(account)` when only the account is known (the CRM resolves accounts),
//!   otherwise `None` (a movement is dropped, a customer fact unmaps the customer).
//! - **Ordering.** `as_of` is the event's `revision_at`: every change of a customer's state or
//!   link advances it monotonically, so a remap after a publish is newer than the published
//!   snapshot and a delayed older event stays `Stale` in the CRM.
//! - **Retraction.** A restated movement fact with a zero change and the detail `Retracted: ...`;
//!   the CRM updates the existing item by `movement_id`.
//! - **Outcomes.** `Unmatched`, `Stale` and `Duplicate` are success; `Unavailable` retries.

use std::sync::{Arc, OnceLock};

use futures_core::future::BoxFuture;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Date, Timestamp};
use wrapt_crm_api::{
    AccountRef, BillingStatus, CompanyFact, CompanyKey, CrmError, Evidence, FactId, FeedOutcome,
    MovementType as CrmMovement, RevenueCustomerFact, RevenueMovementFact, RevenueSource,
    SignalFeed, SignalModule,
};
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_revenue_api::{
    BillingInterval, CustomerMappedV1, CustomerMrrChangedV1, MovementRecordedV1,
    MovementRestatedV1, MovementType, RestatementChange,
};

use crate::consumer::LateRevenue;
use crate::service::unavailable;

/// The consumer's name, as listed in the composition pins and `processed_event`.
pub const SIGNALS_CONSUMER: &str = "revenue.signals";

/// The CRM's feed, filled once by the composition root (consumers are registered before the
/// platform exists).
#[derive(Clone, Default)]
pub struct LateFeed(Arc<OnceLock<Arc<dyn SignalFeed>>>);

impl std::fmt::Debug for LateFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateFeed")
            .field("filled", &self.0.get().is_some())
            .finish()
    }
}

impl LateFeed {
    /// An empty handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs the feed once; returns whether this call installed it.
    pub fn set(&self, feed: Arc<dyn SignalFeed>) -> bool {
        self.0.set(feed).is_ok()
    }

    fn get(&self) -> Option<&Arc<dyn SignalFeed>> {
        self.0.get()
    }
}

/// The consumer over the late-bound dependencies. The composition root registers it when the CRM
/// module is composed and fills `feed` with the CRM's [`SignalFeed`].
#[must_use]
pub fn signals_consumer(late: LateRevenue, feed: LateFeed) -> ConsumerSpec {
    ConsumerSpec::new(
        SIGNALS_CONSUMER,
        EventFilter::Types(vec![
            "revenue.movement.recorded",
            "revenue.movement.restated",
            "revenue.customer.mrr_changed",
            "revenue.customer.mapped",
        ]),
        Arc::new(Signals { late, feed }),
    )
}

/// The company of a fact: the CRM company id, else the product account, else none.
#[must_use]
pub fn company_key(company_ref: Option<&str>, account_ref: Option<&str>) -> Option<CompanyKey> {
    if let Some(id) = company_ref.and_then(|c| c.parse::<Uuid>().ok()) {
        return Some(CompanyKey::Company(id));
    }
    let account = account_ref.and_then(|a| AccountRef::parse(a).ok())?;
    Some(CompanyKey::Account(account))
}

fn evidence(source_key: &str, customer: &str) -> Evidence {
    Evidence {
        module: SignalModule::Revenue,
        target: format!("/revenue/customers/{source_key}/{customer}"),
        label: "Customer revenue".to_owned(),
    }
}

/// What a movement event says, from either payload.
#[derive(Debug, Clone)]
pub struct MovementView {
    /// Source row id.
    pub source_id: Uuid,
    /// Stripe customer.
    pub customer: String,
    /// Account reference.
    pub account_ref: Option<String>,
    /// CRM company id.
    pub company_ref: Option<String>,
    /// Ledger movement id.
    pub movement_id: String,
    /// Kind.
    pub movement_type: MovementType,
    /// Change.
    pub delta: i64,
    /// MRR before.
    pub before: i64,
    /// MRR after.
    pub after: i64,
    /// Currency.
    pub currency: String,
    /// Effective instant.
    pub effective_at: Timestamp,
    /// Inferred churn.
    pub inferred: bool,
    /// Ledger revision.
    pub revision_at: Timestamp,
    /// `None` for `recorded`.
    pub change: Option<RestatementChange>,
}

impl From<MovementRecordedV1> for MovementView {
    fn from(p: MovementRecordedV1) -> Self {
        Self {
            source_id: p.source_id,
            customer: p.stripe_customer_id,
            account_ref: p.account_ref,
            company_ref: p.company_ref,
            movement_id: p.movement_id,
            movement_type: p.movement_type,
            delta: p.mrr_delta_cents,
            before: p.mrr_before_cents,
            after: p.mrr_after_cents,
            currency: p.currency,
            effective_at: p.effective_at,
            inferred: p.inferred,
            revision_at: p.revision_at,
            change: None,
        }
    }
}

impl From<MovementRestatedV1> for MovementView {
    fn from(p: MovementRestatedV1) -> Self {
        Self {
            source_id: p.source_id,
            customer: p.stripe_customer_id,
            account_ref: p.account_ref,
            company_ref: p.company_ref,
            movement_id: p.movement_id,
            movement_type: p.movement_type,
            delta: p.mrr_delta_cents,
            before: p.mrr_before_cents,
            after: p.mrr_after_cents,
            currency: p.currency,
            effective_at: p.effective_at,
            inferred: p.inferred,
            revision_at: p.revision_at,
            change: Some(p.change),
        }
    }
}

fn crm_movement(kind: MovementType) -> CrmMovement {
    match kind {
        MovementType::New => CrmMovement::New,
        MovementType::Expansion => CrmMovement::Expansion,
        MovementType::Contraction => CrmMovement::Contraction,
        MovementType::Churn => CrmMovement::Churn,
        MovementType::Reactivation => CrmMovement::Reactivation,
    }
}

/// The movement fact of an event.
#[must_use]
pub fn movement_fact(event_id: Uuid, v: &MovementView, source: &RevenueSource) -> CompanyFact {
    let retracted = v.change == Some(RestatementChange::Retracted);
    let detail = match v.change {
        None => None,
        Some(RestatementChange::Retracted) => {
            Some("Retracted: the movement is no longer in the revenue data".to_owned())
        }
        Some(RestatementChange::Corrected) => Some("Restated: corrected".to_owned()),
        Some(RestatementChange::Added) => Some("Restated: added from earlier history".to_owned()),
    };
    CompanyFact::RevenueMovement(RevenueMovementFact {
        fact_id: FactId::new(event_id),
        movement_id: v.movement_id.clone(),
        source: source.clone(),
        customer_ref: v.customer.clone(),
        company: company_key(v.company_ref.as_deref(), v.account_ref.as_deref()),
        movement_type: crm_movement(v.movement_type),
        mrr_delta_cents: if retracted { 0 } else { v.delta },
        mrr_before_cents: v.before,
        mrr_after_cents: if retracted { v.before } else { v.after },
        currency: v.currency.to_ascii_uppercase(),
        effective_at: v.effective_at,
        inferred: v.inferred,
        restated: v.change.is_some(),
        detail,
        as_of: v.revision_at,
        evidence: Some(evidence(&source.id, &v.customer)),
    })
}

/// What a customer fact needs besides the company: the state to report.
#[derive(Debug, Clone)]
pub struct CustomerView {
    /// Stripe customer.
    pub customer: String,
    /// Account reference.
    pub account_ref: Option<String>,
    /// CRM company id.
    pub company_ref: Option<String>,
    /// MRR now.
    pub mrr_cents: i64,
    /// Currency.
    pub currency: String,
    /// `paying`, `past_due` or `churned`.
    pub status: String,
    /// Plan.
    pub plan: Option<String>,
    /// Interval.
    pub billing_interval: Option<BillingInterval>,
    /// Seats.
    pub seats: Option<i64>,
    /// First paid instant.
    pub paying_since: Option<Timestamp>,
    /// Revision.
    pub revision_at: Timestamp,
}

impl From<CustomerMrrChangedV1> for CustomerView {
    fn from(p: CustomerMrrChangedV1) -> Self {
        Self {
            customer: p.stripe_customer_id,
            account_ref: p.account_ref,
            company_ref: p.company_ref,
            mrr_cents: p.mrr_after_cents,
            currency: p.currency,
            status: p.status,
            plan: p.plan,
            billing_interval: p.billing_interval,
            seats: p.seats,
            paying_since: p.paying_since,
            revision_at: p.revision_at,
        }
    }
}

fn interval_text(interval: BillingInterval) -> &'static str {
    match interval {
        BillingInterval::Month => "month",
        BillingInterval::Quarter => "quarter",
        BillingInterval::Year => "year",
    }
}

/// The customer fact of an event; `None` for a status the CRM does not know.
#[must_use]
pub fn customer_fact(
    event_id: Uuid,
    v: &CustomerView,
    source: &RevenueSource,
) -> Option<CompanyFact> {
    let status = BillingStatus::parse(&v.status)?;
    Some(CompanyFact::RevenueCustomer(RevenueCustomerFact {
        fact_id: FactId::new(event_id),
        source: source.clone(),
        customer_ref: v.customer.clone(),
        company: company_key(v.company_ref.as_deref(), v.account_ref.as_deref()),
        currency: v.currency.to_ascii_uppercase(),
        mrr_cents: v.mrr_cents,
        plan: v.plan.clone(),
        billing_interval: v.billing_interval.map(|i| interval_text(i).to_owned()),
        seats: v.seats.and_then(|s| u32::try_from(s).ok()),
        status,
        paying_since: v.paying_since.and_then(|t| {
            Date::from_jiff(t.as_jiff().to_zoned(jiff::tz::TimeZone::UTC).date()).ok()
        }),
        as_of: v.revision_at,
        evidence: Some(evidence(&source.id, &v.customer)),
    }))
}

/// Success for every outcome of the CRM but a store failure, which retries.
///
/// # Errors
/// [`HandlerError::Retryable`] for `Unavailable`, `Disabled` and conflicts; a refused fact is
/// permanent.
pub fn settle(result: &Result<FeedOutcome, CrmError>) -> Result<(), HandlerError> {
    match result {
        Ok(
            FeedOutcome::Applied
            | FeedOutcome::Duplicate
            | FeedOutcome::Stale
            | FeedOutcome::Unmatched,
        ) => Ok(()),
        Err(CrmError::Unavailable | CrmError::Disabled) => {
            Err(HandlerError::retryable("the CRM is unavailable"))
        }
        Err(error) => Err(HandlerError::permanent(format!(
            "the CRM refused the revenue fact: {error}"
        ))),
    }
}

struct Signals {
    late: LateRevenue,
    feed: LateFeed,
}

impl Signals {
    async fn source(
        deps: &crate::RevenueDeps,
        cx: &wrapt_core::Ctx,
        id: Uuid,
    ) -> Result<Option<RevenueSource>, HandlerError> {
        let mut tx = crate::service(deps.clone())
            .begin(cx)
            .await
            .map_err(|_| HandlerError::retryable("the revenue store is unavailable"))?;
        let row = sqlx::query("SELECT key, label FROM revenue.source WHERE id = $1")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| {
                let _ = unavailable(&e);
                HandlerError::retryable("the revenue store is unavailable")
            })?;
        let _ = tx.rollback().await;
        Ok(row.map(|r| RevenueSource {
            id: r.get(0),
            label: r.get(1),
        }))
    }

    /// The state to report for a mapping change.
    async fn state(
        deps: &crate::RevenueDeps,
        cx: &wrapt_core::Ctx,
        p: &CustomerMappedV1,
    ) -> Result<Option<CustomerView>, HandlerError> {
        let mut tx = crate::service(deps.clone())
            .begin(cx)
            .await
            .map_err(|_| HandlerError::retryable("the revenue store is unavailable"))?;
        let row = sqlx::query(
            "SELECT mrr_cents, status, plan, billing_interval, seats, paying_since, currency
             FROM revenue.customer_state WHERE source_id = $1 AND stripe_customer_id = $2",
        )
        .bind(p.source_id)
        .bind(&p.stripe_customer_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| {
            let _ = unavailable(&e);
            HandlerError::retryable("the revenue store is unavailable")
        })?;
        let _ = tx.rollback().await;
        Ok(row.map(|r| {
            let interval: Option<String> = r.get(3);
            CustomerView {
                customer: p.stripe_customer_id.clone(),
                account_ref: p.new_account_ref.clone(),
                company_ref: p.new_company_ref.clone(),
                mrr_cents: r.get(0),
                status: r.get(1),
                plan: r.get(2),
                billing_interval: match interval.as_deref() {
                    Some("month") => Some(BillingInterval::Month),
                    Some("quarter") => Some(BillingInterval::Quarter),
                    Some("year") => Some(BillingInterval::Year),
                    _ => None,
                },
                seats: r.get(4),
                paying_since: r.get(5),
                currency: r.get(6),
                revision_at: p.revision_at,
            }
        }))
    }
}

impl EventHandler for Signals {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the revenue event version is unknown",
                ));
            }
            let deps = self
                .late
                .get()
                .ok_or_else(|| HandlerError::retryable("revenue is not wired yet"))?;
            let feed = self
                .feed
                .get()
                .ok_or_else(|| HandlerError::retryable("the CRM feed is not wired yet"))?;
            let bad = |_| HandlerError::permanent("the revenue event does not decode");
            let event_id = event.id.as_uuid();
            let fact = match event.event_type.as_str() {
                "revenue.movement.recorded" | "revenue.movement.restated" => {
                    let view: MovementView = if event.event_type.ends_with("recorded") {
                        serde_json::from_value::<MovementRecordedV1>(event.payload.clone())
                            .map_err(bad)?
                            .into()
                    } else {
                        serde_json::from_value::<MovementRestatedV1>(event.payload.clone())
                            .map_err(bad)?
                            .into()
                    };
                    let Some(source) = Self::source(deps, cx.ctx(), view.source_id).await? else {
                        return Ok(());
                    };
                    Some(movement_fact(event_id, &view, &source))
                }
                "revenue.customer.mrr_changed" => {
                    let payload: CustomerMrrChangedV1 =
                        serde_json::from_value(event.payload.clone()).map_err(bad)?;
                    let source_id = payload.source_id;
                    let view = CustomerView::from(payload);
                    let Some(source) = Self::source(deps, cx.ctx(), source_id).await? else {
                        return Ok(());
                    };
                    customer_fact(event_id, &view, &source)
                }
                "revenue.customer.mapped" => {
                    let payload: CustomerMappedV1 =
                        serde_json::from_value(event.payload.clone()).map_err(bad)?;
                    let Some(source) = Self::source(deps, cx.ctx(), payload.source_id).await?
                    else {
                        return Ok(());
                    };
                    // A customer with no state yet has nothing to report; its first
                    // `mrr_changed` carries the link.
                    match Self::state(deps, cx.ctx(), &payload).await? {
                        Some(view) => customer_fact(event_id, &view, &source),
                        None => None,
                    }
                }
                _ => None,
            };
            let Some(fact) = fact else {
                return Ok(());
            };
            settle(&feed.apply(cx.ctx(), fact).await)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Mutex;
    use wrapt_core::Ctx;

    /// Records the facts and answers with a scripted outcome.
    #[derive(Default)]
    struct FakeFeed {
        facts: Mutex<Vec<CompanyFact>>,
    }

    #[async_trait]
    impl SignalFeed for FakeFeed {
        async fn apply(&self, _cx: &Ctx, fact: CompanyFact) -> Result<FeedOutcome, CrmError> {
            self.facts.lock().unwrap().push(fact);
            Ok(FeedOutcome::Applied)
        }
    }

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn source() -> RevenueSource {
        RevenueSource {
            id: "demo".to_owned(),
            label: "Demo billing".to_owned(),
        }
    }

    const COMPANY: &str = "0192c000-0000-7000-8000-0000000000a1";

    fn movement(
        company: Option<&str>,
        account: Option<&str>,
        change: Option<RestatementChange>,
    ) -> MovementView {
        MovementView {
            source_id: Uuid::from_u128(1),
            customer: "cus_DT7cUnit".to_owned(),
            account_ref: account.map(str::to_owned),
            company_ref: company.map(str::to_owned),
            movement_id: "mv_DT7c".to_owned(),
            movement_type: MovementType::Churn,
            delta: -30_000,
            before: 30_000,
            after: 0,
            currency: "usd".to_owned(),
            effective_at: at("2026-10-18T12:00:00Z"),
            inferred: true,
            revision_at: at("2026-10-20T13:06:11Z"),
            change,
        }
    }

    fn fact_of(f: CompanyFact) -> RevenueMovementFact {
        match f {
            CompanyFact::RevenueMovement(m) => m,
            other => panic!("not a movement: {other:?}"),
        }
    }

    #[test]
    fn a_linked_customer_names_its_company() {
        let f = fact_of(movement_fact(
            Uuid::from_u128(7),
            &movement(Some(COMPANY), Some("quince:ws_a"), None),
            &source(),
        ));
        assert_eq!(
            f.company,
            Some(CompanyKey::Company(COMPANY.parse().unwrap()))
        );
        assert_eq!(f.fact_id, FactId::new(Uuid::from_u128(7)));
        assert_eq!(f.currency, "USD", "the CRM takes ISO codes in capitals");
        assert_eq!(f.source, source());
        assert_eq!(f.mrr_delta_cents, -30_000);
        assert!(!f.restated && f.detail.is_none());
        assert_eq!(f.as_of, at("2026-10-20T13:06:11Z"));
        let evidence = f.evidence.unwrap();
        assert_eq!(evidence.target, "/revenue/customers/demo/cus_DT7cUnit");
        assert!(wrapt_crm_api::valid_evidence_target(&evidence.target));
    }

    #[test]
    fn an_account_only_customer_names_the_account() {
        let f = fact_of(movement_fact(
            Uuid::from_u128(7),
            &movement(None, Some("quince:ws_a"), None),
            &source(),
        ));
        assert_eq!(
            f.company,
            Some(CompanyKey::Account(
                AccountRef::parse("quince:ws_a").unwrap()
            ))
        );
    }

    #[test]
    fn an_unmapped_customer_names_nothing() {
        let f = fact_of(movement_fact(
            Uuid::from_u128(7),
            &movement(None, None, None),
            &source(),
        ));
        assert_eq!(f.company, None);
    }

    #[test]
    fn a_restatement_passes_through_and_a_retraction_is_a_zero_change() {
        let corrected = fact_of(movement_fact(
            Uuid::from_u128(7),
            &movement(Some(COMPANY), None, Some(RestatementChange::Corrected)),
            &source(),
        ));
        assert!(corrected.restated);
        assert_eq!(
            (corrected.mrr_delta_cents, corrected.mrr_after_cents),
            (-30_000, 0)
        );

        let mut view = movement(Some(COMPANY), None, Some(RestatementChange::Retracted));
        view.delta = 0;
        view.after = view.before;
        let retracted = fact_of(movement_fact(Uuid::from_u128(8), &view, &source()));
        assert!(retracted.restated);
        assert_eq!(retracted.mrr_delta_cents, 0);
        assert_eq!(retracted.mrr_after_cents, retracted.mrr_before_cents);
        assert!(retracted.detail.unwrap().starts_with("Retracted: "));
        assert_eq!(retracted.movement_id, "mv_DT7c");
    }

    #[test]
    fn a_retraction_is_zeroed_even_if_the_payload_carries_amounts() {
        let view = movement(Some(COMPANY), None, Some(RestatementChange::Retracted));
        let f = fact_of(movement_fact(Uuid::from_u128(8), &view, &source()));
        assert_eq!((f.mrr_delta_cents, f.mrr_after_cents), (0, 30_000));
    }

    #[test]
    fn a_customer_state_becomes_a_customer_fact_ordered_by_its_revision() {
        let view = CustomerView {
            customer: "cus_DT7cUnit".to_owned(),
            account_ref: None,
            company_ref: Some(COMPANY.to_owned()),
            mrr_cents: 4_500,
            currency: "usd".to_owned(),
            status: "past_due".to_owned(),
            plan: Some("Team Seats".to_owned()),
            billing_interval: Some(BillingInterval::Quarter),
            seats: Some(9),
            paying_since: Some(at("2026-01-10T12:00:00Z")),
            revision_at: at("2026-10-21T08:00:00Z"),
        };
        let Some(CompanyFact::RevenueCustomer(f)) =
            customer_fact(Uuid::from_u128(9), &view, &source())
        else {
            panic!("a customer fact")
        };
        assert_eq!(
            f.company,
            Some(CompanyKey::Company(COMPANY.parse().unwrap()))
        );
        assert_eq!(f.status, BillingStatus::PastDue);
        assert_eq!(f.mrr_cents, 4_500);
        assert_eq!(f.currency, "USD");
        assert_eq!(f.seats, Some(9));
        assert_eq!(f.billing_interval.as_deref(), Some("quarter"));
        assert_eq!(f.paying_since.unwrap().to_string(), "2026-01-10");
        assert_eq!(f.as_of, at("2026-10-21T08:00:00Z"));
        let mut unknown = view;
        unknown.status = "mystery".to_owned();
        assert!(customer_fact(Uuid::from_u128(9), &unknown, &source()).is_none());
    }

    #[test]
    fn every_outcome_but_a_store_failure_is_success() {
        for ok in [
            FeedOutcome::Applied,
            FeedOutcome::Duplicate,
            FeedOutcome::Stale,
            FeedOutcome::Unmatched,
        ] {
            assert!(settle(&Ok(ok)).is_ok());
        }
        assert!(matches!(
            settle(&Err(CrmError::Unavailable)),
            Err(HandlerError::Retryable(_))
        ));
        assert!(matches!(
            settle(&Err(CrmError::Forbidden)),
            Err(HandlerError::Permanent(_))
        ));
    }

    #[tokio::test]
    async fn the_feed_receives_what_the_mapping_built() {
        let feed = FakeFeed::default();
        let cx = Ctx::system("revenue.tests", Arc::new(wrapt_core::time::SystemClock));
        let fact = movement_fact(
            Uuid::from_u128(7),
            &movement(Some(COMPANY), None, None),
            &source(),
        );
        assert!(settle(&feed.apply(&cx, fact).await).is_ok());
        assert_eq!(feed.facts.lock().unwrap().len(), 1);
    }
}
