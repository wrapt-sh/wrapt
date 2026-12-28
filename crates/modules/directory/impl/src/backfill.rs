//! The back-fill of a creation source (ADR-0126 section 6): an administrator who switched a
//! source on can also add the records that existed before. A preview counts them, its token
//! starts one resumable job, and the job creates each record by the same path as a new arrival:
//! an erased person stays erased, somebody known gains nothing, and the job stops when the
//! source is switched off.
//!
//! A record and the place in the list are written in one transaction, so a job that starts again
//! after a crash neither repeats a record nor counts one twice.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_core::future::BoxFuture;
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, ErrorCode, Timestamp};
use wrapt_db::{Db, Schema, Tx};
use wrapt_directory_api::{
    BackfillCandidate, BackfillCandidates, BackfillRequest, CreationPolicy, DirectoryError,
    Ensured, EnsuredOrganization, ResolveRule, SourceArrival,
};
use wrapt_graph::Graph;
use wrapt_jobs::{JobCtx, JobDraft, JobError, JobHandler, JobSpec, LateJobs};
use wrapt_plugin_sdk::directory::ProvidesDirectory;

use crate::creation::{self, Refusal, Sources, admin_session, record};
use crate::ensure;
use crate::extensions::ExtensionCatalog;
use crate::resolver::ResolverConfig;
use crate::writes::{DirectoryWriter, Done, Fail, Who, db_error, ensure_open};
use crate::{SCHEMA, writes};

/// The kind of the job that runs a back-fill.
pub const SOURCE_BACKFILL_KIND: &str = "directory.source_backfill";
/// How long a preview can start its back-fill.
const TOKEN_MINUTES: i32 = 15;
/// Records per page of a plugin's list.
const PAGE: u32 = 200;
/// How long one turn of the job works before it lets others at the queue.
const TURN: Duration = Duration::from_secs(5 * 60);
/// How often a record that meets another writer is tried in one turn.
const TRIES: u32 = 4;

/// A creation source whose earlier records can be added: the plugin that declares it, with its
/// writer of the Directory and its list.
#[derive(Clone)]
pub struct BackfillSource {
    /// The plugin's own schema: the job writes in it, as the plugin does for a new arrival.
    pub schema: Schema,
    /// The plugin's writer.
    pub writer: DirectoryWriter,
    /// The plugin's earlier records.
    pub candidates: Arc<dyn BackfillCandidates>,
}

impl std::fmt::Debug for BackfillSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackfillSource").finish_non_exhaustive()
    }
}

/// The back-fills the composition root wires, by source id.
pub type BackfillSources = BTreeMap<String, BackfillSource>;

/// What a record of the list meets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Met {
    /// Nobody: it is created.
    Nobody,
    /// A record that is there already, in the trash too.
    Known,
    /// The mark of an erased person.
    Erased,
    /// A rule that keeps the address or the domain out (free mail, disposable, internal,
    /// ignored), no address at all, a record the plugin does not list any more, or one the
    /// Directory refuses.
    Excluded,
    /// The source is switched off.
    Off,
    /// Another worker has the run, or it is over: what this one did is taken back.
    Overtaken,
}

impl Met {
    fn person(done: &Ensured) -> Self {
        match (done.person, done.rule) {
            (Some(p), _) if p.created => Self::Nobody,
            (Some(_), _) | (None, ResolveRule::NoMatch) => Self::Known,
            (None, rule) => Self::nothing(rule),
        }
    }

    fn organization(done: &EnsuredOrganization) -> Self {
        match (&done.organization, done.rule) {
            (Some(_), _) if done.created => Self::Nobody,
            (Some(_), _) | (None, ResolveRule::NoMatch) => Self::Known,
            (None, rule) => Self::nothing(rule),
        }
    }

    const fn nothing(rule: ResolveRule) -> Self {
        match rule {
            ResolveRule::Erased => Self::Erased,
            ResolveRule::SourceOff => Self::Off,
            _ => Self::Excluded,
        }
    }
}

/// Counts of what the records meet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, sqlx::FromRow)]
pub(crate) struct Counts {
    pub(crate) created: i64,
    pub(crate) erased: i64,
    pub(crate) known: i64,
    pub(crate) excluded: i64,
}

impl Counts {
    fn add(&mut self, met: Met) {
        match met {
            Met::Nobody => self.created += 1,
            Met::Known => self.known += 1,
            Met::Erased => self.erased += 1,
            Met::Excluded => self.excluded += 1,
            Met::Off | Met::Overtaken => {}
        }
    }

    pub(crate) const fn all(self) -> i64 {
        self.created + self.erased + self.known + self.excluded
    }
}

/// What a back-fill would do, and the token that starts it.
#[derive(Debug, Clone)]
pub(crate) struct Preview {
    pub(crate) token: Uuid,
    pub(crate) expires_at: Timestamp,
    pub(crate) counts: Counts,
    pub(crate) outside_retention: i64,
}

/// A back-fill that was started.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct Run {
    pub(crate) id: Uuid,
    pub(crate) source: String,
    pub(crate) statement_version: String,
    pub(crate) state: String,
    pub(crate) requested_by: Uuid,
    /// How many records the preview counted.
    pub(crate) total: i64,
    #[sqlx(flatten)]
    pub(crate) counts: Counts,
    pub(crate) started_at: Option<Timestamp>,
    pub(crate) finished_at: Option<Timestamp>,
}

const RUN: &str = "id, source, statement_version, state, requested_by, \
     eligible + erased + known + excluded AS total, made AS created, met_erased AS erased, \
     met_known AS known, met_excluded AS excluded, started_at, finished_at";

/// Columns of [`RUN`] for a query that also filters by the preview's columns of the same names.
fn run_sql(tail: &str) -> sqlx::AssertSqlSafe<String> {
    sqlx::AssertSqlSafe(format!(
        "SELECT {RUN} FROM directory.creation_backfill {tail}"
    ))
}

/// One record of a run and the place before it.
pub(crate) struct Step<'a> {
    pub(crate) run: Uuid,
    pub(crate) source: &'a str,
    pub(crate) before: Option<&'a str>,
    pub(crate) candidate: &'a BackfillCandidate,
}

/// Creates the record of `step` and moves the run on, as the plugin `who`.
pub(crate) async fn one(
    graph: &Graph,
    cfg: &ResolverConfig,
    provides: &ProvidesDirectory,
    tx: &mut Tx,
    who: &Who<'_>,
    step: &Step<'_>,
) -> Done<Met> {
    let (source, arrival) = asked(&step.candidate.request);
    if source != Some(step.source) || arrival != Some(SourceArrival::Backfill) {
        return Err(Fail::Dir(DirectoryError::Invalid(
            "the record is not one of this back-fill".to_owned(),
        )));
    }
    let met = match &step.candidate.request {
        BackfillRequest::Person(request) if !ensure::is_address(&request.email) => Met::Excluded,
        BackfillRequest::Person(request) => {
            Met::person(&ensure::run(graph, cfg, provides, tx, who, request).await?)
        }
        BackfillRequest::Organization(request) if !ensure::is_domain(&request.hint) => {
            Met::Excluded
        }
        BackfillRequest::Organization(request) => {
            Met::organization(&ensure::organization(graph, cfg, provides, tx, who, request).await?)
        }
    };
    if met == Met::Off {
        return Ok(met);
    }
    count(tx, step, met).await
}

/// Counts what the record of `step` met and moves the run on, in the transaction that wrote it.
pub(crate) async fn count(tx: &mut Tx, step: &Step<'_>, met: Met) -> Done<Met> {
    let mut counts = Counts::default();
    counts.add(met);
    let moved = sqlx::query(
        "UPDATE directory.creation_backfill SET place = $3, moved_at = now(), \
         made = made + $4, met_erased = met_erased + $5, met_known = met_known + $6, \
         met_excluded = met_excluded + $7 \
         WHERE id = $1 AND state = 'running' AND place IS NOT DISTINCT FROM $2",
    )
    .bind(step.run)
    .bind(step.before)
    .bind(&step.candidate.cursor)
    .bind(counts.created)
    .bind(counts.erased)
    .bind(counts.known)
    .bind(counts.excluded)
    .execute(&mut **tx)
    .await?;
    Ok(if moved.rows_affected() == 0 {
        Met::Overtaken
    } else {
        met
    })
}

/// Whether `error`, which stayed after the last try, is the record's own: the next one can go
/// on. Any other is a failure of the platform, which the whole run waits for.
fn is_the_records(error: &DirectoryError) -> bool {
    match error {
        DirectoryError::Invalid(_) | DirectoryError::Refused(_) => true,
        // A value that is taken, and that no search finds.
        DirectoryError::Internal(code) => code == ErrorCode::Conflict.as_str(),
        _ => false,
    }
}

/// The source and the arrival a request names.
fn asked(request: &BackfillRequest) -> (Option<&str>, Option<SourceArrival>) {
    match request {
        BackfillRequest::Person(p) => match &p.policy {
            CreationPolicy::IfSourceEnabled {
                source, arrival, ..
            } => (Some(source), Some(*arrival)),
            CreationPolicy::Never | CreationPolicy::IfOrgKnown | CreationPolicy::Always => {
                (None, None)
            }
        },
        BackfillRequest::Organization(o) => (Some(&o.source), Some(o.arrival)),
    }
}

/// The back-fills, for administrators.
#[derive(Clone)]
pub(crate) struct Backfills {
    pub(crate) db: Db,
    pub(crate) sources: Sources,
    pub(crate) wired: Arc<BackfillSources>,
    pub(crate) jobs: LateJobs,
}

const OFF: Refusal = Refusal::Conflict("source_off", "The source is switched off.");
const RUNNING: Refusal = Refusal::Conflict(
    "backfill_running",
    "The earlier records of this source are being added already.",
);
const EXPIRED: Refusal = Refusal::Conflict(
    "preview_expired",
    "The preview is out of date. Look at the numbers again.",
);

impl Backfills {
    /// Whether the earlier records of `source` can be added at all.
    pub(crate) fn offers(&self, source: &wrapt_plugin_sdk::directory::CreationSource) -> bool {
        source.backfill && self.wired.contains_key(&source.id)
    }

    /// Counts what a back-fill of `id` would do now, and gives the token that starts it.
    pub(crate) async fn preview(&self, cx: &Ctx, id: &str) -> Result<Preview, Refusal> {
        admin_session(cx)?;
        let listed = self
            .sources
            .read(cx)
            .await?
            .into_iter()
            .find(|s| s.source.id == id)
            .ok_or(Refusal::NotFound)?;
        let Some(wired) = self.wired.get(id).filter(|_| listed.source.backfill) else {
            return Err(Refusal::Conflict(
                "backfill_unsupported",
                "The earlier records of this source cannot be added.",
            ));
        };
        if !listed.available {
            return Err(creation::PLUGIN_OFF);
        }
        if !listed.switch.confirms(&listed.source) {
            return Err(OFF);
        }
        // As the job will meet them: the administrator may not read every record, and sees only
        // the numbers.
        let system = Ctx::system(SOURCE_BACKFILL_KIND, cx.clock().clone());
        let (counts, outside_retention) = self.count(&system, wired).await?;
        let token = Uuid::new_v4();
        let mut tx = self.begin(cx).await?;
        ensure_open(&mut tx).await?;
        // A preview nobody used in time has said what it had to.
        sqlx::query(
            "DELETE FROM directory.creation_backfill \
             WHERE state = 'previewed' AND (expires_at <= $1 OR requested_by = $2 AND source = $3)",
        )
        .bind(cx.now())
        .bind(cx.principal().user_id.as_uuid())
        .bind(id)
        .execute(&mut *tx)
        .await?;
        let expires_at: Timestamp = sqlx::query_scalar(
            "INSERT INTO directory.creation_backfill (id, source, statement_version, state, \
             requested_by, created_at, expires_at, eligible, erased, known, excluded, \
             outside_retention) \
             VALUES ($1, $2, $3, 'previewed', $4, $5, $5 + make_interval(mins => $6), $7, $8, \
                     $9, $10, $11) RETURNING expires_at",
        )
        .bind(token)
        .bind(id)
        .bind(listed.source.statement_version())
        .bind(cx.principal().user_id.as_uuid())
        .bind(cx.now())
        .bind(TOKEN_MINUTES)
        .bind(counts.created)
        .bind(counts.erased)
        .bind(counts.known)
        .bind(counts.excluded)
        .bind(outside_retention)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await.map_err(|e| db_error(&e))?;
        Ok(Preview {
            token,
            expires_at,
            counts,
            outside_retention,
        })
    }

    /// Goes through the plugin's list and says for each record what the job would meet.
    async fn count(&self, cx: &Ctx, source: &BackfillSource) -> Result<(Counts, i64), Refusal> {
        let mut counts = Counts::default();
        let mut outside = 0;
        // The second record of one address meets the one the first would create.
        let mut met_before: HashMap<(Uuid, String), Met> = HashMap::new();
        let mut after: Option<String> = None;
        loop {
            let page = source.candidates.page(cx, after.as_deref(), PAGE).await?;
            outside += i64::try_from(page.outside_retention).unwrap_or(i64::MAX);
            let mut tx = self.begin(cx).await?;
            for candidate in &page.candidates {
                let key = ensure::key_of(&candidate.request);
                let before = key.as_ref().and_then(|k| met_before.get(k)).copied();
                let met = match before {
                    Some(Met::Nobody) => Met::Known,
                    Some(same) => same,
                    None => source.writer.outlook(&mut tx, &candidate.request).await?,
                };
                if let (Some(key), None) = (key, before) {
                    met_before.insert(key, met);
                }
                counts.add(met);
            }
            let _ = tx.rollback().await;
            match page.next {
                Some(next) => after = Some(next),
                None => return Ok((counts, outside)),
            }
        }
    }

    /// Starts the back-fill a preview counted.
    pub(crate) async fn start(&self, cx: &Ctx, id: &str, token: Uuid) -> Result<Run, Refusal> {
        admin_session(cx)?;
        let mut tx = self.begin(cx).await?;
        match self.start_in(&mut tx, cx, id, token).await {
            Ok(run) => {
                tx.commit().await.map_err(|e| db_error(&e))?;
                Ok(run)
            }
            Err(refused) => {
                let _ = tx.rollback().await;
                Err(refused)
            }
        }
    }

    async fn start_in(&self, tx: &mut Tx, cx: &Ctx, id: &str, token: Uuid) -> Result<Run, Refusal> {
        self.sources.extensions.hold(tx).await?;
        let (available, source) = self.sources.declared(cx, id).await?;
        ensure_open(tx).await?;
        if !available {
            return Err(creation::PLUGIN_OFF);
        }
        // The lock on the switch makes two starts of one source follow each other.
        if !creation::lock(tx, id).await?.confirms(&source) {
            return Err(OFF);
        }
        // A run whose job is gone (the worker was killed on its last attempt) does not block the
        // source for ever.
        sqlx::query(
            "UPDATE directory.creation_backfill SET state = 'failed', finished_at = now() \
             WHERE source = $1 AND state = 'running' AND moved_at < now() - interval '1 day'",
        )
        .bind(id)
        .execute(&mut **tx)
        .await?;
        let running: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM directory.creation_backfill \
             WHERE source = $1 AND state = 'running')",
        )
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
        if running {
            return Err(RUNNING);
        }
        let started: Option<Uuid> = sqlx::query_scalar(
            "UPDATE directory.creation_backfill \
             SET state = 'running', started_at = $5, moved_at = now() \
             WHERE id = $1 AND source = $2 AND state = 'previewed' AND requested_by = $3 \
               AND statement_version = $4 AND expires_at > $5 RETURNING id",
        )
        .bind(token)
        .bind(id)
        .bind(cx.principal().user_id.as_uuid())
        .bind(source.statement_version())
        .bind(cx.now())
        .fetch_optional(&mut **tx)
        .await?;
        if started.is_none() {
            return Err(EXPIRED);
        }
        let run: Run = sqlx::query_as(run_sql("WHERE id = $1"))
            .bind(token)
            .fetch_one(&mut **tx)
            .await?;
        let jobs = self
            .jobs
            .get()
            .ok_or(Refusal::Directory(DirectoryError::Unavailable))?;
        jobs.enqueue(
            tx,
            JobDraft::new(SOURCE_BACKFILL_KIND, &json!({"run": token}))
                .unique_key(&format!("source-backfill:{token}")),
        )
        .await
        .map_err(|e| Refusal::Directory(DirectoryError::Internal(e.to_string())))?;
        record(
            tx,
            cx,
            "directory.backfill.started",
            json!({
                "source": id, "statement_version": run.statement_version, "backfill": run.id,
                "records": run.total,
            }),
        )
        .await?;
        Ok(run)
    }

    /// A back-fill that was started, whatever became of it.
    pub(crate) async fn read(&self, cx: &Ctx, run: Uuid) -> Result<Run, Refusal> {
        admin_session(cx)?;
        let mut tx = self.begin(cx).await?;
        let row = sqlx::query_as(run_sql("WHERE id = $1 AND state <> 'previewed'"))
            .bind(run)
            .fetch_optional(&mut *tx)
            .await?;
        let _ = tx.rollback().await;
        row.ok_or(Refusal::NotFound)
    }

    /// The last back-fill of each source that had one.
    pub(crate) async fn latest(&self, cx: &Ctx) -> Result<HashMap<String, Run>, Refusal> {
        let mut tx = self.begin(cx).await?;
        let rows: Vec<Run> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT DISTINCT ON (source) {RUN} FROM directory.creation_backfill \
             WHERE state <> 'previewed' ORDER BY source, started_at DESC, id"
        )))
        .fetch_all(&mut *tx)
        .await?;
        let _ = tx.rollback().await;
        Ok(rows.into_iter().map(|r| (r.source.clone(), r)).collect())
    }

    async fn begin(&self, cx: &Ctx) -> Result<Tx, Refusal> {
        Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| db_error(&e).into())
    }
}

/// How a run ends.
#[derive(Clone, Copy)]
enum End {
    Finished,
    /// The source or its plugin was switched off.
    Stopped,
    Failed,
}

impl End {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Finished => "finished",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
        }
    }
}

#[derive(serde::Deserialize)]
struct Args {
    run: Uuid,
}

struct Handler {
    db: Db,
    wired: Arc<BackfillSources>,
    extensions: Arc<dyn ExtensionCatalog>,
    clock: Arc<dyn Clock>,
}

fn again(error: &DirectoryError) -> JobError {
    JobError::retryable(format!("the back-fill failed: {error}"))
}

impl Handler {
    async fn begin(&self, cx: &Ctx) -> Result<Tx, DirectoryError> {
        Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| db_error(&e))
    }

    /// The source and the place of a run that goes on.
    async fn load(
        &self,
        cx: &Ctx,
        run: Uuid,
    ) -> Result<Option<(String, Option<String>)>, DirectoryError> {
        let mut tx = self.begin(cx).await?;
        let row = sqlx::query_as(
            "SELECT source, place FROM directory.creation_backfill \
             WHERE id = $1 AND state = 'running'",
        )
        .bind(run)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| writes::finish(e.into()))?;
        let _ = tx.rollback().await;
        Ok(row)
    }

    async fn plugin_enabled(&self, cx: &Ctx, source: &str) -> Result<bool, DirectoryError> {
        Ok(self
            .extensions
            .installed(cx)
            .await?
            .iter()
            .any(|p| p.enabled && p.provides.sources.iter().any(|s| s.id == source)))
    }

    /// Ends the run and says so in the audit trail; a run that is over stays as it ended.
    async fn end(&self, cx: &Ctx, run: Uuid, end: End) -> Result<(), DirectoryError> {
        let mut tx = self.begin(cx).await?;
        let done: Option<Run> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "UPDATE directory.creation_backfill SET state = $2, finished_at = $3 \
             WHERE id = $1 AND state = 'running' RETURNING {RUN}"
        )))
        .bind(run)
        .bind(end.as_str())
        .bind(cx.now())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| writes::finish(e.into()))?;
        if let Some(r) = done {
            record(
                &mut tx,
                cx,
                "directory.backfill.finished",
                json!({
                    "source": r.source, "statement_version": r.statement_version,
                    "backfill": r.id, "requested_by": r.requested_by, "outcome": r.state,
                    "created": r.counts.created, "erased": r.counts.erased,
                    "known": r.counts.known, "excluded": r.counts.excluded,
                }),
            )
            .await
            .map_err(|_| DirectoryError::Unavailable)?;
        }
        tx.commit().await.map_err(|e| db_error(&e))
    }

    /// Creates one record in its own transaction, or passes over one that cannot be created.
    async fn step(
        &self,
        cx: &Ctx,
        source: &BackfillSource,
        step: &Step<'_>,
    ) -> Result<Met, DirectoryError> {
        let mut attempt = 1;
        loop {
            let mut tx = Tx::begin(&self.db, source.schema.clone(), cx)
                .await
                .map_err(|e| db_error(&e))?;
            let list = source.candidates.as_ref();
            let done = if attempt <= TRIES {
                source.writer.backfill_one(cx, &mut tx, list, step).await
            } else {
                source.writer.backfill_pass(&mut tx, step).await
            };
            let error = match done {
                Ok(met @ (Met::Off | Met::Overtaken)) => {
                    let _ = tx.rollback().await;
                    return Ok(met);
                }
                Ok(met) => match tx.commit().await {
                    Ok(()) => return Ok(met),
                    Err(error) => db_error(&error),
                },
                Err(error) => {
                    let _ = tx.rollback().await;
                    error
                }
            };
            // Somebody else took the address or the domain in this moment: the next try finds
            // what they did. Anything else fails again.
            if attempt > TRIES || attempt == TRIES && !is_the_records(&error) {
                return Err(error);
            }
            if attempt == TRIES {
                tracing::warn!(
                    backfill = %step.run, place = step.candidate.cursor, %error,
                    "directory: a record of a back-fill is passed over"
                );
            }
            attempt += 1;
        }
    }

    async fn work(&self, job: &JobCtx, cx: &Ctx, run: Uuid) -> Result<(), JobError> {
        let Some((id, mut place)) = self.load(cx, run).await.map_err(|e| again(&e))? else {
            return Ok(());
        };
        let end = async |end| self.end(cx, run, end).await.map_err(|e| again(&e));
        let Some(source) = self.wired.get(&id) else {
            return end(End::Stopped).await;
        };
        let began = Instant::now();
        let mut after = place.clone();
        loop {
            if !self.plugin_enabled(cx, &id).await.map_err(|e| again(&e))? {
                return end(End::Stopped).await;
            }
            let page = source
                .candidates
                .page(cx, after.as_deref(), PAGE)
                .await
                .map_err(|e| again(&e))?;
            for candidate in &page.candidates {
                if job.cancelled().is_cancelled() {
                    return Err(JobError::Cancelled);
                }
                let step = Step {
                    run,
                    source: &id,
                    before: place.as_deref(),
                    candidate,
                };
                match self.step(cx, source, &step).await.map_err(|e| again(&e))? {
                    Met::Off => return end(End::Stopped).await,
                    Met::Overtaken => {
                        return Err(JobError::retryable("another worker has the back-fill"));
                    }
                    _ => {}
                }
                place = Some(candidate.cursor.clone());
            }
            match page.next {
                None => return end(End::Finished).await,
                Some(next) => after = Some(next),
            }
            if began.elapsed() > TURN {
                return Err(JobError::Snooze(Duration::from_secs(1)));
            }
        }
    }
}

impl JobHandler for Handler {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: Args = job.args()?;
            let cx = Ctx::system(SOURCE_BACKFILL_KIND, self.clock.clone());
            let done = self.work(job, &cx, args.run).await;
            if matches!(done, Err(JobError::Retryable(_)))
                && job.attempt() >= job.max_attempts()
                && let Err(error) = self.end(&cx, args.run, End::Failed).await
            {
                tracing::warn!(%error, "directory: a failed back-fill stays marked as running");
            }
            done
        })
    }
}

/// `directory.source_backfill {run}`: one per back-fill that was started.
#[must_use]
pub fn source_backfill_job(
    db: Db,
    wired: Arc<BackfillSources>,
    extensions: Arc<dyn ExtensionCatalog>,
    clock: Arc<dyn Clock>,
) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: SOURCE_BACKFILL_KIND,
            queue: "maintenance",
            max_attempts: 10,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Handler {
            db,
            wired,
            extensions,
            clock,
        }),
    )
}

/// Forgets the back-fills of a purged plugin, after its switches.
pub(crate) async fn forget_plugin(c: &mut PgConnection, plugin: &str) -> Done<()> {
    sqlx::query("DELETE FROM directory.creation_backfill WHERE split_part(source, '.', 1) = $1")
        .bind(plugin)
        .execute(c)
        .await?;
    Ok(())
}
