//! The Boards C15 privacy handler and registry entry (ADR-0019, plan BD1b task 8).
//!
//! * **Own records** (`EraseMode::Delete`): the subject's member rows (their access is rebuilt
//!   and published), their stars and last-opened marks and their client-id hints are removed.
//!   Boards they own or created stay: a board is shared work, and its owner column is an id.
//! * **Shared records**: a board whose text names the subject (title, description, an item, an
//!   agent edit, a stored document state, a version or a queued request) is rewritten. A live
//!   board is redacted through [`BoardDocs`](crate::BoardDocs) as the system, projected, and its
//!   update rows are folded into a fresh snapshot by a forced compaction, so Yjs garbage
//!   collection drops the old text. A trashed board has no collaboration actor: its stored
//!   document is rewritten directly. Versions whose state names the subject are deleted, the
//!   finished `doc_request` rows of the board are deleted, the item index and the graph title
//!   are redacted, and `agent_edit` records are redacted in place. Redaction emits no activity
//!   and no `*.updated` event; the projection run after the rewrite emits the usual
//!   `boards.board.edited`, whose payload carries ids and counts only.
//! * **Legal holds**: a held board is skipped by `erase` (reported `Retained`) and by `expire`.
//! * [`PrivacyHandler::expire`] runs the sweeper rules `boards.trash` (30 days),
//!   `boards.auto_version` (90 days) and `boards.agent_edit` (90 days).
//! * **Export**: a row for each board the subject owns or created, and for each board they
//!   belong to or edited that holds items they authored, with those items as portable board JSON
//!   (`harness-board` v1). Their comments belong to the
//!   shell and are exported by its handler (`shell.comment`, with the `{item}` anchors).

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_boards_api::{BoardItem, BoardJson, MAX_DOC_BYTES, PREFIX};
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::principal::SYSTEM_USER_ID;
use wrapt_db::Tx;
use wrapt_graph::{EntityAcl, EntityMetaPatch, GraphError};
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Redactor, Retention, RetentionRule, RowAcl, RowVisibility,
    SubjectIdentifiers,
};

use crate::collab::{collab_store, erase};
use crate::docs::DocsError;
use crate::service::{Failure, Service};
use crate::{BoardsDeps, SCHEMA};
use wrapt_boards_api::MODULE;

/// The module name in the privacy registry.
pub const PRIVACY_MODULE: &str = MODULE;

const BOARD: &str = "boards.board";
const MEMBER: &str = "boards.board_member";
const SNAPSHOT: &str = "boards.doc_snapshot";
const UPDATE: &str = "boards.doc_update";
const VERSION: &str = "boards.version";
const INDEX: &str = "boards.item_index";
const AGENT_EDIT: &str = "boards.agent_edit";
const CLIENT: &str = "boards.doc_client";
const REQUEST: &str = "boards.doc_request";
const THUMBNAIL_RETIREMENT: &str = "boards.thumbnail_retirement";
const SHORTCUT: &str = "boards.user_shortcut";
/// What redacting the agent ledgers did: rows redacted, and rows kept for a legal hold.
#[derive(Default)]
struct Ledgers {
    tool: u64,
    ledger: u64,
    tool_held: u64,
    ledger_held: u64,
}

const LEDGER: &str = "boards.apply_ledger";
const TOOL_REQUEST: &str = "boards.tool_request";

const TRASH_RULE: &str = "boards.trash";
const AUTO_VERSION_RULE: &str = "boards.auto_version";
const AGENT_EDIT_RULE: &str = "boards.agent_edit";

/// Rows decoded per batch.
const HISTORY_BATCH: i64 = 200;
/// Boards rewritten per batch.
const PAGE: i64 = 100;
/// The most batches one `expire` call purges; the rest wait for the next sweep.
const PURGE_BATCHES: usize = 20;
/// The most agent-edit records one delete removes, and the most batches per call.
const AGENT_EDIT_BATCH: i64 = 500;
const AGENT_EDIT_BATCHES: usize = 20;

/// The registry entry: every table of the `boards` schema, the retention rules and the handler.
#[must_use]
pub fn privacy_entry(handler: Arc<BoardsPrivacy>) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .category(CategoryUse::new(
            Category::Work,
            "Draw and share boards: titles, the document (updates and snapshot), versions, the item index and agent edits with their before-images",
            LegalBasis::LegitimateInterest,
            &[BOARD, UPDATE, SNAPSHOT, VERSION, INDEX, AGENT_EDIT],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Decide who may open a board and attribute document changes to editors",
            LegalBasis::LegitimateInterest,
            &[MEMBER, CLIENT],
        ))
        .category(CategoryUse::new(
            Category::Work,
            "Run a server operation on a document for the collaboration leader: the request with its operations, its caller and its result",
            LegalBasis::LegitimateInterest,
            &[REQUEST],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Replay an agent write and remember which proposals were applied: the stored result of each call, which names ids and hashes and keeps the item text of a before-image only until it is redacted",
            LegalBasis::LegitimateInterest,
            &[TOOL_REQUEST, LEDGER],
        ))
        .category(CategoryUse::new(
            Category::Work,
            "Retire a replaced or erased thumbnail file: the obligation holds only a board id and a file id until the files service has retired the file",
            LegalBasis::LegitimateInterest,
            &[THUMBNAIL_RETIREMENT],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Keep a person's own keyboard shortcut choices for boards: binding ids and chords, keyed by their id",
            LegalBasis::LegitimateInterest,
            &[SHORTCUT],
        ))
        // `boards.viewer_sample` holds counts per board and five-minute bucket and no person; it
        // is pruned at 90 days when a sample is written and removed with its board.
        .not_personal(&[
            "boards.collab_leader",
            // Fixture names, board keys and versions of the demo dataset (OS6f): no personal data.
            "boards.demo_record",
            "boards.folder",
            // One row and a timestamp: the plugin purge's quiesce fence (PL7).
            "boards.purge_fence",
            "boards.viewer_sample",
        ])
        .rule(RetentionRule::new(
            TRASH_RULE,
            Category::Work,
            "boards in the trash, after they were deleted",
            Retention::Days(30),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            AUTO_VERSION_RULE,
            Category::Work,
            "automatic versions of a board's document; named versions stay",
            Retention::Days(90),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            AGENT_EDIT_RULE,
            Category::Work,
            "agent edit records (operations and before-images), the stored results of agent tool calls and of applied proposals; versions stay",
            Retention::Days(90),
            Enforcement::Sweeper,
        ))
        .rule(
            RetentionRule::new(
                REQUEST,
                Category::Work,
                "server operation requests and their results",
                Retention::Hours(24),
                Enforcement::ModuleJob("boards.housekeeping"),
            )
            .hold_exempt("a request ledger, not evidence about any board; the document stays"),
        )
        .handler(handler)
}

/// Boards' side of the C15 operations.
#[derive(Clone)]
pub struct BoardsPrivacy {
    deps: BoardsDeps,
    service: Service,
}

impl std::fmt::Debug for BoardsPrivacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoardsPrivacy").finish_non_exhaustive()
    }
}

fn unavailable(_: impl std::fmt::Debug) -> PrivacyError {
    // The cause is logged where it happened; it can name row content, so it is not repeated.
    PrivacyError::Unavailable("the boards store is unavailable".to_owned())
}

fn failure(e: &Failure) -> PrivacyError {
    tracing::warn!(error = ?e, "a boards operation of a privacy task failed");
    PrivacyError::Unavailable("the boards store is unavailable".to_owned())
}

fn docs_failure(e: &DocsError) -> PrivacyError {
    // A document being written by a person, a leader that moved or a busy store: all retry.
    tracing::warn!(error = ?e, "a document operation of an erasure did not complete");
    PrivacyError::Unavailable("a board document could not be rewritten now".to_owned())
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

/// A thumbnail file whose retirement is not finished: the obligation is kept and retried.
fn cleanup_pending() -> EraseAction {
    EraseAction::Retained {
        reason: "files cleanup pending".to_owned(),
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

/// Whether the logical content of a document names the subject: the items as the redaction
/// reads them (every text-bearing field, connector labels included).
fn items_match(n: &Needles, items: &[BoardItem]) -> bool {
    !erase::redaction_ops(items, &|v| n.json(v)).is_empty()
}

/// Whether a stored version state (zstd of a Yjs v1 update) names the subject. The Yjs text is
/// decoded and read as the items it holds: text typed by different clients is not contiguous in
/// the encoding, so a byte search cannot be trusted. Bytes that are not a document are matched
/// as raw text, which can only over-delete.
fn bytes_match(n: &Needles, bytes: &[u8]) -> bool {
    let plain = zstd::bulk::decompress(bytes, MAX_DOC_BYTES).unwrap_or_else(|_| bytes.to_vec());
    match erase::stored_items(None, std::slice::from_ref(&plain)) {
        Ok(items) => items_match(n, &items),
        Err(_) => n.redactor.matches(&String::from_utf8_lossy(&plain)),
    }
}

/// The ACL an export row carries: the board's graph entity, with every data class a reader must
/// hold. An entity the graph no longer knows is withheld from everyone.
fn acl_of(acls: &HashMap<Uuid, EntityAcl>, board: Uuid) -> RowAcl {
    match acls.get(&board) {
        Some(e) => RowAcl {
            visibility: match e.acl.visibility {
                Visibility::Org => RowVisibility::Org,
                Visibility::Restricted => RowVisibility::Restricted,
            },
            principals: e.acl.principals.clone(),
            data_classes: e.classes.iter().collect(),
            entity_id: Some(board),
        },
        None => RowAcl {
            visibility: RowVisibility::Restricted,
            principals: Vec::new(),
            data_classes: Vec::new(),
            entity_id: Some(board),
        },
    }
}

#[derive(Default)]
struct Pass {
    redacted: u64,
    held: u64,
    titles: u64,
    index: u64,
    versions: u64,
    requests: u64,
    /// Thumbnail files kept by a legal hold or whose retirement is still pending.
    files_held: u64,
    files_pending: u64,
    /// Obligations already counted as held or pending in this pass.
    counted: std::collections::HashSet<(Uuid, Uuid)>,
}

/// The boards that need work: the subject's text is in the title, the description, the item
/// index, an update row, an agent edit or a request, or (`$4`) in a history store found by
/// [`BoardsPrivacy::history_boards`].
const CANDIDATES: &str = "SELECT b.id, b.deleted_at IS NOT NULL AS trashed FROM boards.board b \
    WHERE b.id > $2 AND ( \
        b.title ILIKE ANY($1) OR b.description ILIKE ANY($1) \
        OR EXISTS (SELECT 1 FROM boards.item_index i \
                   WHERE i.board_id = b.id AND i.text ILIKE ANY($1)) \
        OR EXISTS (SELECT 1 FROM boards.doc_update u \
                   WHERE u.doc_id = b.id AND encode(u.update, 'escape') ILIKE ANY($1)) \
        OR EXISTS (SELECT 1 FROM boards.agent_edit a WHERE a.board_id = b.id AND ( \
                   a.ops::text ILIKE ANY($1) OR a.before::text ILIKE ANY($1))) \
        OR EXISTS (SELECT 1 FROM boards.doc_request r WHERE r.doc_id = b.id AND ( \
                   r.body::text ILIKE ANY($1) OR r.result::text ILIKE ANY($1))) \
        OR b.id = ANY($4) \
    ) ORDER BY b.id LIMIT $3";

impl BoardsPrivacy {
    /// A handler over Boards' platform handles. Its document rewrites go through
    /// `deps.docs`: in a worker that is the collaboration leader's request queue.
    #[must_use]
    pub fn new(deps: BoardsDeps) -> Self {
        Self {
            service: Service::maintenance(deps.clone()),
            deps,
        }
    }

    async fn begin(&self, cx: &PrivacyCtx) -> Result<Tx, PrivacyError> {
        authorize(cx)?;
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, &cx.ctx)
            .await
            .map_err(unavailable)?;
        // Erasure and retention expiry run while a failed purge holds the fence (PL7).
        crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
        Ok(tx)
    }

    fn system() -> Actor {
        Actor::System {
            user_id: SYSTEM_USER_ID,
            component: "privacy.boards".to_owned(),
        }
    }

    /// Redacts the document of a live board as the system, projects it, and folds its updates
    /// into a fresh snapshot.
    async fn rewrite_live(
        &self,
        cx: &PrivacyCtx,
        n: &Needles,
        board: Uuid,
    ) -> Result<(), PrivacyError> {
        // From the first read on: the actor flushes a dirty document before it answers, and the
        // purge fence must not refuse that flush.
        let _privacy = crate::fence::PrivacyGuard::new(board);
        let items = self
            .deps
            .docs
            .load_items(board)
            .await
            .map_err(|e| docs_failure(&e))?;
        let ops = erase::redaction_ops(&items, &|v| n.json(v));
        if !ops.is_empty() {
            self.deps
                .docs
                .redact_ops(board, ops, &Self::system())
                .await
                .map_err(|e| docs_failure(&e))?;
        }
        // The board row's sequence follows the update log (a server operation does not move it
        // itself), then the projection reads the new state, so the compaction below may fold
        // every update row.
        let mut tx = self.begin(cx).await?;
        sqlx::query(
            "UPDATE boards.board SET doc_seq = GREATEST(doc_seq, COALESCE(
                 (SELECT max(seq) FROM boards.doc_update WHERE doc_id = $1), 0)) WHERE id = $1",
        )
        .bind(board)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        self.service
            .project_board(board)
            .await
            .map_err(|e| failure(&e))?;
        self.compact(cx, board).await
    }

    /// Forces the compaction of a board's update rows into its snapshot (no minimum age).
    async fn compact(&self, cx: &PrivacyCtx, board: Uuid) -> Result<(), PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let has_rows: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM boards.doc_update WHERE doc_id = $1)")
                .bind(board)
                .fetch_one(&mut *tx)
                .await
                .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        if !has_rows {
            return Ok(());
        }
        let store = collab_store();
        wrapt_collab::compact::compact_doc(
            &self.deps.db,
            &*store,
            &self.deps.clock,
            None,
            board,
            Duration::ZERO,
        )
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, %board, "the compaction of an erasure failed");
            unavailable(e)
        })?;
        Ok(())
    }

    /// Redacts the stored document of a trashed board directly: it has no collaboration actor
    /// and no live editors.
    async fn rewrite_trashed(
        &self,
        cx: &PrivacyCtx,
        n: &Needles,
        board: Uuid,
    ) -> Result<(), PrivacyError> {
        let mut tx = self.begin(cx).await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('boards.doc:' || $1, 0))")
            .bind(board.to_string())
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        let snapshot =
            sqlx::query("SELECT upto_seq, state FROM boards.doc_snapshot WHERE doc_id = $1")
                .bind(board)
                .fetch_optional(&mut *tx)
                .await
                .map_err(unavailable)?;
        let (mut newest, state): (i64, Option<Vec<u8>>) = match snapshot {
            Some(row) => (
                row.try_get("upto_seq").map_err(unavailable)?,
                Some(row.try_get("state").map_err(unavailable)?),
            ),
            None => (0, None),
        };
        let rows =
            sqlx::query("SELECT seq, update FROM boards.doc_update WHERE doc_id = $1 ORDER BY seq")
                .bind(board)
                .fetch_all(&mut *tx)
                .await
                .map_err(unavailable)?;
        let mut updates = Vec::with_capacity(rows.len());
        for row in &rows {
            let seq: i64 = row.try_get("seq").map_err(unavailable)?;
            newest = newest.max(seq);
            updates.push(row.try_get::<Vec<u8>, _>("update").map_err(unavailable)?);
        }
        if state.is_none() && updates.is_empty() {
            tx.rollback().await.map_err(unavailable)?;
            return Ok(());
        }
        let done = erase::redact_stored(state.as_deref(), &updates, &|v| n.json(v))
            .map_err(|e| docs_failure(&e))?;
        sqlx::query("DELETE FROM boards.doc_update WHERE doc_id = $1")
            .bind(board)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        sqlx::query(
            "INSERT INTO boards.doc_snapshot (doc_id, upto_seq, state, state_vector, created_at) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (doc_id) DO UPDATE SET upto_seq = EXCLUDED.upto_seq, \
                 state = EXCLUDED.state, state_vector = EXCLUDED.state_vector, \
                 created_at = EXCLUDED.created_at",
        )
        .bind(board)
        .bind(newest)
        .bind(&done.state)
        .bind(&done.state_vector)
        .bind(self.deps.clock.now())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(())
    }

    /// The plain-row part of a board's redaction: the title, the description and the graph title,
    /// the item index, the versions that name the subject and the finished request rows.
    async fn clean_board(
        &self,
        cx: &PrivacyCtx,
        n: &Needles,
        board: Uuid,
        pass: &mut Pass,
    ) -> Result<(), PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let row = sqlx::query(
            "SELECT title, description, thumbnail_file_id FROM boards.board \
             WHERE id = $1 FOR UPDATE",
        )
        .bind(board)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let Some(row) = row else {
            tx.rollback().await.map_err(unavailable)?;
            return Ok(());
        };
        // The thumbnail is a picture of the text that was just redacted: it goes, the board
        // stays, and the next editing session draws a new one. The reference is dropped in the
        // same transaction that records the file as a retirement obligation, so a held file or a
        // failing files service leaves the work pending (kept, retried by the housekeeping job
        // and reported), never lost. Obligations of earlier replacements are retried here too.
        let thumbnail: Option<Uuid> = row.try_get("thumbnail_file_id").map_err(unavailable)?;
        if let Some(file) = thumbnail {
            sqlx::query("UPDATE boards.board SET thumbnail_file_id = NULL WHERE id = $1")
                .bind(board)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            sqlx::query(
                "INSERT INTO boards.thumbnail_retirement \
                     (board_id, file_id, created_at, erasure_request) \
                 VALUES ($1, $2, $3, $4) \
                 ON CONFLICT (board_id, file_id) DO UPDATE \
                     SET erasure_request = EXCLUDED.erasure_request",
            )
            .bind(board)
            .bind(file)
            .bind(self.deps.clock.now())
            .bind(cx.request.unwrap_or(Uuid::nil()))
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            pass.titles += 1;
        }
        let title: String = row.try_get("title").map_err(unavailable)?;
        let description: String = row.try_get("description").map_err(unavailable)?;
        let new_title = n.redactor.redact(&title).map(|t| cut_chars(t, 255));
        let new_description = n
            .redactor
            .redact(&description)
            .map(|t| cut_chars(t, 10_000));
        if new_title.is_some() || new_description.is_some() {
            let titled = new_title.is_some();
            let title = new_title.unwrap_or(title);
            let description = new_description.unwrap_or(description);
            sqlx::query(
                "UPDATE boards.board SET title = $2, description = $3, version = version + 1 \
                 WHERE id = $1",
            )
            .bind(board)
            .bind(&title)
            .bind(&description)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            if titled {
                // The graph title mirrors the board's; an ACL-less patch emits no event.
                match self
                    .deps
                    .graph
                    .update_entity(
                        &mut tx,
                        board,
                        EntityMetaPatch {
                            title: Some(title),
                            ..EntityMetaPatch::default()
                        },
                    )
                    .await
                {
                    Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
                    Err(e) => return Err(unavailable(e)),
                }
            }
            pass.titles += 1;
        }
        let indexed: Vec<(String, String)> = sqlx::query_as(
            "SELECT item_id, text FROM boards.item_index \
             WHERE board_id = $1 AND text ILIKE ANY($2)",
        )
        .bind(board)
        .bind(&n.patterns)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        for (item, text) in indexed {
            if let Some(new) = n.redactor.redact(&text) {
                sqlx::query(
                    "UPDATE boards.item_index SET text = $3 WHERE board_id = $1 AND item_id = $2",
                )
                .bind(board)
                .bind(item)
                .bind(new)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                pass.index += 1;
            }
        }
        let versions: Vec<(Uuid, Vec<u8>)> =
            sqlx::query_as("SELECT id, state FROM boards.version WHERE board_id = $1")
                .bind(board)
                .fetch_all(&mut *tx)
                .await
                .map_err(unavailable)?;
        let doomed: Vec<Uuid> = versions
            .into_iter()
            .filter(|(_, state)| bytes_match(n, state))
            .map(|(id, _)| id)
            .collect();
        if !doomed.is_empty() {
            pass.versions += sqlx::query("DELETE FROM boards.version WHERE id = ANY($1)")
                .bind(&doomed)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?
                .rows_affected();
        }
        // A request still waiting for the leader is left to it; finished ones hold the items
        // and operations of the past.
        pass.requests += sqlx::query(
            "DELETE FROM boards.doc_request WHERE doc_id = $1 AND finished_at IS NOT NULL",
        )
        .bind(board)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        tx.commit().await.map_err(unavailable)?;
        // The files service is called with no transaction open: the obligation committed with
        // the redaction, so a crash from here on is rediscovered by the erasure's retry.
        self.settle_obligations(cx, Some(board), None, pass).await
    }

    /// Settles the thumbnail retirement obligations of `board` and/or those recorded for the
    /// erasure `request` (and the nil request): the rows are read in a short transaction, the
    /// files service is called with none open, and each settled obligation is deleted in its own
    /// short transaction. Held and pending ones are counted into `pass` once.
    async fn settle_obligations(
        &self,
        cx: &PrivacyCtx,
        board: Option<Uuid>,
        request: Option<Uuid>,
        pass: &mut Pass,
    ) -> Result<(), PrivacyError> {
        let requests: Option<Vec<Uuid>> = request.map(|r| vec![r, Uuid::nil()]);
        let mut tx = self.begin(cx).await?;
        let rows: Vec<(Uuid, Uuid, i64)> = sqlx::query_as(
            "SELECT t.board_id, t.file_id, b.number FROM boards.thumbnail_retirement t \
             JOIN boards.board b ON b.id = t.board_id \
             WHERE ($1::uuid IS NULL OR t.board_id = $1) \
               AND ($2::uuid[] IS NULL OR t.erasure_request = ANY($2)) \
             ORDER BY t.created_at, t.file_id",
        )
        .bind(board)
        .bind(&requests)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        for (board_id, file, number) in rows {
            // A hold placed after the redaction committed still keeps the obligation: no Files
            // call, reported retained like any held board.
            if cx.holds.is_held(board_id) {
                if pass.counted.insert((board_id, file)) {
                    pass.files_held += 1;
                }
                continue;
            }
            let key = format!("{}-{number}", wrapt_boards_api::PREFIX);
            match crate::housekeeping::settle_file(&*self.deps.files_eraser, &key, file).await {
                crate::housekeeping::Settled::Done => {
                    let mut tx = self.begin(cx).await?;
                    sqlx::query(
                        "DELETE FROM boards.thumbnail_retirement \
                         WHERE board_id = $1 AND file_id = $2",
                    )
                    .bind(board_id)
                    .bind(file)
                    .execute(&mut *tx)
                    .await
                    .map_err(unavailable)?;
                    tx.commit().await.map_err(unavailable)?;
                }
                crate::housekeeping::Settled::Held => {
                    if pass.counted.insert((board_id, file)) {
                        pass.files_held += 1;
                    }
                }
                crate::housekeeping::Settled::Pending => {
                    if pass.counted.insert((board_id, file)) {
                        pass.files_pending += 1;
                    }
                }
            }
        }
        Ok(())
    }

    /// The boards whose subject text survives only in a stored document state: the document of
    /// each board (snapshot with update rows) and each version are decoded and read as items,
    /// in keyset batches. Raw SQL cannot match text that different clients typed apart.
    async fn history_boards(
        &self,
        cx: &PrivacyCtx,
        n: &Needles,
    ) -> Result<Vec<Uuid>, PrivacyError> {
        let mut found = BTreeSet::new();
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            let boards: Vec<Uuid> = sqlx::query_scalar(
                "SELECT doc_id FROM (SELECT doc_id FROM boards.doc_snapshot \
                                     UNION SELECT doc_id FROM boards.doc_update) d \
                 WHERE doc_id > $1 ORDER BY doc_id LIMIT $2",
            )
            .bind(after)
            .bind(HISTORY_BATCH)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            let Some(&last) = boards.last() else {
                tx.rollback().await.map_err(unavailable)?;
                break;
            };
            for board in boards {
                let snapshot: Option<Vec<u8>> =
                    sqlx::query_scalar("SELECT state FROM boards.doc_snapshot WHERE doc_id = $1")
                        .bind(board)
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(unavailable)?;
                let updates: Vec<Vec<u8>> = sqlx::query_scalar(
                    "SELECT update FROM boards.doc_update WHERE doc_id = $1 ORDER BY seq",
                )
                .bind(board)
                .fetch_all(&mut *tx)
                .await
                .map_err(unavailable)?;
                let names = match erase::stored_items(snapshot.as_deref(), &updates) {
                    Ok(items) => items_match(n, &items),
                    // Not a document: the byte search is the best that can be done.
                    Err(_) => snapshot.iter().any(|b| bytes_match(n, b)),
                };
                if names {
                    found.insert(board);
                }
            }
            tx.rollback().await.map_err(unavailable)?;
            after = last;
        }
        let mut after = String::new();
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<(Uuid, String, Vec<u8>)> = sqlx::query_as(
                "SELECT board_id, id::text, state FROM boards.version \
                 WHERE id::text > $1 ORDER BY id::text LIMIT $2",
            )
            .bind(&after)
            .bind(HISTORY_BATCH)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            tx.rollback().await.map_err(unavailable)?;
            let Some(last) = rows.last().map(|r| r.1.clone()) else {
                break;
            };
            for (board, _, bytes) in rows {
                if !found.contains(&board) && bytes_match(n, &bytes) {
                    found.insert(board);
                }
            }
            after = last;
        }
        Ok(found.into_iter().collect())
    }

    async fn redact_boards(&self, cx: &PrivacyCtx, n: &Needles) -> Result<Pass, PrivacyError> {
        let history = self.history_boards(cx, n).await?;
        let mut pass = Pass::default();
        // First what an earlier run of this request committed and did not settle (a crash after
        // its commit), whether or not any board still names the subject.
        self.settle_obligations(cx, None, Some(cx.request.unwrap_or(Uuid::nil())), &mut pass)
            .await?;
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
                self.clean_board(cx, n, id, &mut pass).await?;
                pass.redacted += 1;
            }
            after = last;
        }
    }

    async fn redact_agent_edits(&self, cx: &PrivacyCtx, n: &Needles) -> Result<Pass, PrivacyError> {
        type EditRow = (Uuid, Uuid, Value, Value, Value, Value);
        let mut pass = Pass::default();
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<EditRow> = sqlx::query_as(
                "SELECT id, board_id, actor, ops, before, summary FROM boards.agent_edit \
                 WHERE id > $2 AND (actor::text ILIKE ANY($1) OR ops::text ILIKE ANY($1) \
                     OR before::text ILIKE ANY($1) OR summary::text ILIKE ANY($1)) \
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
            for (id, board, mut actor, mut ops, mut before, mut summary) in rows {
                let changed = n.json(&mut actor)
                    | n.json(&mut ops)
                    | n.json(&mut before)
                    | n.json(&mut summary);
                if !changed {
                    continue;
                }
                if cx.holds.is_held(board) {
                    pass.held += 1;
                    continue;
                }
                sqlx::query(
                    "UPDATE boards.agent_edit SET actor = $2, ops = $3, before = $4, summary = $5
                     WHERE id = $1",
                )
                .bind(id)
                .bind(actor)
                .bind(ops)
                .bind(before)
                .bind(summary)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            after = last;
        }
    }

    /// Redacts the stored results of the agent ledgers that name the subject: the replay rows of
    /// MCP calls (`boards.tool_request`) and the recorded results and inverses of applied
    /// proposals (`boards.apply_ledger`). The rows stay, with their keys, `fenced_through` and
    /// the operation: only the text inside `result` is replaced, so the exactly-once fence and
    /// the replay of an unchanged request keep working. Returns `(tool requests, ledger rows)`.
    async fn redact_ledgers(&self, cx: &PrivacyCtx, n: &Needles) -> Result<Ledgers, PrivacyError> {
        let mut out = Ledgers::default();
        let mut tx = self.begin(cx).await?;
        let rows: Vec<(String, String, Value, Option<Uuid>)> = sqlx::query_as(
            "SELECT actor_key, idempotency_key, result, board_id FROM boards.tool_request
             WHERE result::text ILIKE ANY($1) ORDER BY actor_key, idempotency_key
             FOR UPDATE",
        )
        .bind(&n.patterns)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        for (actor, key, mut result, board) in rows {
            if board.is_some_and(|b| cx.holds.is_held(b)) {
                out.tool_held += 1;
                continue;
            }
            if n.json(&mut result) {
                sqlx::query(
                    "UPDATE boards.tool_request SET result = $3
                     WHERE actor_key = $1 AND idempotency_key = $2",
                )
                .bind(actor)
                .bind(key)
                .bind(result)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                out.tool += 1;
            }
        }
        let rows: Vec<(Uuid, String, Value, Option<Uuid>)> = sqlx::query_as(
            "SELECT proposal_id, operation, result, board_id FROM boards.apply_ledger
             WHERE result::text ILIKE ANY($1) ORDER BY proposal_id, operation FOR UPDATE",
        )
        .bind(&n.patterns)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        for (proposal, operation, mut result, board) in rows {
            if board.is_some_and(|b| cx.holds.is_held(b)) {
                out.ledger_held += 1;
                continue;
            }
            if n.json(&mut result) {
                sqlx::query(
                    "UPDATE boards.apply_ledger SET result = $3
                     WHERE proposal_id = $1 AND operation = $2",
                )
                .bind(proposal)
                .bind(operation)
                .bind(result)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                out.ledger += 1;
            }
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(out)
    }

    /// Deletes the replay rows the agent ledgers hold for the subject's own calls (their
    /// `actor_key` ends with their user id).
    async fn delete_own_requests(
        &self,
        cx: &PrivacyCtx,
        user_ids: &[Uuid],
    ) -> Result<(u64, u64), PrivacyError> {
        let ids: Vec<String> = user_ids.iter().map(Uuid::to_string).collect();
        let held: Vec<Uuid> = cx.holds.iter().collect();
        let mut tx = self.begin(cx).await?;
        // A held board's replay rows stay.
        let kept: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM boards.tool_request
             WHERE right(actor_key, 36) = ANY($1) AND board_id = ANY($2)",
        )
        .bind(&ids)
        .bind(&held)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let done = sqlx::query(
            "DELETE FROM boards.tool_request
             WHERE right(actor_key, 36) = ANY($1) AND NOT (COALESCE(board_id = ANY($2), false))",
        )
        .bind(&ids)
        .bind(&held)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        tx.commit().await.map_err(unavailable)?;
        Ok((done, u64::try_from(kept).unwrap_or(0)))
    }

    /// Deletes the ledger rows older than `before` that no held board needs: replay rows by
    /// their creation time, ledger rows by the logical time of their recorded result (a row
    /// that only holds a fence has no date and stays). A row whose result names an edit of a
    /// held board stays with it. Returns `(tool requests, ledger rows)`.
    async fn expire_ledgers(
        &self,
        cx: &Ctx,
        before: wrapt_core::time::Timestamp,
        held: &[Uuid],
    ) -> Result<(u64, u64), PrivacyError> {
        let mut tool = 0_u64;
        let mut ledger = 0_u64;
        for _ in 0..AGENT_EDIT_BATCHES {
            let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx)
                .await
                .map_err(unavailable)?;
            let t = sqlx::query(
                "DELETE FROM boards.tool_request r WHERE (r.actor_key, r.idempotency_key) IN (
                     SELECT q.actor_key, q.idempotency_key FROM boards.tool_request q
                      WHERE q.created_at < $1
                        AND NOT COALESCE(q.board_id = ANY($3), false)
                        AND NOT EXISTS (SELECT 1 FROM boards.agent_edit e
                                         WHERE e.board_id = ANY($3)
                                           AND e.id::text = q.result->>'revert_token')
                      ORDER BY q.created_at LIMIT $2 FOR UPDATE SKIP LOCKED)",
            )
            .bind(before)
            .bind(AGENT_EDIT_BATCH)
            .bind(held)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
            let l = sqlx::query(
                "DELETE FROM boards.apply_ledger a WHERE (a.proposal_id, a.operation) IN (
                     SELECT q.proposal_id, q.operation FROM boards.apply_ledger q
                      WHERE q.result IS NOT NULL
                        AND (q.result->>'at')::timestamptz < $1
                        AND NOT COALESCE(q.board_id = ANY($3), false)
                        AND NOT EXISTS (SELECT 1 FROM boards.agent_edit e
                                         WHERE e.board_id = ANY($3)
                                           AND e.id::text = q.result->'inverse'->>'agent_edit_id')
                      ORDER BY q.proposal_id LIMIT $2 FOR UPDATE SKIP LOCKED)",
            )
            .bind(before)
            .bind(AGENT_EDIT_BATCH)
            .bind(held)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
            tx.commit().await.map_err(unavailable)?;
            tool += t;
            ledger += l;
            let full = u64::try_from(AGENT_EDIT_BATCH).unwrap_or(u64::MAX);
            if t < full && l < full {
                break;
            }
        }
        Ok((tool, ledger))
    }

    /// Delete mode: the subject's own records.
    async fn delete_own(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        report: &mut EraseReport,
    ) -> Result<(), PrivacyError> {
        let dropped = self
            .service
            .drop_members_of(&cx.ctx, &s.user_ids)
            .await
            .map_err(|e| failure(&e))?;
        report.add(MEMBER, EraseAction::Deleted, dropped);
        let mut tx = self.begin(cx).await?;
        let shortcuts = sqlx::query("DELETE FROM boards.user_shortcut WHERE user_id = ANY($1)")
            .bind(&s.user_ids)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
        let mut stars = 0_u64;
        for user in &s.user_ids {
            stars += sqlx::query(
                "UPDATE boards.board SET starred_by = array_remove(starred_by, $1), \
                     last_opened = last_opened - $2 \
                 WHERE starred_by @> ARRAY[$1]::uuid[] OR last_opened ? $2",
            )
            .bind(user)
            .bind(user.to_string())
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
        }
        let hints = sqlx::query("DELETE FROM boards.doc_client WHERE actor_id = ANY($1)")
            .bind(&s.user_ids)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
        tx.commit().await.map_err(unavailable)?;
        report.add(BOARD, EraseAction::Redacted, stars);
        report.add(CLIENT, EraseAction::Deleted, hints);
        report.add(SHORTCUT, EraseAction::Deleted, shortcuts);
        Ok(())
    }

    /// The items of a board, live or stored.
    async fn items_of(
        &self,
        cx: &PrivacyCtx,
        board: Uuid,
        trashed: bool,
    ) -> Result<Vec<BoardItem>, PrivacyError> {
        if !trashed {
            return self
                .deps
                .docs
                .load_items(board)
                .await
                .map_err(|e| docs_failure(&e));
        }
        let mut tx = self.begin(cx).await?;
        let state: Option<Vec<u8>> =
            sqlx::query_scalar("SELECT state FROM boards.doc_snapshot WHERE doc_id = $1")
                .bind(board)
                .fetch_optional(&mut *tx)
                .await
                .map_err(unavailable)?;
        let updates: Vec<Vec<u8>> = sqlx::query_scalar(
            "SELECT update FROM boards.doc_update WHERE doc_id = $1 ORDER BY seq",
        )
        .bind(board)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        erase::stored_items(state.as_deref(), &updates).map_err(|e| docs_failure(&e))
    }

    /// Deletes agent-edit records created before `before`, in bounded batches, skipping the
    /// boards under a legal hold. Versions are untouched. `doc_update.agent_edit_id` has no
    /// foreign key (an attribution hint) and keeps pointing at the deleted id.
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
            let done = sqlx::query(
                "DELETE FROM boards.agent_edit WHERE id IN (
                     SELECT id FROM boards.agent_edit
                      WHERE created_at < $1 AND board_id <> ALL($3)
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
}

type ExportedBoard = (Uuid, i64, String, bool, String, String, bool);

#[async_trait]
impl PrivacyHandler for BoardsPrivacy {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        let needles = Needles::new(s)?;
        let history = self.history_boards(cx, &needles).await?;
        let mut tx = self.begin(cx).await?;
        let text_ids: Vec<String> = s.user_ids.iter().map(Uuid::to_string).collect();
        let c: (i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64) = sqlx::query_as(
            "SELECT \
             (SELECT count(*) FROM boards.board WHERE created_by = ANY($1)), \
             (SELECT count(*) FROM boards.board WHERE owner_id = ANY($1)), \
             (SELECT count(*) FROM boards.board WHERE updated_by = ANY($1)), \
             (SELECT count(*) FROM boards.board_member WHERE principal = ANY($1)), \
             (SELECT count(*) FROM boards.version WHERE created_by = ANY($1)), \
             (SELECT count(*) FROM boards.doc_client WHERE actor_id = ANY($1)), \
             (SELECT count(*) FROM boards.board WHERE starred_by && $1), \
             (SELECT count(*) FROM boards.agent_edit WHERE actor::text ILIKE ANY($2) \
                 OR ops::text ILIKE ANY($2) OR before::text ILIKE ANY($2) \
                 OR summary::text ILIKE ANY($2)), \
             (SELECT count(*) FROM boards.tool_request WHERE right(actor_key, 36) = ANY($3)), \
             (SELECT count(*) FROM boards.tool_request WHERE result::text ILIKE ANY($2)), \
             (SELECT count(*) FROM boards.apply_ledger WHERE result::text ILIKE ANY($2)), \
             (SELECT count(*) FROM boards.user_shortcut WHERE user_id = ANY($1))",
        )
        .bind(&s.user_ids)
        .bind(&needles.patterns)
        .bind(&text_ids)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let boards: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM ({}) c",
            CANDIDATES.replace("ORDER BY b.id LIMIT $3", "AND $3 > 0")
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
            (BOARD, "created_by", c.0),
            (BOARD, "owner", c.1),
            (BOARD, "updated_by", c.2),
            (MEMBER, "member", c.3),
            (VERSION, "created_by", c.4),
            (CLIENT, "actor", c.5),
            (BOARD, "starred", c.6),
            (AGENT_EDIT, "text", c.7),
            (TOOL_REQUEST, "actor", c.8),
            (TOOL_REQUEST, "text", c.9),
            (LEDGER, "text", c.10),
            (SHORTCUT, "own", c.11),
            (BOARD, "text", boards),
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
        // The boards the subject owns, created, belongs to or edited.
        let boards: Vec<ExportedBoard> = sqlx::query_as(
            "SELECT b.id, b.number, b.title, b.deleted_at IS NOT NULL, \
                    b.created_at::text, b.updated_at::text, \
                    (b.owner_id = ANY($1) OR b.created_by = ANY($1)) \
             FROM boards.board b \
             WHERE b.owner_id = ANY($1) OR b.created_by = ANY($1) \
                OR EXISTS (SELECT 1 FROM boards.board_member m \
                           WHERE m.board_id = b.id AND m.principal = ANY($1)) \
                OR EXISTS (SELECT 1 FROM boards.doc_client c \
                           WHERE c.doc_id = b.id AND c.actor_id = ANY($1)) \
                OR EXISTS (SELECT 1 FROM boards.doc_update u \
                           WHERE u.doc_id = b.id AND u.actor_ids && $1) \
             ORDER BY b.created_at, b.id",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let shortcuts: Vec<(serde_json::Value, String)> = sqlx::query_as(
            "SELECT bindings, updated_at::text FROM boards.user_shortcut
             WHERE user_id = ANY($1) ORDER BY user_id",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let ids: Vec<Uuid> = boards.iter().map(|b| b.0).collect();
        let acls = self
            .deps
            .graph
            .entity_acl_any(&mut tx, &ids)
            .await
            .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let actors: Vec<String> = s.user_ids.iter().map(|u| format!("user:{u}")).collect();
        let mut rows = Vec::new();
        for (id, number, title, trashed, created, updated, own) in boards {
            let items = self.items_of(cx, id, trashed).await?;
            let authored: Vec<BoardItem> = items
                .into_iter()
                .filter(|i| i.by.as_ref().is_some_and(|by| actors.contains(by)))
                .collect();
            // A board the person only belongs to, with nothing of their own on it, is not their
            // record; one they own or created is, with the items they authored (maybe none).
            if authored.is_empty() && !own {
                continue;
            }
            let portable = serde_json::to_value(BoardJson::new(authored)).map_err(unavailable)?;
            rows.push(ExportRow {
                acl: Some(acl_of(&acls, id)),
                data: json!({
                    "ref": format!("{PREFIX}-{number}"),
                    "title": title,
                    "created_at": created,
                    "updated_at": updated,
                    "relation": if own { "owner" } else { "author" },
                    "board": portable,
                }),
            });
        }
        let mut bundle = ExportBundle::new(MODULE);
        if !rows.is_empty() {
            bundle.sections.push(ExportSection {
                store: BOARD.to_owned(),
                rows,
            });
        }
        if !shortcuts.is_empty() {
            bundle.sections.push(ExportSection {
                store: SHORTCUT.to_owned(),
                rows: shortcuts
                    .into_iter()
                    .map(|(bindings, updated)| ExportRow {
                        // A personal preference record with no entity ACL.
                        acl: None,
                        data: json!({"bindings": bindings, "updated_at": updated}),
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
            let (replays, kept) = self.delete_own_requests(cx, &s.user_ids).await?;
            report.add(TOOL_REQUEST, EraseAction::Deleted, replays);
            if kept > 0 {
                report.add(TOOL_REQUEST, retained(), kept);
            }
        }

        let pass = self.redact_boards(cx, &needles).await?;
        report.add(SNAPSHOT, EraseAction::Redacted, pass.redacted);
        report.add(BOARD, EraseAction::Redacted, pass.titles);
        report.add(INDEX, EraseAction::Redacted, pass.index);
        report.add(VERSION, EraseAction::Deleted, pass.versions);
        report.add(REQUEST, EraseAction::Deleted, pass.requests);
        if pass.held > 0 {
            report.add(BOARD, retained(), pass.held);
        }
        if pass.files_held > 0 {
            report.add(BOARD, retained(), pass.files_held);
        }
        if pass.files_pending > 0 {
            report.add(BOARD, cleanup_pending(), pass.files_pending);
        }
        let ledgers = self.redact_ledgers(cx, &needles).await?;
        report.add(TOOL_REQUEST, EraseAction::Redacted, ledgers.tool);
        report.add(LEDGER, EraseAction::Redacted, ledgers.ledger);
        if ledgers.tool_held > 0 {
            report.add(TOOL_REQUEST, retained(), ledgers.tool_held);
        }
        if ledgers.ledger_held > 0 {
            report.add(LEDGER, retained(), ledgers.ledger_held);
        }
        let edits = self.redact_agent_edits(cx, &needles).await?;
        report.add(AGENT_EDIT, EraseAction::Redacted, edits.redacted);
        if edits.held > 0 {
            report.add(AGENT_EDIT, retained(), edits.held);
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
        let held: Vec<Uuid> = cutoffs.holds.iter().collect();
        if let Some(before) = cutoffs.cutoff(TRASH_RULE) {
            let mut purged = 0_u64;
            for _ in 0..PURGE_BATCHES {
                let done = self
                    .service
                    .purge_due(before, &held)
                    .await
                    .map_err(|e| failure(&e))?;
                purged += u64::from(done);
                if done == 0 {
                    break;
                }
            }
            report.add(TRASH_RULE, BOARD, purged);
        }
        if let Some(before) = cutoffs.cutoff(AUTO_VERSION_RULE) {
            let pruned = self
                .service
                .prune_auto_versions(before, &held)
                .await
                .map_err(|e| failure(&e))?;
            report.add(AUTO_VERSION_RULE, VERSION, pruned);
        }
        if let Some(before) = cutoffs.cutoff(AGENT_EDIT_RULE) {
            let deleted = self.expire_agent_edits(&cx.ctx, before, &held).await?;
            report.add(AGENT_EDIT_RULE, AGENT_EDIT, deleted);
            let (tool, ledger) = self.expire_ledgers(&cx.ctx, before, &held).await?;
            report.add(AGENT_EDIT_RULE, TOOL_REQUEST, tool);
            report.add(AGENT_EDIT_RULE, LEDGER, ledger);
        }
        Ok(report)
    }
}
