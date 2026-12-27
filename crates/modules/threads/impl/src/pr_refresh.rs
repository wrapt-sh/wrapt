//! `threads.pr_refresh` (TC9a): after a manual pull request link commits, GitHub's state of the
//! pull request is read once more and applied to its links with the provider-timestamp guard.
//!
//! A manual link reads GitHub before its transaction. An event the consumer applies between that
//! read and the commit finds no link, and the link would keep the older state until GitHub next
//! reports the pull request. This read comes after the commit, so it is at least as new as that
//! event; an event applied after the commit finds the link. The job also repairs a link made
//! while GitHub could not be read.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use wrapt_core::Ctx;
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_jobs::{JobCtx, JobDraft, JobError, JobHandler, JobSpec};

use crate::consumers::github_prs::update_links;
use crate::service::{Failure, unavailable};
use crate::{SCHEMA, ThreadsDeps};

/// The job kind.
pub const KIND: &str = "threads.pr_refresh";

/// The arguments of `threads.pr_refresh`: the pull request, as the link names it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrRefreshArgs {
    /// `owner/name`.
    pub repo: String,
    /// Its number.
    pub number: i64,
}

/// Enqueues `threads.pr_refresh` in `tx`. Returns `false` when this process has no jobs handle
/// (the caller then runs [`run`] itself after its commit).
///
/// # Errors
/// A jobs or database failure.
pub(crate) async fn enqueue(
    deps: &ThreadsDeps,
    tx: &mut Tx,
    args: &PrRefreshArgs,
) -> Result<bool, Failure> {
    let Some(jobs) = deps.jobs.get() else {
        return Ok(false);
    };
    let draft = JobDraft::new(KIND, args).unique_key(&format!(
        "{KIND}:{}#{}",
        args.repo.to_lowercase(),
        args.number
    ));
    jobs.enqueue(tx, draft).await.map_err(|error| match error {
        wrapt_jobs::JobsError::Db(e) => Failure::Db(e),
        other => Failure::Error(unavailable(other)),
    })?;
    Ok(true)
}

/// Reads the pull request from GitHub and applies it to its links. A pull request GitHub does
/// not know changes nothing.
///
/// # Errors
/// A retryable error when GitHub or the store is unavailable.
pub async fn run(deps: &ThreadsDeps, args: &PrRefreshArgs) -> Result<(), JobError> {
    let Ok(number) = u64::try_from(args.number) else {
        return Ok(());
    };
    let cx = Ctx::system(KIND, deps.clock.clone());
    let pr = match deps.github_api.pull_request(&cx, &args.repo, number).await {
        Ok(Some(pr)) => pr,
        Ok(None) => return Ok(()),
        Err(_) => return Err(JobError::retryable("GitHub could not be read")),
    };
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (deps, pr) = (deps.clone(), pr.clone());
        Box::pin(async move { update_links(&deps, tx, &pr, None).await.map(|_| ()) })
    })
    .await
    .map_err(|_| JobError::retryable("the threads store is unavailable"))
}

struct Handler {
    deps: ThreadsDeps,
}

impl JobHandler for Handler {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: PrRefreshArgs = job.args()?;
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run(&self.deps, &args) => result,
            }
        })
    }
}

/// The `threads.pr_refresh` job kind.
#[must_use]
pub fn pr_refresh_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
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
