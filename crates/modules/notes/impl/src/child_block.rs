//! The `notes.child_block` job (plan H5, ADR-0033 "Child page link"): creating a page under a
//! parent enqueues it in the same transaction; it appends a `childPage` block for the child to
//! the parent's document as the system actor.
//!
//! The job is idempotent: the operation skips a parent whose document already has a block for
//! the child (and a child that is gone), and the job is unique per parent and child. A leader
//! that is down makes the call `Unavailable`, which retries the job with backoff.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_jobs::{JobCtx, JobDraft, JobError, JobHandler, JobSpec, LateJobs};

use crate::collab::{Caller, DocRequest, OpError};
use crate::service::Service;
use crate::{NotesDeps, SCHEMA};

/// The job kind.
pub const CHILD_BLOCK_KIND: &str = "notes.child_block";

/// The arguments of `notes.child_block`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ChildBlockArgs {
    /// The parent page.
    pub parent: Uuid,
    /// The new child page.
    pub child: Uuid,
}

/// The unique key of the job for a parent and child.
fn unique_key(parent: Uuid, child: Uuid) -> String {
    format!("{CHILD_BLOCK_KIND}:{parent}:{child}")
}

/// Enqueues the job in `tx` (the create transaction). A process without a jobs handle, or whose
/// deploy-time reconcile has not run (`wrapt-server seed` before any server started), logs and
/// leaves the link out: the page is still created. Any other failure fails the create.
///
/// # Errors
/// The enqueue's error, other than the missing job infrastructure.
pub(crate) async fn enqueue(
    jobs: &LateJobs,
    tx: &mut Tx,
    parent: Uuid,
    child: Uuid,
) -> Result<(), wrapt_jobs::JobsError> {
    let Some(jobs) = jobs.get() else {
        tracing::warn!(%parent, %child, "no jobs handle; the child page link is not appended");
        return Ok(());
    };
    let db = |e: sqlx::Error| wrapt_jobs::JobsError::Db(wrapt_db::DbError::from(e));
    sqlx::query("SAVEPOINT notes_child_block")
        .execute(&mut **tx)
        .await
        .map_err(db)?;
    let draft = JobDraft::new(CHILD_BLOCK_KIND, &ChildBlockArgs { parent, child })
        .unique_key(&unique_key(parent, child));
    match jobs.enqueue(tx, draft).await {
        Ok(_) => {}
        // The job infrastructure is not set up (a seed before the deploy's reconcile).
        Err(error) if is_missing_infrastructure(&error) => {
            tracing::warn!(%parent, %child, %error, "the child page link is not appended");
            sqlx::query("ROLLBACK TO SAVEPOINT notes_child_block")
                .execute(&mut **tx)
                .await
                .map_err(db)?;
        }
        Err(error) => return Err(error),
    }
    sqlx::query("RELEASE SAVEPOINT notes_child_block")
        .execute(&mut **tx)
        .await
        .map_err(db)?;
    Ok(())
}

/// Whether the queue or the kind has no row yet: not reconciled, unknown, or the foreign-key
/// violation of a job whose kind row is missing.
fn is_missing_infrastructure(error: &wrapt_jobs::JobsError) -> bool {
    use wrapt_jobs::JobsError;
    match error {
        JobsError::NotReconciled { .. }
        | JobsError::UnknownKind(_)
        | JobsError::UnknownQueue(_) => true,
        JobsError::Db(db) => db.sqlstate() == Some("23503"),
        _ => false,
    }
}

struct ChildBlock {
    deps: NotesDeps,
}

impl ChildBlock {
    async fn run_pair(&self, args: ChildBlockArgs) -> Result<(), JobError> {
        let cx = Ctx::system("notes.child_block", Arc::clone(&self.deps.clock));
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, &cx)
            .await
            .map_err(|_| JobError::retryable("the store is unavailable"))?;
        let number: Option<i64> = sqlx::query_scalar(
            "SELECT number FROM notes.note WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(args.child)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| JobError::retryable("the child page cannot be read"))?;
        let _ = tx.rollback().await;
        let Some(number) = number else {
            return Ok(());
        };
        let caller = Caller::new(cx.actor().clone(), cx.principal().clone());
        let ops = Service::new(self.deps.clone()).ops;
        let request = DocRequest::AppendChildPage {
            child: format!("{}-{number}", wrapt_notes_api::PREFIX),
        };
        match ops.call(args.parent, request, &caller).await {
            Ok(_) | Err(OpError::NotFound | OpError::Forbidden) => Ok(()),
            Err(_) => Err(JobError::retryable("the parent's document is unavailable")),
        }
    }
}

impl JobHandler for ChildBlock {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: ChildBlockArgs = cx.args()?;
            self.run_pair(args).await
        })
    }
}

/// The `notes.child_block` kind and its handler.
#[must_use]
pub fn child_block_job(deps: NotesDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: CHILD_BLOCK_KIND,
            queue: "default",
            max_attempts: 8,
            timeout: Duration::from_secs(60),
            critical: false,
        },
        Arc::new(ChildBlock { deps }),
    )
}
