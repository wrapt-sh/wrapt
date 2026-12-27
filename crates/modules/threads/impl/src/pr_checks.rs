//! Check suites of linked pull requests (TC9b, plan D6; ADR-0035 amendment).
//!
//! - **Projection.** `threads.pr_check_suite` keeps one row per suite of a link's head commit,
//!   versioned by GitHub's `updated_at`: [`upsert`] applies only a suite at least as new as the
//!   stored one, so a rerun on the same commit replaces the row and an older event does not.
//! - **Hydration.** The consumer applies a suite only to a link whose head it is, so the suites
//!   that ran before a pull request was linked, or before its head moved, would be missing.
//!   `threads.pr_checks` reads every suite of the link's head from GitHub, upserts them under the
//!   same guard and only then sets `checks_hydrated_sha`. Until that equals the head, the link
//!   is never [`PrStatus::Ready`].
//! - **Aggregate.** [`derive`] covers the suites of the current head that have runs.
//!
//! A change of what the chip shows, the status or the counts, moves the thread's version and
//! emits `threads.pr.checks_changed`, so open screens refetch.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_integrations_api::events::GithubCheckSuiteSyncedV1;
use wrapt_jobs::{JobCtx, JobDraft, JobError, JobHandler, JobSpec};
use wrapt_threads_api::{PrChecks, PrChecksChangedV1, PrState, PrStatus, ThreadsError};

use crate::repo::{self, Which};
use crate::service::{Failure, draft_for, unavailable};
use crate::{SCHEMA, ThreadsDeps};

/// The job kind.
pub const KIND: &str = "threads.pr_checks";

/// What one suite counts as in the aggregate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Passed,
    Failed,
    Pending,
}

/// A suite's outcome, or `None` when it counts as not reported (`stale`, which GitHub sets on a
/// suite left incomplete for two weeks). A completed suite with a conclusion this does not know
/// is pending: it never makes a pull request ready.
fn outcome(status: &str, conclusion: Option<&str>) -> Option<Outcome> {
    if status != "completed" {
        return Some(Outcome::Pending);
    }
    match conclusion {
        Some("success" | "neutral" | "skipped") => Some(Outcome::Passed),
        Some("failure" | "timed_out" | "cancelled" | "action_required" | "startup_failure") => {
            Some(Outcome::Failed)
        }
        Some("stale") => None,
        _ => Some(Outcome::Pending),
    }
}

/// What a link's chip shows, from its state and the suites of its head that have runs (each a
/// `(status, conclusion)`); `hydrated` is whether every suite of the head was read from GitHub.
#[must_use]
pub(crate) fn derive<'a>(
    state: PrState,
    draft: bool,
    hydrated: bool,
    suites: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
) -> (PrStatus, PrChecks) {
    let mut checks = PrChecks::default();
    for (status, conclusion) in suites {
        let Some(outcome) = outcome(status, conclusion) else {
            continue;
        };
        checks.total = checks.total.saturating_add(1);
        match outcome {
            Outcome::Failed => checks.failed = checks.failed.saturating_add(1),
            Outcome::Pending => checks.pending = checks.pending.saturating_add(1),
            Outcome::Passed => {}
        }
    }
    let status = match state {
        PrState::Merged => PrStatus::Merged,
        PrState::Closed => PrStatus::Closed,
        PrState::Open if draft => PrStatus::Draft,
        PrState::Open if checks.failed > 0 => PrStatus::ChecksFailed,
        PrState::Open if checks.pending > 0 => PrStatus::ChecksPending,
        PrState::Open if checks.total > 0 && hydrated => PrStatus::Ready,
        PrState::Open if checks.total > 0 => PrStatus::ChecksPending,
        PrState::Open => PrStatus::Open,
    };
    (status, checks)
}

/// The suites with runs on each link's current head: `(pr_link_id, status, conclusion)`.
const SUITES_OF_HEAD: &str = "SELECT s.pr_link_id, s.status, s.conclusion
     FROM threads.pr_check_suite s JOIN threads.pr_link l ON l.id = s.pr_link_id
     WHERE s.pr_link_id = ANY($1) AND s.head_sha = l.head_sha AND s.runs > 0
     ORDER BY s.pr_link_id, s.suite_id";

/// The suites of the links' heads, grouped by link: `(status, conclusion)` each.
pub(crate) async fn suites_of(
    tx: &mut Tx,
    links: &[Uuid],
) -> Result<std::collections::HashMap<Uuid, Vec<(String, Option<String>)>>, sqlx::Error> {
    let mut out: std::collections::HashMap<Uuid, Vec<(String, Option<String>)>> =
        std::collections::HashMap::new();
    if links.is_empty() {
        return Ok(out);
    }
    for row in sqlx::query(SUITES_OF_HEAD)
        .bind(links)
        .fetch_all(&mut **tx)
        .await?
    {
        out.entry(row.try_get("pr_link_id")?)
            .or_default()
            .push((row.try_get("status")?, row.try_get("conclusion")?));
    }
    Ok(out)
}

/// One link as the checks need it, read under its row lock.
#[derive(Debug, Clone)]
pub(crate) struct LinkChecks {
    pub(crate) id: Uuid,
    pub(crate) thread_id: Uuid,
    pub(crate) repo: String,
    pub(crate) number: i64,
    pub(crate) url: String,
    pub(crate) head_sha: Option<String>,
    /// Whether every suite of the head was read from GitHub (`checks_hydrated_sha` is the head).
    pub(crate) hydrated: bool,
    /// The chip before the change.
    pub(crate) before: (PrStatus, PrChecks),
}

/// The link's columns [`LinkChecks::read`] needs, for a `SELECT … FOR UPDATE`.
pub(crate) const LINK_COLUMNS: &str =
    "id, thread_id, repo, number, url, state, draft, head_sha, checks_hydrated_sha";

/// What the link's chip shows now, read in `tx`, and its head commit.
async fn summary(
    tx: &mut Tx,
    link: Uuid,
) -> Result<((PrStatus, PrChecks), Option<String>), Failure> {
    let row = sqlx::query(
        "SELECT state, draft, head_sha, checks_hydrated_sha FROM threads.pr_link WHERE id = $1",
    )
    .bind(link)
    .fetch_one(&mut **tx)
    .await?;
    Ok((summary_of(tx, link, &row).await?, row.try_get("head_sha")?))
}

/// The chip of `link` from its row's `state`, `draft`, `head_sha` and `checks_hydrated_sha`.
async fn summary_of(
    tx: &mut Tx,
    link: Uuid,
    row: &sqlx::postgres::PgRow,
) -> Result<(PrStatus, PrChecks), Failure> {
    let state = PrState::parse(&row.try_get::<String, _>("state")?)
        .ok_or_else(|| unavailable("pr link state"))?;
    let draft: bool = row.try_get("draft")?;
    let head: Option<String> = row.try_get("head_sha")?;
    let hydrated: Option<String> = row.try_get("checks_hydrated_sha")?;
    let suites = suites_of(tx, &[link]).await?;
    let suites = suites.get(&link).map(Vec::as_slice).unwrap_or_default();
    Ok(derive(
        state,
        draft,
        head.is_some() && head == hydrated,
        suites.iter().map(|(s, c)| (s.as_str(), c.as_deref())),
    ))
}

impl LinkChecks {
    /// A link from a row of [`LINK_COLUMNS`], with its chip as it is now.
    pub(crate) async fn read(tx: &mut Tx, row: &sqlx::postgres::PgRow) -> Result<Self, Failure> {
        let id: Uuid = row.try_get("id")?;
        let before = summary_of(tx, id, row).await?;
        let head_sha: Option<String> = row.try_get("head_sha")?;
        let hydrated_sha: Option<String> = row.try_get("checks_hydrated_sha")?;
        Ok(Self {
            id,
            thread_id: row.try_get("thread_id")?,
            repo: row.try_get("repo")?,
            number: row.try_get("number")?,
            url: row.try_get("url")?,
            hydrated: head_sha.is_some() && head_sha == hydrated_sha,
            head_sha,
            before,
        })
    }

    /// When the chip changed since [`read`](Self::read), moves the thread's version and emits
    /// `threads.pr.checks_changed`, caused by `cause` when an event caused it. A thread in the
    /// trash keeps the change without an announcement.
    pub(crate) async fn announce(
        &self,
        deps: &ThreadsDeps,
        tx: &mut Tx,
        cause: Option<Uuid>,
    ) -> Result<(), Failure> {
        let ((status, checks), head_sha) = summary(tx, self.id).await?;
        if (status, checks) == self.before {
            return Ok(());
        }
        let mut row = match repo::read_system(tx, Which::Id(self.thread_id), true).await {
            Ok(row) => row,
            Err(ThreadsError::NotFound) => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        repo::advance_version(tx, &mut row).await?;
        let mut draft = draft_for(
            &row,
            "threads.pr.checks_changed",
            &PrChecksChangedV1 {
                pr_id: self.id,
                repo: self.repo.clone(),
                number: self.number,
                url: self.url.clone(),
                head_sha,
                status,
                previous_status: self.before.0,
                checks,
            },
        )?;
        if let Some(cause) = cause {
            draft = draft.causation_id(cause);
        }
        deps.events.emit(tx, draft).await?;
        Ok(())
    }
}

/// Upserts one suite for a link, unless the stored row is newer. At one provider second, a
/// completed suite wins over one that is not: GitHub's `updated_at` has one-second resolution,
/// and a suite that finished in the second it was last reported running is finished. Returns
/// whether the row was written.
pub(crate) async fn upsert(
    tx: &mut Tx,
    link: Uuid,
    suite: &GithubCheckSuiteSyncedV1,
) -> Result<bool, Failure> {
    let (Ok(suite_id), Ok(runs)) = (
        i64::try_from(suite.suite_id),
        i64::try_from(suite.latest_check_runs_count),
    ) else {
        return Ok(false);
    };
    let written: Option<i32> = sqlx::query_scalar(
        "INSERT INTO threads.pr_check_suite AS s
             (pr_link_id, suite_id, head_sha, status, conclusion, runs, provider_updated_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (pr_link_id, suite_id) DO UPDATE SET
             head_sha = EXCLUDED.head_sha, status = EXCLUDED.status,
             conclusion = EXCLUDED.conclusion, runs = EXCLUDED.runs,
             provider_updated_at = EXCLUDED.provider_updated_at
         WHERE s.provider_updated_at < EXCLUDED.provider_updated_at
            OR (s.provider_updated_at = EXCLUDED.provider_updated_at
                AND (EXCLUDED.status = 'completed' OR s.status <> 'completed'))
         RETURNING 1",
    )
    .bind(link)
    .bind(suite_id)
    .bind(&suite.head_sha)
    .bind(&suite.status)
    .bind(&suite.conclusion)
    .bind(runs)
    .bind(suite.updated_at)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(written.is_some())
}

/// Drops the suites of every head but `head` (the link's head moved).
pub(crate) async fn drop_other_heads(
    tx: &mut Tx,
    link: Uuid,
    head: Option<&str>,
) -> Result<(), Failure> {
    sqlx::query(
        "DELETE FROM threads.pr_check_suite
         WHERE pr_link_id = $1 AND head_sha IS DISTINCT FROM $2",
    )
    .bind(link)
    .bind(head)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The arguments of `threads.pr_checks`: the link and the head whose suites it reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrChecksArgs {
    /// The link's id.
    pub pr_id: Uuid,
    /// The head commit.
    pub head_sha: String,
}

/// Enqueues `threads.pr_checks` in `tx`. Returns `false` when this process has no jobs handle
/// (the caller then runs [`run`] itself after its commit, or leaves the link unhydrated).
///
/// # Errors
/// A jobs or database failure.
pub(crate) async fn enqueue(
    deps: &ThreadsDeps,
    tx: &mut Tx,
    args: &PrChecksArgs,
) -> Result<bool, Failure> {
    let Some(jobs) = deps.jobs.get() else {
        return Ok(false);
    };
    let draft =
        JobDraft::new(KIND, args).unique_key(&format!("{KIND}:{}@{}", args.pr_id, args.head_sha));
    jobs.enqueue(tx, draft).await.map_err(|error| match error {
        wrapt_jobs::JobsError::Db(e) => Failure::Db(e),
        other => Failure::Error(unavailable(other)),
    })?;
    Ok(true)
}

/// [`enqueue`] for a consumer: with no jobs handle bound yet, the event fails retryably rather than
/// be recorded as applied with the head never read (the module author guide's
/// rule for late-bound jobs). A caller with a fallback of its own (the manual link, the refresh)
/// calls [`enqueue`].
///
/// # Errors
/// [`ThreadsError::Unavailable`] when no jobs handle is bound; a jobs or database failure.
pub(crate) async fn enqueue_or_retry(
    deps: &ThreadsDeps,
    tx: &mut Tx,
    args: &PrChecksArgs,
) -> Result<(), Failure> {
    if enqueue(deps, tx, args).await? {
        Ok(())
    } else {
        Err(Failure::Error(unavailable("the jobs handle is not bound")))
    }
}

/// Reads every check suite of the link's head from GitHub and applies them, then marks the head
/// hydrated. A link that is gone, or whose head moved since, changes nothing (the move enqueued
/// its own read). A commit GitHub does not know, or a repository no connection covers, has no
/// suites to read: the head is hydrated with what the events bring.
///
/// # Errors
/// A retryable error when GitHub or the store is unavailable.
pub async fn run(deps: &ThreadsDeps, args: &PrChecksArgs) -> Result<(), JobError> {
    let cx = Ctx::system(KIND, deps.clock.clone());
    let repo = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let args = args.clone();
        Box::pin(async move {
            sqlx::query_scalar::<_, String>(
                "SELECT repo FROM threads.pr_link WHERE id = $1 AND head_sha = $2",
            )
            .bind(args.pr_id)
            .bind(&args.head_sha)
            .fetch_optional(&mut **tx)
            .await
            .map_err(Failure::from)
        })
    })
    .await
    .map_err(|_| JobError::retryable("the threads store is unavailable"))?;
    let Some(repo) = repo else {
        return Ok(());
    };
    let suites = match deps
        .github_api
        .check_suites(&cx, &repo, &args.head_sha)
        .await
    {
        Ok(suites) => suites.unwrap_or_default(),
        Err(_) => return Err(JobError::retryable("GitHub could not be read")),
    };
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (deps, args, suites) = (deps.clone(), args.clone(), suites.clone());
        Box::pin(async move { hydrate(&deps, tx, &args, &suites).await })
    })
    .await
    .map_err(|_| JobError::retryable("the threads store is unavailable"))
}

async fn hydrate(
    deps: &ThreadsDeps,
    tx: &mut Tx,
    args: &PrChecksArgs,
    suites: &[GithubCheckSuiteSyncedV1],
) -> Result<(), Failure> {
    let Some(row) = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {LINK_COLUMNS} FROM threads.pr_link WHERE id = $1 AND head_sha = $2 FOR UPDATE"
    )))
    .bind(args.pr_id)
    .bind(&args.head_sha)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(());
    };
    let link = LinkChecks::read(tx, &row).await?;
    for suite in suites.iter().filter(|s| s.head_sha == args.head_sha) {
        upsert(tx, link.id, suite).await?;
    }
    sqlx::query("UPDATE threads.pr_link SET checks_hydrated_sha = $2 WHERE id = $1")
        .bind(link.id)
        .bind(&args.head_sha)
        .execute(&mut **tx)
        .await?;
    link.announce(deps, tx, None).await
}

struct Handler {
    deps: ThreadsDeps,
}

impl JobHandler for Handler {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: PrChecksArgs = job.args()?;
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run(&self.deps, &args) => result,
            }
        })
    }
}

/// The `threads.pr_checks` job kind. A read that keeps failing gives up after five attempts;
/// the head then stays unhydrated and the link never shows *Ready to merge* for it.
#[must_use]
pub fn pr_checks_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: KIND,
            queue: "default",
            max_attempts: 5,
            timeout: Duration::from_secs(60),
            critical: false,
        },
        Arc::new(Handler { deps }),
    )
}

/// Applies one synced suite to every link whose head it is. A link whose head is not hydrated
/// (its read gave up, or the link predates TC9b) has the head read again. The consumer
/// deduplicates by event id before this.
pub(crate) async fn apply_suite(
    deps: &ThreadsDeps,
    tx: &mut Tx,
    suite: &GithubCheckSuiteSyncedV1,
    cause: Uuid,
) -> Result<(), Failure> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {LINK_COLUMNS} FROM threads.pr_link
         WHERE lower(repo) = lower($1) AND head_sha = $2 ORDER BY id FOR UPDATE"
    )))
    .bind(&suite.repository.full_name)
    .bind(&suite.head_sha)
    .fetch_all(&mut **tx)
    .await?;
    for row in &rows {
        let link = LinkChecks::read(tx, row).await?;
        if !link.hydrated {
            enqueue_or_retry(
                deps,
                tx,
                &PrChecksArgs {
                    pr_id: link.id,
                    head_sha: suite.head_sha.clone(),
                },
            )
            .await?;
        }
        if upsert(tx, link.id, suite).await? {
            link.announce(deps, tx, Some(cause)).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(state: PrState, draft: bool, hydrated: bool, suites: &[(&str, Option<&str>)]) -> PrStatus {
        derive(state, draft, hydrated, suites.iter().copied()).0
    }

    #[test]
    fn the_derived_status_takes_the_first_that_applies() {
        let failed = [("completed", Some("failure"))];
        let passed = [("completed", Some("success"))];
        let running = [("in_progress", None)];
        assert_eq!(d(PrState::Merged, false, true, &failed), PrStatus::Merged);
        assert_eq!(d(PrState::Closed, false, true, &failed), PrStatus::Closed);
        assert_eq!(d(PrState::Open, true, true, &failed), PrStatus::Draft);
        assert_eq!(
            d(PrState::Open, false, false, &failed),
            PrStatus::ChecksFailed
        );
        assert_eq!(
            d(PrState::Open, false, true, &running),
            PrStatus::ChecksPending
        );
        assert_eq!(
            d(PrState::Open, false, false, &passed),
            PrStatus::ChecksPending
        );
        assert_eq!(d(PrState::Open, false, true, &passed), PrStatus::Ready);
        assert_eq!(d(PrState::Open, false, true, &[]), PrStatus::Open);
    }

    #[test]
    fn every_conclusion_is_mapped() {
        for c in [
            "failure",
            "timed_out",
            "cancelled",
            "action_required",
            "startup_failure",
        ] {
            assert_eq!(
                d(PrState::Open, false, true, &[("completed", Some(c))]),
                PrStatus::ChecksFailed,
                "{c}"
            );
        }
        for c in ["success", "neutral", "skipped"] {
            assert_eq!(
                d(PrState::Open, false, true, &[("completed", Some(c))]),
                PrStatus::Ready,
                "{c}"
            );
        }
        // Stale counts as not reported; an unknown conclusion never makes the PR ready.
        assert_eq!(
            d(PrState::Open, false, true, &[("completed", Some("stale"))]),
            PrStatus::Open
        );
        assert_eq!(
            d(
                PrState::Open,
                false,
                true,
                &[("completed", Some("something_new"))]
            ),
            PrStatus::ChecksPending
        );
        assert_eq!(
            d(PrState::Open, false, true, &[("completed", None)]),
            PrStatus::ChecksPending
        );
    }

    #[test]
    fn mixed_suites_fail_and_are_counted() {
        let (status, checks) = derive(
            PrState::Open,
            false,
            true,
            [
                ("completed", Some("failure")),
                ("completed", Some("success")),
                ("queued", None),
                ("completed", Some("stale")),
            ],
        );
        assert_eq!(status, PrStatus::ChecksFailed);
        assert_eq!(
            checks,
            PrChecks {
                total: 3,
                failed: 1,
                pending: 1
            }
        );
    }
}
