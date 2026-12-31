//! The project backfill of `shell.proposal` (ADR-0112, FU2): proposals created before the column
//! existed take their target's project, or the first project when they have none (a create not yet
//! applied, a target unknown to the graph or without a project).
//!
//! Resumable and idempotent: batches of [`BATCH`] proposals with a null `project_id`, ordered by
//! id, one short shell-schema transaction each, and only null rows are written, so a rerun changes
//! nothing and a stopped run is continued by calling it again. The same job then
//!
//! 1. sets the `PC` graph rows that are still null to the proposal's project;
//! 2. gives the review Inbox items that have no subject (pending-create requests and failures,
//!    legacy) the project of the proposal named by their `source_ref` (`PC-<n>`);
//! 3. gives the first project to the review-owned graph rows still null, which are the purged
//!    tombstones whose proposal row is gone (retention deletes it).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use sqlx::{query, query_scalar};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::{Db, Tx, TxOptions};
use wrapt_graph::{Graph, GraphError};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::SCHEMA;

/// Proposals (and Inbox items) handled per batch.
pub const BATCH: i64 = 5_000;
/// The job kind and the schedule's name.
pub const PROPOSAL_PROJECT_BACKFILL_KIND: &str = "shell.proposal_project_backfill";

const QUEUE: &str = "maintenance";
const STATEMENT_TIMEOUT: Duration = Duration::from_secs(60);

/// Gives legacy proposals, their graph rows and their subjectless Inbox items a project.
/// Cheap to clone.
#[derive(Clone)]
pub struct ProposalProjectBackfill {
    db: Db,
    graph: Graph,
    batch: i64,
}

impl std::fmt::Debug for ProposalProjectBackfill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProposalProjectBackfill")
            .finish_non_exhaustive()
    }
}

fn storage(error: impl std::fmt::Display) -> String {
    format!("storage: {error}")
}

impl ProposalProjectBackfill {
    /// A backfill over `db`, reading and writing projects through `graph`, [`BATCH`] rows a step.
    #[must_use]
    pub const fn new(db: Db, graph: Graph) -> Self {
        Self {
            db,
            graph,
            batch: BATCH,
        }
    }

    /// The same backfill with `batch` rows a step (tests use a small one).
    #[must_use]
    pub fn with_batch(mut self, batch: usize) -> Self {
        self.batch = i64::try_from(batch.max(1)).unwrap_or(BATCH);
        self
    }

    async fn begin(&self, cx: &Ctx) -> Result<Tx, String> {
        Tx::begin_with(
            &self.db,
            SCHEMA,
            cx,
            TxOptions {
                statement_timeout: Some(STATEMENT_TIMEOUT),
            },
        )
        .await
        .map_err(storage)
    }

    /// One batch of proposals: the project is stored on each, and the `PC` graph rows still null
    /// follow. Returns the proposals written; zero means none was left.
    ///
    /// # Errors
    /// A storage or graph failure, to retry.
    pub async fn backfill_batch(&self, cx: &Ctx) -> Result<u64, String> {
        let mut tx = self.begin(cx).await?;
        let rows: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(
            "SELECT id, target_id FROM shell.proposal WHERE project_id IS NULL \
             ORDER BY id LIMIT $1 FOR UPDATE SKIP LOCKED",
        )
        .bind(self.batch)
        .fetch_all(&mut *tx)
        .await
        .map_err(storage)?;
        if rows.is_empty() {
            let _ = tx.rollback().await;
            return Ok(0);
        }
        let mut lookup: Vec<Uuid> = rows.iter().filter_map(|(_, t)| *t).collect();
        lookup.extend(rows.iter().map(|(id, _)| *id));
        let known = self
            .graph
            .projects_of(&mut tx, &lookup)
            .await
            .map_err(storage)?;
        let project_of = |target: Option<Uuid>| {
            target
                .and_then(|t| known.get(&t).copied().flatten())
                .unwrap_or(DEFAULT_PROJECT_ID)
        };
        let (ids, projects): (Vec<Uuid>, Vec<Uuid>) = rows
            .iter()
            .map(|(id, target)| (*id, project_of(*target)))
            .unzip();
        let done = query(
            "UPDATE shell.proposal p SET project_id = v.p \
             FROM unnest($1::uuid[], $2::uuid[]) AS v(id, p) \
             WHERE p.id = v.id AND p.project_id IS NULL",
        )
        .bind(&ids)
        .bind(&projects)
        .execute(&mut *tx)
        .await
        .map_err(storage)?;

        // The PC graph rows that are still null, per project group.
        let mut groups: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
        for (id, project) in ids.iter().zip(&projects) {
            if matches!(known.get(id), Some(None)) {
                groups.entry(*project).or_default().push(*id);
            }
        }
        for (project, members) in groups {
            match self.graph.set_project(&mut tx, &members, project).await {
                Ok(_) => {}
                Err(GraphError::InvalidState(_) | GraphError::NotFound) => {
                    for id in members {
                        match self.graph.set_project(&mut tx, &[id], project).await {
                            Ok(_) | Err(GraphError::InvalidState(_) | GraphError::NotFound) => {}
                            Err(e) => return Err(storage(e)),
                        }
                    }
                }
                Err(e) => return Err(storage(e)),
            }
        }
        tx.commit().await.map_err(storage)?;
        Ok(done.rows_affected())
    }

    /// One batch of subjectless review Inbox items: the project of the proposal named by their
    /// `source_ref`. Returns the items written.
    async fn inbox_batch(&self, cx: &Ctx) -> Result<u64, String> {
        let mut tx = self.begin(cx).await?;
        let done = query(
            "UPDATE shell.inbox_item i SET project_id = p.project_id \
             FROM shell.proposal p \
             WHERE i.id IN ( \
                 SELECT i2.id FROM shell.inbox_item i2 \
                 WHERE i2.project_id IS NULL AND i2.subject_id IS NULL \
                   AND i2.source_ref LIKE 'PC-%' \
                   AND EXISTS (SELECT 1 FROM shell.proposal p2 \
                               WHERE 'PC-' || p2.number = i2.source_ref \
                                 AND p2.project_id IS NOT NULL) \
                 ORDER BY i2.id LIMIT $1 FOR UPDATE SKIP LOCKED) \
               AND 'PC-' || p.number = i.source_ref AND p.project_id IS NOT NULL",
        )
        .bind(self.batch)
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
        tx.commit().await.map_err(storage)?;
        Ok(done.rows_affected())
    }

    /// Runs every step until nothing is left, or until `cancelled` turns true; returns the
    /// proposals and Inbox items written. A stopped run is continued by calling it again.
    ///
    /// # Errors
    /// As [`backfill_batch`](Self::backfill_batch).
    pub async fn backfill(&self, cx: &Ctx, cancelled: impl Fn() -> bool) -> Result<u64, String> {
        let mut written = 0;
        loop {
            if cancelled() {
                return Ok(written);
            }
            let n = self.backfill_batch(cx).await?;
            written += n;
            if n == 0 {
                break;
            }
        }
        loop {
            if cancelled() {
                return Ok(written);
            }
            let n = self.inbox_batch(cx).await?;
            written += n;
            if n == 0 {
                break;
            }
        }
        if cancelled() {
            return Ok(written);
        }
        // The purged tombstones: review-owned graph rows with no proposal row to read a project from.
        let tombstones = self
            .graph
            .backfill_project(
                &self.db,
                crate::SCHEMA,
                cx,
                DEFAULT_PROJECT_ID,
                &["review".to_owned()],
                0,
            )
            .await
            .map_err(storage)?;
        Ok(written + tombstones)
    }

    /// What is still to do: proposals with a null project, plus the subjectless review Inbox items
    /// whose proposal has one. The activation gate refuses while it is above zero.
    ///
    /// # Errors
    /// A storage failure.
    pub async fn remaining(&self, cx: &Ctx) -> Result<u64, String> {
        let mut tx = self.begin(cx).await?;
        let n: i64 = query_scalar(
            "SELECT (SELECT count(*) FROM shell.proposal WHERE project_id IS NULL) \
                  + (SELECT count(*) FROM shell.inbox_item i \
                     WHERE i.project_id IS NULL AND i.subject_id IS NULL \
                       AND i.source_ref LIKE 'PC-%' \
                       AND EXISTS (SELECT 1 FROM shell.proposal p \
                                   WHERE 'PC-' || p.number = i.source_ref \
                                     AND p.project_id IS NOT NULL))",
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(storage)?;
        let _ = tx.rollback().await;
        Ok(u64::try_from(n).unwrap_or(0))
    }
}

struct Handler {
    graph: Graph,
}

impl JobHandler for Handler {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let job = ProposalProjectBackfill::new(cx.db().clone(), self.graph.clone());
            match job
                .backfill(cx.cx(), || cx.cancelled().is_cancelled())
                .await
            {
                Ok(written) if !cx.cancelled().is_cancelled() => {
                    tracing::info!(written, "proposal project backfill done");
                    Ok(())
                }
                Ok(_) => Err(JobError::Cancelled),
                Err(message) => Err(JobError::retryable(message)),
            }
        })
    }
}

/// The `shell.proposal_project_backfill` kind and its handler (idempotent, so a retry repeats cheap
/// batches).
#[must_use]
pub fn project_backfill_job(graph: Graph) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: PROPOSAL_PROJECT_BACKFILL_KIND,
            queue: QUEUE,
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Handler { graph }),
    )
}

/// Daily at 04:17 UTC, after the modules' backfills and before the copies that read the proposals'
/// graph rows (search, inbox, activity); a missed fire runs once, a running job is not doubled.
#[must_use]
pub fn project_backfill_schedule() -> StaticSchedule {
    StaticSchedule {
        name: PROPOSAL_PROJECT_BACKFILL_KIND,
        cron: "17 4 * * *",
        timezone: "UTC",
        kind: PROPOSAL_PROJECT_BACKFILL_KIND,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
