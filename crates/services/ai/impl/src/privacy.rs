//! The AI service's C15 privacy handler and registry entry (ADR-0019, plan D11 "ai").
//!
//! `ai.call` and `ai.batch` hold ids and metadata only: user ids (who asked, on whose behalf),
//! the route, model, outcome and entity references. The prompt and response bodies live in the
//! `llm-logs` bucket, whose lifecycle rule deletes them after 30 days. Erasure therefore keeps
//! the records and says why; the retention rule `ai.call_records` deletes them after its horizon (30 days by default,
//! `retention.ai_call_days`, 0 keeps) through the sweeper, except calls that belong to a batch
//! still being collected. Before a day's calls go, the day's totals (calls, failures, tokens and
//! web searches per route, model and actor type, no person ids) are written to `ai.call_day` and
//! kept; a call is deleted only when its UTC day has a `ai.call_day_done` row.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_db::{Db, Tx};
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Retention, RetentionRule, SubjectIdentifiers,
};

use crate::SCHEMA;

/// The module name of the entry.
pub const MODULE: &str = "ai";

const CALL: &str = "ai.call";
const BATCH: &str = "ai.batch";

/// The most calls one delete statement removes.
const BATCH_ROWS: i64 = 5_000;
/// The most delete rounds per run (a daily run catches up over several days).
const MAX_ROUNDS: usize = 200;
/// The most days one run summarises.
const MAX_DAYS_PER_RUN: i64 = 400;

/// Why erasure keeps the call records.
const RETAINED: &str = "call records hold ids only; bodies expire after 30 days";

/// The AI registry entry: every table of the `ai` schema, the retention rules and the handler.
#[must_use]
pub fn privacy_entry(handler: Arc<AiPrivacy>, call_days: u32) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .phase(Phase::Source)
        .category(CategoryUse::new(
            Category::Staff,
            "Account for model calls: who asked, on whose behalf, route, model, outcome and the entities involved (ids only)",
            LegalBasis::LegitimateInterest,
            &["ai.call", "ai.batch", "ai.batch_item"],
        ))
        .category(CategoryUse::new(
            Category::LlmLogs,
            "Debug and audit model calls: prompt and response bodies in the llm-logs bucket",
            LegalBasis::LegitimateInterest,
            &["llm-logs/calls/"],
        ))
        .not_personal(&["ai.rate_gate", "ai.call_day", "ai.call_day_done"])
        .rule(RetentionRule::new(
            "ai.call_records",
            Category::Staff,
            "call records (daily totals per route, model and actor type are kept), finished batches and their items",
            Retention::days_or_keep(call_days),
            Enforcement::Sweeper,
        ))
        .rule(
            RetentionRule::new(
                "ai.llm_logs",
                Category::LlmLogs,
                "prompt and response bodies (object storage)",
                Retention::Days(30),
                Enforcement::StorageLifecycle("llm-logs bucket lifecycle"),
            )
            .hold_exempt("the bodies belong to no entity"),
        )
        .handler(handler)
}

/// The privacy operations of the AI service.
#[derive(Clone)]
pub struct AiPrivacy {
    db: Db,
}

impl std::fmt::Debug for AiPrivacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiPrivacy").finish_non_exhaustive()
    }
}

fn db(error: impl std::fmt::Display) -> PrivacyError {
    PrivacyError::Unavailable(error.to_string())
}

fn count(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

fn texts(ids: &[Uuid]) -> Vec<String> {
    ids.iter().map(Uuid::to_string).collect()
}

impl AiPrivacy {
    /// The handler over the service's database.
    #[must_use]
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// Step 1 of the call expiry: writes the daily summary of every whole UTC day that ends at or
    /// before `cutoff`, has calls and is not in the ledger yet. One transaction per day holds its
    /// `ai.call_day` rows and its `ai.call_day_done` row, so a day is counted once and a day with
    /// a ledger row is complete. At most [`MAX_DAYS_PER_RUN`] days per run; the next run goes on.
    ///
    /// # Errors
    /// `Forbidden` for a non-system caller, `Unavailable` on a database error.
    pub async fn summarise_days(
        &self,
        cx: &PrivacyCtx,
        cutoff: Timestamp,
    ) -> Result<u64, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let pending: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT to_char(c.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD') AS d FROM ai.call c \
             WHERE c.created_at < date_trunc('day', $1 AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' \
             AND NOT EXISTS (SELECT 1 FROM ai.call_day_done x WHERE x.day = (c.created_at AT TIME ZONE 'UTC')::date) \
             ORDER BY d LIMIT $2",
        )
        .bind(cutoff)
        .bind(MAX_DAYS_PER_RUN)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        tx.rollback().await.map_err(db)?;
        let mut summarised = 0;
        for day in pending {
            let mut tx = self.begin(cx).await?;
            // The ledger row first: a concurrent run that got there already makes this a no-op.
            let fresh = sqlx::query(
                "INSERT INTO ai.call_day_done (day, summarised_at) VALUES ($1::text::date, $2) \
                 ON CONFLICT (day) DO NOTHING",
            )
            .bind(&day)
            .bind(cx.ctx.now())
            .execute(&mut *tx)
            .await
            .map_err(db)?
            .rows_affected();
            if fresh > 0 {
                sqlx::query(
                    "INSERT INTO ai.call_day (day, route, model, actor_type, calls, failed, input_tokens, \
                        output_tokens, cache_read_tokens, cache_creation_tokens, web_search_requests, \
                        latency_ms_sum, summarised_at) \
                     SELECT $1::text::date, route, model, COALESCE(actor->>'type', 'unknown'), count(*), \
                        count(*) FILTER (WHERE outcome NOT IN ('succeeded', 'pending')), \
                        sum(input_tokens), sum(output_tokens), sum(cache_read_tokens), \
                        sum(cache_creation_tokens), sum(web_search_requests), \
                        COALESCE(sum(latency_ms), 0), $2 \
                     FROM ai.call \
                     WHERE (created_at AT TIME ZONE 'UTC')::date = $1::text::date \
                     GROUP BY route, model, COALESCE(actor->>'type', 'unknown')",
                )
                .bind(&day)
                .bind(cx.ctx.now())
                .execute(&mut *tx)
                .await
                .map_err(db)?;
                summarised += 1;
            }
            tx.commit().await.map_err(db)?;
        }
        Ok(summarised)
    }

    /// Step 2 of the call expiry: deletes calls older than `cutoff` whose UTC day has a
    /// `call_day_done` row, in short transactions of at most [`BATCH_ROWS`] calls. A call of an
    /// unsummarised day, one a batch item points at and one of an unfinished batch stay.
    ///
    /// # Errors
    /// `Forbidden` for a non-system caller, `Unavailable` on a database error.
    pub async fn delete_summarised_calls(
        &self,
        cx: &PrivacyCtx,
        cutoff: Timestamp,
    ) -> Result<u64, PrivacyError> {
        let mut deleted = 0;
        for _ in 0..MAX_ROUNDS {
            let mut tx = self.begin(cx).await?;
            let n = sqlx::query(
                "DELETE FROM ai.call WHERE id IN (SELECT c.id FROM ai.call c WHERE c.created_at < $1 \
                 AND EXISTS (SELECT 1 FROM ai.call_day_done x WHERE x.day = (c.created_at AT TIME ZONE 'UTC')::date) \
                 AND NOT EXISTS (SELECT 1 FROM ai.batch_item i WHERE i.ai_call_id = c.id) \
                 AND (c.batch_id IS NULL OR NOT EXISTS (SELECT 1 FROM ai.batch b WHERE b.id = c.batch_id)) \
                 LIMIT $2 FOR UPDATE OF c SKIP LOCKED)",
            )
            .bind(cutoff)
            .bind(BATCH_ROWS)
            .execute(&mut *tx)
            .await
            .map_err(db)?
            .rows_affected();
            tx.commit().await.map_err(db)?;
            deleted += n;
            if n < u64::try_from(BATCH_ROWS).unwrap_or(0) {
                break;
            }
        }
        Ok(deleted)
    }

    async fn begin(&self, cx: &PrivacyCtx) -> Result<Tx, PrivacyError> {
        if !cx.ctx.principal().is_system() {
            return Err(PrivacyError::Forbidden);
        }
        Tx::begin(&self.db, SCHEMA, &cx.ctx).await.map_err(db)
    }
}

#[derive(sqlx::FromRow)]
struct CallRow {
    id: Uuid,
    route: String,
    model: String,
    outcome: String,
    kind: String,
    created_at: Timestamp,
    finished_at: Option<Timestamp>,
    subject_ref: Option<String>,
    run_ref: Option<String>,
    thread_ref: Option<String>,
    input_refs: Vec<String>,
    batch_id: Option<String>,
    on_behalf_of: Uuid,
}

#[derive(sqlx::FromRow)]
struct BatchRow {
    id: String,
    route: String,
    model: String,
    item_count: i64,
    created_at: Timestamp,
    collected_at: Option<Timestamp>,
    on_behalf_of: Uuid,
}

#[async_trait]
impl PrivacyHandler for AiPrivacy {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let (behalf, actor): (i64, i64) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE on_behalf_of = ANY($1)), \
                    count(*) FILTER (WHERE NOT (on_behalf_of = ANY($1)) AND actor->>'user_id' = ANY($2)) \
             FROM ai.call",
        )
        .bind(&s.user_ids)
        .bind(texts(&s.user_ids))
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        let (b_behalf, b_actor): (i64, i64) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE on_behalf_of = ANY($1)), \
                    count(*) FILTER (WHERE NOT (on_behalf_of = ANY($1)) AND actor->>'user_id' = ANY($2)) \
             FROM ai.batch",
        )
        .bind(&s.user_ids)
        .bind(texts(&s.user_ids))
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        tx.rollback().await.map_err(db)?;
        let mut out = Vec::new();
        for (store, relation, n) in [
            (CALL, "on_behalf_of", behalf),
            (CALL, "actor", actor),
            (BATCH, "on_behalf_of", b_behalf),
            (BATCH, "actor", b_actor),
        ] {
            if n > 0 {
                out.push(Finding {
                    store: store.to_owned(),
                    relation: relation.to_owned(),
                    count: count(n),
                });
            }
        }
        Ok(out)
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let calls: Vec<CallRow> = sqlx::query_as(
            "SELECT id, route, model, outcome, kind, created_at, finished_at, subject_ref, run_ref, \
                    thread_ref, input_refs, batch_id, on_behalf_of \
             FROM ai.call WHERE on_behalf_of = ANY($1) OR actor->>'user_id' = ANY($2) \
             ORDER BY created_at, id",
        )
        .bind(&s.user_ids)
        .bind(texts(&s.user_ids))
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        let batches: Vec<BatchRow> = sqlx::query_as(
            "SELECT id, route, model, item_count, created_at, collected_at, on_behalf_of \
             FROM ai.batch WHERE on_behalf_of = ANY($1) OR actor->>'user_id' = ANY($2) \
             ORDER BY created_at, id",
        )
        .bind(&s.user_ids)
        .bind(texts(&s.user_ids))
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        tx.rollback().await.map_err(db)?;
        // Metadata only: no prompt, response, actor object or provider request id.
        let mut bundle = ExportBundle::new(MODULE);
        if !calls.is_empty() {
            bundle.sections.push(ExportSection {
                store: CALL.to_owned(),
                rows: calls
                    .into_iter()
                    .map(|c| ExportRow {
                        acl: None,
                        data: json!({
                            "id": c.id,
                            "route": c.route,
                            "model": c.model,
                            "status": c.outcome,
                            "kind": c.kind,
                            "created_at": c.created_at,
                            "finished_at": c.finished_at,
                            "subject_ref": c.subject_ref,
                            "run_ref": c.run_ref,
                            "thread_ref": c.thread_ref,
                            "input_refs": c.input_refs,
                            "batch_id": c.batch_id,
                            "on_behalf_of": c.on_behalf_of,
                        }),
                    })
                    .collect(),
            });
        }
        if !batches.is_empty() {
            bundle.sections.push(ExportSection {
                store: BATCH.to_owned(),
                rows: batches
                    .into_iter()
                    .map(|b| ExportRow {
                        acl: None,
                        data: json!({
                            "id": b.id,
                            "route": b.route,
                            "model": b.model,
                            "item_count": b.item_count,
                            "created_at": b.created_at,
                            "collected_at": b.collected_at,
                            "on_behalf_of": b.on_behalf_of,
                        }),
                    })
                    .collect(),
            });
        }
        Ok(bundle)
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        _mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        let found = self.find(cx, s).await?;
        let mut report = EraseReport::new();
        for store in [CALL, BATCH] {
            let n: u64 = found
                .iter()
                .filter(|f| f.store == store)
                .map(|f| f.count)
                .sum();
            if n > 0 {
                report.add(
                    store,
                    EraseAction::Retained {
                        reason: RETAINED.to_owned(),
                    },
                    n,
                );
            }
        }
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        let mut report = ExpireReport::new();
        if let Some(cutoff) = cutoffs.cutoff("ai.call_records") {
            // The daily totals are written before any call row is deleted: the delete requires
            // the day's ledger row, so the order holds even if a step is skipped or fails.
            self.summarise_days(cx, cutoff).await?;
            let mut tx = self.begin(cx).await?;
            // Finished batches go with their items first, so the calls they pointed at are free.
            let items = sqlx::query(
                "DELETE FROM ai.batch_item WHERE batch_id IN \
                 (SELECT id FROM ai.batch WHERE collected_at IS NOT NULL AND created_at < $1)",
            )
            .bind(cutoff)
            .execute(&mut *tx)
            .await
            .map_err(db)?
            .rows_affected();
            let batches = sqlx::query(
                "DELETE FROM ai.batch WHERE collected_at IS NOT NULL AND created_at < $1",
            )
            .bind(cutoff)
            .execute(&mut *tx)
            .await
            .map_err(db)?
            .rows_affected();
            tx.commit().await.map_err(db)?;
            let calls = self.delete_summarised_calls(cx, cutoff).await?;
            report.add("ai.call_records", CALL, calls);
            report.add("ai.call_records", BATCH, batches);
            report.add("ai.call_records", "ai.batch_item", items);
        }
        Ok(report)
    }
}
