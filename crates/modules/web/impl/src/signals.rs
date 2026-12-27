//! Company signals (DT5c D8 to D10, WEB-FR-40 and WEB-FR-42, ADR-0066, ADR-0081): the daily
//! `web.company_visits_daily`, the 15-minute `web.buying_signals`, and the consumer and job
//! `web.company_signals` that hand both to the CRM's signal feed as facts.
//!
//! All counts come from the analytics port `CompanyActivity` as the system principal. A read
//! enumerates **every** page; the daily job emits all of a day's events and writes
//! its ledger row in one transaction, so a failure before the commit emits nothing and a re-run
//! of a ledgered day emits nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_analytics_api::{
    CompaniesPage, CompaniesRequest, CompanyActivity, CompanyActivityRow, CompanySel,
    CompanySource, DayZone, PathPattern, PropertyDirectory, PropertyKind, TimeRange,
};
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, Date, Timestamp};
use wrapt_crm_api::{
    CompanyFact, CompanyKey, CompanyRange, Confidence, CrmError, Evidence, FactId, SignalModule,
    SignalSource, WebBuyingSignalFact, WebDayFact, WebSource,
};
use wrapt_db::Tx;
use wrapt_events::{
    AclSnapshot, ConsumerSpec, Event, EventDraft, EventFilter, EventHandler, HandlerCtx,
    HandlerError, Subject,
};
use wrapt_jobs::{
    JobCtx, JobDraft, JobError, JobHandler, JobSpec, LateJobs, Misfire, Overlap, StaticSchedule,
};
use wrapt_settings::Settings;
use wrapt_web_api::events::{
    COMPANY_BUYING_SIGNAL, COMPANY_VISITED, CompanyBuyingSignalV1, CompanyVisitedV1, EventCompany,
};
use wrapt_web_api::{MODULE, WebError};

use crate::goal_metrics::JobsSlot;
use crate::reports::query_error;
use crate::service::{WebDeps, directory_error, unavailable};
use crate::settings::{BUYING_SIGNAL_RULES, BuyingSignalRules};
use crate::{ENABLED, SCHEMA};

/// The daily job: the previous UTC day's company visits.
pub const VISITS_KIND: &str = "web.company_visits_daily";
/// The 15-minute job: buying-signal rules.
pub const BUYING_SIGNALS_KIND: &str = "web.buying_signals";
/// The job that applies one company event to the CRM.
pub const COMPANY_SIGNALS_KIND: &str = "web.company_signals";
/// The consumer of the company events that queues [`COMPANY_SIGNALS_KIND`].
pub const COMPANY_SIGNALS_CONSUMER: &str = "web.company_signals";
/// The rows one page of a read has in the jobs (the port's maximum).
pub const PAGE_SIZE: u32 = wrapt_analytics_api::COMPANIES_PAGE_MAX;
/// A stop for a paging loop; reaching it is an error, never a silent truncation.
const MAX_PAGES: usize = 10_000;
/// Pages shown per company in an event.
const KEY_PAGES: u32 = 10;
/// How long a job waits while the module is switched off.
const IDLE: Duration = Duration::from_secs(60 * 60);
/// The namespace of the fact ids of re-read web days.
const FACT_NAMESPACE: Uuid = Uuid::from_u128(0x7c2e_91a4_5d38_4b6f_a0e1_3f58_96c7_d2b4);
/// Companies per re-read request.
const SOURCE_CHUNK: usize = 100;

// --------------------------------------------------------------------------------- shared reads

/// Every row of `companies`, page by page.
async fn read_all(
    activity: &dyn CompanyActivity,
    cx: &Ctx,
    mut request: CompaniesRequest,
) -> Result<Vec<CompanyActivityRow>, WebError> {
    let mut out = Vec::new();
    for _ in 0..MAX_PAGES {
        let page = activity
            .companies(cx, request.clone())
            .await
            .map_err(query_error)?;
        out.extend(page.rows);
        match page.next {
            Some(next) => request.page.after = Some(next),
            None => return Ok(out),
        }
    }
    Err(unavailable("the companies read did not end"))
}

fn base_request(
    range: (Timestamp, Timestamp),
    properties: Vec<String>,
    page_size: u32,
) -> CompaniesRequest {
    CompaniesRequest {
        properties,
        range: TimeRange::Between {
            from: range.0,
            to: range.1,
        },
        by_day: false,
        tz: DayZone::Utc,
        companies: None,
        paths: None,
        identified_by: None,
        min_people: None,
        min_pageviews: None,
        include_people: false,
        top_pages: Some(KEY_PAGES),
        page: CompaniesPage {
            after: None,
            limit: page_size.clamp(1, PAGE_SIZE),
        },
    }
}

/// The text that names a row's company: the CRM id, else the unknown business domain.
fn company_text(row: &CompanyActivityRow) -> Option<String> {
    match row.company_id {
        Some(id) => Some(id.to_string()),
        None if !row.company_domain.is_empty() => Some(row.company_domain.clone()),
        None => None,
    }
}

fn event_company(row: &CompanyActivityRow) -> Option<EventCompany> {
    match (row.company_id, &row.company_key) {
        (Some(id), Some(key)) => Some(EventCompany {
            id,
            key: key.clone(),
        }),
        _ => None,
    }
}

fn source_names(row: &CompanyActivityRow) -> Vec<String> {
    row.sources.iter().map(|s| s.as_str().to_owned()).collect()
}

fn utc_midnight(date: jiff::civil::Date) -> Result<Timestamp, WebError> {
    let zoned = date.to_zoned(TimeZone::UTC).map_err(unavailable)?;
    Ok(Timestamp::from_jiff(zoned.timestamp()))
}

/// The subject of a company event: the CRM key (`C-n`), else `web:company-domain:<domain>`.
fn subject(row: &CompanyActivityRow) -> Result<Subject, WebError> {
    if let (Some(id), Some(key)) = (row.company_id, &row.company_key) {
        let reference: Ref = key.parse().map_err(unavailable)?;
        return Ok(Subject {
            reference,
            id,
            version: None,
        });
    }
    let reference = ExternalRef::new(MODULE, &format!("company-domain:{}", row.company_domain))
        .map(Ref::External)
        .map_err(unavailable)?;
    Ok(Subject {
        reference,
        id: Uuid::new_v5(&Uuid::NAMESPACE_DNS, row.company_domain.as_bytes()),
        version: None,
    })
}

fn web_properties(
    properties: Vec<wrapt_analytics_api::Property>,
) -> Vec<wrapt_analytics_api::Property> {
    properties
        .into_iter()
        .filter(|p| p.kind == PropertyKind::Web)
        .collect()
}

// -------------------------------------------------------------------------------- daily visits

/// What a run of the daily job did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VisitsReport {
    /// The UTC day (`YYYY-MM-DD`).
    pub day: String,
    /// `web.company.visited` events emitted.
    pub emitted: usize,
    /// The day was already in the ledger (or there is no analytics store): nothing was read.
    pub skipped: bool,
}

/// The previous UTC day's visits (WEB-FR-42): reads every page of the day's company rows across
/// every web property, then, in **one** transaction, records the ledger row
/// `web.company_visit_day` and emits one `web.company.visited` per row. A failure before the
/// commit emits nothing and the retry re-reads the whole day; a ledgered day is not read again.
/// `page_size` is the page of the reads (the job uses the port's maximum).
///
/// # Errors
/// `Disabled` while the module is off, or a read, store or event failure; a rerun is safe.
pub async fn run_company_visits(
    deps: &WebDeps,
    clock: Arc<dyn Clock>,
    page_size: u32,
) -> Result<VisitsReport, WebError> {
    let cx = Ctx::system(VISITS_KIND, clock);
    if !deps.settings.is_on(&ENABLED, cx.principal()) {
        return Err(WebError::Disabled);
    }
    let today = cx.now().as_jiff().to_zoned(TimeZone::UTC).date();
    let day = today.yesterday().map_err(unavailable)?;
    let day_date = Date::from_jiff(day).map_err(unavailable)?;
    let mut report = VisitsReport {
        day: day_date.to_string(),
        ..VisitsReport::default()
    };
    if !deps.catalog_reads.store_configured() {
        report.skipped = true;
        return Ok(report);
    }
    let mut read = Tx::begin(&deps.db, SCHEMA, &cx)
        .await
        .map_err(unavailable)?;
    let ledgered: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM web.company_visit_day WHERE day = $1)")
            .bind(day_date)
            .fetch_one(&mut *read)
            .await
            .map_err(unavailable)?;
    read.rollback().await.map_err(unavailable)?;
    if ledgered {
        report.skipped = true;
        return Ok(report);
    }
    let range = (utc_midnight(day)?, utc_midnight(today)?);
    let properties = web_properties(
        deps.properties
            .properties(&cx)
            .await
            .map_err(directory_error)?,
    );
    let project_of: BTreeMap<String, Option<Uuid>> = properties
        .iter()
        .map(|p| (p.slug.clone(), p.project_id))
        .collect();
    let mut rows = Vec::new();
    // Which properties each company visited: one read per property (people are distinct per
    // read, so the all-property read below is the one whose numbers are reported).
    let mut visited: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    if !properties.is_empty() {
        // Explicit web slugs: an empty list would read every property, apps included (M2).
        let slugs: Vec<String> = properties.iter().map(|p| p.slug.clone()).collect();
        let mut all = base_request(range, slugs, page_size);
        all.by_day = true;
        rows = read_all(deps.company_activity.as_ref(), &cx, all).await?;
        for p in &properties {
            let request = base_request(range, vec![p.slug.clone()], page_size);
            for row in read_all(deps.company_activity.as_ref(), &cx, request).await? {
                if let Some(key) = company_text(&row) {
                    visited.entry(key).or_default().insert(p.slug.clone());
                }
            }
        }
    }
    rows.retain(|r| company_text(r).is_some());
    let mut tx = Tx::begin(&deps.db, SCHEMA, &cx)
        .await
        .map_err(unavailable)?;
    crate::fence::ensure_open(&mut tx).await?;
    // The ledger first: a concurrent run that already recorded the day makes this one fail
    // before it emits anything.
    sqlx::query(
        "INSERT INTO web.company_visit_day (day, \"rows\", emitted_at) VALUES ($1, $2, $3)",
    )
    .bind(day_date)
    .bind(i32::try_from(rows.len()).map_err(unavailable)?)
    .bind(cx.now())
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    for row in &rows {
        let key = company_text(row).unwrap_or_default();
        let payload = CompanyVisitedV1 {
            company: event_company(row),
            domain: row.company_domain.clone(),
            date: day_date.to_string(),
            people: u32::try_from(row.people).unwrap_or(u32::MAX),
            pageviews: u32::try_from(row.pageviews).unwrap_or(u32::MAX),
            key_pages: row.top_pages.iter().map(|p| p.path.clone()).collect(),
            sources: source_names(row),
            properties: visited
                .get(&key)
                .map(|set| set.iter().cloned().collect())
                .unwrap_or_default(),
        };
        // ADR-0112 decision 14: stamped with the project of the properties the company visited
        // when they all share one; a visit across projects stays unstamped.
        let project = visited.get(&key).and_then(|set| {
            let mut found = set
                .iter()
                .filter_map(|slug| project_of.get(slug).copied().flatten());
            let first = found.next()?;
            found.all(|p| p == first).then_some(first)
        });
        let draft = EventDraft::new(COMPANY_VISITED, subject(row)?, &payload, AclSnapshot::org())
            .map_err(unavailable)?
            .in_project(project);
        deps.events
            .emit(&mut tx, draft)
            .await
            .map_err(unavailable)?;
    }
    tx.commit().await.map_err(unavailable)?;
    report.emitted = rows.len();
    Ok(report)
}

// ----------------------------------------------------------------------------- buying signals

/// What a run of the buying-signal job did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SignalsReport {
    /// Companies that matched a rule.
    pub matched: usize,
    /// `web.company.buying_signal` events emitted (the others were debounced).
    pub emitted: usize,
}

/// The rules (WEB-FR-40) over the last `window_days` of every web property: a company fires
/// `intent_pages` when at least `min_people` people read the intent paths, else `pricing_views`
/// when the pricing page has at least `min_pricing_views` views; each is debounced for
/// `debounce_hours` per property and company. The event and the state row are written in one
/// transaction. `page_size` is the page of the reads.
///
/// # Errors
/// `Disabled` while the module is off, or a read, store or event failure; a rerun is safe.
pub async fn run_buying_signals(
    deps: &WebDeps,
    clock: Arc<dyn Clock>,
    page_size: u32,
) -> Result<SignalsReport, WebError> {
    let cx = Ctx::system(BUYING_SIGNALS_KIND, clock);
    if !deps.settings.is_on(&ENABLED, cx.principal()) {
        return Err(WebError::Disabled);
    }
    let mut report = SignalsReport::default();
    if !deps.catalog_reads.store_configured() {
        return Ok(report);
    }
    let rules = deps.settings.get(&BUYING_SIGNAL_RULES);
    let now = cx.now();
    let from = Timestamp::from_jiff(
        now.as_jiff()
            .checked_sub(jiff::SignedDuration::from_hours(
                i64::from(rules.window_days) * 24,
            ))
            .map_err(unavailable)?,
    );
    let properties = web_properties(
        deps.properties
            .properties(&cx)
            .await
            .map_err(directory_error)?,
    );
    for p in &properties {
        let mut intent = base_request((from, now), vec![p.slug.clone()], page_size);
        intent.paths = Some(
            rules
                .intent_paths
                .iter()
                .cloned()
                .map(PathPattern)
                .collect(),
        );
        intent.min_people = Some(rules.min_people);
        let mut pricing = base_request((from, now), vec![p.slug.clone()], page_size);
        pricing.paths = Some(vec![PathPattern(rules.pricing_path.clone())]);
        pricing.min_pageviews = Some(rules.min_pricing_views);
        let mut matches: BTreeMap<String, (CompanyActivityRow, &'static str)> = BTreeMap::new();
        for row in read_all(deps.company_activity.as_ref(), &cx, pricing).await? {
            if let Some(key) = company_text(&row) {
                matches.insert(key, (row, "pricing_views"));
            }
        }
        // `intent_pages` wins when both rules match.
        for row in read_all(deps.company_activity.as_ref(), &cx, intent).await? {
            if let Some(key) = company_text(&row) {
                matches.insert(key, (row, "intent_pages"));
            }
        }
        report.matched += matches.len();
        for (key, (row, rule)) in matches {
            if emit_signal(
                deps,
                &cx,
                &rules,
                &p.slug,
                i16::try_from(p.id).map_err(unavailable)?,
                &key,
                &row,
                rule,
            )
            .await?
            {
                report.emitted += 1;
            }
        }
    }
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
async fn emit_signal(
    deps: &WebDeps,
    cx: &Ctx,
    rules: &BuyingSignalRules,
    property: &str,
    property_id: i16,
    key: &str,
    row: &CompanyActivityRow,
    rule: &'static str,
) -> Result<bool, WebError> {
    let now = cx.now();
    let threshold = Timestamp::from_jiff(
        now.as_jiff()
            .checked_sub(jiff::SignedDuration::from_hours(i64::from(
                rules.debounce_hours,
            )))
            .map_err(unavailable)?,
    );
    let pages: Vec<String> = row.top_pages.iter().map(|p| p.path.clone()).collect();
    let evidence = json!({
        "pages": pages, "people": row.people, "views": row.pageviews, "property": property,
    });
    let project = deps
        .properties
        .property(cx, property)
        .await
        .ok()
        .and_then(|p| p.project_id);
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    crate::fence::ensure_open(&mut tx).await?;
    // A newer signal inside the debounce window leaves the row alone and returns nothing.
    let fired = sqlx::query(
        "INSERT INTO web.company_signal_state (property_id, company, last_signal_at, rule, evidence) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (property_id, company) DO UPDATE \
           SET last_signal_at = EXCLUDED.last_signal_at, rule = EXCLUDED.rule, \
               evidence = EXCLUDED.evidence \
           WHERE web.company_signal_state.last_signal_at <= $6 \
         RETURNING 1",
    )
    .bind(property_id)
    .bind(key)
    .bind(now)
    .bind(rule)
    .bind(&evidence)
    .bind(threshold)
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?;
    if fired.is_none() {
        tx.rollback().await.map_err(unavailable)?;
        return Ok(false);
    }
    let payload = CompanyBuyingSignalV1 {
        company: event_company(row),
        domain: row.company_domain.clone(),
        property: property.to_owned(),
        detected_at: now.to_string(),
        rule: rule.to_owned(),
        pages,
        people: u32::try_from(row.people).unwrap_or(u32::MAX),
        views: u32::try_from(row.pageviews).unwrap_or(u32::MAX),
        period_days: rules.window_days,
        source: if row.sources.contains(&CompanySource::Identified) {
            "identified"
        } else {
            "account"
        }
        .to_owned(),
        confidence: "high".to_owned(),
    };
    let draft = EventDraft::new(
        COMPANY_BUYING_SIGNAL,
        subject(row)?,
        &payload,
        AclSnapshot::org(),
    )
    .map_err(unavailable)?
    .in_project(project);
    deps.events
        .emit(&mut tx, draft)
        .await
        .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(true)
}

/// A company's newest buying signal inside `window_days`, by `company_text` key (the Companies
/// tab's orange dot).
pub(crate) async fn recent_signals(
    deps: &WebDeps,
    cx: &Ctx,
    now: Timestamp,
    texts: &[String],
) -> Result<BTreeMap<String, (Timestamp, String)>, WebError> {
    if texts.is_empty() {
        return Ok(BTreeMap::new());
    }
    let window = deps.settings.get(&BUYING_SIGNAL_RULES).window_days;
    let from = Timestamp::from_jiff(
        now.as_jiff()
            .checked_sub(jiff::SignedDuration::from_hours(i64::from(window) * 24))
            .map_err(unavailable)?,
    );
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let rows = sqlx::query(
        "SELECT DISTINCT ON (company) company, last_signal_at, rule FROM web.company_signal_state \
         WHERE company = ANY($1) AND last_signal_at >= $2 ORDER BY company, last_signal_at DESC",
    )
    .bind(texts)
    .bind(from)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.rollback().await.map_err(unavailable)?;
    rows.iter()
        .map(|r| {
            Ok((
                r.try_get::<String, _>("company").map_err(unavailable)?,
                (
                    r.try_get::<Timestamp, _>("last_signal_at")
                        .map_err(unavailable)?,
                    r.try_get::<String, _>("rule").map_err(unavailable)?,
                ),
            ))
        })
        .collect()
}

// ----------------------------------------------------------------------- events into the CRM

#[derive(Debug, Serialize, Deserialize)]
struct SignalArgs {
    event_id: Uuid,
    event_type: String,
    occurred_at: Timestamp,
    payload: Value,
}

fn key_of(company: Option<&EventCompany>, domain: &str) -> Option<CompanyKey> {
    match company {
        Some(c) => Some(CompanyKey::Company(c.id)),
        None if !domain.is_empty() => Some(CompanyKey::Domain(domain.to_owned())),
        None => None,
    }
}

fn evidence(target_name: &str, label: String) -> Evidence {
    Evidence {
        module: SignalModule::Web,
        target: format!("/web?tab=companies&company={target_name}"),
        label,
    }
}

fn web_sources(names: &[String]) -> Vec<WebSource> {
    names.iter().filter_map(|n| WebSource::parse(n)).collect()
}

/// Maps a company event to the CRM's fact (D9). `Ok(None)` for an event that names no company.
fn to_fact(args: &SignalArgs) -> Result<Option<CompanyFact>, JobError> {
    let fact_id = FactId::new(args.event_id);
    match args.event_type.as_str() {
        COMPANY_VISITED => {
            let p: CompanyVisitedV1 = serde_json::from_value(args.payload.clone())
                .map_err(|_| permanent("the company visit payload cannot be read"))?;
            let Some(company) = key_of(p.company.as_ref(), &p.domain) else {
                return Ok(None);
            };
            let date: Date = p
                .date
                .parse()
                .map_err(|_| permanent("the company visit date cannot be read"))?;
            let name = p
                .company
                .as_ref()
                .map_or(p.domain.as_str(), |c| c.key.as_str());
            Ok(Some(CompanyFact::WebDay(WebDayFact {
                fact_id,
                company,
                date,
                people: p.people,
                pageviews: p.pageviews,
                key_pages: p.key_pages.iter().take(10).cloned().collect(),
                sources: web_sources(&p.sources),
                as_of: args.occurred_at,
                evidence: Some(evidence(name, format!("Web visits on {}", p.date))),
            })))
        }
        COMPANY_BUYING_SIGNAL => {
            let p: CompanyBuyingSignalV1 = serde_json::from_value(args.payload.clone())
                .map_err(|_| permanent("the buying signal payload cannot be read"))?;
            let Some(company) = key_of(p.company.as_ref(), &p.domain) else {
                return Ok(None);
            };
            let detected_at: Timestamp = p
                .detected_at
                .parse()
                .map_err(|_| permanent("the buying signal time cannot be read"))?;
            let name = p
                .company
                .as_ref()
                .map_or(p.domain.as_str(), |c| c.key.as_str());
            Ok(Some(CompanyFact::WebBuyingSignal(WebBuyingSignalFact {
                fact_id,
                company,
                detected_at,
                pages: p.pages.clone(),
                people: p.people,
                views: p.views,
                period_days: p.period_days,
                source: WebSource::parse(&p.source).unwrap_or(WebSource::Identified),
                confidence: Some(Confidence::High),
                evidence: Some(evidence(name, format!("Buying signal on {}", p.property))),
            })))
        }
        _ => Ok(None),
    }
}

fn permanent(message: &str) -> JobError {
    JobError::Permanent {
        code: "invalid_event",
        message: message.to_owned(),
    }
}

struct CompanySignals(WebDeps);

impl JobHandler for CompanySignals {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: SignalArgs = job.args()?;
            let Some(fact) = to_fact(&args)? else {
                tracing::warn!(event = %args.event_id, "a company event names no company; dropped");
                return Ok(());
            };
            let cx = Ctx::system(COMPANY_SIGNALS_KIND, job.cx().clock().clone());
            // The Web kill switch holds queued work too (plan D9): it waits, nothing is applied.
            if !self.0.settings.is_on(&ENABLED, cx.principal()) {
                return Err(JobError::Snooze(IDLE));
            }
            // The CRM plugin is off: the job holds (nothing is applied, nothing is lost).
            let Some(feed) = self.0.signal_feed.get() else {
                return Err(JobError::Snooze(IDLE));
            };
            // The write into the CRM sits inside the purge fence.
            let fence = crate::fence::hold(&self.0.db, &cx)
                .await
                .map_err(|_| JobError::retryable("the purge fence could not be read"))?;
            if fence.is_none() {
                return Err(JobError::Snooze(IDLE));
            }
            let outcome = feed.apply(&cx, fact).await;
            drop(fence);
            match outcome {
                Ok(outcome) => {
                    tracing::info!(event = %args.event_id, ?outcome, "company fact applied");
                    Ok(())
                }
                Err(CrmError::Invalid(_)) => {
                    tracing::warn!(event = %args.event_id, "the CRM refused a company fact; dropped");
                    Ok(())
                }
                Err(_) => Err(JobError::retryable(
                    "the CRM could not apply the company fact",
                )),
            }
        })
    }
}

/// `web.company_signals`: the maintenance queue, up to five attempts.
#[must_use]
pub fn company_signals_job(deps: WebDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: COMPANY_SIGNALS_KIND,
            queue: "maintenance",
            max_attempts: 5,
            timeout: Duration::from_secs(60),
            critical: false,
        },
        Arc::new(CompanySignals(deps)),
    )
}

struct EnqueueSignal(JobsSlot);

impl EventHandler for EnqueueSignal {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the company event version is unknown",
                ));
            }
            let jobs = self
                .0
                .get()
                .and_then(LateJobs::get)
                .ok_or_else(|| HandlerError::retryable("the jobs registry is not bound yet"))?;
            let retry = |_: &dyn std::fmt::Display| {
                HandlerError::retryable("the company signal job could not be queued")
            };
            let args = SignalArgs {
                event_id: event.id.as_uuid(),
                event_type: event.event_type.clone(),
                occurred_at: event.occurred_at,
                payload: event.payload.clone(),
            };
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(|e| retry(&e))?;
            // A purge in progress: the event is acknowledged and queues nothing.
            if crate::fence::is_set(&mut tx).await.map_err(|e| retry(&e))? {
                return Ok(());
            }
            // One job per event: a redelivery joins the pending one.
            jobs.enqueue(
                &mut tx,
                JobDraft::new(COMPANY_SIGNALS_KIND, &args)
                    .unique_key(&format!("web-company-signal:{}", event.id)),
            )
            .await
            .map_err(|e| retry(&e))?;
            tx.commit().await.map_err(|e| retry(&e))?;
            Ok(())
        })
    }
}

/// The consumer of `web.company.visited` and `web.company.buying_signal` that queues
/// [`COMPANY_SIGNALS_KIND`]. The slot is filled by a job factory (see the adapter).
#[must_use]
pub fn company_signals_consumer(slot: JobsSlot) -> ConsumerSpec {
    ConsumerSpec::new(
        COMPANY_SIGNALS_CONSUMER,
        EventFilter::Types(vec![COMPANY_VISITED, COMPANY_BUYING_SIGNAL]),
        Arc::new(EnqueueSignal(slot)),
    )
}

// ------------------------------------------------------------------------------ scheduled jobs

struct Visits(WebDeps);

impl JobHandler for Visits {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            match run_company_visits(&self.0, job.cx().clock().clone(), PAGE_SIZE).await {
                Ok(report) => {
                    tracing::info!(?report, "company visits emitted");
                    Ok(())
                }
                Err(WebError::Disabled | WebError::AnalyticsUnavailable) => {
                    Err(JobError::Snooze(IDLE))
                }
                Err(_) => Err(JobError::retryable(
                    "the company visits run failed; see the log",
                )),
            }
        })
    }
}

struct Signals(WebDeps);

impl JobHandler for Signals {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            match run_buying_signals(&self.0, job.cx().clock().clone(), PAGE_SIZE).await {
                Ok(report) => {
                    tracing::info!(?report, "buying signals checked");
                    Ok(())
                }
                Err(WebError::Disabled | WebError::AnalyticsUnavailable) => {
                    Err(JobError::Snooze(IDLE))
                }
                Err(_) => Err(JobError::retryable(
                    "the buying signal run failed; see the log",
                )),
            }
        })
    }
}

/// `web.company_visits_daily`: the maintenance queue, up to five attempts.
#[must_use]
pub fn company_visits_job(deps: WebDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: VISITS_KIND,
            queue: "maintenance",
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Visits(deps)),
    )
}

/// 02:00 UTC every day (WEB-FR-42): the previous UTC day.
#[must_use]
pub fn company_visits_schedule() -> StaticSchedule {
    StaticSchedule {
        name: VISITS_KIND,
        cron: "0 2 * * *",
        timezone: "UTC",
        kind: VISITS_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

/// `web.buying_signals`: the maintenance queue, up to three attempts.
#[must_use]
pub fn buying_signals_job(deps: WebDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: BUYING_SIGNALS_KIND,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(10 * 60),
            critical: false,
        },
        Arc::new(Signals(deps)),
    )
}

/// Every 15 minutes.
#[must_use]
pub fn buying_signals_schedule() -> StaticSchedule {
    StaticSchedule {
        name: BUYING_SIGNALS_KIND,
        cron: "*/15 * * * *",
        timezone: "UTC",
        kind: BUYING_SIGNALS_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

// ----------------------------------------------------------------------------- signal source

/// The CRM's re-read of web days (CC5 D12, DT5c D9): the same `CompanyActivity::companies` read
/// per range (UTC days, every page), answering **one fact per company and date of every
/// requested range**, zero-valued for a date without visits, so a day emptied by an identity
/// change or an erasure is retracted (the CRM deletes its item for a newer zero fact). Fact ids
/// are `UUIDv5(web namespace, "<company>:<day>:<as_of ms>")`, new per restatement (ADR-0081),
/// with `as_of` the read time.
pub struct WebSignalSource {
    activity: Arc<dyn CompanyActivity>,
    properties: Arc<dyn PropertyDirectory>,
    settings: Settings,
    store: bool,
}

/// The signal source over the analytics port; register it in `CrmDeps.signal_sources`.
/// `store_configured` says whether an analytics store exists: without one the port answers
/// empty for every day, which must not be mistaken for "no visits" (it would retract the CRM's
/// items), so the source then answers nothing.
#[must_use]
pub fn web_signal_source(
    activity: Arc<dyn CompanyActivity>,
    properties: Arc<dyn PropertyDirectory>,
    settings: Settings,
    store_configured: bool,
) -> WebSignalSource {
    WebSignalSource {
        activity,
        properties,
        settings,
        store: store_configured,
    }
}

fn fail(error: &WebError) -> CrmError {
    tracing::error!(error = %error, "the web days re-read failed");
    CrmError::Unavailable
}

fn selector(key: &CompanyKey) -> Option<CompanySel> {
    match key {
        CompanyKey::Company(id) => Some(CompanySel::Id { id: *id }),
        CompanyKey::Domain(d) => Some(CompanySel::Domain { domain: d.clone() }),
        CompanyKey::Account(_) => None,
    }
}

fn matches_key(row: &CompanyActivityRow, key: &CompanyKey) -> bool {
    match key {
        CompanyKey::Company(id) => row.company_id == Some(*id),
        CompanyKey::Domain(d) => {
            row.company_id.is_none() && row.company_domain.eq_ignore_ascii_case(d)
        }
        CompanyKey::Account(_) => false,
    }
}

fn key_text(key: &CompanyKey) -> String {
    match key {
        CompanyKey::Company(id) => id.to_string(),
        CompanyKey::Domain(d) => d.clone(),
        CompanyKey::Account(a) => a.to_string(),
    }
}

#[async_trait]
impl SignalSource for WebSignalSource {
    fn name(&self) -> &'static str {
        "web"
    }

    async fn web_days(
        &self,
        cx: &Ctx,
        companies: &[CompanyRange],
    ) -> Result<Vec<CompanyFact>, CrmError> {
        if !self.store || !self.settings.is_on(&ENABLED, cx.principal()) {
            return Ok(Vec::new());
        }
        let mut by_range: BTreeMap<(Date, Date), Vec<&CompanyKey>> = BTreeMap::new();
        for r in companies {
            if selector(&r.company).is_some() {
                by_range.entry((r.from, r.to)).or_default().push(&r.company);
            }
        }
        // Only web properties count as web activity; an empty list would read every property.
        let listed = match self.properties.properties(cx).await {
            Ok(listed) => listed,
            // Analytics off: nothing to say about web days (never mistaken for "no visits").
            Err(wrapt_analytics_api::AnalyticsError::Disabled) => return Ok(Vec::new()),
            Err(e) => return Err(fail(&directory_error(e))),
        };
        let slugs: Vec<String> = web_properties(listed).into_iter().map(|p| p.slug).collect();
        if slugs.is_empty() {
            return Ok(Vec::new());
        }
        let as_of = cx.now();
        let as_of_ms = as_of.as_nanosecond() / 1_000_000;
        let mut facts = Vec::new();
        for ((from, to), keys) in by_range {
            let start = utc_midnight(from.as_jiff()).map_err(|e| fail(&e))?;
            let end = utc_midnight(to.as_jiff().tomorrow().map_err(|e| fail(&unavailable(e)))?)
                .map_err(|e| fail(&e))?;
            for chunk in keys.chunks(SOURCE_CHUNK) {
                let mut request = base_request((start, end), slugs.clone(), PAGE_SIZE);
                request.by_day = true;
                request.companies = Some(chunk.iter().filter_map(|k| selector(k)).collect());
                let rows = read_all(self.activity.as_ref(), cx, request)
                    .await
                    .map_err(|e| fail(&e))?;
                for key in chunk {
                    let mut day = from.as_jiff();
                    while day <= to.as_jiff() {
                        let date = Date::from_jiff(day).map_err(|e| fail(&unavailable(e)))?;
                        let text = date.to_string();
                        let row = rows.iter().find(|r| {
                            r.day.as_deref() == Some(text.as_str()) && matches_key(r, key)
                        });
                        let name = row
                            .and_then(|r| r.company_key.clone())
                            .unwrap_or_else(|| key_text(key));
                        let id = Uuid::new_v5(
                            &FACT_NAMESPACE,
                            format!("{name}:{text}:{as_of_ms}").as_bytes(),
                        );
                        facts.push(CompanyFact::WebDay(WebDayFact {
                            fact_id: FactId::new(id),
                            company: (*key).clone(),
                            date,
                            people: row.map_or(0, |r| u32::try_from(r.people).unwrap_or(u32::MAX)),
                            pageviews: row
                                .map_or(0, |r| u32::try_from(r.pageviews).unwrap_or(u32::MAX)),
                            key_pages: row
                                .map(|r| {
                                    r.top_pages
                                        .iter()
                                        .take(10)
                                        .map(|p| p.path.clone())
                                        .collect()
                                })
                                .unwrap_or_default(),
                            sources: row
                                .map(|r| {
                                    r.sources
                                        .iter()
                                        .filter_map(|s| WebSource::parse(s.as_str()))
                                        .collect()
                                })
                                .unwrap_or_default(),
                            as_of,
                            evidence: row.map(|_| evidence(&name, format!("Web visits on {text}"))),
                        }));
                        day = day.tomorrow().map_err(|e| fail(&unavailable(e)))?;
                    }
                }
            }
        }
        Ok(facts)
    }

    async fn product_usage(
        &self,
        _cx: &Ctx,
        _accounts: &[wrapt_crm_api::AccountRange],
    ) -> Result<Vec<CompanyFact>, CrmError> {
        Ok(Vec::new())
    }
}
