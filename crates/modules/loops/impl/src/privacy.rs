//! Loops' C15 privacy handler and registry entry (ADR-0019, SV7 plan D3, D5, D6 and D11 "loops").
//!
//! * **Shared records**: loops, versions and runs are kept in both modes and have no own records
//!   of the subject; free text is redacted wherever the subject's identifiers occur: the loop's
//!   `name` (and graph title) and `paused_reason`, a version's `instructions`, a run's `summary`,
//!   `result`, `error_message` and `skip_reason`, every `run_event` payload, and an output's
//!   `preview`, `edit_diff` and `reason`. Redaction bumps a loop's `version` and emits no event
//!   and no activity.
//! * **Legal holds**: rows of a held loop are skipped by `erase` (reported `Retained`) and by
//!   `expire`.
//! * [`PrivacyHandler::expire`] runs `loops.run_transcripts`: `run_event` rows older than the
//!   cutoff are deleted and the text of finished runs and their outputs older than the cutoff is
//!   cleared (the run, its status and its counters stay, they are not a transcript).
//! * `loops.run` deletes finished runs older than the cutoff with their events, outputs and graph
//!   entities; live and unresolved runs, a loop's last run and held loops' runs stay.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_db::Tx;
use wrapt_graph::{EntityAcl, EntityMetaPatch, EntityState, GraphError};
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Redactor, Retention, RetentionRule, RowAcl, RowVisibility,
    SubjectIdentifiers,
};

use crate::{LoopsDeps, PREFIX, RUN_CHILD, SCHEMA};

/// The module name of the entry.
pub const MODULE: &str = "loops";

/// The rule key of the run transcript retention.
pub const TRANSCRIPTS_RULE: &str = "loops.run_transcripts";

/// The rule key of the finished-run retention.
pub const RUN_RULE: &str = "loops.run";

const LOOP: &str = "loops.loop";
const VERSION: &str = "loops.loop_version";
const RUN: &str = "loops.run";
const EVENT: &str = "loops.run_event";
const OUTPUT: &str = "loops.output";

/// Rows rewritten per transaction.
const PAGE: i64 = 200;
/// Rows deleted or cleared per transaction by `expire`.
const EXPIRE_PAGE: i64 = 5_000;
/// `loops.loop.name` holds at most this many characters.
const NAME_CHARS: usize = 200;
/// `loops.loop.paused_reason`, `run.summary` and `run.error_message` hold at most this many
/// characters.
const SHORT_CHARS: usize = 500;
/// `loops.loop_version.instructions` holds at most this many characters.
const INSTRUCTIONS_CHARS: usize = 20_000;
/// `loops.run_event.payload` holds at most this many bytes of JSON text.
const PAYLOAD_BYTES: usize = 65_536;

/// The Loops registry entry: every table of the `loops` schema, the retention rule and the handler.
#[must_use]
pub fn privacy_entry(handler: Arc<LoopsPrivacy>, run_days: u32) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .phase(Phase::Source)
        .category(CategoryUse::new(
            Category::Work,
            "Define repeating work: a loop's name, owner, instructions, inputs, triggers and versions",
            LegalBasis::LegitimateInterest,
            &[LOOP, VERSION, "loops.trigger"],
        ))
        .category(CategoryUse::new(
            Category::AgentTranscripts,
            "Record what each run did: its summary, result, errors, step events, outputs and who requested it",
            LegalBasis::LegitimateInterest,
            &[RUN, EVENT, OUTPUT],
        ))
        .not_personal(&[
            // Fixture name, loop key and version of the demo dataset (OS6f): no personal data.
            "loops.demo_record",
            "loops.processed_event",
            "loops.migration_state",
        ])
        .rule(RetentionRule::new(
            TRANSCRIPTS_RULE,
            Category::AgentTranscripts,
            "run step events, and the summary, result, errors and output previews of finished runs",
            Retention::Months(12),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            RUN_RULE,
            Category::AgentTranscripts,
            "finished runs with their step events, outputs and graph entries",
            // `0` days keeps them: a `Days(0)` default would cut at `now` and delete them all.
            Retention::days_or_keep(run_days),
            Enforcement::Sweeper,
        ))
        .handler(handler)
}

/// Loops' side of the C15 operations.
#[derive(Clone)]
pub struct LoopsPrivacy {
    deps: LoopsDeps,
}

impl std::fmt::Debug for LoopsPrivacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoopsPrivacy").finish_non_exhaustive()
    }
}

fn unavailable(_: impl std::fmt::Debug) -> PrivacyError {
    // The cause can name row content, so it is not repeated.
    PrivacyError::Unavailable("the loops store is unavailable".to_owned())
}

fn authorize(cx: &PrivacyCtx) -> Result<(), PrivacyError> {
    if cx.ctx.principal().is_system() {
        Ok(())
    } else {
        Err(PrivacyError::Forbidden)
    }
}

fn count(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

/// Records `n` held rows of `store` as retained; nothing when `n` is zero.
fn retain(report: &mut EraseReport, store: &str, n: u64) {
    if n > 0 {
        report.add(
            store,
            EraseAction::Retained {
                reason: "legal hold".to_owned(),
            },
            n,
        );
    }
}

/// `text` cut to at most `max` characters.
fn cut_chars(text: String, max: usize) -> String {
    if text.chars().count() <= max {
        text
    } else {
        text.chars().take(max).collect()
    }
}

/// The subject's identifiers as redaction needles plus the `ILIKE` patterns that select
/// candidate rows.
struct Needles {
    redactor: Redactor,
    patterns: Vec<String>,
}

impl Needles {
    fn new(s: &SubjectIdentifiers) -> Result<Self, PrivacyError> {
        let redactor = Redactor::new(&s.normalized())?;
        let patterns = redactor.like_patterns();
        Ok(Self { redactor, patterns })
    }

    fn json(&self, value: &mut Option<Value>) -> bool {
        value
            .as_mut()
            .is_some_and(|value| self.redactor.redact_json(value))
    }

    fn text(&self, value: &mut Option<String>) -> bool {
        let Some(text) = value.as_deref() else {
            return false;
        };
        match self.redactor.redact(text) {
            Some(new) => {
                *value = Some(new);
                true
            }
            None => false,
        }
    }
}

/// What one redaction pass did.
#[derive(Default)]
struct Pass {
    redacted: u64,
    held: u64,
}

/// The ACL an export row carries: the loop's graph entity, with every data class a reader must
/// hold (`EntityAcl::classes`, ADR-0009 multi-class entities). An entity the graph no longer
/// knows is withheld from everyone.
fn acl_of(acls: &HashMap<Uuid, EntityAcl>, loop_id: Uuid) -> RowAcl {
    match acls.get(&loop_id) {
        Some(e) => RowAcl {
            visibility: match e.acl.visibility {
                Visibility::Org => RowVisibility::Org,
                Visibility::Restricted => RowVisibility::Restricted,
            },
            principals: e.acl.principals.clone(),
            data_classes: e.classes.iter().collect(),
            entity_id: Some(loop_id),
        },
        None => RowAcl {
            visibility: RowVisibility::Restricted,
            principals: Vec::new(),
            data_classes: Vec::new(),
            entity_id: Some(loop_id),
        },
    }
}

type OutputText = (Uuid, Uuid, Option<Value>, Option<Value>, Option<String>);

type RunText = (
    Uuid,
    Uuid,
    Option<String>,
    Option<Value>,
    Option<String>,
    Option<String>,
);

impl LoopsPrivacy {
    /// A handler over Loops' platform handles.
    #[must_use]
    pub fn new(deps: LoopsDeps) -> Self {
        Self { deps }
    }

    async fn begin(&self, cx: &PrivacyCtx) -> Result<Tx, PrivacyError> {
        authorize(cx)?;
        Tx::begin(&self.deps.db, SCHEMA, &cx.ctx)
            .await
            .map_err(unavailable)
    }

    async fn redact_loops(&self, cx: &PrivacyCtx, n: &Needles) -> Result<Pass, PrivacyError> {
        let mut pass = Pass::default();
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<(Uuid, String, Option<String>)> = sqlx::query_as(
                "SELECT id, name, paused_reason FROM loops.loop \
                 WHERE id > $2 AND (name ILIKE ANY($1) OR paused_reason ILIKE ANY($1)) \
                 ORDER BY id LIMIT $3 FOR UPDATE",
            )
            .bind(&n.patterns)
            .bind(after)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            let Some(last) = rows.last().map(|r| r.0) else {
                tx.rollback().await.map_err(unavailable)?;
                return Ok(pass);
            };
            for (id, name, reason) in rows {
                let (mut name, mut reason) = (Some(name), reason);
                if !(n.text(&mut name) | n.text(&mut reason)) {
                    continue;
                }
                if cx.holds.is_held(id) {
                    pass.held += 1;
                    continue;
                }
                let name = cut_chars(name.unwrap_or_default(), NAME_CHARS);
                sqlx::query(
                    "UPDATE loops.loop SET name = $2, paused_reason = $3, version = version + 1 \
                     WHERE id = $1",
                )
                .bind(id)
                .bind(&name)
                .bind(reason.map(|r| cut_chars(r, SHORT_CHARS)))
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                // The graph title mirrors the loop's name; an ACL-less patch emits no event.
                match self
                    .deps
                    .graph
                    .update_entity(
                        &mut tx,
                        id,
                        EntityMetaPatch {
                            title: Some(name),
                            ..EntityMetaPatch::default()
                        },
                    )
                    .await
                {
                    Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
                    Err(e) => return Err(unavailable(e)),
                }
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            after = last;
        }
    }

    async fn redact_versions(&self, cx: &PrivacyCtx, n: &Needles) -> Result<Pass, PrivacyError> {
        let mut pass = Pass::default();
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
                "SELECT id, loop_id, instructions FROM loops.loop_version \
                 WHERE id > $2 AND instructions ILIKE ANY($1) ORDER BY id LIMIT $3 FOR UPDATE",
            )
            .bind(&n.patterns)
            .bind(after)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            let Some(last) = rows.last().map(|r| r.0) else {
                tx.rollback().await.map_err(unavailable)?;
                return Ok(pass);
            };
            for (id, loop_id, text) in rows {
                let mut text = Some(text);
                if !n.text(&mut text) {
                    continue;
                }
                if cx.holds.is_held(loop_id) {
                    pass.held += 1;
                    continue;
                }
                sqlx::query("UPDATE loops.loop_version SET instructions = $2 WHERE id = $1")
                    .bind(id)
                    .bind(cut_chars(text.unwrap_or_default(), INSTRUCTIONS_CHARS))
                    .execute(&mut *tx)
                    .await
                    .map_err(unavailable)?;
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            after = last;
        }
    }

    async fn redact_runs(&self, cx: &PrivacyCtx, n: &Needles) -> Result<Pass, PrivacyError> {
        let mut pass = Pass::default();
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<RunText> = sqlx::query_as(
                "SELECT id, loop_id, summary, result, error_message, skip_reason FROM loops.run \
                 WHERE id > $2 AND (summary ILIKE ANY($1) OR result::text ILIKE ANY($1) \
                     OR error_message ILIKE ANY($1) OR skip_reason ILIKE ANY($1)) \
                 ORDER BY id LIMIT $3 FOR UPDATE",
            )
            .bind(&n.patterns)
            .bind(after)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            let Some(last) = rows.last().map(|r| r.0) else {
                tx.rollback().await.map_err(unavailable)?;
                return Ok(pass);
            };
            for (id, loop_id, mut summary, mut result, mut error, mut skip) in rows {
                let changed = n.text(&mut summary)
                    | n.json(&mut result)
                    | n.text(&mut error)
                    | n.text(&mut skip);
                if !changed {
                    continue;
                }
                if cx.holds.is_held(loop_id) {
                    pass.held += 1;
                    continue;
                }
                sqlx::query(
                    "UPDATE loops.run SET summary = $2, result = $3, error_message = $4, \
                     skip_reason = $5 WHERE id = $1",
                )
                .bind(id)
                .bind(summary.map(|s| cut_chars(s, SHORT_CHARS)))
                .bind(result)
                .bind(error.map(|e| cut_chars(e, SHORT_CHARS)))
                .bind(skip)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            after = last;
        }
    }

    async fn redact_events(&self, cx: &PrivacyCtx, n: &Needles) -> Result<Pass, PrivacyError> {
        let mut pass = Pass::default();
        let (mut after, mut after_seq) = (Uuid::nil(), -1_i64);
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<(Uuid, i64, Uuid, Value)> = sqlx::query_as(
                "SELECT e.run_id, e.seq, r.loop_id, e.payload FROM loops.run_event e \
                 JOIN loops.run r ON r.id = e.run_id \
                 WHERE (e.run_id, e.seq) > ($2, $3) AND e.payload::text ILIKE ANY($1) \
                 ORDER BY e.run_id, e.seq LIMIT $4 FOR UPDATE OF e",
            )
            .bind(&n.patterns)
            .bind(after)
            .bind(after_seq)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            let Some(&(last, last_seq, ..)) = rows.last() else {
                tx.rollback().await.map_err(unavailable)?;
                return Ok(pass);
            };
            for (run, seq, loop_id, payload) in rows {
                let mut payload = Some(payload);
                if !n.json(&mut payload) {
                    continue;
                }
                if cx.holds.is_held(loop_id) {
                    pass.held += 1;
                    continue;
                }
                let payload = payload.unwrap_or(Value::Null);
                if payload.to_string().len() > PAYLOAD_BYTES {
                    return Err(PrivacyError::Invalid(
                        "a redacted run event no longer fits its limit".to_owned(),
                    ));
                }
                sqlx::query(
                    "UPDATE loops.run_event SET payload = $3 WHERE run_id = $1 AND seq = $2",
                )
                .bind(run)
                .bind(seq)
                .bind(payload)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            (after, after_seq) = (last, last_seq);
        }
    }

    async fn redact_outputs(&self, cx: &PrivacyCtx, n: &Needles) -> Result<Pass, PrivacyError> {
        let mut pass = Pass::default();
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<OutputText> = sqlx::query_as(
                "SELECT o.id, r.loop_id, o.preview, o.edit_diff, o.reason FROM loops.output o \
                     JOIN loops.run r ON r.id = o.run_id \
                     WHERE o.id > $2 AND (o.preview::text ILIKE ANY($1) \
                         OR o.edit_diff::text ILIKE ANY($1) OR o.reason ILIKE ANY($1)) \
                     ORDER BY o.id LIMIT $3 FOR UPDATE OF o",
            )
            .bind(&n.patterns)
            .bind(after)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            let Some(last) = rows.last().map(|r| r.0) else {
                tx.rollback().await.map_err(unavailable)?;
                return Ok(pass);
            };
            for (id, loop_id, mut preview, mut diff, mut reason) in rows {
                let changed = n.json(&mut preview) | n.json(&mut diff) | n.text(&mut reason);
                if !changed {
                    continue;
                }
                if cx.holds.is_held(loop_id) {
                    pass.held += 1;
                    continue;
                }
                sqlx::query(
                    "UPDATE loops.output SET preview = $2, edit_diff = $3, reason = $4 \
                     WHERE id = $1",
                )
                .bind(id)
                .bind(preview)
                .bind(diff)
                .bind(reason)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            after = last;
        }
    }

    /// Runs `sql` (a statement with `$1` cutoff, `$2` held loop and run ids and `$3` page size) in pages
    /// until a page changes fewer rows than the page size; returns the total.
    async fn page_until_done(
        &self,
        cx: &PrivacyCtx,
        sql: &str,
        before: wrapt_core::Timestamp,
        cutoffs: &Cutoffs,
    ) -> Result<u64, PrivacyError> {
        let held: Vec<Uuid> = cutoffs.holds.iter().collect();
        let mut total = 0;
        loop {
            let mut tx = self.begin(cx).await?;
            let n = sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
                .bind(before)
                .bind(&held)
                .bind(EXPIRE_PAGE)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?
                .rows_affected();
            tx.commit().await.map_err(unavailable)?;
            total += n;
            if n < u64::try_from(EXPIRE_PAGE).unwrap_or(u64::MAX) {
                return Ok(total);
            }
        }
    }
}

#[async_trait]
impl PrivacyHandler for LoopsPrivacy {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        let needles = Needles::new(s)?;
        let mut tx = self.begin(cx).await?;
        let row = sqlx::query(
            "SELECT \
             (SELECT count(*) FROM loops.loop WHERE owner_id = ANY($1) OR created_by = ANY($1)), \
             (SELECT count(*) FROM loops.run WHERE requested_by = ANY($1)), \
             (SELECT count(*) FROM loops.output WHERE resolved_by = ANY($1)), \
             (SELECT count(*) FROM loops.loop WHERE name ILIKE ANY($2) OR paused_reason ILIKE ANY($2)), \
             (SELECT count(*) FROM loops.loop_version WHERE instructions ILIKE ANY($2)), \
             (SELECT count(*) FROM loops.run WHERE summary ILIKE ANY($2) OR result::text ILIKE ANY($2) \
                 OR error_message ILIKE ANY($2) OR skip_reason ILIKE ANY($2)), \
             (SELECT count(*) FROM loops.run_event WHERE payload::text ILIKE ANY($2)), \
             (SELECT count(*) FROM loops.output WHERE preview::text ILIKE ANY($2) \
                 OR edit_diff::text ILIKE ANY($2) OR reason ILIKE ANY($2))",
        )
        .bind(&s.user_ids)
        .bind(&needles.patterns)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let mut c = [0_i64; 8];
        for (i, slot) in c.iter_mut().enumerate() {
            *slot = row.try_get(i).map_err(unavailable)?;
        }
        let mut out = Vec::new();
        for (store, relation, n) in [
            (LOOP, "owner", c[0]),
            (RUN, "requested_by", c[1]),
            (OUTPUT, "resolved_by", c[2]),
            (LOOP, "text", c[3]),
            (VERSION, "text", c[4]),
            (RUN, "text", c[5]),
            (EVENT, "text", c[6]),
            (OUTPUT, "text", c[7]),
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
        let loops: Vec<(Uuid, i64, String, String, String, String)> = sqlx::query_as(
            "SELECT id, number, name, status, created_at::text, updated_at::text FROM loops.loop \
             WHERE owner_id = ANY($1) OR created_by = ANY($1) ORDER BY created_at, id",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        // Run metadata only: no summary, result, error text or event.
        let runs: Vec<(
            Uuid,
            i64,
            i64,
            String,
            String,
            String,
            String,
            Option<String>,
        )> = sqlx::query_as(
            "SELECT l.id, l.number, r.number, r.status, r.mode, r.trigger_kind, \
                     r.queued_at::text, r.finished_at::text \
                 FROM loops.run r JOIN loops.loop l ON l.id = r.loop_id \
                 WHERE r.requested_by = ANY($1) ORDER BY r.queued_at, r.id",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let mut ids: Vec<Uuid> = loops
            .iter()
            .map(|l| l.0)
            .chain(runs.iter().map(|r| r.0))
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let acls = self
            .deps
            .graph
            .entity_acl_any(&mut tx, &ids)
            .await
            .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;

        let loop_rows: Vec<ExportRow> = loops
            .into_iter()
            .map(|(id, number, name, status, created, updated)| ExportRow {
                acl: Some(acl_of(&acls, id)),
                data: json!({
                    "ref": format!("{PREFIX}-{number}"),
                    "name": name,
                    "status": status,
                    "created_at": created,
                    "updated_at": updated,
                }),
            })
            .collect();
        let run_rows: Vec<ExportRow> = runs
            .into_iter()
            .map(
                |(loop_id, loop_number, number, status, mode, trigger, queued, finished)| {
                    ExportRow {
                        acl: Some(acl_of(&acls, loop_id)),
                        data: json!({
                            "ref": format!("{PREFIX}-{loop_number}/{RUN_CHILD}-{number}"),
                            "status": status,
                            "mode": mode,
                            "trigger": trigger,
                            "queued_at": queued,
                            "finished_at": finished,
                        }),
                    }
                },
            )
            .collect();
        let mut bundle = ExportBundle::new(MODULE);
        for (store, rows) in [(LOOP, loop_rows), (RUN, run_rows)] {
            if !rows.is_empty() {
                bundle.sections.push(ExportSection {
                    store: store.to_owned(),
                    rows,
                });
            }
        }
        Ok(bundle)
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        _mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        authorize(cx)?;
        let needles = Needles::new(s)?;
        let mut report = EraseReport::new();
        // Loops keeps no record that is only the subject's, so both modes redact the same text.
        for (store, pass) in [
            (LOOP, self.redact_loops(cx, &needles).await?),
            (VERSION, self.redact_versions(cx, &needles).await?),
            (RUN, self.redact_runs(cx, &needles).await?),
            (EVENT, self.redact_events(cx, &needles).await?),
            (OUTPUT, self.redact_outputs(cx, &needles).await?),
        ] {
            report.add(store, EraseAction::Redacted, pass.redacted);
            retain(&mut report, store, pass.held);
        }
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        authorize(cx)?;
        let mut report = ExpireReport::new();
        if let Some(before) = cutoffs.cutoff(TRANSCRIPTS_RULE) {
            self.expire_transcripts(cx, cutoffs, before, &mut report)
                .await?;
        }
        if let Some(before) = cutoffs.cutoff(RUN_RULE) {
            self.expire_runs(cx, cutoffs, before, &mut report).await?;
        }
        Ok(report)
    }
}

impl LoopsPrivacy {
    /// `loops.run_transcripts`: step events deleted, the text of finished runs and outputs cleared.
    async fn expire_transcripts(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
        before: wrapt_core::Timestamp,
        report: &mut ExpireReport,
    ) -> Result<(), PrivacyError> {
        // Step events: deleted. Held loops' runs are skipped throughout.
        let events = self
            .page_until_done(
                cx,
                "DELETE FROM loops.run_event e USING ( \
                     SELECT e.run_id, e.seq FROM loops.run_event e \
                     JOIN loops.run r ON r.id = e.run_id \
                     WHERE e.at < $1 AND NOT (r.loop_id = ANY($2) OR r.id = ANY($2)) LIMIT $3 \
                 ) d WHERE e.run_id = d.run_id AND e.seq = d.seq",
                before,
                cutoffs,
            )
            .await?;
        report.add(TRANSCRIPTS_RULE, EVENT, events);
        // The text of finished runs: cleared, the run itself (status, counters) stays.
        let runs = self
            .page_until_done(
                cx,
                "UPDATE loops.run r SET summary = NULL, result = NULL, error_message = NULL \
                 FROM ( \
                     SELECT id FROM loops.run \
                     WHERE queued_at < $1 AND finished_at IS NOT NULL AND NOT (loop_id = ANY($2) OR id = ANY($2)) \
                         AND (summary IS NOT NULL OR result IS NOT NULL OR error_message IS NOT NULL) \
                     LIMIT $3 \
                 ) d WHERE r.id = d.id",
                before,
                cutoffs,
            )
            .await?;
        report.add(TRANSCRIPTS_RULE, RUN, runs);
        let outputs = self
            .page_until_done(
                cx,
                "UPDATE loops.output o SET preview = NULL, edit_diff = NULL FROM ( \
                     SELECT o.id FROM loops.output o JOIN loops.run r ON r.id = o.run_id \
                     WHERE o.created_at < $1 AND NOT (r.loop_id = ANY($2) OR r.id = ANY($2)) \
                         AND (o.preview IS NOT NULL OR o.edit_diff IS NOT NULL) \
                     LIMIT $3 \
                 ) d WHERE o.id = d.id",
                before,
                cutoffs,
            )
            .await?;
        report.add(TRANSCRIPTS_RULE, OUTPUT, outputs);
        Ok(())
    }

    /// `loops.run`: finished runs queued before `before` are deleted with their events, outputs
    /// and graph entities, in short transactions of at most [`EXPIRE_PAGE`] runs.
    ///
    /// The age is `queued_at`, as for the transcript rule: it is set when the run is admitted
    /// (never NULL, indexed) and a run finishes within its deadline, so it is the run's time to
    /// within a few hours; `finished_at` can be NULL for a run that was skipped or cancelled
    /// while queued. Kept: runs that are not finished (`queued`, `running`, `needs_review`), a run
    /// with a `pending` output or a write in flight (the engine's own "unresolved" test), the
    /// loop's `last_run_id` every run of a held loop and a run held on its own. A run's trigger key is freed with it;
    /// the horizon is far past the event and schedule replay windows that use it.
    async fn expire_runs(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
        before: wrapt_core::Timestamp,
        report: &mut ExpireReport,
    ) -> Result<(), PrivacyError> {
        let held: Vec<Uuid> = cutoffs.holds.iter().collect();
        loop {
            let mut tx = self.begin(cx).await?;
            // Lock the runs with the check: a run cannot become unresolved between the two.
            let ids: Vec<Uuid> = sqlx::query_scalar(
                "SELECT r.id FROM loops.run r \
                 WHERE r.queued_at < $1 \
                   AND r.status IN ('succeeded', 'failed', 'skipped', 'cancelled', 'timed_out', 'test') \
                   AND r.writes_in_flight = 0 \
                   AND NOT (r.loop_id = ANY($2) OR r.id = ANY($2)) \
                   AND NOT EXISTS (SELECT 1 FROM loops.output o WHERE o.run_id = r.id AND o.state = 'pending') \
                   AND NOT EXISTS (SELECT 1 FROM loops.loop l WHERE l.id = r.loop_id AND l.last_run_id = r.id) \
                 ORDER BY r.queued_at, r.id LIMIT $3 FOR UPDATE OF r SKIP LOCKED",
            )
            .bind(before)
            .bind(&held)
            .bind(EXPIRE_PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            if ids.is_empty() {
                return Ok(());
            }
            let events = delete_children(&mut tx, "loops.run_event", &ids).await?;
            let outputs = delete_children(&mut tx, "loops.output", &ids).await?;
            // Only entities that still exist are touched: a run admitted before graph entries
            // existed, or one whose entity was already deleted, purged or erased, is just removed.
            let states = self
                .deps
                .graph
                .entity_states(&mut tx, &ids)
                .await
                .map_err(unavailable)?;
            let live: Vec<Uuid> = ids
                .iter()
                .copied()
                .filter(|id| states.get(id).is_some_and(|s| s.is_live()))
                .collect();
            self.deps
                .graph
                .delete_many(&mut tx, &live)
                .await
                .map_err(unavailable)?;
            for id in ids.iter().filter(|id| {
                states
                    .get(id)
                    .is_some_and(|s| s.is_live() || *s == EntityState::Deleted)
            }) {
                self.deps
                    .graph
                    .purge(&mut tx, *id)
                    .await
                    .map_err(unavailable)?;
            }
            let runs = sqlx::query("DELETE FROM loops.run WHERE id = ANY($1)")
                .bind(&ids)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?
                .rows_affected();
            tx.commit().await.map_err(unavailable)?;
            report.add(RUN_RULE, EVENT, events);
            report.add(RUN_RULE, OUTPUT, outputs);
            report.add(RUN_RULE, RUN, runs);
            if i64::try_from(ids.len()).unwrap_or(i64::MAX) < EXPIRE_PAGE {
                return Ok(());
            }
        }
    }
}

/// Deletes the `run_id` rows of `table` (`loops.run_event` or `loops.output`) of the runs `ids`.
async fn delete_children(
    tx: &mut Tx,
    table: &'static str,
    ids: &[Uuid],
) -> Result<u64, PrivacyError> {
    Ok(sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM {table} WHERE run_id = ANY($1)"
    )))
    .bind(ids)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?
    .rows_affected())
}
