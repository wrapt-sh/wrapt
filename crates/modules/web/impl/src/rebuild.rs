//! Session rebuilds (plan DT5 D7): the request, its progress and the `web.sessions_rebuild` job.
//!
//! An administrator asks for a day range of one property; the request row and the job are written
//! in one transaction. The job walks the days oldest first through the analytics
//! [`SessionRebuild`] port, commits `days_done` after each day and resumes from it after a
//! restart. A day that fails ends the rebuild as `failed` (the days before it stay rebuilt); a
//! writer lock that stays busy or a shutdown leaves it `running` and retries.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use jiff::Span;
use jiff::civil::Date as CivilDate;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;
use wrapt_analytics_api::{AnalyticsError, SessionRebuild, WRITER_LOCK_BUSY};
use wrapt_authz::Action;
use wrapt_core::{Ctx, Date};
use wrapt_db::{Db, Tx};
use wrapt_events::audit::{self, AuditCategory, AuditDraft, AuditOutcome};
use wrapt_jobs::{JobCtx, JobDraft, JobError, JobHandler, JobId, JobSpec, JobState, JobsError};
use wrapt_settings::Settings;
use wrapt_web_api::{
    RebuildStatus, RequestSessionRebuild, SessionRebuild as SessionRebuildDto, SessionRebuildList,
    WebError,
};

use crate::service::{Service, invalid, unavailable};
use crate::{ENABLED, SCHEMA};

/// The job kind.
pub const REBUILD_KIND: &str = "web.sessions_rebuild";
/// The oldest day a rebuild may start from, in months before today (the event retention).
const MAX_MONTHS: i64 = 25;
/// How many rebuilds the list shows.
const LIST: i64 = 20;
/// How long the job waits before it looks again while `web.enabled` is off.
const IDLE: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Serialize, Deserialize)]
struct Args {
    rebuild_id: Uuid,
}

/// The columns [`dto`] reads; spliced into literal statements so the SQL stays static.
macro_rules! columns {
    () => {
        "id, from_day, to_day, status, days_done, days_total, error, created_at, created_by, \
         finished_at"
    };
}

fn dto(row: &PgRow) -> Result<SessionRebuildDto, WebError> {
    let status: String = row.try_get("status").map_err(unavailable)?;
    let count = |name: &str| -> Result<u32, WebError> {
        let n: i32 = row.try_get(name).map_err(unavailable)?;
        u32::try_from(n).map_err(unavailable)
    };
    Ok(SessionRebuildDto {
        id: row.try_get("id").map_err(unavailable)?,
        from: row.try_get("from_day").map_err(unavailable)?,
        to: row.try_get("to_day").map_err(unavailable)?,
        status: RebuildStatus::parse(&status).ok_or(WebError::Internal)?,
        days_done: count("days_done")?,
        days_total: count("days_total")?,
        error: row.try_get("error").map_err(unavailable)?,
        created_at: row.try_get("created_at").map_err(unavailable)?,
        created_by: row.try_get("created_by").map_err(unavailable)?,
        finished_at: row.try_get("finished_at").map_err(unavailable)?,
    })
}

fn days_between(from: CivilDate, to: CivilDate) -> Option<i64> {
    to.since(from).ok().map(|s| i64::from(s.get_days()))
}

impl Service {
    /// Moves the property's queued or running rebuilds whose job reached a terminal state to
    /// `cancelled` or `failed`, so a cancelled or exhausted job no longer blocks new requests.
    /// Job states come from the jobs platform's public read API.
    async fn reconcile(&self, cx: &Ctx, tx: &mut Tx, property: i16) -> Result<(), WebError> {
        let Some(jobs) = self.deps.jobs.get() else {
            return Ok(());
        };
        let active: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(
            "SELECT id, job_id FROM web.session_rebuild \
             WHERE property_id = $1 AND status IN ('queued', 'running')",
        )
        .bind(property)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        for (id, job_id) in active {
            let Some(job_id) = job_id else { continue };
            let (status, message) = match jobs
                .get(&self.deps.db, cx, JobId::from_uuid(job_id))
                .await
            {
                Ok(row) => match row.state {
                    JobState::Cancelled => ("cancelled", "the rebuild job was cancelled"),
                    JobState::Discarded => ("failed", "the rebuild job gave up after its retries"),
                    _ => continue,
                },
                Err(JobsError::NotFound) => ("failed", "the rebuild job no longer exists"),
                Err(e) => return Err(unavailable(e)),
            };
            sqlx::query(
                "UPDATE web.session_rebuild SET status = $2, error = $3, finished_at = $4 \
                 WHERE id = $1 AND status IN ('queued', 'running')",
            )
            .bind(id)
            .bind(status)
            .bind(message)
            .bind(cx.now())
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        }
        Ok(())
    }

    /// Requests a rebuild of `from..=to` (reporting days of the property's time zone).
    ///
    /// # Errors
    /// Validation failures (pointers `/from`, `/to`), `Conflict("rebuild_in_progress")` while one
    /// is queued or running, forbidden for members, agent principals, not found, disabled or a
    /// store failure.
    pub async fn request_session_rebuild(
        &self,
        cx: &Ctx,
        property: &str,
        body: RequestSessionRebuild,
    ) -> Result<SessionRebuildDto, WebError> {
        self.gate(cx, Action::Admin)?;
        let prop = self.property_w(cx, property).await?;
        let tz = TimeZone::get(&prop.timezone).unwrap_or(TimeZone::UTC);
        let today = cx.now().as_jiff().to_zoned(tz).date();
        let (from, to) = (body.from.as_jiff(), body.to.as_jiff());
        let mut errors = Vec::new();
        if to > today {
            errors.push(wrapt_core::FieldError::new(
                "/to",
                "in_future",
                "the last day cannot be after today in the property's time zone",
            ));
        }
        if from > to {
            errors.push(wrapt_core::FieldError::new(
                "/from",
                "after_to",
                "the first day cannot be after the last day",
            ));
        }
        let oldest = today
            .checked_sub(Span::new().months(MAX_MONTHS))
            .map_err(unavailable)?;
        if from < oldest {
            errors.push(wrapt_core::FieldError::new(
                "/from",
                "too_old",
                "events are kept for 25 months; the first day is older",
            ));
        }
        if !errors.is_empty() {
            return Err(invalid(errors));
        }
        let total = days_between(from, to)
            .and_then(|d| i32::try_from(d + 1).ok())
            .ok_or(WebError::Internal)?;

        let jobs = self
            .deps
            .jobs
            .get()
            .ok_or_else(|| unavailable("the jobs registry is not bound"))?;
        let id = Uuid::now_v7();
        let user = cx.actor().user_id().as_uuid();
        let via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        let mut tx = self.begin_write(cx).await?;
        self.reconcile(cx, &mut tx, prop.id).await?;
        let inserted = sqlx::query(concat!(
            "INSERT INTO web.session_rebuild (id, property_id, from_day, to_day, status, \
             days_done, days_total, created_at, created_by, created_via) \
             VALUES ($1, $2, $3, $4, 'queued', 0, $5, $6, $7, $8) RETURNING ",
            columns!()
        ))
        .bind(id)
        .bind(prop.id)
        .bind(body.from)
        .bind(body.to)
        .bind(total)
        .bind(cx.now())
        .bind(user)
        .bind(&via)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| match &e {
            sqlx::Error::Database(db) if db.code().as_deref() == Some("23505") => {
                WebError::Conflict("rebuild_in_progress".to_owned())
            }
            _ => unavailable(e),
        })?;
        let job = jobs
            .enqueue(
                &mut tx,
                JobDraft::new(REBUILD_KIND, &Args { rebuild_id: id })
                    .unique_key(&format!("web-rebuild:{id}")),
            )
            .await
            .map_err(unavailable)?;
        sqlx::query("UPDATE web.session_rebuild SET job_id = $2 WHERE id = $1")
            .bind(id)
            .bind(job.id().as_uuid())
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        audit::record(
            &mut tx,
            AuditDraft::new(
                AuditCategory::Security,
                "web.session_rebuild.requested",
                AuditOutcome::Success,
            )
            .details(serde_json::json!({
                "property_id": prop.id,
                "rebuild_id": id,
                "from": body.from,
                "to": body.to,
                "days": total,
            })),
        )
        .await
        .map_err(unavailable)?;
        let out = dto(&inserted)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(out)
    }

    /// The property's newest rebuilds (at most 20), newest first.
    ///
    /// # Errors
    /// Disabled, not found, forbidden or a store failure.
    pub async fn session_rebuilds(
        &self,
        cx: &Ctx,
        property: &str,
    ) -> Result<SessionRebuildList, WebError> {
        self.gate(cx, Action::Read)?;
        let prop = self.property(cx, property).await?;
        let mut tx = self.begin(cx).await?;
        self.reconcile(cx, &mut tx, prop.id).await?;
        let rows = sqlx::query(concat!(
            "SELECT ",
            columns!(),
            " FROM web.session_rebuild WHERE property_id = $1 \
             ORDER BY created_at DESC, id DESC LIMIT $2"
        ))
        .bind(prop.id)
        .bind(LIST)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let items = rows.iter().map(dto).collect::<Result<_, _>>()?;
        tx.commit().await.map_err(unavailable)?;
        Ok(SessionRebuildList { items })
    }
}

// -- the job --------------------------------------------------------------------------------------

/// What the rebuild job needs.
#[derive(Clone)]
pub struct RebuildDeps {
    /// The application pool.
    pub db: Db,
    /// The runtime settings (`web.enabled`).
    pub settings: Settings,
}

struct Loaded {
    property_id: u16,
    from: CivilDate,
    days_done: i32,
    days_total: i32,
    status: RebuildStatus,
}

async fn load(deps: &RebuildDeps, cx: &Ctx, id: Uuid) -> Result<Option<Loaded>, JobError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
        .await
        .map_err(|e| JobError::retryable(e.to_string()))?;
    let row = sqlx::query(
        "SELECT property_id, from_day, status, days_done, days_total \
         FROM web.session_rebuild WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| JobError::retryable(e.to_string()))?;
    let Some(row) = row else { return Ok(None) };
    let bad = |e: sqlx::Error| JobError::retryable(e.to_string());
    let property: i16 = row.try_get("property_id").map_err(bad)?;
    let from: Date = row.try_get("from_day").map_err(bad)?;
    let status: String = row.try_get("status").map_err(bad)?;
    Ok(Some(Loaded {
        property_id: u16::try_from(property)
            .map_err(|_| JobError::permanent("bad_row", "the property id is out of range"))?,
        from: from.as_jiff(),
        days_done: row.try_get("days_done").map_err(bad)?,
        days_total: row.try_get("days_total").map_err(bad)?,
        status: RebuildStatus::parse(&status)
            .ok_or_else(|| JobError::permanent("bad_row", "unknown status"))?,
    }))
}

/// Runs a statement that updates the rebuild row in its own transaction.
async fn update(
    deps: &RebuildDeps,
    cx: &Ctx,
    id: Uuid,
    sql: &'static str,
    bind: impl FnOnce(
        sqlx::query::Query<'_, sqlx::Postgres, sqlx::postgres::PgArguments>,
    ) -> sqlx::query::Query<'_, sqlx::Postgres, sqlx::postgres::PgArguments>,
) -> Result<(), JobError> {
    let bad = |e: &dyn std::fmt::Display| JobError::retryable(e.to_string());
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(|e| bad(&e))?;
    // A purge in progress: the run writes nothing more and waits.
    if crate::fence::is_set(&mut tx).await.map_err(|e| bad(&e))? {
        return Err(JobError::Snooze(IDLE));
    }
    bind(sqlx::query(sql).bind(id))
        .execute(&mut *tx)
        .await
        .map_err(|e| bad(&e))?;
    tx.commit().await.map_err(|e| bad(&e))
}

/// Marks the rebuild failed: `$2` the message, `$3` the finish time.
const FAILED_SQL: &str = "UPDATE web.session_rebuild SET status = 'failed', error = $2, \
     finished_at = $3 WHERE id = $1 AND status IN ('queued', 'running')";

async fn mark_failed(
    deps: &RebuildDeps,
    cx: &Ctx,
    id: Uuid,
    message: &str,
) -> Result<(), JobError> {
    let now = cx.now();
    update(
        deps,
        cx,
        id,
        "UPDATE web.session_rebuild SET status = 'failed', error = $2, finished_at = $3 \
         WHERE id = $1 AND status IN ('queued', 'running')",
        |q| q.bind(message.to_owned()).bind(now),
    )
    .await
}

/// A short message for the row; never SQL text or a store message.
fn describe(error: &AnalyticsError) -> &'static str {
    match error {
        AnalyticsError::NotFound => "the property no longer exists",
        AnalyticsError::Disabled => "the analytics module is turned off",
        _ => "the session store failed; see the server log",
    }
}

/// Runs one rebuild: see the module documentation.
///
/// Returns `Ok` when the rebuild finished, failed (recorded on the row, not retried), was already
/// over or does not exist. Returns [`JobError::Snooze`] while `web.enabled` is off (the row stays
/// queued and the job looks again later) and [`JobError::Retryable`] when the writer lock stayed
/// busy or the store could not be reached; the row stays `running` and the next attempt resumes
/// at `days_done`. On the last attempt a retryable failure is recorded as `failed`.
///
/// # Errors
/// As above.
pub async fn run_session_rebuild(
    deps: &RebuildDeps,
    rebuilder: &dyn SessionRebuild,
    cx: &Ctx,
    rebuild_id: Uuid,
    last_attempt: bool,
) -> Result<(), JobError> {
    if !deps.settings.is_on(&ENABLED, cx.principal()) {
        return Err(JobError::Snooze(IDLE));
    }
    let Some(row) = load(deps, cx, rebuild_id).await? else {
        return Ok(());
    };
    if !row.status.is_open() {
        return Ok(());
    }
    update(
        deps,
        cx,
        rebuild_id,
        "UPDATE web.session_rebuild SET status = 'running' WHERE id = $1 AND status = 'queued'",
        |q| q,
    )
    .await?;
    for done in row.days_done..row.days_total {
        let day = row
            .from
            .checked_add(Span::new().days(i64::from(done)))
            .map_err(|e| JobError::permanent("bad_row", e.to_string()))?;
        let day =
            Date::from_jiff(day).map_err(|e| JobError::permanent("bad_row", e.to_string()))?;
        // The rewrite of the day in Analytics sits inside the purge fence. The progress write and
        // the rules read of the rebuilder use the held transaction, not a second connection.
        let Some(fence) = crate::fence::hold(&deps.db, cx)
            .await
            .map_err(|_| JobError::retryable("the purge fence could not be read"))?
        else {
            return Err(JobError::Snooze(IDLE));
        };
        let result = fence
            .scope(rebuilder.rebuild_day(cx, row.property_id, day))
            .await;
        // Analytics being off (the plugin, or the purge fence) is not the rebuild's failure: the
        // request keeps its progress and the job looks again later, whatever the attempt.
        if matches!(result, Err(AnalyticsError::Disabled)) {
            return Err(JobError::Snooze(IDLE));
        }
        let (sql, finished) = match &result {
            Ok(_) => (
                "UPDATE web.session_rebuild SET days_done = $2 WHERE id = $1",
                None,
            ),
            Err(AnalyticsError::Conflict(reason)) if reason == WRITER_LOCK_BUSY => {
                if !last_attempt {
                    return Err(JobError::retryable("the property's session writer is busy"));
                }
                (
                    FAILED_SQL,
                    Some("another session writer kept the property busy".to_owned()),
                )
            }
            Err(error) => {
                tracing::error!(%error, %rebuild_id, %day, "session rebuild failed");
                (FAILED_SQL, Some(format!("{day}: {}", describe(error))))
            }
        };
        {
            let mut tx = fence.lock().await;
            let query = sqlx::query(sql).bind(rebuild_id);
            let query = match &finished {
                None => query.bind(done + 1),
                Some(message) => query.bind(message.clone()).bind(cx.now()),
            };
            query
                .execute(&mut **tx)
                .await
                .map_err(|e| JobError::retryable(e.to_string()))?;
        }
        fence
            .commit()
            .await
            .map_err(|_| JobError::retryable("the rebuild progress could not be saved"))?;
        if finished.is_some() {
            return Ok(());
        }
    }
    let now = cx.now();
    update(
        deps,
        cx,
        rebuild_id,
        "UPDATE web.session_rebuild SET status = 'done', days_done = days_total, \
         finished_at = $2 WHERE id = $1",
        |q| q.bind(now),
    )
    .await
}

struct Rebuild {
    deps: RebuildDeps,
    rebuilder: Arc<dyn SessionRebuild>,
}

impl JobHandler for Rebuild {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: Args = job.args()?;
            let last = job.attempt() >= job.max_attempts();
            let result = tokio::select! {
                biased;
                // A shutdown or a lost lease: the row stays `running`, the next attempt resumes.
                () = job.cancelled().cancelled() => Err(JobError::retryable("the rebuild was interrupted")),
                result = run_session_rebuild(
                    &self.deps, self.rebuilder.as_ref(), job.cx(), args.rebuild_id, last) => result,
            };
            if last && matches!(result, Err(JobError::Retryable(_))) {
                // No attempt is left: the row must not stay active.
                let _ = mark_failed(
                    &self.deps,
                    job.cx(),
                    args.rebuild_id,
                    "the rebuild job gave up after its retries",
                )
                .await;
            }
            result
        })
    }
}

/// `web.sessions_rebuild`: the maintenance queue; up to 10 attempts, each resuming at `days_done`.
#[must_use]
pub fn rebuild_job(
    deps: RebuildDeps,
    rebuilder: Arc<dyn SessionRebuild>,
) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: REBUILD_KIND,
            queue: "maintenance",
            max_attempts: 10,
            timeout: Duration::from_secs(6 * 60 * 60),
            critical: false,
        },
        Arc::new(Rebuild { deps, rebuilder }),
    )
}
