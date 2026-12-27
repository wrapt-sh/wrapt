//! Tracking health (DT5b B7, WEB-FR-57): the hourly job `web.tracking_health` compares each
//! non-archived goal and the key events `$pageview` and `signup_completed` of every web
//! property with the same two hours on the same weekday of the previous four weeks, all counted
//! through C3 as the module's system principal. A subject whose baseline is at least
//! [`MIN_BASELINE`] events and whose last two complete hours are under [`ALERT_FRACTION`] of it
//! is an anomaly. An anomaly is raised once (a row of `web.tracking_alert`, the event
//! `web.tracking.anomaly_detected` and, through the event's describer, an Inbox item for the
//! administrators); it stays open without being raised again and is resolved by the first run in
//! which the subject is no longer an anomaly. Bot share is on the Overview, not here.
//!
//! Properties have no owner field, so the Inbox item goes to the active administrators (read
//! once per run through identity), as the Threads administrator alerts do.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use jiff::tz::TimeZone;
use jiff::{Span, Unit, ZonedRound};
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_analytics_api::{AdHocQuery, AdHocResult, EventMatch, Property, TrendGrain};
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, Subject};
use wrapt_identity::{Identity, UserStatus};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_web_api::events::{TRACKING_ANOMALY_DETECTED, TrackingAnomalyV1};
use wrapt_web_api::{MODULE, WebError};

use crate::reports::{PAGEVIEW, SIGNUP_EVENT, Scope, ask, between, count, match_trend};
use crate::service::{Prop, WebDeps, directory_error, unavailable};
use crate::{ENABLED, SCHEMA};

/// The job kind.
pub const TRACKING_HEALTH_KIND: &str = "web.tracking_health";
/// A subject whose baseline is under this many events in the window is too quiet to judge.
pub const MIN_BASELINE: f64 = 20.0;
/// A subject is an anomaly under this fraction of its baseline.
pub const ALERT_FRACTION: f64 = 0.30;
/// How many earlier weeks make the baseline.
pub const BASELINE_WEEKS: u32 = 4;
/// The length of the compared window, in hours.
pub const WINDOW_HOURS: i64 = 2;

/// What the numbers say about one subject.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The baseline is under [`MIN_BASELINE`]: not judged.
    Quiet,
    /// At or above [`ALERT_FRACTION`] of the baseline.
    Healthy,
    /// Below [`ALERT_FRACTION`] of a baseline of at least [`MIN_BASELINE`].
    Low,
}

/// What a run does with a subject, given whether an anomaly is open for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Open an anomaly and raise it.
    Open,
    /// Resolve the open anomaly.
    Resolve,
    /// Nothing changes (not low and none open, or still low and already raised).
    Keep,
}

/// The mean of the counts of the earlier weeks (zero when there are none).
#[must_use]
pub fn baseline(weeks: &[u64]) -> f64 {
    if weeks.is_empty() {
        return 0.0;
    }
    #[allow(clippy::cast_precision_loss)]
    let sum = weeks.iter().sum::<u64>() as f64;
    #[allow(clippy::cast_precision_loss)]
    let n = weeks.len() as f64;
    sum / n
}

/// Judges `current` against `baseline`.
#[must_use]
pub fn verdict(current: u64, baseline: f64) -> Verdict {
    if baseline < MIN_BASELINE {
        return Verdict::Quiet;
    }
    #[allow(clippy::cast_precision_loss)]
    let current = current as f64;
    if current < ALERT_FRACTION * baseline {
        Verdict::Low
    } else {
        Verdict::Healthy
    }
}

/// The debounce: raise on the first low run, keep quiet while it stays open, resolve when it is
/// not low any more (a baseline that fell under the minimum counts as not low).
#[must_use]
pub fn step(verdict: Verdict, open: bool) -> Step {
    match (verdict == Verdict::Low, open) {
        (true, false) => Step::Open,
        (false, true) => Step::Resolve,
        _ => Step::Keep,
    }
}

/// A window: start and exclusive end.
pub type Window = (Timestamp, Timestamp);

/// The compared window and its earlier weeks, in UTC: the last two complete hours of the
/// property's day clock, and the same wall-clock hours 7, 14, 21 and 28 days earlier.
///
/// # Errors
/// An unknown time zone or a date outside the supported range.
pub fn windows(now: Timestamp, timezone: &str) -> Result<(Window, Vec<Window>), WebError> {
    let tz = TimeZone::get(timezone).map_err(unavailable)?;
    let end = now
        .as_jiff()
        .to_zoned(tz)
        .round(
            ZonedRound::new()
                .smallest(Unit::Hour)
                .mode(jiff::RoundMode::Trunc),
        )
        .map_err(unavailable)?;
    let span = |end: &jiff::Zoned| -> Result<(Timestamp, Timestamp), WebError> {
        let start = end
            .checked_sub(Span::new().hours(WINDOW_HOURS))
            .map_err(unavailable)?;
        Ok((
            Timestamp::from_jiff(start.timestamp()),
            Timestamp::from_jiff(end.timestamp()),
        ))
    };
    let current = span(&end)?;
    let mut earlier = Vec::new();
    for week in 1..=BASELINE_WEEKS {
        let shifted = end
            .checked_sub(Span::new().days(7 * i64::from(week)))
            .map_err(unavailable)?;
        earlier.push(span(&shifted)?);
    }
    Ok((current, earlier))
}

/// What one run did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HealthReport {
    /// Subjects judged.
    pub checked: u32,
    /// Anomalies raised.
    pub raised: u32,
    /// Anomalies resolved.
    pub resolved: u32,
}

/// The handles the job needs beyond the web module's.
#[derive(Clone)]
pub struct TrackingDeps {
    /// The web module's handles.
    pub web: WebDeps,
    /// Identity, to find the administrators.
    pub identity: Identity,
}

struct Subject_ {
    kind: &'static str,
    slug: String,
    name: String,
    matches: Option<EventMatch>,
}

fn hourly(mut query: AdHocQuery) -> AdHocQuery {
    if let AdHocQuery::Trend(t) = &mut query {
        t.grain = TrendGrain::Hour;
    }
    query
}

async fn window_count(
    deps: &WebDeps,
    cx: &Ctx,
    prop: &Prop,
    subject: &Subject_,
    range: (Timestamp, Timestamp),
) -> Result<u64, WebError> {
    let sc = Scope { prop, filters: &[] };
    let query = match &subject.matches {
        Some(matches) => match_trend(&sc, matches, between(range)),
        None => crate::reports::signups_query(&sc, range),
    };
    let AdHocResult::Trend { series, .. } = ask(deps.query.as_ref(), cx, hourly(query)).await?
    else {
        return Err(crate::reports::wrong_kind("trend"));
    };
    Ok(series
        .iter()
        .flat_map(|s| &s.points)
        .map(|p| count(p.value))
        .sum())
}

async fn admin_ids(identity: &Identity, cx: &Ctx) -> Result<Vec<Uuid>, WebError> {
    let mut admins = Vec::new();
    let mut after = None;
    loop {
        let page = identity
            .list_users(cx, after, wrapt_identity::USER_PAGE_MAX)
            .await
            .map_err(unavailable)?;
        admins.extend(
            page.users
                .iter()
                .filter(|u| {
                    u.role == wrapt_core::principal::Role::Admin && u.status == UserStatus::Active
                })
                .map(|u| u.id.as_uuid()),
        );
        match page.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    Ok(admins)
}

/// Deletes `web.define_goal` replay rows older than a day, like `tasks.tool_request`.
async fn prune_tool_requests(deps: &TrackingDeps, cx: &Ctx) -> Result<(), WebError> {
    let mut tx = Tx::begin(&deps.web.db, crate::SCHEMA, cx)
        .await
        .map_err(unavailable)?;
    crate::fence::ensure_open(&mut tx).await?;
    sqlx::query("DELETE FROM web.tool_request WHERE created_at < $1 - INTERVAL '24 hours'")
        .bind(cx.now())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)
}

/// Runs the check for every web property now (the job calls it hourly; tests call it with a
/// clock).
///
/// # Errors
/// `Disabled` while the module is off, or a store, identity or query failure; a rerun is safe.
pub async fn run_tracking_health(
    deps: &TrackingDeps,
    clock: Arc<dyn Clock>,
) -> Result<HealthReport, WebError> {
    let cx = Ctx::system("web.tracking_health", clock);
    if !deps.web.settings.is_on(&ENABLED, cx.principal()) {
        return Err(WebError::Disabled);
    }
    prune_tool_requests(deps, &cx).await?;
    if !deps.web.catalog_reads.store_configured() {
        // No analytics store means no events to judge; the hourly run is not a failure.
        return Ok(HealthReport::default());
    }
    let properties = deps
        .web
        .properties
        .properties(&cx)
        .await
        .map_err(directory_error)?;
    let mut recipients: Option<Vec<Uuid>> = None;
    let mut report = HealthReport::default();
    for p in properties
        .iter()
        .filter(|p| p.kind == wrapt_analytics_api::PropertyKind::Web)
    {
        check_property(deps, &cx, p, &mut recipients, &mut report).await?;
    }
    Ok(report)
}

async fn check_property(
    deps: &TrackingDeps,
    cx: &Ctx,
    p: &Property,
    recipients: &mut Option<Vec<Uuid>>,
    report: &mut HealthReport,
) -> Result<(), WebError> {
    let web = &deps.web;
    let prop = Prop {
        id: i16::try_from(p.id).map_err(unavailable)?,
        slug: p.slug.clone(),
        timezone: p.timezone.clone(),
        namespace: p.namespace.clone(),
        project: p.project_id,
    };
    let mut tx = Tx::begin(&web.db, SCHEMA, cx).await.map_err(unavailable)?;
    let goals = crate::goals::live_goals(&mut tx, prop.id).await?;
    drop(tx);
    let mut subjects: Vec<Subject_> = goals
        .into_iter()
        .map(|(_, g)| Subject_ {
            kind: "goal",
            slug: g.slug,
            name: g.name,
            matches: Some(g.matches),
        })
        .collect();
    for (event, matches) in [
        (
            PAGEVIEW,
            Some(EventMatch {
                event: PAGEVIEW.to_owned(),
                filters: Vec::new(),
            }),
        ),
        (SIGNUP_EVENT, None),
    ] {
        subjects.push(Subject_ {
            kind: "event",
            slug: event.to_owned(),
            name: event.to_owned(),
            matches,
        });
    }
    let (current_window, earlier) = windows(cx.now(), &prop.timezone)?;
    for subject in &subjects {
        let current = window_count(web, cx, &prop, subject, current_window).await?;
        let mut weeks = Vec::new();
        for range in &earlier {
            weeks.push(window_count(web, cx, &prop, subject, *range).await?);
        }
        let base = baseline(&weeks);
        report.checked += 1;
        let v = verdict(current, base);
        let mut tx = Tx::begin(&web.db, SCHEMA, cx).await.map_err(unavailable)?;
        crate::fence::ensure_open(&mut tx).await?;
        let open = open_alert(&mut tx, prop.id, subject).await?;
        match step(v, open.is_some()) {
            Step::Keep => {}
            Step::Resolve => {
                resolve(&mut tx, open, cx.now()).await?;
                report.resolved += 1;
            }
            Step::Open => {
                if recipients.is_none() {
                    *recipients = Some(admin_ids(&deps.identity, cx).await?);
                }
                let id = Uuid::now_v7();
                sqlx::query(
                    "INSERT INTO web.tracking_alert (id, property_id, subject_kind, \
                     subject_slug, current_count, baseline, opened_at) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7)",
                )
                .bind(id)
                .bind(prop.id)
                .bind(subject.kind)
                .bind(&subject.slug)
                .bind(i64::try_from(current).unwrap_or(i64::MAX))
                .bind(base)
                .bind(cx.now())
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                let payload = TrackingAnomalyV1 {
                    property: p.slug.clone(),
                    property_name: p.name.clone(),
                    subject_kind: subject.kind.to_owned(),
                    subject: subject.slug.clone(),
                    subject_name: subject.name.clone(),
                    current,
                    baseline: base,
                    window_start: current_window.0.to_string(),
                    window_end: current_window.1.to_string(),
                    recipients: recipients.clone().unwrap_or_default(),
                };
                // External ids take letters, digits and `_.:-`; `$pageview` becomes `_pageview`.
                let slug: String = subject
                    .slug
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || "_.:-".contains(c) {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect();
                let reference = ExternalRef::new(
                    MODULE,
                    &format!("tracking:{}:{}:{slug}", p.slug, subject.kind),
                )
                .map(Ref::External)
                .map_err(unavailable)?;
                let draft = EventDraft::new(
                    TRACKING_ANOMALY_DETECTED,
                    Subject {
                        reference,
                        id,
                        version: None,
                    },
                    &payload,
                    AclSnapshot::org(),
                )
                .map_err(unavailable)?
                .in_project(prop.project);
                web.events.emit(&mut tx, draft).await.map_err(unavailable)?;
                report.raised += 1;
            }
        }
        tx.commit().await.map_err(unavailable)?;
    }
    // Anomalies of subjects that are gone (an archived goal) end with them.
    let live: Vec<(String, String)> = subjects
        .iter()
        .map(|s| (s.kind.to_owned(), s.slug.clone()))
        .collect();
    let mut tx = Tx::begin(&web.db, SCHEMA, cx).await.map_err(unavailable)?;
    crate::fence::ensure_open(&mut tx).await?;
    let open = sqlx::query(
        "SELECT id, subject_kind, subject_slug FROM web.tracking_alert \
         WHERE property_id = $1 AND resolved_at IS NULL FOR UPDATE",
    )
    .bind(prop.id)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    for row in open {
        let kind: String = row.try_get("subject_kind").map_err(unavailable)?;
        let slug: String = row.try_get("subject_slug").map_err(unavailable)?;
        if !live.contains(&(kind, slug)) {
            let id: Uuid = row.try_get("id").map_err(unavailable)?;
            resolve(&mut tx, Some(id), cx.now()).await?;
            report.resolved += 1;
        }
    }
    tx.commit().await.map_err(unavailable)?;
    Ok(())
}

async fn open_alert(
    tx: &mut Tx,
    property: i16,
    subject: &Subject_,
) -> Result<Option<Uuid>, WebError> {
    let row: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM web.tracking_alert WHERE property_id = $1 AND subject_kind = $2 \
         AND subject_slug = $3 AND resolved_at IS NULL FOR UPDATE",
    )
    .bind(property)
    .bind(subject.kind)
    .bind(&subject.slug)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(row.map(|r| r.0))
}

async fn resolve(tx: &mut Tx, id: Option<Uuid>, at: Timestamp) -> Result<(), WebError> {
    sqlx::query("UPDATE web.tracking_alert SET resolved_at = $2 WHERE id = $1")
        .bind(id)
        .bind(at)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    Ok(())
}

struct Health(TrackingDeps);

impl JobHandler for Health {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            match run_tracking_health(&self.0, job.cx().clock().clone()).await {
                Ok(report) => {
                    tracing::info!(?report, "tracking health checked");
                    Ok(())
                }
                Err(WebError::Disabled | WebError::AnalyticsUnavailable) => {
                    Err(JobError::Snooze(Duration::from_secs(3600)))
                }
                Err(_) => Err(JobError::retryable(
                    "the tracking health run failed; see the log",
                )),
            }
        })
    }
}

/// `web.tracking_health`: the maintenance queue, up to three attempts.
#[must_use]
pub fn tracking_health_job(deps: TrackingDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: TRACKING_HEALTH_KIND,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(10 * 60),
            critical: false,
        },
        Arc::new(Health(deps)),
    )
}

/// Hourly, at minute 7 UTC (the hour's events have been ingested by then).
#[must_use]
pub fn tracking_health_schedule() -> StaticSchedule {
    StaticSchedule {
        name: TRACKING_HEALTH_KIND,
        cron: "7 * * * *",
        timezone: "UTC",
        kind: TRACKING_HEALTH_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_baseline_is_the_mean_of_the_four_weeks() {
        assert!((baseline(&[40, 20, 30, 10]) - 25.0).abs() < f64::EPSILON);
        assert!(baseline(&[]).abs() < f64::EPSILON);
    }

    #[test]
    fn thirty_percent_of_the_baseline_is_the_line() {
        // Baseline 100: 29 is low, 30 is healthy.
        assert_eq!(verdict(29, 100.0), Verdict::Low);
        assert_eq!(verdict(30, 100.0), Verdict::Healthy);
        assert_eq!(verdict(0, 100.0), Verdict::Low);
        assert_eq!(verdict(500, 100.0), Verdict::Healthy);
    }

    #[test]
    fn a_quiet_subject_is_never_judged() {
        assert_eq!(verdict(0, MIN_BASELINE - 0.1), Verdict::Quiet);
        assert_eq!(verdict(0, 0.0), Verdict::Quiet);
        assert_eq!(verdict(0, MIN_BASELINE), Verdict::Low);
    }

    #[test]
    fn the_debounce_raises_once_and_resolves_on_recovery() {
        assert_eq!(step(Verdict::Low, false), Step::Open);
        assert_eq!(step(Verdict::Low, true), Step::Keep);
        assert_eq!(step(Verdict::Healthy, true), Step::Resolve);
        assert_eq!(step(Verdict::Quiet, true), Step::Resolve);
        assert_eq!(step(Verdict::Healthy, false), Step::Keep);
        assert_eq!(step(Verdict::Quiet, false), Step::Keep);
    }

    fn at(text: &str) -> Timestamp {
        Timestamp::from_jiff(text.parse().unwrap())
    }

    #[test]
    fn the_windows_are_the_last_two_complete_hours_and_four_weekly_shifts() {
        let (current, earlier) = windows(at("2026-10-27T10:30:00Z"), "UTC").unwrap();
        assert_eq!(
            current,
            (at("2026-10-27T08:00:00Z"), at("2026-10-27T10:00:00Z"))
        );
        assert_eq!(earlier.len(), 4);
        assert_eq!(
            earlier[0],
            (at("2026-10-20T08:00:00Z"), at("2026-10-20T10:00:00Z"))
        );
        assert_eq!(
            earlier[3],
            (at("2026-09-29T08:00:00Z"), at("2026-09-29T10:00:00Z"))
        );
    }

    #[test]
    fn the_weekly_shift_keeps_the_wall_clock_across_a_dst_change() {
        // Berlin leaves summer time on 2026-10-25: the Tuesday 08:00-10:00 local window of
        // 10-27 is 07:00-09:00 UTC, and a week earlier (still summer time) it was 06:00-08:00.
        let (current, earlier) = windows(at("2026-10-27T09:30:00Z"), "Europe/Berlin").unwrap();
        assert_eq!(
            current,
            (at("2026-10-27T07:00:00Z"), at("2026-10-27T09:00:00Z"))
        );
        assert_eq!(
            earlier[0],
            (at("2026-10-20T06:00:00Z"), at("2026-10-20T08:00:00Z"))
        );
    }
}
