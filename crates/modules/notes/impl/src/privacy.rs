//! Notes' C15 privacy handler and registry entry (ADR-0019, SV7 plan D3, D5, D6 and D11
//! "notes").
//!
//! * **Own records**: in [`EraseMode::Delete`] the pages of the subject's private space are
//!   purged (any age, any trash state, attachments erased through the [`FilesEraser`] first),
//!   their space memberships, the pages shared with them and their request ledgers (`create_request`, `tool_request`) are
//!   deleted. In `Pseudonymize` mode they stay (keyed by the user id) and are redacted like
//!   shared pages.
//! * **Shared records**: a page that names the subject is rewritten by the system caller through
//!   [`DocOps`] (`ReplaceAll` with the redacted Markdown, so no ACL bypass by a person is needed),
//!   then a forced compaction folds the update rows into a fresh snapshot, so Yjs garbage
//!   collection drops the old text. The page's `version` and `doc_request` rows and every
//!   `projection_history` row but the redacted base of the current version are deleted, its title and graph title and its `agent_edit` records are redacted. A
//!   trashed page has no collaboration actor; its document is rewritten directly.
//! * **Legal holds**: held pages are skipped by `erase` (reported `Retained`) and by `expire`.
//! * [`PrivacyHandler::expire`] runs the `notes.trash` and `notes.agent_edit` rules, which moved
//!   out of `notes.housekeeping` so holds apply.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_doc_format::ops::{MAX_MARKDOWN_BYTES, Op};
use wrapt_doc_format::{project, yjs};
use wrapt_graph::{EntityAcl, EntityMetaPatch, GraphError};
use wrapt_notes_api::NotesError;
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Redactor, Retention, RetentionRule, RowAcl, RowVisibility,
    SubjectIdentifiers,
};
use yrs::updates::encoder::Encode;
use yrs::{ReadTxn, Transact};

use crate::collab::loader::{apply_update, unzip};
use crate::collab::{Caller, DocOps, DocRequest, OpError};
use crate::files::FilesErasure;
use crate::pages::{encode_document, initial_document};
use crate::service::{Failure, Service};
use crate::{NotesDeps, SCHEMA};
use wrapt_notes_api::PREFIX;

/// The module name of the entry.
pub const MODULE: &str = "notes";

const NOTE: &str = "notes.note";
const SPACE: &str = "notes.space";
const MEMBER: &str = "notes.space_member";
const SHARE: &str = "notes.page_share";
const DOCUMENT: &str = "notes.doc_snapshot";
const AGENT_EDIT: &str = "notes.agent_edit";
const VERSION: &str = "notes.version";
/// The rule key of the page version retention.
pub const VERSION_RULE: &str = "notes.version";
const HISTORY: &str = "notes.projection_history";
const REQUEST: &str = "notes.doc_request";
const CREATE_REQUEST: &str = "notes.create_request";
const TOOL_REQUEST: &str = "notes.tool_request";
const FILES: &str = "files.object";

/// History rows decoded per batch.
const HISTORY_BATCH: i64 = 200;
/// Rows rewritten per batch.
const PAGE: i64 = 100;
/// The most pages one `expire` call purges; the rest wait for the next sweep.
const PURGE_BATCH: usize = 200;
/// The most agent-edit records one delete removes.
const AGENT_EDIT_BATCH: i64 = 500;
/// The most batches one `expire` call deletes.
const AGENT_EDIT_BATCHES: usize = 20;
/// The most page versions one delete removes (each carries a compressed document state).
const VERSION_BATCH: i64 = 500;
/// The most batches one `expire` call deletes.
const VERSION_BATCHES: usize = 20;

/// The Notes registry entry: every table of the `notes` schema, the retention rules and the
/// handler.
#[must_use]
pub fn privacy_entry(handler: Arc<NotesPrivacy>, version_days: u32) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .phase(Phase::Source)
        .category(CategoryUse::new(
            Category::Work,
            "Write and share pages: the page tree with titles, the document (updates and snapshot), its derived projection and the agent edits with their before-images",
            LegalBasis::LegitimateInterest,
            &[
                NOTE,
                SPACE,
                "notes.doc_update",
                DOCUMENT,
                "notes.projection",
                HISTORY,
                VERSION,
                AGENT_EDIT,
            ],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Decide who may open a space or a shared page and attribute document changes to editors",
            LegalBasis::LegitimateInterest,
            &[MEMBER, SHARE, "notes.doc_client"],
        ))
        .category(CategoryUse::new(
            Category::Work,
            "Run a server operation on a document for the collaboration leader: the request with its Markdown operations and its caller",
            LegalBasis::LegitimateInterest,
            &[REQUEST],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Replay a write for 24 hours and remember which proposals were applied",
            LegalBasis::LegitimateInterest,
            &[CREATE_REQUEST, TOOL_REQUEST, "notes.apply_ledger"],
        ))
        .not_personal(&[
            "notes.collab_leader",
            // Fixture names, page keys and versions of the demo dataset (OS6f): no personal data.
            "notes.demo_record",
            "notes.processed_event",
            // One row and a timestamp: the plugin purge's quiesce fence (PL7).
            "notes.purge_fence",
        ])
        .rule(RetentionRule::new(
            "notes.trash",
            Category::Work,
            "pages in the trash, after they were deleted",
            Retention::Days(30),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            "notes.agent_edit",
            Category::Work,
            "agent edit records (operations and before-images)",
            Retention::Days(90),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            VERSION_RULE,
            Category::Work,
            "page versions (the saved state of a page before an agent edit)",
            // `0` days keeps them: a `Days(0)` default would cut at `now` and delete them all.
            Retention::days_or_keep(version_days),
            Enforcement::Sweeper,
        ))
        .rule(
            RetentionRule::new(
                REQUEST,
                Category::Work,
                "server operation requests and their results",
                Retention::Hours(24),
                Enforcement::ModuleJob("notes.housekeeping"),
            )
            .hold_exempt("a request ledger, not evidence about any page; the document stays"),
        )
        .rule(
            RetentionRule::new(
                HISTORY,
                Category::Work,
                "the Markdown of earlier projections that read windows are served from",
                Retention::Hours(24),
                Enforcement::ModuleJob("notes.housekeeping"),
            )
            .hold_exempt("a derived cache of the document, which stays"),
        )
        .rule(
            RetentionRule::new(
                TOOL_REQUEST,
                Category::Staff,
                "stored results of agent write tool calls",
                Retention::Hours(24),
                Enforcement::ModuleJob("notes.housekeeping"),
            )
            .hold_exempt("a replay ledger, not evidence about any page"),
        )
        .rule(
            RetentionRule::new(
                CREATE_REQUEST,
                Category::Staff,
                "page-creation idempotency records",
                Retention::Days(30),
                Enforcement::ModuleJob(crate::retention_logs::KIND),
            )
            .hold_exempt("a replay ledger, not evidence about any page"),
        )
        .handler(handler)
}

/// Notes' side of the C15 operations.
#[derive(Clone)]
pub struct NotesPrivacy {
    deps: NotesDeps,
    service: Service,
    ops: DocOps,
}

impl std::fmt::Debug for NotesPrivacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotesPrivacy").finish_non_exhaustive()
    }
}

fn unavailable(_: impl std::fmt::Debug) -> PrivacyError {
    // The cause is logged where it happened; it can name row content, so it is not repeated.
    PrivacyError::Unavailable("the notes store is unavailable".to_owned())
}

fn failure(e: Failure) -> PrivacyError {
    match e {
        Failure::Error(NotesError::Invalid(_)) => {
            PrivacyError::Invalid("notes refused the operation".to_owned())
        }
        other => unavailable(other),
    }
}

fn op_failure(e: &OpError) -> PrivacyError {
    // A document being written by a person, a leader that moved or a busy store: all retry.
    tracing::warn!(error = ?e, "a document operation of an erasure did not complete");
    PrivacyError::Unavailable("a page document could not be rewritten now".to_owned())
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

fn retained() -> EraseAction {
    EraseAction::Retained {
        reason: "legal hold".to_owned(),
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

    fn json(&self, value: &mut Value) -> bool {
        self.redactor.redact_json(value)
    }
}

/// The ACL an export row carries: the page's graph entity, with every data class a reader must
/// hold (`EntityAcl::classes`, ADR-0009 multi-class entities). An entity the graph no longer
/// knows is withheld from everyone.
fn acl_of(acls: &HashMap<Uuid, EntityAcl>, page: Uuid) -> RowAcl {
    match acls.get(&page) {
        Some(e) => RowAcl {
            visibility: match e.acl.visibility {
                Visibility::Org => RowVisibility::Org,
                Visibility::Restricted => RowVisibility::Restricted,
            },
            principals: e.acl.principals.clone(),
            data_classes: e.classes.iter().collect(),
            entity_id: Some(page),
        },
        None => RowAcl {
            visibility: RowVisibility::Restricted,
            principals: Vec::new(),
            data_classes: Vec::new(),
            entity_id: Some(page),
        },
    }
}

#[derive(Default)]
struct Pass {
    redacted: u64,
    held: u64,
    titles: u64,
    versions: u64,
    history: u64,
    requests: u64,
}

/// The pages that need work: the subject's text is in the title, the projection, an update row,
/// an agent edit or a request, or (`$4`) in a history store found by [`NotesPrivacy::history_pages`].
const CANDIDATES: &str = "SELECT n.id, n.deleted_at IS NOT NULL AS trashed FROM notes.note n \
    WHERE n.id > $2 AND ( \
        n.title ILIKE ANY($1) \
        OR EXISTS (SELECT 1 FROM notes.projection p \
                   WHERE p.note_id = n.id AND p.markdown ILIKE ANY($1)) \
        OR EXISTS (SELECT 1 FROM notes.doc_update u \
                   WHERE u.note_id = n.id AND encode(u.update, 'escape') ILIKE ANY($1)) \
        OR EXISTS (SELECT 1 FROM notes.agent_edit a WHERE a.note_id = n.id AND ( \
                   a.ops::text ILIKE ANY($1) OR a.before::text ILIKE ANY($1) \
                   OR a.summary::text ILIKE ANY($1) \
                   OR array_to_string(a.inserted, E'\\n') ILIKE ANY($1))) \
        OR EXISTS (SELECT 1 FROM notes.doc_request r WHERE r.note_id = n.id AND ( \
                   r.body::text ILIKE ANY($1) OR r.result::text ILIKE ANY($1))) \
        OR n.id = ANY($4) \
    ) ORDER BY n.id LIMIT $3";

/// Whether stored history bytes name the subject: zstd text or a zstd Yjs state, read as the
/// document's Markdown and as raw text; undecodable bytes are matched as they are.
fn history_matches(n: &Needles, bytes: &[u8], markdown: bool) -> bool {
    let plain = zstd::bulk::decompress(bytes, 64 * 1024 * 1024).unwrap_or_else(|_| bytes.to_vec());
    if n.redactor.matches(&String::from_utf8_lossy(&plain)) {
        return true;
    }
    if markdown {
        return false;
    }
    let doc = yjs::new_doc(None);
    apply_update(&doc, &plain).is_ok()
        && n.redactor.matches(&project(&yjs::read_doc(&doc)).markdown)
}

impl NotesPrivacy {
    /// A handler over Notes' platform handles. `ops` runs the document rewrites: the local
    /// collaboration leader when this process leads, the `doc_request` queue otherwise
    /// ([`DocOps::queue_only`] in a worker).
    #[must_use]
    pub fn new(deps: NotesDeps, ops: DocOps) -> Self {
        Self {
            service: Service::with_ops(deps.clone(), ops.clone()),
            deps,
            ops,
        }
    }

    async fn begin(&self, cx: &PrivacyCtx) -> Result<Tx, PrivacyError> {
        authorize(cx)?;
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, &cx.ctx)
            .await
            .map_err(unavailable)?;
        // C15 erasure stays possible under a purge fence left by a failed purge (ADR-0115).
        crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
        Ok(tx)
    }

    fn caller(cx: &PrivacyCtx) -> Caller {
        Caller::new(cx.ctx.actor().clone(), cx.ctx.principal().clone())
    }

    /// Delete mode: purges the pages of the subject's private space, then removes memberships
    /// and request ledgers. Returns the files' unfinished store work.
    async fn delete_own(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        report: &mut EraseReport,
    ) -> Result<(), PrivacyError> {
        let held: Vec<Uuid> = cx.holds.iter().collect();
        let mut tx = self.begin(cx).await?;
        let spaces: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM notes.space WHERE kind = 'private' AND owner_id = ANY($1)",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;

        let mut files = FilesErasure::default();
        let mut purged = 0_u64;
        for space in &spaces {
            // Leaves first; a held page keeps its ancestors, which then keep the space's rest.
            while let Some(done) = self
                .service
                .purge_forced(&cx.ctx, *space, &held)
                .await
                .map_err(failure)?
            {
                files.merge(&done);
                purged += 1;
            }
        }
        report.add(NOTE, EraseAction::Deleted, purged);
        report.add(FILES, EraseAction::Deleted, files.erased);
        if files.retained_on_hold > 0 {
            report.add(
                FILES,
                EraseAction::Retained {
                    reason: "legal hold on the file".to_owned(),
                },
                files.retained_on_hold,
            );
        }
        report.add_pending(FILES, files.pending, files.tracked_until);

        let shares = self
            .service
            .drop_shares_of(&cx.ctx, &s.user_ids)
            .await
            .map_err(failure)?;
        report.add(SHARE, EraseAction::Deleted, shares);

        let mut tx = self.begin(cx).await?;
        let touched: Vec<Uuid> = sqlx::query_scalar(
            "DELETE FROM notes.space_member WHERE user_id = ANY($1) RETURNING space_id",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        for space in &touched {
            crate::repo::notify_access(&mut tx, *space)
                .await
                .map_err(|e| unavailable(format!("{e:?}")))?;
        }
        let text_ids: Vec<String> = s.user_ids.iter().map(Uuid::to_string).collect();
        let creates =
            sqlx::query("DELETE FROM notes.create_request WHERE right(actor_key, 36) = ANY($1)")
                .bind(&text_ids)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?
                .rows_affected();
        let tools =
            sqlx::query("DELETE FROM notes.tool_request WHERE right(actor_key, 36) = ANY($1)")
                .bind(&text_ids)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?
                .rows_affected();
        tx.commit().await.map_err(unavailable)?;
        report.add(MEMBER, EraseAction::Deleted, touched.len() as u64);
        report.add(CREATE_REQUEST, EraseAction::Deleted, creates);
        report.add(TOOL_REQUEST, EraseAction::Deleted, tools);
        Ok(())
    }

    /// Redacts the document of a live page through the system caller and folds its updates into
    /// a fresh snapshot.
    async fn rewrite_live(
        &self,
        cx: &PrivacyCtx,
        n: &Needles,
        id: Uuid,
    ) -> Result<(), PrivacyError> {
        let caller = Self::caller(cx);
        let (version, markdown) = self
            .ops
            .render_live(id, &caller)
            .await
            .map_err(|e| op_failure(&e))?;
        if let Some(new) = n.redactor.redact(&markdown) {
            if new.len() > MAX_MARKDOWN_BYTES {
                return Err(PrivacyError::Invalid(
                    "a page is too large to be redacted in one operation".to_owned(),
                ));
            }
            let base = u64::try_from(version).map_err(unavailable)?;
            self.ops
                .call(
                    id,
                    DocRequest::ApplyOps {
                        ops: vec![Op::ReplaceAll {
                            markdown: new,
                            base_version: base,
                        }],
                        base_version: Some(version),
                        idempotency_key: None,
                        reason: Some("privacy erasure".to_owned()),
                    },
                    &caller,
                )
                .await
                .map_err(|e| op_failure(&e))?;
            // Projects the new state, so the compaction below may fold every update row.
            self.ops
                .render_live(id, &caller)
                .await
                .map_err(|e| op_failure(&e))?;
        }
        crate::collab::compact_note_exempt(
            &self.deps.db,
            &self.deps.clock,
            None,
            id,
            Duration::ZERO,
        )
        .await
        .map_err(unavailable)?;
        Ok(())
    }

    /// Redacts the document of a trashed page directly: it has no collaboration actor and no
    /// live editors. The document is rebuilt from the redacted Markdown.
    async fn rewrite_trashed(
        &self,
        cx: &PrivacyCtx,
        n: &Needles,
        id: Uuid,
    ) -> Result<(), PrivacyError> {
        let mut tx = self.begin(cx).await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('notes.doc:' || $1, 0))")
            .bind(id.to_string())
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        let snapshot =
            sqlx::query("SELECT upto_seq, state FROM notes.doc_snapshot WHERE note_id = $1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(unavailable)?;
        let doc = yjs::new_doc(None);
        let mut upto = 0_i64;
        if let Some(row) = snapshot {
            upto = row.try_get("upto_seq").map_err(unavailable)?;
            let state: Vec<u8> = row.try_get("state").map_err(unavailable)?;
            if !state.is_empty() {
                let state = unzip(&state).map_err(unavailable)?;
                apply_update(&doc, &state).map_err(unavailable)?;
            }
        }
        let rows = sqlx::query(
            "SELECT seq, update FROM notes.doc_update WHERE note_id = $1 AND seq > $2 ORDER BY seq",
        )
        .bind(id)
        .bind(upto)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let mut newest = upto;
        for row in &rows {
            let seq: i64 = row.try_get("seq").map_err(unavailable)?;
            let bytes: Vec<u8> = row.try_get("update").map_err(unavailable)?;
            apply_update(&doc, &bytes).map_err(unavailable)?;
            newest = newest.max(seq);
        }
        let markdown = project(&yjs::read_doc(&doc)).markdown;
        // The document is rebuilt even when its text is clean, so stale update rows that still
        // hold deleted text are gone too.
        let new = n.redactor.redact(&markdown).unwrap_or(markdown);
        let node = initial_document(Some(&new));
        let state = zstd::bulk::compress(&encode_document(&node), 3).map_err(unavailable)?;
        let vector = {
            let fresh = yjs::new_doc(None);
            apply_update(&fresh, &encode_document(&node)).map_err(unavailable)?;
            fresh.transact().state_vector().encode_v1()
        };
        let now = self.deps.clock.now();
        sqlx::query("DELETE FROM notes.doc_update WHERE note_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        sqlx::query("DELETE FROM notes.doc_client WHERE note_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        sqlx::query(
            "INSERT INTO notes.doc_snapshot (note_id, upto_seq, state, state_vector, created_at) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (note_id) DO UPDATE SET upto_seq = EXCLUDED.upto_seq, \
                 state = EXCLUDED.state, state_vector = EXCLUDED.state_vector, \
                 created_at = EXCLUDED.created_at",
        )
        .bind(id)
        .bind(newest)
        .bind(&state)
        .bind(&vector)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        crate::projection::write(&mut tx, id, newest, &node, now)
            .await
            .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(())
    }

    /// The part of a page's redaction that is plain rows: the title (and the graph title), the
    /// version, history and request rows.
    async fn clean_page(
        &self,
        cx: &PrivacyCtx,
        n: &Needles,
        id: Uuid,
        pass: &mut Pass,
    ) -> Result<(), PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let title: Option<String> =
            sqlx::query_scalar("SELECT title FROM notes.note WHERE id = $1 FOR UPDATE")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(unavailable)?;
        let Some(title) = title else {
            tx.rollback().await.map_err(unavailable)?;
            return Ok(());
        };
        if let Some(new) = n.redactor.redact(&title) {
            let new = cut_chars(new, 255);
            sqlx::query("UPDATE notes.note SET title = $2, version = version + 1 WHERE id = $1")
                .bind(id)
                .bind(&new)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            // The graph title mirrors the page's; an ACL-less patch emits no event.
            match self
                .deps
                .graph
                .update_entity(
                    &mut tx,
                    id,
                    EntityMetaPatch {
                        title: Some(new),
                        ..EntityMetaPatch::default()
                    },
                )
                .await
            {
                Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
                Err(e) => return Err(unavailable(e)),
            }
            pass.titles += 1;
        }
        for (table, slot) in [
            ("notes.version", &mut pass.versions),
            ("notes.projection_history", &mut pass.history),
            ("notes.doc_request", &mut pass.requests),
        ] {
            *slot += sqlx::query(sqlx::AssertSqlSafe(format!(
                "DELETE FROM {table} WHERE note_id = $1"
            )))
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
        }
        // The base of the page's current version stays: a later whole-page write (a second
        // erasure, a restore replaying two) reads it, and without it every such write is refused
        // with a conflict. It is the current projection, already redacted; a projection that
        // still matches is not kept.
        let current = sqlx::query(
            "SELECT doc_seq, markdown, block_index FROM notes.projection WHERE note_id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        if let Some(row) = current {
            let seq: i64 = row.try_get("doc_seq").map_err(unavailable)?;
            let markdown: String = row.try_get("markdown").map_err(unavailable)?;
            let index: Value = row.try_get("block_index").map_err(unavailable)?;
            if n.redactor.redact(&markdown).is_none() {
                let packed = zstd::encode_all(markdown.as_bytes(), 3).map_err(unavailable)?;
                sqlx::query(
                    "INSERT INTO notes.projection_history (note_id, doc_seq, markdown, block_index, created_at)
                     VALUES ($1, $2, $3, $4, $5) ON CONFLICT (note_id, doc_seq) DO NOTHING",
                )
                .bind(id)
                .bind(seq)
                .bind(packed)
                .bind(index)
                .bind(self.deps.clock.now())
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            }
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(())
    }

    /// The pages whose subject text survives only in a history store: `notes.version`,
    /// `notes.projection_history` and `notes.doc_snapshot` hold zstd or Yjs bytes that SQL cannot
    /// match, so they are decoded here in keyset batches.
    async fn history_pages(&self, cx: &PrivacyCtx, n: &Needles) -> Result<Vec<Uuid>, PrivacyError> {
        let mut found = std::collections::BTreeSet::new();
        for (sql, packed_markdown) in [
            (
                "SELECT note_id, note_id::text AS key, state AS bytes FROM notes.doc_snapshot \
                 WHERE note_id::text > $1 ORDER BY note_id LIMIT $2",
                false,
            ),
            (
                "SELECT note_id, id::text AS key, state AS bytes FROM notes.version \
                 WHERE id::text > $1 ORDER BY id LIMIT $2",
                false,
            ),
            (
                "SELECT note_id, (note_id::text || ':' || lpad(doc_seq::text, 20, '0')) AS key, \
                        markdown AS bytes FROM notes.projection_history \
                 WHERE (note_id::text || ':' || lpad(doc_seq::text, 20, '0')) > $1 \
                 ORDER BY key LIMIT $2",
                true,
            ),
        ] {
            let mut after = String::new();
            loop {
                let mut tx = self.begin(cx).await?;
                let rows: Vec<(Uuid, String, Vec<u8>)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(&after)
                    .bind(HISTORY_BATCH)
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(unavailable)?;
                tx.rollback().await.map_err(unavailable)?;
                let Some(last) = rows.last().map(|r| r.1.clone()) else {
                    break;
                };
                for (note, _, bytes) in rows {
                    if !found.contains(&note) && history_matches(n, &bytes, packed_markdown) {
                        found.insert(note);
                    }
                }
                after = last;
            }
        }
        Ok(found.into_iter().collect())
    }

    async fn redact_pages(&self, cx: &PrivacyCtx, n: &Needles) -> Result<Pass, PrivacyError> {
        let history = self.history_pages(cx, n).await?;
        let mut pass = Pass::default();
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<(Uuid, bool)> = sqlx::query_as(CANDIDATES)
                .bind(&n.patterns)
                .bind(after)
                .bind(PAGE)
                .bind(&history)
                .fetch_all(&mut *tx)
                .await
                .map_err(unavailable)?;
            tx.rollback().await.map_err(unavailable)?;
            let Some(&(last, _)) = rows.last() else {
                return Ok(pass);
            };
            for (id, trashed) in rows {
                if cx.holds.is_held(id) {
                    pass.held += 1;
                    continue;
                }
                if trashed {
                    self.rewrite_trashed(cx, n, id).await?;
                } else {
                    self.rewrite_live(cx, n, id).await?;
                }
                self.clean_page(cx, n, id, &mut pass).await?;
                pass.redacted += 1;
            }
            after = last;
        }
    }

    async fn redact_spaces(&self, cx: &PrivacyCtx, n: &Needles) -> Result<u64, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, name FROM notes.space WHERE name ILIKE ANY($1) ORDER BY id FOR UPDATE",
        )
        .bind(&n.patterns)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let mut done = 0;
        for (id, name) in rows {
            let Some(new) = n.redactor.redact(&name) else {
                continue;
            };
            let new = cut_chars(new, 100);
            sqlx::query("UPDATE notes.space SET name = $2, version = version + 1 WHERE id = $1")
                .bind(id)
                .bind(&new)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            match self
                .deps
                .graph
                .update_entity(
                    &mut tx,
                    id,
                    EntityMetaPatch {
                        title: Some(new),
                        ..EntityMetaPatch::default()
                    },
                )
                .await
            {
                Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
                Err(e) => return Err(unavailable(e)),
            }
            done += 1;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(done)
    }

    async fn redact_agent_edits(&self, cx: &PrivacyCtx, n: &Needles) -> Result<Pass, PrivacyError> {
        type EditRow = (Uuid, Uuid, Value, Value, Value, Vec<String>);
        let mut pass = Pass::default();
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<EditRow> = sqlx::query_as(
                "SELECT id, note_id, ops, before, summary, inserted FROM notes.agent_edit \
                 WHERE id > $2 AND (ops::text ILIKE ANY($1) OR before::text ILIKE ANY($1) \
                     OR summary::text ILIKE ANY($1) \
                     OR array_to_string(inserted, E'\\n') ILIKE ANY($1)) \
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
            for (id, note, mut ops, mut before, mut summary, inserted) in rows {
                let mut inserted = inserted;
                let mut changed = n.json(&mut ops) | n.json(&mut before) | n.json(&mut summary);
                for text in &mut inserted {
                    if let Some(new) = n.redactor.redact(text) {
                        *text = new;
                        changed = true;
                    }
                }
                if !changed {
                    continue;
                }
                if cx.holds.is_held(note) {
                    pass.held += 1;
                    continue;
                }
                sqlx::query(
                    "UPDATE notes.agent_edit SET ops = $2, before = $3, summary = $4, \
                     inserted = $5 WHERE id = $1",
                )
                .bind(id)
                .bind(ops)
                .bind(before)
                .bind(summary)
                .bind(&inserted)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            after = last;
        }
    }
}

#[async_trait]
impl PrivacyHandler for NotesPrivacy {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        let needles = Needles::new(s)?;
        let history = self.history_pages(cx, &needles).await?;
        let mut tx = self.begin(cx).await?;
        let text_ids: Vec<String> = s.user_ids.iter().map(Uuid::to_string).collect();
        let c: (
            i64,
            i64,
            i64,
            i64,
            i64,
            i64,
            i64,
            i64,
            i64,
            i64,
            i64,
            i64,
            i64,
        ) = sqlx::query_as(
            "SELECT \
             (SELECT count(*) FROM notes.note WHERE created_by = ANY($1)), \
             (SELECT count(*) FROM notes.note WHERE owner_id = ANY($1)), \
             (SELECT count(*) FROM notes.note WHERE updated_by = ANY($1)), \
             (SELECT count(*) FROM notes.space WHERE owner_id = ANY($1)), \
             (SELECT count(*) FROM notes.space_member WHERE user_id = ANY($1)), \
             (SELECT count(*) FROM notes.create_request WHERE right(actor_key, 36) = ANY($2)), \
             (SELECT count(*) FROM notes.tool_request WHERE right(actor_key, 36) = ANY($2)), \
             (SELECT count(*) FROM notes.version WHERE created_by = ANY($1)), \
             (SELECT count(*) FROM notes.doc_client WHERE actor_id = ANY($1)), \
             (SELECT count(*) FROM notes.space WHERE name ILIKE ANY($3)), \
             (SELECT count(*) FROM notes.agent_edit WHERE ops::text ILIKE ANY($3) \
                 OR before::text ILIKE ANY($3) OR summary::text ILIKE ANY($3) \
                 OR array_to_string(inserted, E'\\n') ILIKE ANY($3)), \
             (SELECT count(*) FROM notes.page_share WHERE user_id = ANY($1)), \
             (SELECT count(*) FROM notes.page_share WHERE created_by = ANY($1))",
        )
        .bind(&s.user_ids)
        .bind(&text_ids)
        .bind(&needles.patterns)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let pages: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM ({}) c",
            CANDIDATES.replace("ORDER BY n.id LIMIT $3", "AND $3 > 0")
        )))
        .bind(&needles.patterns)
        .bind(Uuid::nil())
        .bind(1_i64)
        .bind(&history)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let mut out = Vec::new();
        for (store, relation, n) in [
            (NOTE, "created_by", c.0),
            (NOTE, "owner", c.1),
            (NOTE, "updated_by", c.2),
            (SPACE, "private_owner", c.3),
            (MEMBER, "member", c.4),
            (CREATE_REQUEST, "actor", c.5),
            (TOOL_REQUEST, "actor", c.6),
            (VERSION, "created_by", c.7),
            ("notes.doc_client", "actor", c.8),
            (SPACE, "text", c.9),
            (AGENT_EDIT, "text", c.10),
            (SHARE, "shared_with", c.11),
            (SHARE, "shared_by", c.12),
            (NOTE, "text", pages),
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
        type PageRow = (Uuid, i64, String, String, String, bool, Option<String>);
        let pages: Vec<PageRow> = sqlx::query_as(
            "SELECT n.id, n.number, n.title, n.created_at::text, n.updated_at::text, \
                 sp.kind = 'private' AND sp.owner_id = ANY($1), p.markdown \
             FROM notes.note n JOIN notes.space sp ON sp.id = n.space_id \
                 LEFT JOIN notes.projection p ON p.note_id = n.id \
             WHERE n.created_by = ANY($1) OR (sp.kind = 'private' AND sp.owner_id = ANY($1)) \
             ORDER BY n.created_at, n.id",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        // The pages shared with the subject and by them, by reference only: the page belongs to
        // the people who share it.
        type ShareRow = (Uuid, i64, String, String, bool);
        let shares: Vec<ShareRow> = sqlx::query_as(
            "SELECT n.id, n.number, ps.role, ps.created_at::text, ps.user_id = ANY($1) \
             FROM notes.page_share ps JOIN notes.note n ON n.id = ps.note_id \
             WHERE ps.user_id = ANY($1) OR ps.created_by = ANY($1) \
             ORDER BY ps.created_at, ps.id",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let mut ids: Vec<Uuid> = pages.iter().map(|p| p.0).collect();
        ids.extend(shares.iter().map(|s| s.0));
        ids.sort_unstable();
        ids.dedup();
        let acls = self
            .service
            .deps
            .graph
            .entity_acl_any(&mut tx, &ids)
            .await
            .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let rows: Vec<ExportRow> = pages
            .into_iter()
            .map(|(id, number, title, created, updated, private, md)| {
                let mut data = json!({
                    "ref": format!("{PREFIX}-{number}"),
                    "title": title,
                    "created_at": created,
                    "updated_at": updated,
                    "relation": if private { "private space" } else { "author" },
                });
                // The Markdown of the subject's private pages; shared pages are listed by
                // reference only (their content belongs to the people who share them).
                if private && let Some(md) = md {
                    data["markdown"] = Value::String(md);
                }
                ExportRow {
                    acl: Some(acl_of(&acls, id)),
                    data,
                }
            })
            .collect();
        let mut bundle = ExportBundle::new(MODULE);
        if !rows.is_empty() {
            bundle.sections.push(ExportSection {
                store: NOTE.to_owned(),
                rows,
            });
        }
        if !shares.is_empty() {
            bundle.sections.push(ExportSection {
                store: SHARE.to_owned(),
                rows: shares
                    .into_iter()
                    .map(|(id, number, role, at, with)| ExportRow {
                        acl: Some(acl_of(&acls, id)),
                        data: json!({
                            "ref": format!("{PREFIX}-{number}"),
                            "role": role,
                            "shared_at": at,
                            "relation": if with { "shared with" } else { "shared by" },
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
        mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        authorize(cx)?;
        let needles = Needles::new(s)?;
        let mut report = EraseReport::new();

        if mode == EraseMode::Delete && !s.user_ids.is_empty() {
            self.delete_own(cx, s, &mut report).await?;
        }

        let pages = self.redact_pages(cx, &needles).await?;
        report.add(DOCUMENT, EraseAction::Redacted, pages.redacted);
        report.add(NOTE, EraseAction::Redacted, pages.titles);
        report.add(VERSION, EraseAction::Deleted, pages.versions);
        report.add(HISTORY, EraseAction::Deleted, pages.history);
        report.add(REQUEST, EraseAction::Deleted, pages.requests);
        if pages.held > 0 {
            report.add(NOTE, retained(), pages.held);
        }
        let edits = self.redact_agent_edits(cx, &needles).await?;
        report.add(AGENT_EDIT, EraseAction::Redacted, edits.redacted);
        if edits.held > 0 {
            report.add(AGENT_EDIT, retained(), edits.held);
        }
        let spaces = self.redact_spaces(cx, &needles).await?;
        report.add(SPACE, EraseAction::Redacted, spaces);
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        authorize(cx)?;
        let mut report = ExpireReport::new();
        let held: Vec<Uuid> = cutoffs.holds.iter().collect();
        if let Some(before) = cutoffs.cutoff("notes.trash") {
            let mut purged = 0_u64;
            for _ in 0..PURGE_BATCH {
                // Leaves first; the files report is left to the files sweeper to finish.
                if self
                    .service
                    .purge_one(&cx.ctx, before, &held)
                    .await
                    .map_err(failure)?
                    .is_none()
                {
                    break;
                }
                purged += 1;
            }
            report.add("notes.trash", NOTE, purged);
        }
        if let Some(before) = cutoffs.cutoff("notes.agent_edit") {
            let deleted = self.expire_agent_edits(&cx.ctx, before, &held).await?;
            report.add("notes.agent_edit", AGENT_EDIT, deleted);
        }
        if let Some(before) = cutoffs.cutoff(VERSION_RULE) {
            let deleted = self.expire_versions(&cx.ctx, before, &held).await?;
            report.add(VERSION_RULE, VERSION, deleted);
        }
        Ok(report)
    }
}

impl NotesPrivacy {
    /// Deletes agent-edit records created before `before`, in bounded batches, skipping the
    /// pages under a legal hold. `doc_update.agent_edit_id` has no
    /// foreign key (an attribution hint) and keeps pointing at the deleted id; a revert of a
    /// deleted record is `404`.
    async fn expire_agent_edits(
        &self,
        cx: &Ctx,
        before: wrapt_core::time::Timestamp,
        held: &[Uuid],
    ) -> Result<u64, PrivacyError> {
        let mut total = 0_u64;
        for _ in 0..AGENT_EDIT_BATCHES {
            let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx)
                .await
                .map_err(unavailable)?;
            crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
            let done = sqlx::query(
                "DELETE FROM notes.agent_edit WHERE id IN (
                     SELECT id FROM notes.agent_edit
                      WHERE created_at < $1 AND note_id <> ALL($3)
                      ORDER BY created_at, id LIMIT $2 FOR UPDATE SKIP LOCKED)",
            )
            .bind(before)
            .bind(AGENT_EDIT_BATCH)
            .bind(held)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
            tx.commit().await.map_err(unavailable)?;
            total += done;
            if done < u64::try_from(AGENT_EDIT_BATCH).unwrap_or(u64::MAX) {
                break;
            }
        }
        Ok(total)
    }

    /// Deletes page versions created before `before`, in bounded batches, skipping the pages
    /// under a legal hold. Nothing references a version: the revert of an agent edit reads its own
    /// `before` record, and the only read of the table besides privacy is the "one version per
    /// ten minutes" check at write time.
    async fn expire_versions(
        &self,
        cx: &Ctx,
        before: wrapt_core::time::Timestamp,
        held: &[Uuid],
    ) -> Result<u64, PrivacyError> {
        let mut total = 0_u64;
        for _ in 0..VERSION_BATCHES {
            let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx)
                .await
                .map_err(unavailable)?;
            // The purge fence trigger fires on DELETE; retention cleanup is exempt.
            crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
            let done = sqlx::query(
                "DELETE FROM notes.version WHERE id IN (
                     SELECT id FROM notes.version
                      WHERE created_at < $1 AND note_id <> ALL($3)
                      ORDER BY created_at, id LIMIT $2 FOR UPDATE SKIP LOCKED)",
            )
            .bind(before)
            .bind(VERSION_BATCH)
            .bind(held)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
            tx.commit().await.map_err(unavailable)?;
            total += done;
            if done < u64::try_from(VERSION_BATCH).unwrap_or(u64::MAX) {
                break;
            }
        }
        Ok(total)
    }
}
