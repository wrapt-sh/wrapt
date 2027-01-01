//! The module schedule API (AG7 D2, ADR-0007): schedules that a module owns and changes at run
//! time, stored as `source = 'dynamic'` rows of `jobs.schedule`.
//!
//! `Jobs::schedules()` already returns the static schedules registered in code, so this API is
//! `Jobs::module_schedules()`. Every call runs in its own `harness_jobs` transaction (module
//! roles hold no privilege on `jobs.schedule`), so a module cannot make a change here atomic with
//! its own write; it converges with a job instead. The deploy-time [`Jobs::sync`] never touches
//! these rows.
//!
//! The scheduler adds `fire_at` (the occurrence instant, UTC, RFC 3339) to the arguments of every
//! job a dynamic schedule enqueues, so a handler can use it as an idempotency key. That is why
//! arguments given here may not contain a `fire_at` key.

use serde_json::Value;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::{Db, DbError, RetryPolicy, Tx, retry_tx};

use crate::cron::{CronSchedule, format_local};
use crate::error::JobsError;
use crate::registry::{Jobs, Misfire, Overlap};
use crate::{SCHEMA, ScheduleId};

/// The longest schedule name, in bytes.
const MAX_NAME_BYTES: usize = 200;
/// The most occurrences [`next_fires`] returns.
pub const MAX_NEXT_FIRES: usize = 100;
/// The args key the scheduler sets on a dynamic schedule's jobs.
pub(crate) const FIRE_AT: &str = "fire_at";

/// A schedule a module asks for.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleSchedule {
    /// The unique name, shared with the static schedules (which win a clash).
    pub name: String,
    /// The module that owns it; `kind` must start with `<owner_module>.`.
    pub owner_module: String,
    /// What the module calls the owner of this schedule (a loop key, for example). Listed by
    /// [`ModuleSchedules::list_for_owner`].
    pub owner_ref: String,
    /// A standard 5-field cron pattern.
    pub cron: String,
    /// The IANA zone the pattern is read in.
    pub timezone: String,
    /// The registered job kind to enqueue.
    pub kind: String,
    /// The job's arguments: a JSON object without a `fire_at` key.
    pub args: Value,
    /// The queue, when not the kind's own.
    pub queue: Option<String>,
    /// What to do about a missed fire time.
    pub misfire: Misfire,
    /// What to do when the previous job has not finished.
    pub overlap: Overlap,
    /// Whether the schedule fires.
    pub enabled: bool,
}

/// What [`ModuleSchedules::upsert`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpsertOutcome {
    /// A new row.
    Created,
    /// An existing row changed.
    Updated,
    /// The row already had exactly this definition; nothing was written.
    Unchanged,
}

/// A dynamic schedule as stored.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleScheduleRow {
    /// The unique name.
    pub name: String,
    /// The owner reference given at upsert.
    pub owner_ref: String,
    /// The cron pattern.
    pub cron: String,
    /// The zone.
    pub timezone: String,
    /// The job kind.
    pub kind: String,
    /// The arguments given at upsert.
    pub args: Value,
    /// The queue, when set.
    pub queue: Option<String>,
    /// The misfire policy.
    pub misfire: Misfire,
    /// The overlap policy.
    pub overlap: Overlap,
    /// Whether the schedule fires.
    pub enabled: bool,
    /// The instant of the next occurrence.
    pub next_run_at: Timestamp,
    /// The wall-clock form of the next occurrence, `YYYY-MM-DDTHH:MM:SS`.
    pub next_fire_local: String,
    /// The wall-clock form of the last consumed occurrence.
    pub last_fire_local: Option<String>,
    /// When the scheduler last enqueued a job.
    pub last_run_at: Option<Timestamp>,
    /// When the row was created.
    pub created_at: Timestamp,
    /// When the row last changed.
    pub updated_at: Timestamp,
}

/// The module schedule API of one [`Jobs`] handle; see [`Jobs::module_schedules`].
#[derive(Debug, Clone, Copy)]
pub struct ModuleSchedules<'a> {
    jobs: &'a Jobs,
}

impl Jobs {
    /// The module schedule API (dynamic schedules).
    #[must_use]
    pub fn module_schedules(&self) -> ModuleSchedules<'_> {
        ModuleSchedules { jobs: self }
    }
}

fn parse_misfire(s: &str) -> Misfire {
    if s == "skip" {
        Misfire::Skip
    } else {
        Misfire::RunOnce
    }
}

fn parse_overlap(s: &str) -> Overlap {
    match s {
        "queue" => Overlap::Queue,
        "cancel_previous" => Overlap::CancelPrevious,
        _ => Overlap::Skip,
    }
}

fn bad_cron(e: impl std::fmt::Display) -> JobsError {
    JobsError::Invalid(format!("cron or time zone: {e}"))
}

/// The instants of the next `n` occurrences of `cron` in `timezone` strictly after `after`, by
/// the scheduler's rule: a wall-clock time that repeats (fall-back) fires once, at its first
/// instant; one that does not exist (spring-forward) fires at the transition instant.
///
/// # Errors
/// [`JobsError::Invalid`] for a bad pattern or zone, or `n` above [`MAX_NEXT_FIRES`].
pub fn next_fires(
    cron: &str,
    timezone: &str,
    after: Timestamp,
    n: usize,
) -> Result<Vec<Timestamp>, JobsError> {
    if n > MAX_NEXT_FIRES {
        return Err(JobsError::Invalid(format!(
            "at most {MAX_NEXT_FIRES} occurrences can be previewed"
        )));
    }
    let schedule = CronSchedule::parse(cron, timezone).map_err(bad_cron)?;
    let mut out = Vec::with_capacity(n);
    if n == 0 {
        return Ok(out);
    }
    let mut local = schedule.next_after(after).map_err(bad_cron)?;
    loop {
        out.push(schedule.instant(local).map_err(bad_cron)?);
        if out.len() == n {
            return Ok(out);
        }
        local = schedule.first_after(local).map_err(bad_cron)?;
    }
}

impl ModuleSchedules<'_> {
    /// Creates or updates the dynamic schedule `s.name` (the actor stored is `cx`'s).
    ///
    /// Idempotent: a call with the definition already stored writes nothing. The next
    /// occurrence is computed on creation and recomputed (after now) only when the pattern, the
    /// zone or `enabled` changes to true; any other change keeps the schedule's position.
    ///
    /// # Errors
    /// [`JobsError::Invalid`] for a name a static schedule uses, a kind that does not start with
    /// `<owner_module>.`, a bad pattern or zone, args that are not a JSON object or contain
    /// `fire_at`; [`JobsError::UnknownKind`] and [`JobsError::UnknownQueue`]; a database error.
    pub async fn upsert(
        &self,
        db: &Db,
        cx: &Ctx,
        s: ModuleSchedule,
    ) -> Result<UpsertOutcome, JobsError> {
        self.validate(&s)?;
        let jobs = self.jobs.clone();
        retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            let (jobs, s) = (jobs.clone(), s.clone());
            Box::pin(async move { jobs.upsert_in(tx, &s).await })
        })
        .await
    }

    /// Deletes the dynamic schedule `name`. Whether a row was deleted; a static schedule is never
    /// deleted here. Jobs it already enqueued are untouched.
    ///
    /// # Errors
    /// A database error.
    pub async fn delete(&self, db: &Db, cx: &Ctx, name: &str) -> Result<bool, JobsError> {
        retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            let name = name.to_owned();
            Box::pin(async move {
                let deleted = sqlx::query!(
                    "DELETE FROM jobs.schedule WHERE name = $1 AND source = 'dynamic'",
                    name,
                )
                .execute(&mut **tx)
                .await?
                .rows_affected();
                Ok::<_, JobsError>(deleted > 0)
            })
        })
        .await
    }

    /// The dynamic schedules whose `owner_ref` is `owner_ref`, sorted by name.
    ///
    /// # Errors
    /// A database error.
    pub async fn list_for_owner(
        &self,
        db: &Db,
        cx: &Ctx,
        owner_ref: &str,
    ) -> Result<Vec<ModuleScheduleRow>, JobsError> {
        retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            let owner_ref = owner_ref.to_owned();
            Box::pin(async move {
                let rows = sqlx::query!(
                    "SELECT name, owner_ref, cron, timezone, kind, args, queue, misfire, overlap, \
                       enabled, next_run_at, next_fire_local, last_fire_local, last_run_at, \
                       created_at, updated_at \
                     FROM jobs.schedule WHERE source = 'dynamic' AND owner_ref = $1 \
                     ORDER BY name",
                    owner_ref,
                )
                .fetch_all(&mut **tx)
                .await?;
                Ok::<_, JobsError>(
                    rows.into_iter()
                        .map(|r| ModuleScheduleRow {
                            name: r.name,
                            owner_ref: r.owner_ref.unwrap_or_default(),
                            cron: r.cron,
                            timezone: r.timezone,
                            kind: r.kind,
                            args: r.args,
                            queue: r.queue,
                            misfire: parse_misfire(&r.misfire),
                            overlap: parse_overlap(&r.overlap),
                            enabled: r.enabled,
                            next_run_at: r.next_run_at,
                            next_fire_local: r.next_fire_local,
                            last_fire_local: r.last_fire_local,
                            last_run_at: r.last_run_at,
                            created_at: r.created_at,
                            updated_at: r.updated_at,
                        })
                        .collect(),
                )
            })
        })
        .await
    }

    /// The pure checks; the database ones (a static row of that name) run in the transaction.
    fn validate(&self, s: &ModuleSchedule) -> Result<(), JobsError> {
        if s.name.is_empty()
            || s.name.len() > MAX_NAME_BYTES
            || s.name.chars().any(char::is_control)
        {
            return Err(JobsError::Invalid(format!(
                "the schedule name must be 1 to {MAX_NAME_BYTES} bytes without control characters"
            )));
        }
        if s.owner_ref.is_empty() {
            return Err(JobsError::Invalid(
                "the owner reference is empty".to_owned(),
            ));
        }
        if self
            .jobs
            .registry
            .schedules
            .iter()
            .any(|e| e.def.name == s.name)
        {
            return Err(JobsError::Invalid(format!(
                "schedule name `{}` belongs to a static schedule",
                s.name
            )));
        }
        if self.jobs.kind(&s.kind).is_none() {
            return Err(JobsError::UnknownKind(s.kind.clone()));
        }
        let prefix = format!("{}.", s.owner_module);
        if s.owner_module.is_empty() || !s.kind.starts_with(&prefix) {
            return Err(JobsError::Invalid(format!(
                "job kind `{}` does not start with `{prefix}`",
                s.kind
            )));
        }
        if let Some(queue) = &s.queue
            && !self.jobs.registry.queues.contains_key(queue.as_str())
        {
            return Err(JobsError::UnknownQueue(queue.clone()));
        }
        CronSchedule::parse(&s.cron, &s.timezone).map_err(bad_cron)?;
        match s.args.as_object() {
            None => return Err(JobsError::Invalid("args must be a JSON object".to_owned())),
            Some(o) if o.contains_key(FIRE_AT) => {
                return Err(JobsError::Invalid(format!(
                    "args may not contain `{FIRE_AT}`: the scheduler sets it"
                )));
            }
            Some(_) => {}
        }
        Ok(())
    }
}

impl Jobs {
    pub(crate) async fn upsert_in(
        &self,
        tx: &mut Tx,
        s: &ModuleSchedule,
    ) -> Result<UpsertOutcome, JobsError> {
        let now = self.clock.now();
        let actor = tx.actor().cloned().ok_or(JobsError::NoActor)?;
        let actor_json = serde_json::to_value(&actor)
            .map_err(|_| JobsError::Invalid("the actor cannot be stored".to_owned()))?;
        let cron = CronSchedule::parse(&s.cron, &s.timezone).map_err(bad_cron)?;

        let existing = sqlx::query!(
            "SELECT id, source, owner_ref, cron, timezone, kind, args, queue, misfire, overlap, \
               enabled \
             FROM jobs.schedule WHERE name = $1 FOR UPDATE",
            s.name,
        )
        .fetch_optional(&mut **tx)
        .await
        .map_err(DbError::from_sqlx)?;

        let Some(row) = existing else {
            let next_local = cron.next_after(now).map_err(bad_cron)?;
            let next_run_at = cron.instant(next_local).map_err(bad_cron)?;
            // A concurrent upsert of the same name may insert between the SELECT and here; the
            // unique violation rolls this transaction back and `retry_tx` does not retry it, so
            // the caller sees a conflict and calls again.
            sqlx::query!(
                "INSERT INTO jobs.schedule (id, name, source, cron, timezone, kind, args, queue, \
                   owner_ref, enabled, misfire, overlap, next_run_at, next_fire_local, actor, \
                   created_at, updated_at) \
                 VALUES ($1, $2, 'dynamic', $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, \
                   $15, $15)",
                ScheduleId::new().as_uuid(),
                s.name,
                s.cron,
                s.timezone,
                s.kind,
                s.args,
                s.queue,
                s.owner_ref,
                s.enabled,
                s.misfire.as_str(),
                s.overlap.as_str(),
                next_run_at,
                format_local(next_local),
                actor_json,
                now,
            )
            .execute(&mut **tx)
            .await
            .map_err(DbError::from_sqlx)?;
            return Ok(UpsertOutcome::Created);
        };

        if row.source != "dynamic" {
            return Err(JobsError::Invalid(format!(
                "schedule name `{}` belongs to a static schedule",
                s.name
            )));
        }
        let same = row.owner_ref.as_deref() == Some(s.owner_ref.as_str())
            && row.cron == s.cron
            && row.timezone == s.timezone
            && row.kind == s.kind
            && row.args == s.args
            && row.queue == s.queue
            && row.misfire == s.misfire.as_str()
            && row.overlap == s.overlap.as_str()
            && row.enabled == s.enabled;
        if same {
            return Ok(UpsertOutcome::Unchanged);
        }
        let reposition =
            row.cron != s.cron || row.timezone != s.timezone || (s.enabled && !row.enabled);
        if reposition {
            let next_local = cron.next_after(now).map_err(bad_cron)?;
            let next_run_at = cron.instant(next_local).map_err(bad_cron)?;
            sqlx::query!(
                "UPDATE jobs.schedule SET owner_ref = $2, cron = $3, timezone = $4, kind = $5, \
                   args = $6, queue = $7, misfire = $8, overlap = $9, enabled = $10, \
                   next_run_at = $11, next_fire_local = $12, actor = $13, updated_at = $14 \
                 WHERE id = $1",
                row.id,
                s.owner_ref,
                s.cron,
                s.timezone,
                s.kind,
                s.args,
                s.queue,
                s.misfire.as_str(),
                s.overlap.as_str(),
                s.enabled,
                next_run_at,
                format_local(next_local),
                actor_json,
                now,
            )
            .execute(&mut **tx)
            .await
            .map_err(DbError::from_sqlx)?;
        } else {
            sqlx::query!(
                "UPDATE jobs.schedule SET owner_ref = $2, kind = $3, args = $4, queue = $5, \
                   misfire = $6, overlap = $7, enabled = $8, actor = $9, updated_at = $10 \
                 WHERE id = $1",
                row.id,
                s.owner_ref,
                s.kind,
                s.args,
                s.queue,
                s.misfire.as_str(),
                s.overlap.as_str(),
                s.enabled,
                actor_json,
                now,
            )
            .execute(&mut **tx)
            .await
            .map_err(DbError::from_sqlx)?;
        }
        Ok(UpsertOutcome::Updated)
    }
}
