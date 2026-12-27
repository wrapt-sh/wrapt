//! The projection of a board's document (plan BD1b task 6, ADR-0101 section 5): the job
//! `boards.project` reads the live document through [`BoardDocs`](crate::BoardDocs) and writes
//!
//! - `boards.item_index`, one row for each item (type, plain text, `ref`, frame, world box);
//! - `board.item_count` and `board.projected_seq`, which is also the compaction watermark;
//! - the `board_item` links of the link graph (`ref_card` and `[[REF]]` chips, anchor `#item`);
//! - one `boards.board.edited` event for the run when something changed.
//!
//! A flush of people's changes enqueues the job two seconds out, once per burst
//! ([`JobTrigger`]); server operations (copy, template, restore) project synchronously. The job
//! always reads the document, so an index never depends on update rows surviving.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_boards_api::{BoardEditedV1, BoardItem};
use wrapt_collab::CollabError;
use wrapt_core::Ctx;
use wrapt_core::principal::Principal;
use wrapt_core::refs::{Anchor, Fragment, Ref};
use wrapt_db::Tx;
use wrapt_graph::{
    Access, GraphError, LinkDirection, LinkKey, LinkSource, LinksQuery, NewLink, ResolveState,
};
use wrapt_jobs::{JobCtx, JobDraft, JobError, JobHandler, JobSpec, LateJobs};

use crate::collab::ProjectionTrigger;
use crate::collab::text::markdown_plain;
use crate::events::BOARD_EDITED;
use crate::repo::{self, Which};
use crate::service::{Failure, Service, unavailable};

/// The job kind.
pub const PROJECT_KIND: &str = "boards.project";
/// The link kind of the graph: a board item that points at an entity.
pub(crate) const LINK_KIND: &str = "board_item";

/// How long a projection waits after the first flush of a burst.
const DELAY: Duration = Duration::from_secs(2);
/// How many times one run goes round when flushes keep arriving.
const MAX_PASSES: usize = 4;
/// The most boards one sweep projects.
pub(crate) const SWEEP_BATCH: i64 = 50;

/// The arguments of `boards.project`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) struct ProjectArgs {
    pub(crate) board_id: Uuid,
}

// ---------------------------------------------------------------- what an item gives the index

/// One item as the index holds it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Entry {
    pub(crate) id: String,
    pub(crate) kind: String,
    pub(crate) text: String,
    pub(crate) reference: Option<String>,
    pub(crate) frame: Option<String>,
    pub(crate) bbox: [f64; 4],
}

/// The type-data keys whose text is searchable (`name` is a file card's, `url`, `description` and
/// `site` an embed's; table cells and tags are read separately).
const TEXT_KEYS: [&str; 8] = [
    "title",
    "body",
    "alt",
    "caption",
    "name",
    "url",
    "description",
    "site",
];

/// The Markdown strings an item carries: its text, a connector label and the text-like data.
fn markdown_of(item: &BoardItem) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    if let Some(text) = item.text.as_deref() {
        out.push(text);
    }
    if let Some(label) = item.c.as_ref().and_then(|c| c.lb.as_deref()) {
        out.push(label);
    }
    for key in TEXT_KEYS {
        if let Some(text) = item.d.get(key).and_then(serde_json::Value::as_str) {
            out.push(text);
        }
    }
    // Table cells, flattened row by row.
    if let Some(rows) = item.d.get("cells").and_then(serde_json::Value::as_array) {
        for row in rows.iter().filter_map(serde_json::Value::as_array) {
            out.extend(row.iter().filter_map(serde_json::Value::as_str));
        }
    }
    out
}

/// The tags of an item (`d.tags`).
pub(crate) fn tags_of(item: &BoardItem) -> Vec<&str> {
    item.d
        .get("tags")
        .and_then(serde_json::Value::as_array)
        .map(|tags| tags.iter().filter_map(serde_json::Value::as_str).collect())
        .unwrap_or_default()
}

/// What the index and `q` searches match: [`plain_of`] and the tags.
pub(crate) fn search_of(item: &BoardItem) -> String {
    let mut text = plain_of(item);
    for tag in tags_of(item) {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(tag);
    }
    text
}

pub(crate) fn plain_of(item: &BoardItem) -> String {
    markdown_of(item)
        .into_iter()
        .map(markdown_plain)
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The reference a `ref_card` shows.
pub(crate) fn card_ref(item: &BoardItem) -> Option<Ref> {
    if item.t != "ref_card" {
        return None;
    }
    item.d.get("ref")?.as_str()?.parse().ok()
}

/// The world box of every item: a child's position is relative to its frame (frames never
/// nest); a connector spans its two ends.
pub(crate) fn world_boxes(items: &[BoardItem]) -> BTreeMap<&str, [f64; 4]> {
    let frames: BTreeMap<&str, (f64, f64)> = items
        .iter()
        .filter(|i| i.t == "frame")
        .map(|i| (i.id.as_str(), (i.x, i.y)))
        .collect();
    let mut out: BTreeMap<&str, [f64; 4]> = BTreeMap::new();
    for item in items.iter().filter(|i| i.t != "connector") {
        let (dx, dy) = item
            .p
            .as_deref()
            .and_then(|p| frames.get(p))
            .copied()
            .unwrap_or((0.0, 0.0));
        out.insert(item.id.as_str(), [item.x + dx, item.y + dy, item.w, item.h]);
    }
    for item in items.iter().filter(|i| i.t == "connector") {
        let Some(c) = item.c.as_ref() else {
            out.insert(item.id.as_str(), [0.0; 4]);
            continue;
        };
        let points: Vec<[f64; 2]> = [&c.a, &c.b]
            .into_iter()
            .filter_map(|end| match (&end.i, end.x, end.y) {
                (Some(target), _, _) => out
                    .get(target.as_str())
                    .map(|b| [b[0] + b[2] / 2.0, b[1] + b[3] / 2.0])
                    .or(end.pt),
                (None, Some(x), Some(y)) => Some([x, y]),
                _ => end.pt,
            })
            .collect();
        let bbox = if points.is_empty() {
            [0.0; 4]
        } else {
            let fold = |pick: fn([f64; 2]) -> f64, f: fn(f64, f64) -> f64| {
                points.iter().map(|p| pick(*p)).reduce(f).unwrap_or(0.0)
            };
            let (x0, x1) = (fold(|p| p[0], f64::min), fold(|p| p[0], f64::max));
            let (y0, y1) = (fold(|p| p[1], f64::min), fold(|p| p[1], f64::max));
            [x0, y0, x1 - x0, y1 - y0]
        };
        out.insert(item.id.as_str(), bbox);
    }
    out
}

/// The index rows of a document.
pub(crate) fn entries(items: &[BoardItem]) -> Vec<Entry> {
    let boxes = world_boxes(items);
    items
        .iter()
        .map(|item| Entry {
            id: item.id.clone(),
            kind: item.t.clone(),
            text: search_of(item),
            reference: card_ref(item).map(|r| r.to_string()),
            frame: item.p.clone(),
            bbox: boxes.get(item.id.as_str()).copied().unwrap_or([0.0; 4]),
        })
        .collect()
}

/// Every `(item, target)` pair of the document: a `ref_card`'s reference and each explicit
/// `[[REF]]` chip in the item's text.
pub(crate) fn references(items: &[BoardItem]) -> BTreeSet<(String, Ref)> {
    let mut out = BTreeSet::new();
    for item in items {
        if let Some(reference) = card_ref(item) {
            out.insert((item.id.clone(), reference));
        }
        for markdown in markdown_of(item) {
            for found in wrapt_core::refs::extract(markdown, |_| false) {
                if found.explicit {
                    out.insert((item.id.clone(), found.reference));
                }
            }
        }
    }
    out
}

/// What changed between two sets of index rows, by item type.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Diff {
    pub(crate) added: BTreeMap<String, u32>,
    pub(crate) changed: BTreeMap<String, u32>,
    pub(crate) deleted: BTreeMap<String, u32>,
    /// Ids to write (added and changed) and to remove.
    pub(crate) upsert: Vec<usize>,
    pub(crate) remove: Vec<String>,
}

impl Diff {
    pub(crate) fn is_empty(&self) -> bool {
        self.upsert.is_empty() && self.remove.is_empty()
    }
}

pub(crate) fn diff(old: &[Entry], new: &[Entry]) -> Diff {
    let old: BTreeMap<&str, &Entry> = old.iter().map(|e| (e.id.as_str(), e)).collect();
    let mut out = Diff::default();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for (n, entry) in new.iter().enumerate() {
        seen.insert(entry.id.as_str());
        match old.get(entry.id.as_str()) {
            None => {
                *out.added.entry(entry.kind.clone()).or_insert(0) += 1;
                out.upsert.push(n);
            }
            Some(before) if *before != entry => {
                *out.changed.entry(entry.kind.clone()).or_insert(0) += 1;
                out.upsert.push(n);
            }
            Some(_) => {}
        }
    }
    for (id, entry) in old {
        if !seen.contains(id) {
            *out.deleted.entry(entry.kind.clone()).or_insert(0) += 1;
            out.remove.push(id.to_owned());
        }
    }
    out
}

// ---------------------------------------------------------------- the run

impl Service {
    /// Projects the document of `board` once: the whole of the module's derived state. Returns
    /// the document sequence that was projected, `None` when the board is gone or trashed.
    pub(crate) async fn project_board(&self, board: Uuid) -> Result<Option<i64>, Failure> {
        let cx = Ctx::system("boards.projection", self.deps.clock.clone());
        // The sequence first: whatever the document holds when it is read next is at least this.
        let mut tx = self.begin(&cx).await?;
        let Some(row) = repo::find(&mut tx, Which::Id(board), false).await? else {
            return Ok(None);
        };
        tx.rollback().await?;
        if row.deleted_at.is_some() {
            return Ok(None);
        }
        let snapshot = self.deps.docs.load_snapshot(board).await?;
        // The sequence the snapshot itself includes; a store with no ordering falls back to the
        // sequence the board row held before the read (whatever was read is at least that).
        let seq = snapshot.seq.unwrap_or(row.doc_seq);
        let items = snapshot.items;
        let new = entries(&items);
        let wanted = references(&items);

        let mut tx = self.begin_write(&cx).await?;
        let Some(row) = repo::find(&mut tx, Which::Id(board), true).await? else {
            return Ok(None);
        };
        if row.deleted_at.is_some() {
            return Ok(None);
        }
        // A run that read its snapshot before a newer run committed must not write it over the
        // newer index and links: under the lock it is skipped, and the newer watermark stands.
        if snapshot.seq.is_some() && seq < row.projected_seq {
            tx.rollback().await?;
            return Ok(Some(row.projected_seq));
        }
        let old = read_index(&mut tx, board).await?;
        let diff = diff(&old, &new);
        write_index(&mut tx, board, &new, &diff, cx.now()).await?;
        self.sync_links(&mut tx, board, &wanted).await?;
        let count = i32::try_from(new.len()).unwrap_or(i32::MAX);
        let previous = row.projected_seq;
        let covered = previous.max(seq);
        let last_author: Option<Uuid> = if diff.is_empty() {
            None
        } else {
            sqlx::query_scalar(
                "SELECT actor_ids[1] FROM boards.doc_update
                 WHERE doc_id = $1 AND seq > $2 AND seq <= $3 AND cardinality(actor_ids) > 0
                 ORDER BY seq DESC LIMIT 1",
            )
            .bind(board)
            .bind(previous)
            .bind(covered)
            .fetch_optional(&mut *tx)
            .await?
        };
        sqlx::query(
            "UPDATE boards.board SET item_count = $2, projected_seq = $3,
                 version = version + CASE WHEN $4 THEN 1 ELSE 0 END,
                 updated_at = CASE WHEN $4 THEN $5 ELSE updated_at END,
                 updated_by = CASE WHEN $4 THEN COALESCE($6, updated_by) ELSE updated_by END
             WHERE id = $1",
        )
        .bind(board)
        .bind(count)
        .bind(covered)
        .bind(!diff.is_empty())
        .bind(cx.now())
        .bind(last_author)
        .execute(&mut *tx)
        .await?;
        if !diff.is_empty() {
            let authors: Vec<Uuid> = sqlx::query_scalar(
                "SELECT DISTINCT a FROM boards.doc_update u, unnest(u.actor_ids) AS a
                 WHERE u.doc_id = $1 AND u.seq > $2 AND u.seq <= $3 ORDER BY a",
            )
            .bind(board)
            .bind(previous)
            .bind(covered)
            .fetch_all(&mut *tx)
            .await?;
            let saved = repo::find(&mut tx, Which::Id(board), false)
                .await?
                .ok_or_else(|| unavailable("a board vanished inside its transaction"))?;
            let payload = BoardEditedV1 {
                authors,
                added: diff.added,
                changed: diff.changed,
                deleted: diff.deleted,
                item_count: count,
                doc_seq: covered,
            };
            self.emit(&mut tx, BOARD_EDITED, &saved, &payload, None)
                .await?;
        }
        tx.commit().await?;
        Ok(Some(covered))
    }

    /// Projects after a server operation. A failure is logged and left to the job and the sweep:
    /// the operation itself has succeeded.
    pub(crate) async fn project_after(&self, board: Uuid) {
        if let Err(error) = self.project_board(board).await {
            tracing::warn!(%board, error = ?error, "the projection after a server operation failed");
        }
    }

    /// Makes the graph's `board_item` links of `board` equal `wanted`: resolves the targets (the
    /// existence rule: a target that does not exist or is gone gives no link), adds the missing
    /// links and removes the stale ones.
    async fn sync_links(
        &self,
        tx: &mut Tx,
        board: Uuid,
        wanted: &BTreeSet<(String, Ref)>,
    ) -> Result<(), Failure> {
        let refs: Vec<Ref> = wanted
            .iter()
            .map(|(_, r)| r.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut targets: BTreeMap<Ref, Uuid> = BTreeMap::new();
        // Targets the document still names but that are gone for now (trashed): their links stay.
        let mut gone: BTreeMap<Ref, Uuid> = BTreeMap::new();
        if !refs.is_empty() {
            let resolved = self
                .deps
                .graph
                .resolve(tx, &Principal::system(), &refs)
                .await?;
            for (reference, resolution) in refs.iter().zip(resolved) {
                let Some(id) = resolution.id.filter(|id| *id != board) else {
                    continue;
                };
                match resolution.state {
                    ResolveState::Active | ResolveState::Archived => {
                        targets.insert(reference.clone(), id);
                    }
                    ResolveState::Deleted => {
                        gone.insert(reference.clone(), id);
                    }
                    _ => {}
                }
            }
        }
        let want: BTreeSet<(Uuid, String)> = wanted
            .iter()
            .filter_map(|(item, r)| targets.get(r).map(|id| (*id, item.clone())))
            .collect();
        let kept: BTreeSet<(Uuid, String)> = wanted
            .iter()
            .filter_map(|(item, r)| gone.get(r).map(|id| (*id, item.clone())))
            .collect();
        let mut have: BTreeSet<(Uuid, String)> = BTreeSet::new();
        let mut after = None;
        loop {
            let page = self
                .deps
                .graph
                .links(
                    tx,
                    &Principal::system(),
                    board,
                    &LinksQuery {
                        direction: LinkDirection::Out,
                        kind: Some(LINK_KIND.to_owned()),
                        include_inactive: true,
                        after,
                        limit: LinksQuery::MAX_LIMIT,
                        ..LinksQuery::default()
                    },
                )
                .await?;
            for link in page.items.iter().filter(|l| l.source == "system") {
                if let Some(Anchor::Fragment(fragment)) = &link.anchor {
                    have.insert((link.other.id, fragment.as_str().to_owned()));
                }
            }
            match page.next {
                Some(next) => after = Some(next),
                None => break,
            }
        }
        for (to, item) in want.difference(&have) {
            let Ok(fragment) = Fragment::new(item) else {
                continue;
            };
            match self
                .deps
                .graph
                .link(
                    tx,
                    Access::System,
                    NewLink {
                        from: board,
                        to: *to,
                        kind: LINK_KIND.to_owned(),
                        source: LinkSource::System,
                        anchor: Some(Anchor::Fragment(fragment)),
                    },
                )
                .await
            {
                Ok(_) => {}
                // The target changed state between resolving and linking: the next run sees it.
                Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
                Err(other) => return Err(other.into()),
            }
        }
        for (to, item) in have.difference(&want).filter(|l| !kept.contains(l)) {
            let Ok(fragment) = Fragment::new(item) else {
                continue;
            };
            self.deps
                .graph
                .unlink(
                    tx,
                    Access::System,
                    LinkKey {
                        from: board,
                        to: *to,
                        kind: LINK_KIND.to_owned(),
                        source: LinkSource::System,
                        anchor: Some(Anchor::Fragment(fragment)),
                    },
                )
                .await?;
        }
        Ok(())
    }

    /// The run's last look: under the document's write barrier (every flush holds it from before
    /// its enqueue to its commit), whether flushes the run did not read have committed.
    async fn newer_updates(&self, board: Uuid) -> Result<bool, Failure> {
        let cx = Ctx::system("boards.projection", self.deps.clock.clone());
        let mut tx = self.begin(&cx).await?;
        sqlx::query(
            "SELECT pg_advisory_xact_lock_shared(hashtextextended('boards.doc:' || $1, 0))",
        )
        .bind(board.to_string())
        .execute(&mut *tx)
        .await?;
        let behind: Option<bool> = sqlx::query_scalar(
            "SELECT doc_seq > projected_seq FROM boards.board
             WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(board)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(behind.unwrap_or(false))
    }

    /// Projects live boards whose projection is behind their document: the sweep that catches a
    /// flush whose job could not be enqueued.
    pub(crate) async fn project_stale(&self) -> Result<u32, Failure> {
        let cx = Ctx::system("boards.projection", self.deps.clock.clone());
        let mut tx = self.begin(&cx).await?;
        let stale: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM boards.board
             WHERE deleted_at IS NULL AND doc_seq > projected_seq ORDER BY updated_at LIMIT $1",
        )
        .bind(SWEEP_BATCH)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        let mut done = 0;
        for board in stale {
            if self.project_board(board).await?.is_some() {
                done += 1;
            }
        }
        Ok(done)
    }
}

/// One `item_index` row as the database returns it.
type IndexTuple = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    f64,
    f64,
    f64,
    f64,
);

async fn read_index(tx: &mut Tx, board: Uuid) -> Result<Vec<Entry>, Failure> {
    let rows: Vec<IndexTuple> = sqlx::query_as(
        "SELECT item_id, type, text, ref, frame_id, bbox_x, bbox_y, bbox_w, bbox_h
             FROM boards.item_index WHERE board_id = $1",
    )
    .bind(board)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, kind, text, reference, frame, x, y, w, h)| Entry {
            id,
            kind,
            text,
            reference,
            frame,
            bbox: [x, y, w, h],
        })
        .collect())
}

async fn write_index(
    tx: &mut Tx,
    board: Uuid,
    new: &[Entry],
    diff: &Diff,
    now: wrapt_core::time::Timestamp,
) -> Result<(), Failure> {
    if !diff.remove.is_empty() {
        sqlx::query("DELETE FROM boards.item_index WHERE board_id = $1 AND item_id = ANY($2)")
            .bind(board)
            .bind(&diff.remove)
            .execute(&mut **tx)
            .await?;
    }
    for chunk in diff.upsert.chunks(5_000) {
        let rows: Vec<&Entry> = chunk.iter().map(|n| &new[*n]).collect();
        sqlx::query(
            "INSERT INTO boards.item_index
                (board_id, item_id, type, text, ref, frame_id, bbox_x, bbox_y, bbox_w, bbox_h,
                 updated_at)
             SELECT $1, i, t, x, r, f, bx, by, bw, bh, $11
             FROM unnest($2::text[], $3::text[], $4::text[], $5::text[], $6::text[],
                         $7::float8[], $8::float8[], $9::float8[], $10::float8[])
                  AS u(i, t, x, r, f, bx, by, bw, bh)
             ON CONFLICT (board_id, item_id) DO UPDATE SET
                type = EXCLUDED.type, text = EXCLUDED.text, ref = EXCLUDED.ref,
                frame_id = EXCLUDED.frame_id, bbox_x = EXCLUDED.bbox_x, bbox_y = EXCLUDED.bbox_y,
                bbox_w = EXCLUDED.bbox_w, bbox_h = EXCLUDED.bbox_h,
                updated_at = EXCLUDED.updated_at",
        )
        .bind(board)
        .bind(rows.iter().map(|e| e.id.clone()).collect::<Vec<_>>())
        .bind(rows.iter().map(|e| e.kind.clone()).collect::<Vec<_>>())
        .bind(rows.iter().map(|e| e.text.clone()).collect::<Vec<_>>())
        .bind(rows.iter().map(|e| e.reference.clone()).collect::<Vec<_>>())
        .bind(rows.iter().map(|e| e.frame.clone()).collect::<Vec<_>>())
        .bind(rows.iter().map(|e| e.bbox[0]).collect::<Vec<_>>())
        .bind(rows.iter().map(|e| e.bbox[1]).collect::<Vec<_>>())
        .bind(rows.iter().map(|e| e.bbox[2]).collect::<Vec<_>>())
        .bind(rows.iter().map(|e| e.bbox[3]).collect::<Vec<_>>())
        .bind(now)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

// ---------------------------------------------------------------- the job

struct Project {
    service: Service,
}

fn retryable(error: &Failure) -> JobError {
    tracing::warn!(error = ?error, "a projection run failed");
    JobError::retryable("the projection cannot be written now")
}

impl JobHandler for Project {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: ProjectArgs = cx.args()?;
            for _ in 0..MAX_PASSES {
                match self.service.project_board(args.board_id).await {
                    Ok(None) => return Ok(()),
                    Ok(Some(_)) => {}
                    // The plugin purge's fence is set: nothing is projected, nothing is retried.
                    Err(Failure::Fenced) => return Ok(()),
                    Err(Failure::Error(wrapt_boards_api::BoardsError::Unavailable)) => {
                        return Err(JobError::retryable("the document cannot be read now"));
                    }
                    Err(other) => return Err(retryable(&other)),
                }
                // A flush that this run absorbed may have committed after the read.
                if !self
                    .service
                    .newer_updates(args.board_id)
                    .await
                    .map_err(|e| retryable(&e))?
                {
                    return Ok(());
                }
            }
            Err(JobError::retryable("the document keeps changing"))
        })
    }
}

/// The `boards.project` kind and its handler (default queue).
#[must_use]
pub fn project_job(deps: crate::BoardsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: PROJECT_KIND,
            queue: "default",
            max_attempts: 5,
            timeout: Duration::from_secs(60),
            critical: false,
        },
        Arc::new(Project {
            service: Service::new(deps),
        }),
    )
}

// ---------------------------------------------------------------- the trigger

/// The [`ProjectionTrigger`] of production: a flush enqueues `boards.project`, unique for the
/// board and the projection it is behind, two seconds out for people's changes. Without a bound
/// jobs handle (a test, a process without a worker registry) it does nothing and the sweep of
/// `boards.housekeeping` projects the board.
#[derive(Clone)]
pub struct JobTrigger {
    jobs: LateJobs,
}

impl std::fmt::Debug for JobTrigger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobTrigger").finish_non_exhaustive()
    }
}

impl JobTrigger {
    /// A trigger over `jobs`.
    #[must_use]
    pub fn new(jobs: LateJobs) -> Self {
        Self { jobs }
    }
}

fn to_collab(error: impl std::fmt::Display) -> CollabError {
    CollabError::Hook(error.to_string())
}

#[async_trait]
impl ProjectionTrigger for JobTrigger {
    async fn changed(
        &self,
        tx: &mut Tx,
        board: Uuid,
        _doc_seq: i64,
        human: bool,
    ) -> Result<(), CollabError> {
        // The write barrier: the job's last look waits for this flush to commit.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('boards.doc:' || $1, 0))")
            .bind(board.to_string())
            .execute(&mut **tx)
            .await?;
        let Some(jobs) = self.jobs.get() else {
            return Ok(());
        };
        let row: Option<(i64, i64)> =
            sqlx::query_as("SELECT doc_seq, projected_seq FROM boards.board WHERE id = $1")
                .bind(board)
                .fetch_optional(&mut **tx)
                .await?;
        let Some((doc_seq, projected)) = row else {
            return Ok(());
        };
        if doc_seq <= projected {
            return Ok(());
        }
        let mut draft = JobDraft::new(PROJECT_KIND, &ProjectArgs { board_id: board })
            .unique_key(&format!("{PROJECT_KIND}:{board}:{projected}"));
        if human {
            draft = draft.delay(DELAY);
        }
        // Saving people's work never depends on the queue: a failed enqueue is rolled back to a
        // savepoint and the sweep projects the board instead.
        sqlx::query("SAVEPOINT boards_project_enqueue")
            .execute(&mut **tx)
            .await?;
        if let Err(error) = jobs.enqueue(tx, draft).await {
            tracing::warn!(%board, %error, "the projection job cannot be enqueued; the sweep will project");
            sqlx::query("ROLLBACK TO SAVEPOINT boards_project_enqueue")
                .execute(&mut **tx)
                .await?;
        }
        sqlx::query("RELEASE SAVEPOINT boards_project_enqueue")
            .execute(&mut **tx)
            .await
            .map_err(to_collab)?;
        Ok(())
    }
}
