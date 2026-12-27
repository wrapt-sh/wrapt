//! The back-fill of the Directory from the CRM (ADR-0126 section 4, plan DR3 task 7, design D8).
//!
//! Rows that exist before the dual-write, or that a previous binary wrote without the mirror
//! (a rollback), reach the Directory through the same helpers and snapshots every write path
//! uses. A page of people, companies, product accounts and merge records is one transaction
//! with the purge-fence check, the writes and the cursor, so a crash or a cancel keeps every
//! committed batch and the next run continues after it. The writes change nothing that is
//! already equal, so a second pass is idempotent. When every kind is done the Directory is told
//! (`mark_backfill_complete`) and the job returns at once from then on, until a full drift
//! check finds a difference after the completion (`backfill_needed`): then the cursors are
//! reset and the pass runs again (the roll-forward repair).

use std::any::Any;
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_directory_api::{DirectoryWrites, SourceKind};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use super::mirror;
use super::snapshot::{self, AccountSelect, Select};
use crate::service::Failure;
use crate::{CrmDeps, SCHEMA};

/// Rows copied per transaction.
pub const BATCH: usize = 200;
/// The job kind and the schedule's name.
pub const DIRECTORY_BACKFILL_KIND: &str = "crm.directory_backfill";

const PEOPLE: &str = "people";
const COMPANIES: &str = "companies";
const ACCOUNTS: &str = "accounts";
const MERGES: &str = "merges";
/// The row that says the whole pass finished and the Directory knows it.
const COMPLETE: &str = "complete";
/// The sweep for Directory rows the CRM no longer has: the same keyset paging over the
/// Directory's side. It runs after the copies, in the same pass.
const ORPHAN_PEOPLE: &str = "orphan_people";
const ORPHAN_COMPANIES: &str = "orphan_companies";
const ORPHAN_ACCOUNTS: &str = "orphan_accounts";
const KINDS: [&str; 7] = [
    PEOPLE,
    COMPANIES,
    ACCOUNTS,
    MERGES,
    ORPHAN_PEOPLE,
    ORPHAN_COMPANIES,
    ORPHAN_ACCOUNTS,
];

fn failed(error: impl std::fmt::Display) -> String {
    tracing::warn!(%error, "the crm directory back-fill failed a batch");
    "the copy of a batch into the directory failed".to_owned()
}

/// A failed mirror write: only its kind is logged (a database message can quote a value).
fn failure(error: &Failure) -> String {
    let kind = match error {
        Failure::Db(_) => "database",
        Failure::Error(_) | Failure::Transient(_) | Failure::Directory(_) => "directory",
        _ => "other",
    };
    failed(kind)
}

fn erased(tx: &mut Tx) -> &mut (dyn Any + Send) {
    tx
}

/// What a run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirectoryBackfillProgress {
    /// Rows of the CRM handled by this call.
    pub rows: u64,
    /// Transactions this call committed with rows or a cursor.
    pub batches: u64,
    /// Whether the pass is complete; false when the run was cancelled first.
    pub done: bool,
}

/// A position in one kind's id order.
#[derive(Debug, Clone, Default)]
struct Cursor {
    id: Option<Uuid>,
    account: Option<(String, String)>,
    done: bool,
}

/// Copies the CRM's base rows into the Directory. Cheap to clone.
#[derive(Clone)]
pub struct CrmDirectoryBackfill {
    deps: CrmDeps,
}

impl std::fmt::Debug for CrmDirectoryBackfill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CrmDirectoryBackfill")
            .finish_non_exhaustive()
    }
}

impl CrmDirectoryBackfill {
    /// A back-fill over the module's dependencies (the Directory handle is `deps.directory`).
    #[must_use]
    pub const fn new(deps: CrmDeps) -> Self {
        Self { deps }
    }

    async fn begin(&self, cx: &Ctx) -> Result<Tx, String> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(failed)?;
        // A plugin purge in progress deletes the rows this would copy (ADR-0115): stop.
        if crate::fence::is_set(&mut tx).await.map_err(failed)? {
            return Err("the crm purge fence is set".to_owned());
        }
        Ok(tx)
    }

    /// Copies every row, `batch` rows per transaction (0 means [`BATCH`]). `cancelled` is asked
    /// before each batch; when it turns true the run stops with `done` false and a later call
    /// continues after the last committed batch.
    ///
    /// # Errors
    /// A storage or Directory failure, to retry; the batches committed before it stay.
    pub async fn run(
        &self,
        cx: &Ctx,
        batch: usize,
        cancelled: impl Fn() -> bool,
    ) -> Result<DirectoryBackfillProgress, String> {
        let size = if batch == 0 { BATCH } else { batch };
        let limit = i64::try_from(size).map_err(failed)?;
        let mut progress = DirectoryBackfillProgress::default();
        let Some(mut cursors) = self.prepare(cx).await? else {
            // The rows are complete; the rules may still be due (an installation that finished
            // the copy before the rules were part of it, or a rule edit a previous binary made).
            if !cancelled() && self.rules(cx, false).await? {
                progress.batches += 1;
            }
            progress.done = true;
            return Ok(progress);
        };
        for kind in KINDS {
            let mut cursor = cursors.remove(kind).unwrap_or_default();
            while !cursor.done {
                if cancelled() {
                    return Ok(progress);
                }
                let handled = self.batch(cx, kind, &mut cursor, limit).await?;
                progress.rows += handled;
                progress.batches += 1;
            }
        }
        if cancelled() {
            return Ok(progress);
        }
        self.rules(cx, true).await?;
        progress.batches += 1;
        self.finish(cx).await?;
        progress.batches += 1;
        progress.done = true;
        Ok(progress)
    }

    /// Reads the cursors. `None` when the pass is complete and nothing asks for another; a
    /// complete pass that the Directory wants again starts from nothing.
    async fn prepare(
        &self,
        cx: &Ctx,
    ) -> Result<Option<std::collections::HashMap<String, Cursor>>, String> {
        let mut tx = self.begin(cx).await?;
        let rows = sqlx::query(
            "SELECT kind, after_id, after_namespace, after_account, done_at IS NOT NULL AS done \
             FROM crm.directory_backfill",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(failed)?;
        let complete = rows
            .iter()
            .any(|r| r.get::<String, _>("kind") == COMPLETE && r.get::<bool, _>("done"));
        let mut cursors = std::collections::HashMap::new();
        if complete {
            let needed = self
                .deps
                .directory
                .backfill_needed(erased(&mut tx))
                .await
                .map_err(failed)?;
            if !needed {
                let _ = tx.rollback().await;
                return Ok(None);
            }
            sqlx::query("DELETE FROM crm.directory_backfill")
                .execute(&mut *tx)
                .await
                .map_err(failed)?;
            tx.commit().await.map_err(failed)?;
            return Ok(Some(cursors));
        }
        for row in &rows {
            let namespace: Option<String> = row.get("after_namespace");
            let account: Option<String> = row.get("after_account");
            cursors.insert(
                row.get::<String, _>("kind"),
                Cursor {
                    id: row.get("after_id"),
                    account: namespace.zip(account),
                    done: row.get("done"),
                },
            );
        }
        let _ = tx.rollback().await;
        Ok(Some(cursors))
    }

    /// One transaction: a page of `kind` after the cursor, its writes and the new cursor.
    async fn batch(
        &self,
        cx: &Ctx,
        kind: &str,
        cursor: &mut Cursor,
        limit: i64,
    ) -> Result<u64, String> {
        let dir: &dyn DirectoryWrites = self.deps.directory.as_ref();
        let mut tx = self.begin(cx).await?;
        // The length of a sweep's page, which decides when it is done (`None` for the copies,
        // where the rows handled decide).
        let mut done_len: Option<usize> = None;
        let (handled, last_id, last_account) = match kind {
            PEOPLE => {
                let page = snapshot::people(
                    &mut tx,
                    Select::LockedAfter {
                        after: cursor.id,
                        limit,
                    },
                )
                .await
                .map_err(|e| failure(&e))?;
                let last = page.last().map(|p| p.upsert.id);
                let n = page.len();
                for snap in page {
                    mirror::person_snapshot(&mut tx, dir, snap)
                        .await
                        .map_err(|e| failure(&e))?;
                }
                (n, last, None)
            }
            COMPANIES => {
                let page = snapshot::companies(
                    &mut tx,
                    Select::LockedAfter {
                        after: cursor.id,
                        limit,
                    },
                )
                .await
                .map_err(|e| failure(&e))?;
                let last = page.last().map(|c| c.upsert.id);
                let n = page.len();
                for snap in page {
                    mirror::company_snapshot(&mut tx, dir, snap)
                        .await
                        .map_err(|e| failure(&e))?;
                }
                (n, last, None)
            }
            ACCOUNTS => {
                let page = snapshot::accounts(
                    &mut tx,
                    AccountSelect::LockedAfter {
                        after: cursor.account.clone(),
                        limit,
                    },
                )
                .await
                .map_err(|e| failure(&e))?;
                let last = page
                    .last()
                    .map(|a| (a.namespace.clone(), a.account_id.clone()));
                let n = page.len();
                for account in &page {
                    dir.upsert_account(erased(&mut tx), account)
                        .await
                        .map_err(failed)?;
                }
                (n, None, last)
            }
            ORPHAN_PEOPLE | ORPHAN_COMPANIES | ORPHAN_ACCOUNTS => {
                let (page, last) = self.sweep(&mut tx, kind, cursor.id, limit).await?;
                // The sweep's rows are not copies: they stay out of the pass's row count.
                done_len = Some(page);
                (0, last, None)
            }
            _ => {
                let ids: Vec<Uuid> = sqlx::query_scalar(
                    "SELECT id FROM crm.merge_record WHERE ($1::uuid IS NULL OR id > $1) \
                     ORDER BY id LIMIT $2",
                )
                .bind(cursor.id)
                .bind(limit)
                .fetch_all(&mut *tx)
                .await
                .map_err(failed)?;
                let now = cx.now();
                for id in &ids {
                    mirror::mirror_merge_of(&mut tx, dir, *id, now)
                        .await
                        .map_err(|e| failure(&e))?;
                }
                (ids.len(), ids.last().copied(), None)
            }
        };
        let done = i64::try_from(done_len.unwrap_or(handled)).map_err(failed)? < limit;
        let id = last_id.or(cursor.id);
        let account = last_account.or_else(|| cursor.account.clone());
        sqlx::query(
            "INSERT INTO crm.directory_backfill (kind, after_id, after_namespace, after_account, done_at) \
             VALUES ($1, $2, $3, $4, CASE WHEN $5 THEN now() END) \
             ON CONFLICT (kind) DO UPDATE SET after_id = EXCLUDED.after_id, \
             after_namespace = EXCLUDED.after_namespace, after_account = EXCLUDED.after_account, \
             done_at = EXCLUDED.done_at, updated_at = now()",
        )
        .bind(kind)
        .bind(id)
        .bind(account.as_ref().map(|a| a.0.clone()))
        .bind(account.as_ref().map(|a| a.1.clone()))
        .bind(done)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
        tx.commit().await.map_err(failed)?;
        cursor.id = id;
        cursor.account = account;
        cursor.done = done;
        u64::try_from(handled).map_err(failed)
    }

    /// One page of the Directory's entities that the CRM asserts, in id order after `after`, and
    /// the removal (`purge_entity`, the same transaction) of each the CRM no longer has. A hard
    /// delete by a binary that did not write the Directory leaves such rows; the current binary
    /// commits both sides together, so a page read here cannot race a CRM write. Returns the
    /// page's length and its last id.
    async fn sweep(
        &self,
        tx: &mut Tx,
        kind: &str,
        after: Option<Uuid>,
        limit: i64,
    ) -> Result<(usize, Option<Uuid>), String> {
        let dir: &dyn DirectoryWrites = self.deps.directory.as_ref();
        let source = match kind {
            ORPHAN_PEOPLE => SourceKind::Person,
            ORPHAN_COMPANIES => SourceKind::Organization,
            _ => SourceKind::Account,
        };
        let page = dir
            .source_entities_after(erased(tx), source, after, limit)
            .await
            .map_err(failed)?;
        let last = page.last().map(|e| e.id);
        let ids: Vec<Uuid> = page.iter().map(|e| e.id).collect();
        let keys: Vec<String> = page.iter().filter_map(|e| e.external_key.clone()).collect();
        let alive: std::collections::HashSet<Uuid> = match source {
            SourceKind::Person => {
                sqlx::query_scalar("SELECT id FROM crm.person WHERE id = ANY($1)")
                    .bind(&ids)
                    .fetch_all(&mut **tx)
                    .await
                    .map_err(failed)?
                    .into_iter()
                    .collect()
            }
            SourceKind::Organization => {
                sqlx::query_scalar("SELECT id FROM crm.company WHERE id = ANY($1)")
                    .bind(&ids)
                    .fetch_all(&mut **tx)
                    .await
                    .map_err(failed)?
                    .into_iter()
                    .collect()
            }
            SourceKind::Account => std::collections::HashSet::new(),
        };
        let live_keys: std::collections::HashSet<String> = if source == SourceKind::Account {
            sqlx::query_scalar(
                "SELECT namespace || ':' || account_id FROM crm.product_account \
                 WHERE namespace || ':' || account_id = ANY($1) \
                 UNION SELECT namespace || ':' || account_id FROM crm.company_account \
                 WHERE namespace || ':' || account_id = ANY($1)",
            )
            .bind(&keys)
            .fetch_all(&mut **tx)
            .await
            .map_err(failed)?
            .into_iter()
            .collect()
        } else {
            std::collections::HashSet::new()
        };
        for entity in &page {
            let gone = match source {
                SourceKind::Account => entity
                    .external_key
                    .as_ref()
                    .is_none_or(|k| !live_keys.contains(k)),
                _ => !alive.contains(&entity.id),
            };
            if gone {
                dir.purge_entity(erased(tx), entity.id)
                    .await
                    .map_err(failed)?;
            }
        }
        Ok((page.len(), last))
    }

    /// Copies the domain rules and match overrides (the seeded rules included) and removes the
    /// Directory's others, in one transaction that also records the copy. Without `force` only
    /// when the Directory asks for it. Returns whether it copied.
    async fn rules(&self, cx: &Ctx, force: bool) -> Result<bool, String> {
        let dir: &dyn DirectoryWrites = self.deps.directory.as_ref();
        let mut tx = self.begin(cx).await?;
        if !force
            && !dir
                .rules_copy_needed(erased(&mut tx))
                .await
                .map_err(failed)?
        {
            let _ = tx.rollback().await;
            return Ok(false);
        }
        super::rules::copy_rules(&mut tx, dir)
            .await
            .map_err(|e| failure(&e))?;
        tx.commit().await.map_err(failed)?;
        Ok(true)
    }

    /// Tells the Directory the copy is complete and remembers it.
    async fn finish(&self, cx: &Ctx) -> Result<(), String> {
        let mut tx = self.begin(cx).await?;
        self.deps
            .directory
            .mark_backfill_complete(erased(&mut tx))
            .await
            .map_err(failed)?;
        sqlx::query(
            "INSERT INTO crm.directory_backfill (kind, done_at) VALUES ($1, now()) \
             ON CONFLICT (kind) DO UPDATE SET done_at = now(), updated_at = now()",
        )
        .bind(COMPLETE)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
        tx.commit().await.map_err(failed)?;
        Ok(())
    }
}

struct Handler {
    job: CrmDirectoryBackfill,
}

impl JobHandler for Handler {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let system = Ctx::system(DIRECTORY_BACKFILL_KIND, self.job.deps.clock.clone());
            match self
                .job
                .run(&system, 0, || cx.cancelled().is_cancelled())
                .await
            {
                Ok(p) if p.done => {
                    if p.rows > 0 || p.batches > 0 {
                        tracing::info!(
                            rows = p.rows,
                            batches = p.batches,
                            "crm directory back-fill done"
                        );
                    }
                    Ok(())
                }
                Ok(_) => Err(JobError::Cancelled),
                Err(message) => Err(JobError::retryable(message)),
            }
        })
    }
}

/// The `crm.directory_backfill` kind and its handler (idempotent and resumable, so a retry
/// continues after the last committed batch).
#[must_use]
pub fn directory_backfill_job(deps: CrmDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: DIRECTORY_BACKFILL_KIND,
            queue: "maintenance",
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Handler {
            job: CrmDirectoryBackfill::new(deps),
        }),
    )
}

/// Every ten minutes: a finished back-fill costs one short read and returns, an unfinished one
/// (a restart, a cancel, a rollback repaired by roll-forward) continues. A missed fire runs
/// once, a running job is not doubled.
#[must_use]
pub fn directory_backfill_schedule() -> StaticSchedule {
    StaticSchedule {
        name: DIRECTORY_BACKFILL_KIND,
        cron: "*/10 * * * *",
        timezone: "UTC",
        kind: DIRECTORY_BACKFILL_KIND,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
