//! The C5 provider of Product Analytics (DT6b I3, ADR-0081): the daily job that publishes
//! `product.account.usage_summarized`, the consumer that maps `product.account.*` events to the
//! CRM's company facts, and the `SignalSource` the CRM's nightly restatement and back-fill read.
//!
//! The events are owned by the analytics schema (the `product` event family is registered there),
//! so the job reads the numbers through the C3 query layer and hands them to the analytics
//! `UsagePublisher`, which records the UTC day and emits one event per account in one transaction.
//! No fact carries a person's name or email: only account names, counts and domains of admins.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use serde_json::json;
use uuid::Uuid;
use wrapt_analytics_api::events::{
    ACCOUNT_CREATED, ACCOUNT_UPDATED, ACCOUNT_USAGE_SUMMARIZED, AccountCreatedV1, AccountUpdatedV1,
    AccountUsageSummarizedV1,
};
use wrapt_analytics_api::{ACCOUNTS_MAX, AccountUsage, AnalyticsError};
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, Date, Timestamp};
use wrapt_crm_api::{
    AccountRange, AccountRef, CompanyFact, CompanyRange, CrmError, DomainAdmins, Evidence, FactId,
    ProductAccountFact, ProductUsageFact, SignalFeed, SignalModule, SignalSource,
    valid_evidence_target,
};
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_plugins_api::Optional;

use crate::activity::{Activity, Count, Span, count_of};
use crate::service::ProductDeps;
use crate::settings::{ENABLED, WORKSPACES};

/// The daily job: the previous UTC day's usage of every account.
pub const USAGE_KIND: &str = "product.account_usage_daily";
/// The consumer of the `product.account.*` events that feeds the CRM.
pub const SIGNALS_CONSUMER: &str = "product.company_signals";
/// How long a job waits while the module is switched off.
const IDLE: Duration = Duration::from_secs(60 * 60);
/// The namespace of the fact ids of re-read usage days.
const FACT_NAMESPACE: Uuid = Uuid::from_u128(0x3b6d_41e8_7a52_4c90_b1f3_0d94_e2a7_58c1);
/// Accounts per re-read query.
const SOURCE_CHUNK: usize = 100;

fn utc_midnight(day: jiff::civil::Date) -> Result<Timestamp, AnalyticsError> {
    day.to_zoned(jiff::tz::TimeZone::UTC)
        .map(|z| Timestamp::from_jiff(z.timestamp()))
        .map_err(|_| AnalyticsError::Internal)
}

/// The seven UTC days ending on `day`, as `[from, to)`.
fn week_ending(day: jiff::civil::Date) -> Result<Span, AnalyticsError> {
    let first = day
        .checked_sub(jiff::Span::new().days(6))
        .map_err(|_| AnalyticsError::Internal)?;
    let next = day.tomorrow().map_err(|_| AnalyticsError::Internal)?;
    Ok(Span::Between(utc_midnight(first)?, utc_midnight(next)?))
}

fn evidence(account: &AccountRef, label: String) -> Option<Evidence> {
    let mut id = String::new();
    for b in format!("{}/{}", account.namespace, account.account_id).bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b':' | b'-') {
            id.push(char::from(b));
        } else {
            id.push_str(&format!("%{b:02X}"));
        }
    }
    let target = format!("/product/workspaces?account={id}");
    valid_evidence_target(&target).then_some(Evidence {
        module: SignalModule::Product,
        target,
        label,
    })
}

// ------------------------------------------------------------------------------- the daily job

/// What a run of the daily job did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct UsageReport {
    /// The UTC day, `YYYY-MM-DD`.
    pub day: String,
    /// Events emitted.
    pub emitted: usize,
    /// True when nothing was emitted: the day was ledgered, or there is no analytics store.
    pub skipped: bool,
}

/// Publishes the previous UTC day's usage: for every account of the identity graph, the distinct
/// users with a core action in the seven days ending that day (zero for an account with none).
/// Runs as the system principal. The day is emitted once; a rerun emits nothing.
///
/// # Errors
/// Disabled while `product.enabled` is off, or a read or store failure; a rerun is safe.
pub async fn run_account_usage(
    deps: &ProductDeps,
    clock: Arc<dyn Clock>,
) -> Result<UsageReport, AnalyticsError> {
    let cx = Ctx::system(USAGE_KIND, clock);
    if !deps.settings.is_on(&ENABLED, cx.principal()) {
        return Err(AnalyticsError::Disabled);
    }
    let today = cx.now().as_jiff().to_zoned(jiff::tz::TimeZone::UTC).date();
    let day = today.yesterday().map_err(|_| AnalyticsError::Internal)?;
    let date = Date::from_jiff(day).map_err(|_| AnalyticsError::Internal)?;
    let mut report = UsageReport {
        day: date.to_string(),
        ..UsageReport::default()
    };
    let settings = deps.settings.get(&WORKSPACES);
    let accounts = deps
        .accounts
        .accounts(&cx, None, None, ACCOUNTS_MAX)
        .await?;
    let activity = Activity::new(deps.query.clone());
    let span = week_ending(day)?;
    let namespaces: BTreeSet<&str> = accounts.iter().map(|a| a.namespace.as_str()).collect();
    let mut active: BTreeMap<(String, String), u32> = BTreeMap::new();
    for ns in namespaces {
        let found = match activity
            .by_account(&cx, ns, &settings.active_events, Count::Users, &span, None)
            .await
        {
            Ok(found) => found,
            // No analytics store: nothing to say about usage (never mistaken for zero usage).
            Err(AnalyticsError::Unavailable) => {
                report.skipped = true;
                return Ok(report);
            }
            Err(e) => return Err(e),
        };
        for (account, v) in found {
            active.insert(
                (ns.to_owned(), account),
                u32::try_from(count_of(v)).unwrap_or(u32::MAX),
            );
        }
    }
    let rows: Vec<AccountUsage> = accounts
        .into_iter()
        .map(|a| AccountUsage {
            active_users_7d: active
                .get(&(a.namespace.clone(), a.account_id.clone()))
                .copied()
                .unwrap_or(0),
            namespace: a.namespace,
            account_id: a.account_id,
        })
        .collect();
    // The publish writes into Analytics: it runs inside the purge fence, so a plugin purge waits
    // for it, and a run that starts after the fence was set publishes nothing.
    let Some(fence) = crate::fence::hold(&deps.db, &cx)
        .await
        .map_err(|_| AnalyticsError::Internal)?
    else {
        return Err(AnalyticsError::Disabled);
    };
    let published = deps.usage.publish_usage(&cx, date, rows).await;
    fence
        .release()
        .await
        .map_err(|_| AnalyticsError::Internal)?;
    let published = published?;
    report.emitted = published.emitted;
    report.skipped = published.skipped;
    Ok(report)
}

struct Usage(ProductDeps);

impl JobHandler for Usage {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            match run_account_usage(&self.0, job.cx().clock().clone()).await {
                Ok(report) => {
                    tracing::info!(?report, "account usage summarized");
                    Ok(())
                }
                Err(AnalyticsError::Disabled) => Err(JobError::Snooze(IDLE)),
                Err(_) => Err(JobError::retryable(
                    "the account usage run failed; see the log",
                )),
            }
        })
    }
}

/// `product.account_usage_daily`: the maintenance queue, up to five attempts.
#[must_use]
pub fn usage_job(deps: ProductDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: USAGE_KIND,
            queue: "maintenance",
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Usage(deps)),
    )
}

/// 02:00 UTC every day (ADR-0081): the previous UTC day.
#[must_use]
pub fn usage_schedule() -> StaticSchedule {
    StaticSchedule {
        name: USAGE_KIND,
        cron: "0 2 * * *",
        timezone: "UTC",
        kind: USAGE_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

// ------------------------------------------------------------------- events into the CRM facts

/// Maps an event to the CRM's fact. `Ok(None)` for an event that names no valid account (an
/// identity namespace that is not a CRM account namespace, for example one with a dot).
///
/// # Errors
/// A payload that cannot be read.
pub fn to_fact(event: &Event) -> Result<Option<CompanyFact>, String> {
    let fact_id = FactId::new(event.id.as_uuid());
    match event.event_type.as_str() {
        ACCOUNT_CREATED | ACCOUNT_UPDATED => {
            let created = event.event_type == ACCOUNT_CREATED;
            let facts = if created {
                serde_json::from_value::<AccountCreatedV1>(event.payload.clone()).map(|p| p.account)
            } else {
                serde_json::from_value::<AccountUpdatedV1>(event.payload.clone()).map(|p| p.account)
            }
            .map_err(|_| "the account payload cannot be read".to_owned())?;
            let Ok(account) =
                AccountRef::parse(&format!("{}:{}", facts.namespace, facts.account_id))
            else {
                return Ok(None);
            };
            let mut admins: BTreeMap<String, u32> = BTreeMap::new();
            for m in facts
                .members
                .iter()
                .filter(|m| m.is_admin && !m.email_domain.is_empty())
            {
                *admins.entry(m.email_domain.clone()).or_default() += 1;
            }
            Ok(Some(CompanyFact::ProductAccount(ProductAccountFact {
                fact_id,
                name: facts
                    .name
                    .clone()
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or_else(|| facts.account_id.clone()),
                account,
                created,
                admin_domains: admins
                    .into_iter()
                    .map(|(domain, admins)| DomainAdmins { domain, admins })
                    .collect(),
                members: u32::try_from(facts.members.len()).unwrap_or(u32::MAX),
                occurred_at: event.occurred_at,
            })))
        }
        ACCOUNT_USAGE_SUMMARIZED => {
            let p: AccountUsageSummarizedV1 = serde_json::from_value(event.payload.clone())
                .map_err(|_| "the usage payload cannot be read".to_owned())?;
            let Ok(account) = AccountRef::parse(&format!("{}:{}", p.namespace, p.account_id))
            else {
                return Ok(None);
            };
            let date: Date = p
                .date
                .parse()
                .map_err(|_| "the usage date cannot be read".to_owned())?;
            Ok(Some(CompanyFact::ProductUsage(ProductUsageFact {
                fact_id,
                evidence: evidence(&account, format!("Active users on {}", p.date)),
                account,
                date,
                active_users_7d: p.active_users_7d,
                as_of: event.occurred_at,
            })))
        }
        _ => Ok(None),
    }
}

/// The CRM's signal feed, bound after composition (the consumer is registered before the
/// platform exists; the daily job's factory fills the cell).
#[derive(Clone, Default)]
pub struct LateSignals(Arc<OnceLock<(Optional<dyn SignalFeed>, wrapt_settings::Settings)>>);

impl std::fmt::Debug for LateSignals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateSignals")
            .field("bound", &self.0.get().is_some())
            .finish()
    }
}

impl LateSignals {
    /// An empty cell.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Supplies the feed (optional: the CRM plugin) and the settings (the kill switch). The first
    /// value wins.
    pub fn bind(&self, feed: Optional<dyn SignalFeed>, settings: wrapt_settings::Settings) -> bool {
        self.0.set((feed, settings)).is_ok()
    }
}

struct ApplyFacts {
    late: LateSignals,
}

impl EventHandler for ApplyFacts {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the product account event version is unknown",
                ));
            }
            let (feed, settings) =
                self.late.0.get().ok_or_else(|| {
                    HandlerError::retryable("the CRM signal feed is not bound yet")
                })?;
            // The kill switch holds the delivery: it waits, nothing is applied.
            if !settings.is_on(&ENABLED, cx.ctx().principal()) {
                return Err(HandlerError::defer("product analytics is turned off"));
            }
            // The CRM plugin is off: the delivery waits (the plugin gate also holds the consumer
            // with its cursor, so the event is neither lost nor applied).
            let Some(feed) = feed.get() else {
                return Err(HandlerError::defer("the CRM is not enabled"));
            };
            let fact = match to_fact(event) {
                Ok(Some(fact)) => fact,
                Ok(None) => {
                    tracing::debug!(event = %event.id, "an account event the CRM has no fact for");
                    return Ok(());
                }
                Err(message) => return Err(HandlerError::permanent(message)),
            };
            // The write into the CRM sits inside the purge fence: a plugin purge waits for the
            // call, and a delivery that starts after the fence was set applies nothing and is
            // retried (never acknowledged).
            let fence = crate::fence::hold(cx.db(), cx.ctx())
                .await
                .map_err(|_| HandlerError::retryable("the purge fence could not be read"))?;
            let Some(fence) = fence else {
                return Err(HandlerError::defer("a plugin purge is running"));
            };
            let applied = feed.apply(cx.ctx(), fact).await;
            let _ = fence.release().await;
            match applied {
                Ok(outcome) => {
                    tracing::info!(event = %event.id, ?outcome, "product fact applied");
                    Ok(())
                }
                Err(CrmError::Invalid(_)) => {
                    tracing::warn!(event = %event.id, "the CRM refused a product fact; dropped");
                    Ok(())
                }
                Err(_) => Err(HandlerError::retryable(
                    "the CRM could not apply the product fact",
                )),
            }
        })
    }
}

/// The consumer of `product.account.created`, `.updated` and `.usage_summarized` that applies
/// each as a CRM fact (ADR-0081). `late` is filled by a job factory (see the adapter).
#[must_use]
pub fn signals_consumer(late: LateSignals) -> ConsumerSpec {
    ConsumerSpec::new(
        SIGNALS_CONSUMER,
        EventFilter::Types(vec![
            ACCOUNT_CREATED,
            ACCOUNT_UPDATED,
            ACCOUNT_USAGE_SUMMARIZED,
        ]),
        Arc::new(ApplyFacts { late }),
    )
}

// ---------------------------------------------------------------------------- signal source

/// The CRM's re-read of usage days (CC5 D12): the same per-account read the daily job does, for
/// every day of every requested range, answering **one fact per account and date**, zero-valued
/// for a day without activity so an emptied day is restated. Fact ids are
/// `UUIDv5(namespace, "<account>:<day>:<as_of ms>")`, new per restatement (ADR-0081).
pub struct ProductSignalSource {
    activity: Activity,
    settings: wrapt_settings::Settings,
    store: bool,
}

/// The signal source over the C3 query layer; register it in `CrmDeps.signal_sources`.
/// `store_configured` says whether an analytics store exists: without one every read would answer
/// "no activity", which must not be mistaken for zero usage, so the source then answers nothing.
#[must_use]
pub fn product_signal_source(
    query: Arc<dyn wrapt_analytics_api::QueryService>,
    settings: wrapt_settings::Settings,
    store_configured: bool,
) -> ProductSignalSource {
    ProductSignalSource {
        activity: Activity::new(query),
        settings,
        store: store_configured,
    }
}

fn fail(error: &AnalyticsError) -> CrmError {
    tracing::error!(error = ?error, "the product usage re-read failed");
    CrmError::Unavailable
}

#[async_trait]
impl SignalSource for ProductSignalSource {
    fn name(&self) -> &'static str {
        "product_usage"
    }

    async fn web_days(
        &self,
        _cx: &Ctx,
        _companies: &[CompanyRange],
    ) -> Result<Vec<CompanyFact>, CrmError> {
        Ok(Vec::new())
    }

    async fn product_usage(
        &self,
        cx: &Ctx,
        accounts: &[AccountRange],
    ) -> Result<Vec<CompanyFact>, CrmError> {
        if !self.store || !self.settings.is_on(&ENABLED, cx.principal()) {
            return Ok(Vec::new());
        }
        let settings = self.settings.get(&WORKSPACES);
        // (namespace, from, to) -> account keys
        let mut groups: BTreeMap<(String, Date, Date), Vec<&AccountRef>> = BTreeMap::new();
        for r in accounts {
            groups
                .entry((r.account.namespace.clone(), r.from, r.to))
                .or_default()
                .push(&r.account);
        }
        let as_of = cx.now();
        let as_of_ms = as_of.as_nanosecond() / 1_000_000;
        let mut facts = Vec::new();
        for ((namespace, from, to), refs) in groups {
            for chunk in refs.chunks(SOURCE_CHUNK) {
                let keys: Vec<String> = chunk.iter().map(|a| a.account_id.clone()).collect();
                let mut day = from.as_jiff();
                while day <= to.as_jiff() {
                    let span = week_ending(day).map_err(|e| fail(&e))?;
                    let found = match self
                        .activity
                        .by_account(
                            cx,
                            &namespace,
                            &settings.active_events,
                            Count::Users,
                            &span,
                            Some(&keys),
                        )
                        .await
                    {
                        Ok(found) => found,
                        // Analytics off: nothing to say about usage.
                        Err(AnalyticsError::Disabled) => return Ok(Vec::new()),
                        Err(e) => return Err(fail(&e)),
                    };
                    let date = Date::from_jiff(day).map_err(|_| CrmError::Unavailable)?;
                    for account in chunk {
                        let id = Uuid::new_v5(
                            &FACT_NAMESPACE,
                            format!("{account}:{date}:{as_of_ms}").as_bytes(),
                        );
                        let wau = found
                            .get(&account.account_id)
                            .map_or(0, |v| u32::try_from(count_of(*v)).unwrap_or(u32::MAX));
                        facts.push(CompanyFact::ProductUsage(ProductUsageFact {
                            fact_id: FactId::new(id),
                            account: (*account).clone(),
                            date,
                            active_users_7d: wau,
                            as_of,
                            evidence: evidence(account, format!("Active users on {date}")),
                        }));
                    }
                    day = day.tomorrow().map_err(|_| CrmError::Unavailable)?;
                }
            }
        }
        Ok(facts)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::needless_pass_by_value)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn event(event_type: &str, payload: Value) -> Event {
        serde_json::from_value(json!({
            "id": "0192d3c5-7a1e-7c3b-9f0e-2b4c6d8e0a11",
            "type": event_type,
            "schema_version": 1,
            "occurred_at": "2026-10-20T02:00:03.000Z",
            "actor": {"type": "user", "user_id": "0192d3c5-7a1e-7c3b-9f0e-2b4c6d8e0a01"},
            "subject": {"ref": "product:account:toucan:acme-1",
                        "id": "0192d3c5-7a1e-7c3b-9f0e-2b4c6d8e0a03", "version": null},
            "payload": payload,
            "facets": null, "causation_id": null,
            "correlation_id": "0192d3c5-7a1e-7c3b-9f0e-2b4c6d8e0a05",
            "client_key": null, "traceparent": null,
            "acl": {"visibility": "org", "principals": [], "data_class": null},
            "feed_seq": 1
        }))
        .unwrap()
    }

    #[test]
    fn an_account_event_becomes_a_product_account_fact_with_admin_domains_only() {
        let created = event(
            ACCOUNT_CREATED,
            json!({"namespace": "toucan", "account_id": "acme-1", "name": "Acme One",
                   "members": [
                       {"email_domain": "acme.example", "is_admin": true},
                       {"email_domain": "acme.example", "is_admin": true},
                       {"email_domain": "mail.example", "is_admin": false},
                       {"email_domain": "", "is_admin": true}]}),
        );
        let Some(CompanyFact::ProductAccount(f)) = to_fact(&created).unwrap() else {
            panic!("a product account fact")
        };
        assert_eq!(f.account.to_string(), "toucan:acme-1");
        assert_eq!(f.name, "Acme One");
        assert!(f.created);
        assert_eq!(f.members, 4);
        assert_eq!(
            f.admin_domains,
            [DomainAdmins {
                domain: "acme.example".into(),
                admins: 2
            }]
        );
        assert_eq!(
            f.fact_id.event_id.to_string(),
            "0192d3c5-7a1e-7c3b-9f0e-2b4c6d8e0a11"
        );

        // An update without a name shows the key; it is not a creation.
        let updated = event(
            ACCOUNT_UPDATED,
            json!({"namespace": "toucan", "account_id": "acme-1", "members": []}),
        );
        let Some(CompanyFact::ProductAccount(f)) = to_fact(&updated).unwrap() else {
            panic!("a product account fact")
        };
        assert_eq!(
            (f.name.as_str(), f.created, f.members),
            ("acme-1", false, 0)
        );
    }

    #[test]
    fn a_usage_event_becomes_a_product_usage_fact_for_the_fixture_account() {
        let usage = event(
            ACCOUNT_USAGE_SUMMARIZED,
            json!({"namespace": "toucan", "account_id": "acme/1", "name": "Acme One",
                   "date": "2026-10-19", "active_users_7d": 7}),
        );
        let Some(CompanyFact::ProductUsage(f)) = to_fact(&usage).unwrap() else {
            panic!("a product usage fact")
        };
        assert_eq!(f.account.account_id, "acme/1");
        assert_eq!(f.date.to_string(), "2026-10-19");
        assert_eq!(f.active_users_7d, 7);
        assert_eq!(f.as_of, usage.occurred_at);
        let evidence = f.evidence.unwrap();
        assert_eq!(evidence.module, SignalModule::Product);
        // The router's `?account=` is `<namespace>/<account>` (`parseAccount`): the link must
        // decode to that (review finding 8), with the slash percent-encoded in the query.
        assert_eq!(
            evidence.target,
            "/product/workspaces?account=toucan%2Facme%2F1"
        );
        assert!(valid_evidence_target(&evidence.target));
        let value = evidence.target.split_once("account=").unwrap().1;
        let decoded = value.replace("%2F", "/");
        let (namespace, account_id) = decoded.split_once('/').unwrap();
        assert_eq!((namespace, account_id), ("toucan", "acme/1"));
    }

    #[test]
    fn events_the_crm_cannot_address_or_read_are_dropped_or_refused() {
        // A namespace with a dot is not a CRM account namespace.
        let dotted = event(
            ACCOUNT_USAGE_SUMMARIZED,
            json!({"namespace": "acme.example", "account_id": "a", "date": "2026-10-19",
                   "active_users_7d": 1}),
        );
        assert_eq!(to_fact(&dotted).unwrap(), None);
        let unrelated = event("product.annotation.created", json!({}));
        assert_eq!(to_fact(&unrelated).unwrap(), None);
        let broken = event(ACCOUNT_USAGE_SUMMARIZED, json!({"namespace": "toucan"}));
        assert!(to_fact(&broken).is_err());
    }
}
