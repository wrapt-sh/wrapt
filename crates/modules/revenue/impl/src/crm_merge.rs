//! The `revenue.crm_merged` consumer and the `revenue.directory_merged_reconcile` job (plan DT7c
//! D16 "CRM merges", task H4; ADR-0075 section 2, ADR-0082; ADR-0126 section 8, DR5b): when the
//! Directory merges organization `from` into `into`, every Revenue row that names `from` follows.
//! Current customer links are closed and written again with the survivor (the method and
//! confidence stay, `created_via = crm_merge`, evidence `merge_record`); `account_company` rows and
//! open Unmapped-queue candidates move; each re-pointed customer gets a dictionary push, a newer
//! revision and `revenue.customer.mapped`.
//!
//! **The survivor is resolved, not trusted.** A parked event can be delivered after a later merge
//! (A into B, then B into C), so `into_ref` is resolved through the graph (`Graph::resolve_one`,
//! its `canonical_ref` and entity id) and the rows end on C. Delivering the same event twice, or
//! the second merge afterwards, finds nothing on the loser and changes nothing; an event naming a
//! company Revenue has no rows for is a no-op.
//!
//! **The moved-row log.** Each row a merge re-points or deletes is recorded in
//! `revenue.merge_move` with its before-image and the post-merge value, in the transaction of the
//! move and idempotent by the merge record id (kept 90 days by the `revenue.merge_move` rule).
//!
//! **Where the merge comes from.** The consumer listens to exactly `directory.organization.merged`
//! (`wrapt_directory_api::EntityMergedV1`; the CRM's v1 `crm.company.merged` is not consumed, so a
//! merge is never applied twice). The reconciler pages `DirectoryReads::merges_since` from a stored
//! watermark and applies any merge that still has rows on the loser, so an outage longer than the
//! events' retention loses no move. It runs on a schedule and right after the plugin is enabled.
//! Revenue stores no deal references.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::Principal;
use wrapt_core::refs::Ref;
use wrapt_db::Tx;
use wrapt_directory_api::{
    DirectoryReads, EntityKind, EntityMergedV1, MergeMirror, MergeWatermark,
};
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_graph::Resolution;
use wrapt_jobs::{
    JobCtx, JobDraft, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule,
};
use wrapt_revenue_api::RevenueError;

use crate::consumer::LateRevenue;
use crate::links::{
    CompanySide, LinkSource, Provenance, current_link, lock_customer, replace_link,
};
use crate::service::unavailable;
use crate::{RevenueDeps, SCHEMA};

/// The consumer's name, as listed in the composition pins and `processed_event`.
pub const CRM_MERGED_CONSUMER: &str = "revenue.crm_merged";
/// The reconciler's job kind and schedule name.
pub const DIRECTORY_MERGED_RECONCILE: &str = "revenue.directory_merged_reconcile";
/// The retention rule of the moved-row log.
pub const MERGE_MOVE_RULE: &str = "revenue.merge_move";

const ORGANIZATION_MERGED: &str = "directory.organization.merged";
/// Records read from the Directory per batch.
const BATCH: usize = 100;
/// The row of `revenue.directory_merged_state` the reconciler keeps its watermark in.
const STATE: &str = "reconcile";
/// How far behind its watermark a run starts again (the moves are idempotent by record id).
const OVERLAP: Duration = Duration::from_secs(5 * 60);

/// The consumer over the late-bound dependencies.
#[must_use]
pub fn crm_merged_consumer(late: LateRevenue) -> ConsumerSpec {
    ConsumerSpec::new(
        CRM_MERGED_CONSUMER,
        EventFilter::Types(vec![ORGANIZATION_MERGED]),
        Arc::new(CrmMerged(late)),
    )
}

struct CrmMerged(LateRevenue);

fn retryable<T: std::fmt::Debug>(failure: T) -> HandlerError {
    tracing::warn!(?failure, "a revenue CRM merge attempt failed");
    HandlerError::retryable("the revenue store is unavailable")
}

/// A merge of two organizations, as Revenue applies it.
#[derive(Debug, Clone)]
pub(crate) struct OrganizationMerge {
    /// The Directory's merge record (the id the moves are idempotent by).
    pub(crate) record: Uuid,
    /// The merged-away organization.
    pub(crate) from_id: Uuid,
    /// Its key.
    pub(crate) from_ref: String,
    /// The survivor.
    pub(crate) into_id: Uuid,
    /// Its key.
    pub(crate) into_ref: String,
}

/// The survivor the graph knows now: id, key and name. An unresolvable reference keeps the
/// merge's own.
async fn survivor(
    deps: &RevenueDeps,
    tx: &mut Tx,
    merge: &OrganizationMerge,
) -> Result<(Uuid, String, Option<String>), HandlerError> {
    let own = || (merge.into_id, merge.into_ref.clone(), None);
    let Ok(reference) = merge.into_ref.parse::<Ref>() else {
        return Ok(own());
    };
    let resolved: Resolution = deps
        .graph
        .resolve_one(tx, &Principal::system(), &reference)
        .await
        .map_err(retryable)?;
    match (resolved.id, resolved.canonical_ref) {
        (Some(id), Some(canonical)) => Ok((
            id,
            canonical.to_string(),
            resolved.title.filter(|t| !t.is_empty()),
        )),
        _ => {
            tracing::warn!(
                survivor = %merge.into_ref,
                "the merge survivor does not resolve; using the event's organization"
            );
            Ok(own())
        }
    }
}

/// Applies one merge inside `tx` (resolve the survivor, move the rows, log the moves); whether
/// anything moved.
async fn apply(
    deps: &RevenueDeps,
    tx: &mut Tx,
    merge: &OrganizationMerge,
) -> Result<bool, HandlerError> {
    // The merge's moves and its undo never run at the same time; a merge the Directory has undone
    // is never applied (Revenue was off through both, and its restore found nothing).
    crate::unmerged::lock_merge(tx, merge.record)
        .await
        .map_err(retryable)?;
    if let Some(reads) = &deps.directory_reads
        && reads
            .merge_undone(
                &Ctx::system(CRM_MERGED_CONSUMER, deps.clock.clone()),
                merge.record,
            )
            .await
            .map_err(retryable)?
            .is_some()
    {
        return Ok(false);
    }
    let (target_id, target_key, name) = survivor(deps, tx, merge).await?;
    if target_id == merge.from_id {
        return Ok(false);
    }
    repoint(deps, tx, merge, target_id, &target_key, name)
        .await
        .map_err(retryable)
}

impl EventHandler for CrmMerged {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if event.event_type != ORGANIZATION_MERGED {
                return Ok(());
            }
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the directory merge event version is unknown",
                ));
            }
            let p: EntityMergedV1 =
                serde_json::from_value(event.payload.clone()).map_err(|_| {
                    HandlerError::permanent("the directory merge event does not decode")
                })?;
            let deps = self
                .0
                .get()
                .ok_or_else(|| HandlerError::retryable("revenue is not wired yet"))?;
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            if !crate::fence::dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(retryable)?
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            let merge = OrganizationMerge {
                record: p.merge_record_id,
                from_id: p.from_id,
                from_ref: p.from_ref,
                into_id: p.into_id,
                into_ref: p.into_ref,
            };
            apply(deps, &mut tx, &merge).await?;
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}

/// One row of `revenue.merge_move`.
struct Moved<'a> {
    record: Uuid,
    table: &'static str,
    row_id: String,
    customer: Option<(Uuid, &'a str)>,
    entities: [Uuid; 2],
    action: &'static str,
    before: Value,
    after: Option<Value>,
}

/// Logs a moved row; a second log of the same row for the same merge record changes nothing.
async fn log_move(tx: &mut Tx, m: &Moved<'_>) -> Result<(), RevenueError> {
    sqlx::query(
        "INSERT INTO revenue.merge_move
           (merge_record_id, table_name, row_id, source_id, stripe_customer_id, entity_ids,
            action, before, after)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
         ON CONFLICT (merge_record_id, table_name, row_id) DO NOTHING",
    )
    .bind(m.record)
    .bind(m.table)
    .bind(&m.row_id)
    .bind(m.customer.map(|c| c.0))
    .bind(m.customer.map(|c| c.1))
    .bind(m.entities.as_slice())
    .bind(m.action)
    .bind(&m.before)
    .bind(&m.after)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(())
}

async fn repoint(
    deps: &RevenueDeps,
    tx: &mut Tx,
    p: &OrganizationMerge,
    target_id: Uuid,
    target_key: &str,
    target_name: Option<String>,
) -> Result<bool, RevenueError> {
    let entities = [p.from_id, p.into_id];
    let mut moved = false;
    let customers: Vec<(Uuid, String, String, String)> = sqlx::query_as(
        "SELECT l.source_id, s.key, s.warehouse_id, l.stripe_customer_id
         FROM revenue.customer_link l JOIN revenue.source s ON s.id = l.source_id
         WHERE l.company_id = $1 AND l.valid_to IS NULL ORDER BY l.source_id, l.stripe_customer_id",
    )
    .bind(p.from_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    for (source_id, key, warehouse_id, customer) in customers {
        let source = LinkSource {
            id: source_id,
            key,
            warehouse_id,
        };
        lock_customer(tx, source_id, &customer).await?;
        let Some(cur) = current_link(tx, source_id, &customer, true).await? else {
            continue;
        };
        let mut sides = cur.sides();
        let Some(company) = sides.company.take().filter(|c| c.id == p.from_id) else {
            continue;
        };
        let before = json!({"company_id": company.id, "company_key": company.key, "current": true});
        sides.company = Some(CompanySide {
            id: target_id,
            key: target_key.to_owned(),
            ..company
        });
        let changed = replace_link(
            deps,
            tx,
            &source,
            &customer,
            &sides,
            &Provenance {
                created_by: None,
                via: "crm_merge",
                evidence: json!({"merge_record": p.record, "from": p.from_ref}),
            },
        )
        .await?;
        if changed.is_some() {
            let new_row: Option<Uuid> = sqlx::query_scalar(
                "SELECT id FROM revenue.customer_link
                 WHERE source_id = $1 AND stripe_customer_id = $2 AND valid_to IS NULL",
            )
            .bind(source_id)
            .bind(&customer)
            .fetch_optional(&mut **tx)
            .await
            .map_err(unavailable)?;
            log_move(
                tx,
                &Moved {
                    record: p.record,
                    table: "customer_link",
                    row_id: cur.id.to_string(),
                    customer: Some((source_id, &customer)),
                    entities,
                    action: "repointed",
                    before,
                    after: Some(json!({
                        "link_id": new_row,
                        "company_id": target_id,
                        "company_key": target_key,
                    })),
                },
            )
            .await?;
            moved = true;
        }
    }
    let accounts = sqlx::query(
        "SELECT account_ref, company_key FROM revenue.account_company
         WHERE company_id = $1 ORDER BY account_ref FOR UPDATE",
    )
    .bind(p.from_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    for row in &accounts {
        let account: String = row.try_get("account_ref").map_err(unavailable)?;
        let old_key: String = row.try_get("company_key").map_err(unavailable)?;
        sqlx::query(
            "UPDATE revenue.account_company SET company_id = $2, company_key = $3, updated_at = $4
             WHERE account_ref = $1",
        )
        .bind(&account)
        .bind(target_id)
        .bind(target_key)
        .bind(deps.clock.now())
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        log_move(
            tx,
            &Moved {
                record: p.record,
                table: "account_company",
                row_id: account,
                customer: None,
                entities,
                action: "repointed",
                before: json!({"company_id": p.from_id, "company_key": old_key}),
                after: Some(json!({"company_id": target_id, "company_key": target_key})),
            },
        )
        .await?;
        moved = true;
    }
    // Open candidates naming the loser: dropped where the customer already has one for the
    // survivor, moved otherwise.
    let duplicates = sqlx::query(
        "SELECT f.id, f.source_id, f.stripe_customer_id, f.company_key, f.reason,
                f.score::float8 AS score, f.status, f.created_at
         FROM revenue.link_suggestion f
         WHERE f.company_id = $1 AND f.status = 'open'
           AND EXISTS (SELECT 1 FROM revenue.link_suggestion t
                       WHERE t.source_id = f.source_id AND t.stripe_customer_id = f.stripe_customer_id
                         AND t.company_id = $2)
         ORDER BY f.id FOR UPDATE OF f",
    )
    .bind(p.from_id)
    .bind(target_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    for row in &duplicates {
        let id: Uuid = row.try_get("id").map_err(unavailable)?;
        let source_id: Uuid = row.try_get("source_id").map_err(unavailable)?;
        let customer: String = row.try_get("stripe_customer_id").map_err(unavailable)?;
        let created: wrapt_core::Timestamp = row.try_get("created_at").map_err(unavailable)?;
        let before = json!({
            "source_id": source_id,
            "company_id": p.from_id,
            "company_key": row.try_get::<String, _>("company_key").map_err(unavailable)?,
            "reason": row.try_get::<String, _>("reason").map_err(unavailable)?,
            "score": row.try_get::<Option<f64>, _>("score").map_err(unavailable)?,
            "status": row.try_get::<String, _>("status").map_err(unavailable)?,
            "created_at": created,
        });
        sqlx::query("DELETE FROM revenue.link_suggestion WHERE id = $1")
            .bind(id)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        log_move(
            tx,
            &Moved {
                record: p.record,
                table: "link_suggestion",
                row_id: id.to_string(),
                customer: Some((source_id, &customer)),
                entities,
                action: "deleted",
                before,
                after: None,
            },
        )
        .await?;
        moved = true;
    }
    let name = target_name.unwrap_or_else(|| target_key.to_owned());
    let candidates = sqlx::query(
        "SELECT id, source_id, stripe_customer_id, company_key FROM revenue.link_suggestion
         WHERE company_id = $1 AND status = 'open' ORDER BY id FOR UPDATE",
    )
    .bind(p.from_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    for row in &candidates {
        let id: Uuid = row.try_get("id").map_err(unavailable)?;
        let source_id: Uuid = row.try_get("source_id").map_err(unavailable)?;
        let customer: String = row.try_get("stripe_customer_id").map_err(unavailable)?;
        let old_key: String = row.try_get("company_key").map_err(unavailable)?;
        sqlx::query(
            "UPDATE revenue.link_suggestion SET company_id = $2, company_key = $3, company_name = $4
             WHERE id = $1",
        )
        .bind(id)
        .bind(target_id)
        .bind(target_key)
        .bind(&name)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        log_move(
            tx,
            &Moved {
                record: p.record,
                table: "link_suggestion",
                row_id: id.to_string(),
                customer: Some((source_id, &customer)),
                entities,
                action: "repointed",
                before: json!({"company_id": p.from_id, "company_key": old_key}),
                after: Some(json!({"company_id": target_id, "company_key": target_key})),
            },
        )
        .await?;
        moved = true;
    }
    Ok(moved)
}

// --------------------------------------------------------------------------- the reconciler

/// What a run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirectoryMergedProgress {
    /// Merge records looked at.
    pub seen: u64,
    /// Organization merges whose moves this run applied.
    pub applied: u64,
}

/// Pages the Directory's merge records and applies the moves of the organization merges Revenue
/// has not applied. Cheap to clone.
#[derive(Clone)]
pub struct DirectoryMergedReconciler {
    deps: RevenueDeps,
    reads: Arc<dyn DirectoryReads>,
}

impl std::fmt::Debug for DirectoryMergedReconciler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryMergedReconciler")
            .finish_non_exhaustive()
    }
}

fn failed(error: impl std::fmt::Display) -> String {
    tracing::warn!(%error, "the revenue directory merge reconciler failed a batch");
    "the application of a batch of directory merges failed".to_owned()
}

impl DirectoryMergedReconciler {
    /// A reconciler over Revenue's dependencies and the Directory's reads.
    #[must_use]
    pub const fn new(deps: RevenueDeps, reads: Arc<dyn DirectoryReads>) -> Self {
        Self { deps, reads }
    }

    /// Reads the watermark, backed off by [`OVERLAP`].
    async fn watermark(&self, cx: &Ctx) -> Result<Option<MergeWatermark>, String> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(failed)?;
        let row = sqlx::query(
            "SELECT after_at, after_id FROM revenue.directory_merged_state WHERE name = $1",
        )
        .bind(STATE)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed)?;
        let _ = tx.rollback().await;
        let Some(row) = row else { return Ok(None) };
        let at: Option<wrapt_core::Timestamp> = row.try_get("after_at").map_err(failed)?;
        Ok(at.and_then(|at| {
            at.as_jiff()
                .checked_sub(jiff::SignedDuration::try_from(OVERLAP).ok()?)
                .ok()
                .map(|t| MergeWatermark {
                    at: wrapt_core::Timestamp::from_jiff(t),
                    id: Uuid::nil(),
                })
        }))
    }

    /// Applies the moves of every organization merge the Directory recorded since the stored
    /// watermark, `batch` records per transaction (0 means [`BATCH`]), and stores the new
    /// watermark with each batch.
    ///
    /// # Errors
    /// A storage or Directory failure, to retry; the batches committed before it stay.
    pub async fn run(&self, cx: &Ctx, batch: usize) -> Result<DirectoryMergedProgress, String> {
        let size = if batch == 0 { BATCH } else { batch };
        let limit = i64::try_from(size).map_err(failed)?;
        let mut progress = DirectoryMergedProgress::default();
        let mut after = self.watermark(cx).await?;
        loop {
            let page = self
                .reads
                .merges_since(cx, after, limit)
                .await
                .map_err(failed)?;
            let Some(last) = page.last().map(MergeMirror::watermark) else {
                return Ok(progress);
            };
            let applied = self.apply_page(cx, &page, last).await?;
            progress.seen += u64::try_from(page.len()).map_err(failed)?;
            progress.applied += applied;
            after = Some(last);
            if page.len() < size {
                return Ok(progress);
            }
        }
    }

    /// The keys of the two organizations of a merge, from their numbers in the Directory.
    async fn keys(
        &self,
        cx: &Ctx,
        merge: &MergeMirror,
    ) -> Result<Option<(String, String)>, String> {
        let rows = self
            .reads
            .organizations(cx, &[merge.from_id, merge.into_id])
            .await
            .map_err(failed)?;
        let key = |id: Uuid| {
            rows.iter()
                .find(|o| o.row.id == id)
                .map(|o| format!("C-{}", o.row.number))
        };
        Ok(key(merge.from_id).zip(key(merge.into_id)))
    }

    /// One transaction: applies the moves of the organization merges of `page` and stores `last`
    /// as the watermark. A fence set by a purge in progress stops the run.
    async fn apply_page(
        &self,
        cx: &Ctx,
        page: &[MergeMirror],
        last: MergeWatermark,
    ) -> Result<u64, String> {
        let mut merges = Vec::new();
        for merge in page.iter().filter(|m| m.entity == EntityKind::Organization) {
            if let Some((from_ref, into_ref)) = self.keys(cx, merge).await? {
                merges.push(OrganizationMerge {
                    record: merge.id,
                    from_id: merge.from_id,
                    from_ref,
                    into_id: merge.into_id,
                    into_ref,
                });
            }
        }
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(failed)?;
        if crate::fence::is_set(&mut tx).await.map_err(failed)? {
            return Err("the revenue purge fence is set".to_owned());
        }
        let mut applied = 0u64;
        for merge in &merges {
            let done = apply(&self.deps, &mut tx, merge)
                .await
                .map_err(|error| failed(format!("{error:?}")))?;
            applied += u64::from(done);
        }
        sqlx::query(
            "INSERT INTO revenue.directory_merged_state (name, after_at, after_id)
             VALUES ($1, $2, $3) ON CONFLICT (name) DO UPDATE SET
             after_at = EXCLUDED.after_at, after_id = EXCLUDED.after_id, updated_at = now()",
        )
        .bind(STATE)
        .bind(last.at)
        .bind(last.id)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
        tx.commit().await.map_err(failed)?;
        Ok(applied)
    }
}

struct Reconcile {
    job: DirectoryMergedReconciler,
}

impl JobHandler for Reconcile {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            if cx.cancelled().is_cancelled() {
                return Err(JobError::Cancelled);
            }
            let system = Ctx::system(DIRECTORY_MERGED_RECONCILE, self.job.deps.clock.clone());
            match self.job.run(&system, 0).await {
                Ok(p) => {
                    if p.applied > 0 {
                        tracing::info!(applied = p.applied, "revenue applied directory merges");
                    }
                    Ok(())
                }
                Err(message) => Err(JobError::retryable(message)),
            }
        })
    }
}

/// The `revenue.directory_merged_reconcile` kind and its handler (idempotent; a retry continues
/// from the last committed watermark).
#[must_use]
pub fn directory_merged_reconcile_job(
    deps: RevenueDeps,
    reads: Arc<dyn DirectoryReads>,
) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: DIRECTORY_MERGED_RECONCILE,
            queue: "maintenance",
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Reconcile {
            job: DirectoryMergedReconciler::new(deps, reads),
        }),
    )
}

/// Every five minutes. A missed fire runs once, a running job is not doubled.
#[must_use]
pub fn directory_merged_reconcile_schedule() -> StaticSchedule {
    StaticSchedule {
        name: DIRECTORY_MERGED_RECONCILE,
        cron: "*/5 * * * *",
        timezone: "UTC",
        kind: DIRECTORY_MERGED_RECONCILE,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

/// Asks for a reconciliation now: the composition calls it when Revenue is enabled, so merges
/// made while it was off (and whose events retention may have trimmed) are applied at once
/// instead of at the next scheduled run. The job stays held until the gate opens.
///
/// # Errors
/// A database or job failure, as text.
pub async fn request_directory_merged(
    deps: &RevenueDeps,
    cx: &Ctx,
    started: wrapt_core::Timestamp,
) -> Result<(), String> {
    let jobs = deps.jobs.get().ok_or("the jobs are not bound")?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(failed)?;
    if crate::fence::is_set(&mut tx).await.map_err(failed)? {
        return Ok(());
    }
    jobs.enqueue(
        &mut tx,
        JobDraft::new(DIRECTORY_MERGED_RECONCILE, &json!({}))
            .unique_key(&format!("merged:{started}")),
    )
    .await
    .map_err(|e| failed(format!("{e:?}")))?;
    tx.commit().await.map_err(failed)?;
    Ok(())
}
