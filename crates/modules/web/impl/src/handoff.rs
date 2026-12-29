//! The identification hand-off (DT5c D9 and D11, WEB-FR-44 and WEB-FR-45, ADR-0062 rule 6): the
//! minutely `web.identification_handoff` turns analytics' identification records into
//! `web.visitor.identified` events, and the consumer and job `web.crm_intake` give each visitor to
//! the CRM's `WebIntake`.
//!
//! The event holds no email and no name (ADR-0019): the intake job reads them from
//! `PersonDirectory` as the system principal when it runs, so an erased person leaves nothing in
//! the outbox and the job finds no person.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use wrapt_analytics_api::{AnalyticsError, Identification, PersonCard, Touch};
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, Timestamp};
use wrapt_crm_api::{CrmError, IntakeVia, TouchSummary, VisitorIdentified};
use wrapt_db::Tx;
use wrapt_events::{
    AclSnapshot, ConsumerSpec, Event, EventDraft, EventFilter, EventHandler, HandlerCtx,
    HandlerError, Subject,
};
use wrapt_jobs::{
    JobCtx, JobDraft, JobError, JobHandler, JobSpec, LateJobs, Misfire, Overlap, StaticSchedule,
};
use wrapt_web_api::events::{VISITOR_IDENTIFIED, VisitorIdentifiedV1, VisitorTouchV1};
use wrapt_web_api::{MODULE, WebError};

use crate::goal_metrics::JobsSlot;
use crate::service::unavailable;
use crate::{ENABLED, SCHEMA, WebDeps};

/// The minutely job that emits `web.visitor.identified`.
pub const HANDOFF_KIND: &str = "web.identification_handoff";
/// The job that gives one identified visitor to the CRM.
pub const CRM_INTAKE_KIND: &str = "web.crm_intake";
/// The consumer of `web.visitor.identified` that queues [`CRM_INTAKE_KIND`].
pub const CRM_INTAKE_CONSUMER: &str = "web.crm_intake";
/// The name of the hand-off's row in `web.handoff_cursor`.
const CURSOR: &str = "identification";
/// The row of the visitors who are known without a form (their creation source).
const KNOWN_CURSOR: &str = "known_by_email";
/// Records per page of the hand-off (D9).
const PAGE: u32 = 200;
/// A stop for the paging loop, so a misbehaving port cannot hold the job forever.
const MAX_PAGES: usize = 1_000;

/// What one run of the hand-off did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HandoffReport {
    /// Events emitted.
    pub emitted: usize,
    /// Records passed without an event (the person is gone, merged away or erased).
    pub skipped: usize,
}

fn touch(t: &Touch) -> VisitorTouchV1 {
    VisitorTouchV1 {
        channel: t.channel.clone(),
        source: t.source.clone(),
        medium: t.medium.clone(),
        campaign: t.campaign.clone(),
        landing_path: t.landing_path.clone(),
        at: t.at.to_string(),
    }
}

fn subject(record: &Identification) -> Result<Subject, WebError> {
    let reference = ExternalRef::new(
        MODULE,
        &format!("visitor:{}:{}", record.namespace, record.person_id),
    )
    .map(Ref::External)
    .map_err(unavailable)?;
    Ok(Subject {
        reference,
        id: record.person_id,
        version: None,
    })
}

/// The cursor `name`: the `seq` of the last record handed over (0 when none).
async fn read_cursor(deps: &WebDeps, cx: &Ctx, name: &str) -> Result<i64, WebError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let seq: Option<i64> = sqlx::query_scalar("SELECT seq FROM web.handoff_cursor WHERE name = $1")
        .bind(name)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
    tx.rollback().await.map_err(unavailable)?;
    Ok(seq.unwrap_or(0))
}

/// Moves the cursor `name` forward to `seq`.
async fn move_cursor(tx: &mut Tx, cx: &Ctx, name: &str, seq: i64) -> Result<(), WebError> {
    sqlx::query(
        "INSERT INTO web.handoff_cursor (name, seq, updated_at) VALUES ($1, $2, $3) \
         ON CONFLICT (name) DO UPDATE SET seq = GREATEST(web.handoff_cursor.seq, EXCLUDED.seq), \
                                          updated_at = EXCLUDED.updated_at",
    )
    .bind(name)
    .bind(seq)
    .bind(cx.now())
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(())
}

/// One record: the event (when the person still exists) and the cursor, in one transaction.
async fn hand_over(
    deps: &WebDeps,
    cx: &Ctx,
    record: &Identification,
    card: Option<&PersonCard>,
) -> Result<bool, WebError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    crate::fence::ensure_open(&mut tx).await?;
    if let Some(card) = card {
        let payload = VisitorIdentifiedV1 {
            namespace: record.namespace.clone(),
            person_id: record.person_id,
            via: record.via.as_str().to_owned(),
            email_domain: card.email_domain.clone(),
            company_hint: card.company_hint.clone(),
            first_touch: card.first_touch.as_ref().map(touch),
            last_touch: card.last_touch.as_ref().map(touch),
            occurred_at: record.occurred_at.to_string(),
        };
        // ADR-0112 decision 14: the namespace's project (its properties share one).
        let project = deps.properties.properties(cx).await.ok().and_then(|all| {
            all.into_iter()
                .find(|p| p.namespace == record.namespace)
                .and_then(|p| p.project_id)
        });
        let draft = EventDraft::new(
            VISITOR_IDENTIFIED,
            subject(record)?,
            &payload,
            AclSnapshot::org(),
        )
        .map_err(unavailable)?
        .in_project(project);
        deps.events
            .emit(&mut tx, draft)
            .await
            .map_err(unavailable)?;
    }
    move_cursor(&mut tx, cx, CURSOR, record.seq).await?;
    tx.commit().await.map_err(unavailable)?;
    Ok(card.is_some())
}

fn analytics_error(error: &AnalyticsError) -> WebError {
    match error {
        AnalyticsError::Disabled => WebError::AnalyticsUnavailable,
        other => unavailable(other),
    }
}

/// Emits `web.visitor.identified` for every ready identification record after the cursor.
///
/// # Errors
/// [`WebError::Disabled`] while `web.enabled` or `analytics.enabled` is off; `Internal` when a
/// store fails (the cursor stays at the last record that was handed over).
pub async fn run_identification_handoff(
    deps: &WebDeps,
    clock: Arc<dyn Clock>,
) -> Result<HandoffReport, WebError> {
    let cx = Ctx::system(HANDOFF_KIND, clock);
    if !deps.settings.is_on(&ENABLED, cx.principal()) {
        return Err(WebError::Disabled);
    }
    let mut report = HandoffReport::default();
    let mut cursor = read_cursor(deps, &cx, CURSOR).await?;
    for _ in 0..MAX_PAGES {
        let page = deps
            .persons
            .identifications(&cx, cursor, PAGE)
            .await
            .map_err(|e| analytics_error(&e))?;
        let Some(last) = page.last().map(|r| r.seq) else {
            return Ok(report);
        };
        for record in &page {
            let cards = deps
                .persons
                .persons(&cx, &record.namespace, &[record.person_id])
                .await
                .map_err(|e| analytics_error(&e))?;
            if hand_over(deps, &cx, record, cards.first()).await? {
                report.emitted += 1;
            } else {
                report.skipped += 1;
            }
        }
        cursor = last;
    }
    Err(unavailable("the identification hand-off did not end"))
}

/// Makes persons of the visitors who gave their address on a website without a form, while an
/// administrator has their creation source on (ADR-0126 section 6); returns how many were handed
/// over. While it is off nobody is read.
///
/// # Errors
/// [`WebError::Disabled`] while a module is off or purged; `Internal` when a store fails (the
/// cursor stays at the last page that was handed over).
pub async fn run_known_visitors(deps: &WebDeps, clock: Arc<dyn Clock>) -> Result<usize, WebError> {
    let cx = Ctx::system(HANDOFF_KIND, clock);
    if !deps.settings.is_on(&ENABLED, cx.principal()) {
        return Err(WebError::Disabled);
    }
    let source = VisitorSource::IdentifiedVisitors;
    let since = deps
        .people
        .source_on_since(&cx, source)
        .await
        .map_err(|_| unavailable("the creation source could not be read"))?;
    let Some(since) = since else { return Ok(0) };
    if !deps.people.serves(&cx).await {
        return Ok(0);
    }
    let mut handed = 0;
    let mut cursor = read_cursor(deps, &cx, KNOWN_CURSOR).await?;
    for _ in 0..MAX_PAGES {
        let page = deps
            .persons
            .known_by_email(&cx, since, cursor, PAGE)
            .await
            .map_err(|e| analytics_error(&e))?;
        if page.through == cursor {
            break;
        }
        // The writes sit inside the purge fence.
        let Some(fence) = crate::fence::hold(&deps.db, &cx).await? else {
            return Err(WebError::Disabled);
        };
        for person in &page.persons {
            let Some(email) = person.card.email.as_deref() else {
                continue;
            };
            let visitor = SourceVisitor {
                source,
                namespace: &person.card.namespace,
                email,
                name: person.card.name.as_deref(),
                arrived: person.arrived,
                first_touch: person.card.first_touch.as_ref(),
                last_touch: person.card.last_touch.as_ref(),
            };
            match deps.people.create_from_source(&cx, &visitor).await {
                Ok(()) | Err(PeopleError::Invalid) => handed += 1,
                Err(PeopleError::Unavailable) => {
                    return Err(unavailable("a visitor could not be handed over"));
                }
            }
        }
        move_cursor(&mut *fence.lock().await, &cx, KNOWN_CURSOR, page.through).await?;
        fence.commit().await?;
        cursor = page.through;
        if !page.more {
            break;
        }
    }
    Ok(handed)
}

struct Handoff(WebDeps);

impl JobHandler for Handoff {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let clock = job.cx().clock();
            let handed = async {
                let report = run_identification_handoff(&self.0, clock.clone()).await?;
                if report.emitted + report.skipped > 0 {
                    tracing::info!(?report, "identifications handed over");
                }
                let known = run_known_visitors(&self.0, clock.clone()).await?;
                if known > 0 {
                    tracing::info!(known, "visitors known by email handed over");
                }
                Ok(())
            };
            match handed.await {
                Ok(()) => Ok(()),
                // The next minute tries again; nothing is lost while a module is off.
                Err(WebError::Disabled | WebError::AnalyticsUnavailable) => Ok(()),
                Err(_) => Err(JobError::retryable(
                    "the identification hand-off failed; see the log",
                )),
            }
        })
    }
}

/// `web.identification_handoff`: the maintenance queue, up to three attempts.
#[must_use]
pub fn identification_handoff_job(deps: WebDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: HANDOFF_KIND,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Handoff(deps)),
    )
}

/// Every minute, one run at a time (a run that is still going makes the next one skip).
#[must_use]
pub fn identification_handoff_schedule() -> StaticSchedule {
    StaticSchedule {
        name: HANDOFF_KIND,
        cron: "* * * * *",
        timezone: "UTC",
        kind: HANDOFF_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

// ------------------------------------------------------------------------------------- the CRM

/// What the intake job needs: nothing personal.
#[derive(Debug, Serialize, Deserialize)]
struct IntakeArgs {
    event_id: Uuid,
    payload: VisitorIdentifiedV1,
}

struct EnqueueIntake(JobsSlot);

impl EventHandler for EnqueueIntake {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the visitor event version is unknown",
                ));
            }
            let payload: VisitorIdentifiedV1 = serde_json::from_value(event.payload.clone())
                .map_err(|_| HandlerError::unsupported("the visitor event payload is invalid"))?;
            let jobs = self
                .0
                .get()
                .and_then(LateJobs::get)
                .ok_or_else(|| HandlerError::retryable("the jobs registry is not bound yet"))?;
            let retry = |_: &dyn std::fmt::Display| {
                HandlerError::retryable("the CRM intake job could not be queued")
            };
            let args = IntakeArgs {
                event_id: event.id.as_uuid(),
                payload,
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
                JobDraft::new(CRM_INTAKE_KIND, &args)
                    .unique_key(&format!("web-crm-intake:{}", event.id)),
            )
            .await
            .map_err(|e| retry(&e))?;
            tx.commit().await.map_err(|e| retry(&e))?;
            Ok(())
        })
    }
}

/// The consumer of `web.visitor.identified` that queues [`CRM_INTAKE_KIND`]. The slot is filled
/// by a job factory (see the adapter).
#[must_use]
pub fn crm_intake_consumer(slot: JobsSlot) -> ConsumerSpec {
    ConsumerSpec::new(
        CRM_INTAKE_CONSUMER,
        EventFilter::Types(vec![VISITOR_IDENTIFIED]),
        Arc::new(EnqueueIntake(slot)),
    )
}

pub(crate) fn summary(t: &VisitorTouchV1) -> TouchSummary {
    let some = |s: &str| (!s.is_empty()).then(|| s.to_owned());
    TouchSummary {
        channel: t.channel.clone(),
        source: some(&t.source),
        medium: some(&t.medium),
        campaign: some(&t.campaign),
        at: t.at.parse().ok(),
    }
}

struct CrmIntake(WebDeps);

impl JobHandler for CrmIntake {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: IntakeArgs = job.args()?;
            let p = &args.payload;
            let via = match p.via.as_str() {
                "form" => IntakeVia::Form,
                "signup" => IntakeVia::Signup,
                _ => {
                    tracing::warn!(event = %args.event_id, "an unknown identification kind; dropped");
                    return Ok(());
                }
            };
            let cx = Ctx::system(CRM_INTAKE_KIND, job.cx().clock().clone());
            // The Web kill switch holds queued work too (plan D9): it waits, nothing is read or
            // handed over.
            if !self.0.settings.is_on(&ENABLED, cx.principal()) {
                return Err(JobError::Snooze(Duration::from_secs(60 * 60)));
            }
            let cards = match self
                .0
                .persons
                .persons(&cx, &p.namespace, &[p.person_id])
                .await
            {
                Ok(cards) => cards,
                Err(AnalyticsError::Disabled | AnalyticsError::Internal) => {
                    return Err(JobError::retryable(
                        "the analytics persons could not be read",
                    ));
                }
                Err(_) => {
                    tracing::warn!(event = %args.event_id, "the person cannot be read; dropped");
                    return Ok(());
                }
            };
            // An erased or vanished person, or one without an email: nothing to hand over.
            let Some(card) = cards.into_iter().next() else {
                tracing::info!(event = %args.event_id, "the person is gone; nothing to hand over");
                return Ok(());
            };
            let Some(email) = card.email else {
                tracing::info!(event = %args.event_id, "the person has no email; nothing to hand over");
                return Ok(());
            };
            let visitor = VisitorIdentified {
                event_id: args.event_id,
                namespace: p.namespace.clone(),
                email,
                name: card.name,
                via,
                company_hint: p.company_hint.clone(),
                first_touch: p.first_touch.as_ref().map(summary),
                last_touch: p.last_touch.as_ref().map(summary),
                // Personal text: from the card, never from the event (ADR-0019).
                self_reported: card.self_reported,
            };
            hand_visitor_over(&self.0, &cx, visitor, p.occurred_at.parse().ok()).await
        })
    }
}

/// What the Directory does for Web while the CRM is off or after it answered (release R2,
/// ADR-0126 section 5). The composition root implements it over the Directory with Web's own
/// delegated writer; Web never touches the Directory's tables.
#[async_trait::async_trait]
pub trait VisitorPeople: Send + Sync {
    /// Whether the Directory can take a person right now (the plugin is enabled and its copy of
    /// the CRM's people is complete).
    async fn serves(&self, cx: &Ctx) -> bool;

    /// Creates the person of a form lead (any address except the workspace's own, service and
    /// disposable domains and an erased one; linked to the organization of its domain) or finds
    /// the one that exists, and asserts Web's source on it.
    ///
    /// # Errors
    /// [`PeopleError`].
    async fn create_form_lead(
        &self,
        cx: &Ctx,
        email: &str,
        name: Option<&str>,
    ) -> Result<(), PeopleError>;

    /// Asserts Web's source on the person of an address the CRM matched or created; creates
    /// nothing.
    ///
    /// # Errors
    /// [`PeopleError`].
    async fn assert_source(&self, cx: &Ctx, email: &str) -> Result<(), PeopleError>;

    /// Since when an administrator has `source` on; `None` while it is off (ADR-0126 section 6).
    ///
    /// # Errors
    /// [`PeopleError`].
    async fn source_on_since(
        &self,
        cx: &Ctx,
        source: VisitorSource,
    ) -> Result<Option<Timestamp>, PeopleError>;

    /// Creates the person of a visitor no rule creates, while the visitor's source is on and for
    /// an arrival after it was switched on: any address except the workspace's own, service and
    /// disposable domains and an erased one. Somebody known stays as they are.
    ///
    /// # Errors
    /// [`PeopleError`].
    async fn create_from_source(
        &self,
        cx: &Ctx,
        visitor: &SourceVisitor<'_>,
    ) -> Result<(), PeopleError>;

    /// Ends what the sources wrote about an address no identity in Analytics has any more, be it
    /// for its retention, an erasure or a purge; returns how many statements ended. What Web said
    /// by another rule and what other plugins say stay, and so does the person. Works while Web
    /// Analytics or Analytics is off. The default does nothing.
    ///
    /// # Errors
    /// [`PeopleError`]; nothing ends for an identity that could not be read.
    async fn end_unkept_visitors(&self, _cx: &Ctx) -> Result<u64, PeopleError> {
        Ok(0)
    }
}

/// The creation sources Web feeds (ADR-0126 section 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisitorSource {
    /// People who signed up for a product.
    ProductSignups,
    /// Visitors who gave their address without a form.
    IdentifiedVisitors,
}

/// A visitor a creation source may make a person of.
#[derive(Debug, Clone)]
pub struct SourceVisitor<'a> {
    /// The source.
    pub source: VisitorSource,
    /// The product or site the visitor came to.
    pub namespace: &'a str,
    /// The address.
    pub email: &'a str,
    /// The name, when given.
    pub name: Option<&'a str>,
    /// When they signed up or were first known.
    pub arrived: Timestamp,
    /// The first visit.
    pub first_touch: Option<&'a Touch>,
    /// The last visit.
    pub last_touch: Option<&'a Touch>,
}

/// Why [`VisitorPeople`] did not write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeopleError {
    /// The address is not an email; retrying cannot fix it.
    Invalid,
    /// The Directory failed or cannot be used now; retry later.
    Unavailable,
}

/// No Directory (tests that build [`WebDeps`] without one): it never serves.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoVisitorPeople;

#[async_trait::async_trait]
impl VisitorPeople for NoVisitorPeople {
    async fn serves(&self, _: &Ctx) -> bool {
        false
    }
    async fn create_form_lead(&self, _: &Ctx, _: &str, _: Option<&str>) -> Result<(), PeopleError> {
        Err(PeopleError::Unavailable)
    }
    async fn assert_source(&self, _: &Ctx, _: &str) -> Result<(), PeopleError> {
        Err(PeopleError::Unavailable)
    }
    async fn source_on_since(
        &self,
        _: &Ctx,
        _: VisitorSource,
    ) -> Result<Option<Timestamp>, PeopleError> {
        Ok(None)
    }
    async fn create_from_source(&self, _: &Ctx, _: &SourceVisitor<'_>) -> Result<(), PeopleError> {
        Err(PeopleError::Unavailable)
    }
}

/// What became of a sign-up the CRM named nobody for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignupSource {
    /// Its source is off, or the sign-up is older than the switch: everything is as without it.
    Off,
    /// The Directory has the person, or keeps the address out.
    Done,
    /// The source is on and the Directory cannot take the person now.
    Later,
}

/// Makes a person of a sign-up while the source "Product sign-ups" is on.
async fn signup_from_source(deps: &WebDeps, cx: &Ctx, signup: &SourceVisitor<'_>) -> SignupSource {
    match deps.people.source_on_since(cx, signup.source).await {
        Ok(Some(since)) if signup.arrived >= since => {}
        Ok(_) => return SignupSource::Off,
        Err(_) => return SignupSource::Later,
    }
    if !deps.people.serves(cx).await {
        return SignupSource::Later;
    }
    match deps.people.create_from_source(cx, signup).await {
        Ok(()) | Err(PeopleError::Invalid) => SignupSource::Done,
        Err(PeopleError::Unavailable) => SignupSource::Later,
    }
}

/// Hands one identified visitor over. While the CRM answers its intake decides and writes as
/// before, and Web then asserts its own source on the person the intake named (release R2). While
/// the CRM is off (its plugin, or its kill switch) a form creates its person through the
/// Directory (the CRM adopts it when it is back) and a sign-up waits: its eligibility is a CRM
/// fact. The job calls it; tests call it directly.
///
/// A sign-up the CRM names nobody for, or cannot decide on now, becomes a person when an
/// administrator switched "Product sign-ups" on before `arrived`, the time of the sign-up. It
/// still waits for a CRM that is off, whose rules may adopt the person later.
///
/// # Errors
/// [`JobError::Snooze`] while the visitor must wait (a sign-up with the CRM off, the Directory not
/// serving, or the purge fence set), [`JobError::Retryable`] when a store fails.
pub async fn hand_visitor_over(
    deps: &WebDeps,
    cx: &Ctx,
    visitor: VisitorIdentified,
    arrived: Option<Timestamp>,
) -> Result<(), JobError> {
    let event_id = visitor.event_id;
    let hold = || JobError::Snooze(Duration::from_secs(60 * 60));
    // The writes sit inside the purge fence.
    let fence = crate::fence::hold(&deps.db, cx)
        .await
        .map_err(|_| JobError::retryable("the purge fence could not be read"))?;
    if fence.is_none() {
        return Err(hold());
    }
    let (email, name, via) = (visitor.email.clone(), visitor.name.clone(), visitor.via);
    let namespace = visitor.namespace.clone();
    let signup = arrived
        .filter(|_| via == IntakeVia::Signup)
        .map(|arrived| SourceVisitor {
            source: VisitorSource::ProductSignups,
            namespace: &namespace,
            email: &email,
            name: name.as_deref(),
            arrived,
            first_touch: None,
            last_touch: None,
        });
    let outcome = match deps.web_intake.get() {
        Some(intake) => intake.visitor_identified(cx, visitor).await,
        // The CRM plugin is off.
        None => Err(CrmError::Disabled),
    };
    let result = match outcome {
        Err(CrmError::Disabled) => match via {
            // The CRM cannot decide: a form needs no CRM fact; a sign-up does. Its source does
            // not, and the CRM still gets the sign-up when it is back.
            IntakeVia::Signup => {
                if let Some(signup) = &signup {
                    signup_from_source(deps, cx, signup).await;
                }
                Err(hold())
            }
            IntakeVia::Form => {
                if deps.people.serves(cx).await {
                    match deps
                        .people
                        .create_form_lead(cx, &email, name.as_deref())
                        .await
                    {
                        Ok(()) => {
                            tracing::info!(event = %event_id, "form lead created without the CRM");
                            Ok(())
                        }
                        Err(PeopleError::Invalid) => {
                            tracing::warn!(event = %event_id, "the address is not an email; dropped");
                            Ok(())
                        }
                        Err(PeopleError::Unavailable) => {
                            Err(JobError::retryable("the Directory could not take the lead"))
                        }
                    }
                } else {
                    Err(hold())
                }
            }
        },
        Ok(outcome) => {
            let named = outcome.person.is_some();
            let done = intake_result(event_id, Ok(outcome));
            if named && done.is_ok() {
                match deps.people.assert_source(cx, &email).await {
                    Ok(()) | Err(PeopleError::Invalid) => Ok(()),
                    Err(PeopleError::Unavailable) => Err(JobError::retryable(
                        "the Directory could not record the source",
                    )),
                }
            } else if let (Some(signup), Ok(())) = (&signup, &done) {
                match signup_from_source(deps, cx, signup).await {
                    SignupSource::Off | SignupSource::Done => done,
                    SignupSource::Later => Err(hold()),
                }
            } else {
                done
            }
        }
        other => intake_result(event_id, other),
    };
    drop(fence);
    result
}

/// What the intake job does with the CRM's answer. `Invalid` is dropped (retrying cannot fix it);
/// `Disabled` (the CRM kill switch is off while its plugin is on) holds the job, like the
/// plugin-off case, so the lead is delivered when the CRM is on again.
fn intake_result(
    event_id: Uuid,
    outcome: Result<wrapt_crm_api::IntakeOutcome, CrmError>,
) -> Result<(), JobError> {
    match outcome {
        Ok(outcome) => {
            tracing::info!(
                event = %event_id, created = outcome.created, rule = ?outcome.rule,
                duplicate = outcome.duplicate, "visitor handed to the CRM"
            );
            Ok(())
        }
        Err(CrmError::Disabled) => {
            tracing::info!(event = %event_id, "the CRM is off; the visitor is held");
            Err(JobError::Snooze(Duration::from_secs(60 * 60)))
        }
        Err(CrmError::Invalid(_)) => {
            tracing::warn!(event = %event_id, "the CRM refused the visitor; dropped");
            Ok(())
        }
        Err(_) => Err(JobError::retryable("the CRM could not take the visitor")),
    }
}

/// `web.crm_intake`: the maintenance queue, up to five attempts.
#[must_use]
pub fn crm_intake_job(deps: WebDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: CRM_INTAKE_KIND,
            queue: "maintenance",
            max_attempts: 5,
            timeout: Duration::from_secs(60),
            critical: false,
        },
        Arc::new(CrmIntake(deps)),
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn event_touch(campaign: &str, at: &str) -> VisitorTouchV1 {
        VisitorTouchV1 {
            channel: "Paid Search".into(),
            source: "google".into(),
            medium: String::new(),
            campaign: campaign.into(),
            landing_path: "/".into(),
            at: at.into(),
        }
    }

    #[test]
    fn summary_keeps_the_touch_time() {
        let s = summary(&event_touch("spring", "2026-10-01T08:30:00Z"));
        assert_eq!(s.channel, "Paid Search");
        assert_eq!(s.source.as_deref(), Some("google"));
        assert_eq!(s.medium, None);
        assert_eq!(s.campaign.as_deref(), Some("spring"));
        assert_eq!(s.at, Some("2026-10-01T08:30:00Z".parse().unwrap()));
    }

    #[test]
    fn summary_without_a_readable_time_has_none() {
        assert_eq!(summary(&event_touch("", "not a time")).at, None);
    }

    #[test]
    fn the_event_payload_has_no_answer_field() {
        let json = serde_json::to_value(VisitorIdentifiedV1 {
            namespace: "ns".into(),
            person_id: Uuid::nil(),
            via: "form".into(),
            email_domain: None,
            company_hint: None,
            first_touch: None,
            last_touch: None,
            occurred_at: "2026-10-01T08:30:00Z".into(),
        })
        .unwrap();
        assert!(json.get("self_reported").is_none());
    }

    #[test]
    fn intake_disabled_holds_the_lead() {
        let r = intake_result(Uuid::nil(), Err(CrmError::Disabled));
        assert!(matches!(r, Err(JobError::Snooze(_))), "{r:?}");
    }

    #[test]
    fn intake_invalid_is_dropped_and_unavailable_retries() {
        assert!(intake_result(Uuid::nil(), Err(CrmError::Invalid(Vec::new()))).is_ok());
        assert!(matches!(
            intake_result(Uuid::nil(), Err(CrmError::Unavailable)),
            Err(JobError::Retryable(_))
        ));
    }
}
