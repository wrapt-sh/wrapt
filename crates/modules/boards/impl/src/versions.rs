//! Versions (plan BD1b task 5, ADR-0101 section 4): full-state copies of the document, named by
//! people or taken once a day by the system, at most 100 per board; automatic ones are kept 90
//! days. Restore never replaces the document: it computes the item-level difference between the
//! live document and the version and applies it as one forward transaction through `BoardDocs`.

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_boards_api::{
    BoardItem, BoardVersion, BoardVersionDetail, BoardsError, MAX_DOC_BYTES, MAX_VERSIONS,
    RestoreOutcome, VersionKind,
};
use wrapt_core::time::Timestamp;
use wrapt_core::{Ctx, FieldError};
use wrapt_db::Tx;

use crate::docs::ItemOp;
use crate::repo::{self, parse_key};
use crate::roles::Need;
use crate::service::{Failure, Loaded, Service, stamp, unavailable, user};

const MAX_LABEL: usize = 255;
const ZSTD_LEVEL: i32 = 3;

fn to_version(row: &PgRow) -> Result<BoardVersion, Failure> {
    let kind: String = row.try_get("kind")?;
    Ok(BoardVersion {
        id: row.try_get("id")?,
        kind: VersionKind::parse(&kind)
            .ok_or_else(|| unavailable("a version row has a bad kind"))?,
        label: row.try_get("label")?,
        doc_seq: row.try_get("doc_seq")?,
        item_count: row.try_get("item_count")?,
        created_at: row.try_get("created_at")?,
        created_by: user(row.try_get("created_by")?),
    })
}

const VERSION_COLS: &str = "id, kind, label, doc_seq, item_count, created_at, created_by";

/// The result of comparing the live items with a version's.
#[derive(Debug, Default)]
pub(crate) struct Diff {
    pub(crate) ops: Vec<ItemOp>,
    pub(crate) restored: u32,
    pub(crate) changed: u32,
    pub(crate) removed: u32,
}

fn by_id(items: &[BoardItem]) -> BTreeMap<&str, Map<String, Value>> {
    items
        .iter()
        .map(|item| {
            let map = match serde_json::to_value(item) {
                Ok(Value::Object(map)) => map,
                _ => Map::new(),
            };
            (item.id.as_str(), map)
        })
        .collect()
}

/// The forward difference that turns `live` into `target`: items missing from the live document
/// come back (added with their ids), items on both sides get the fields that differ set (and
/// the fields the version lacks unset, since an absent key is the default), items the version
/// does not have are removed. Fields that are equal are not touched, so a concurrent edit of
/// another field survives.
pub(crate) fn diff(live: &[BoardItem], target: &[BoardItem]) -> Diff {
    let live_map = by_id(live);
    let target_map = by_id(target);
    let mut out = Diff::default();
    for (id, wanted) in &target_map {
        if !live_map.contains_key(id)
            && let Some(item) = target.iter().find(|i| i.id == *id)
        {
            out.ops.push(ItemOp::Add(Box::new(item.clone())));
            out.restored += 1;
        }
        let Some(now) = live_map.get(id) else {
            continue;
        };
        let set: Map<String, Value> = wanted
            .iter()
            .filter(|(key, value)| now.get(*key) != Some(*value))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let unset: Vec<String> = now
            .keys()
            .filter(|key| !wanted.contains_key(*key))
            .cloned()
            .collect();
        if !set.is_empty() || !unset.is_empty() {
            out.ops.push(ItemOp::Set {
                id: (*id).to_owned(),
                set,
                unset,
            });
            out.changed += 1;
        }
    }
    for id in live_map.keys() {
        if !target_map.contains_key(id) {
            out.ops.push(ItemOp::Remove((*id).to_owned()));
            out.removed += 1;
        }
    }
    out
}

fn check_label(label: &str) -> Result<&str, BoardsError> {
    let trimmed = label.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_LABEL {
        return Err(BoardsError::Invalid(vec![FieldError::new(
            "/label",
            "invalid",
            "The name must be 1 to 255 characters.",
        )]));
    }
    Ok(trimmed)
}

fn compress(bytes: &[u8]) -> Result<Vec<u8>, Failure> {
    zstd::bulk::compress(bytes, ZSTD_LEVEL).map_err(unavailable)
}

fn decompress(bytes: &[u8]) -> Result<Vec<u8>, Failure> {
    zstd::bulk::decompress(bytes, MAX_DOC_BYTES).map_err(unavailable)
}

impl Service {
    pub(crate) async fn versions_list(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Vec<BoardVersion>, Failure> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(BoardsError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let loaded = self
            .authorize(&mut tx, cx, which, Action::Read, Need::Read, false)
            .await?;
        live(&loaded)?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {VERSION_COLS} FROM boards.version WHERE board_id = $1
             ORDER BY created_at DESC, id DESC"
        )))
        .bind(loaded.row.id)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.iter().map(to_version).collect()
    }

    /// One version with its saved items (read role, the same access as the list).
    #[tracing::instrument(skip_all, fields(board = %key))]
    pub(crate) async fn version_detail(
        &self,
        cx: &Ctx,
        key: &str,
        version: Uuid,
    ) -> Result<BoardVersionDetail, Failure> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(BoardsError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let loaded = self
            .authorize(&mut tx, cx, which, Action::Read, Need::Read, false)
            .await?;
        live(&loaded)?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {VERSION_COLS}, state FROM boards.version WHERE id = $1 AND board_id = $2"
        )))
        .bind(version)
        .bind(loaded.row.id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(BoardsError::NotFound)?;
        tx.rollback().await?;
        let meta = to_version(&row)?;
        let state: Vec<u8> = row.try_get("state")?;
        let items = self.deps.docs.decode_state(&decompress(&state)?).await?;
        Ok(BoardVersionDetail {
            version: meta,
            items,
        })
    }

    #[tracing::instrument(skip_all, fields(board = %key))]
    pub(crate) async fn version_create(
        &self,
        cx: &Ctx,
        key: &str,
        label: &str,
    ) -> Result<BoardVersion, Failure> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(BoardsError::NotFound)?;
        let label = check_label(label)?;
        // The document is read through the collaboration leader, which locks the board row in
        // its own transaction: this one must not hold that lock across the call.
        let hint = self.archived_hint(cx, which, Action::Write).await;
        let mut tx = self.begin_write(cx).await?;
        let Loaded { row, .. } = self
            .authorize_known(&mut tx, cx, which, Action::Write, Need::Write, false, hint)
            .await?;
        if row.deleted_at.is_some() {
            return Err(BoardsError::NotFound.into());
        }
        self.agent_write(cx, row.agent_policy)?;
        tx.rollback().await?;
        let state = self.deps.docs.full_state(row.id).await?;
        let stamp = stamp(cx)?;
        let hint = self.archived_hint(cx, which, Action::Write).await;
        let mut tx = self.begin_write(cx).await?;
        let Loaded { row, .. } = self
            .authorize_known(&mut tx, cx, which, Action::Write, Need::Write, true, hint)
            .await?;
        if row.deleted_at.is_some() {
            return Err(BoardsError::NotFound.into());
        }
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM boards.version WHERE board_id = $1")
                .bind(row.id)
                .fetch_one(&mut *tx)
                .await?;
        if usize::try_from(count).unwrap_or(usize::MAX) >= MAX_VERSIONS {
            return Err(BoardsError::Conflict(
                "A board keeps at most 100 versions; delete one first.".into(),
            )
            .into());
        }
        let saved = insert_version(
            &mut tx,
            row.id,
            VersionKind::Manual,
            Some(label),
            row.doc_seq.max(state.seq),
            &state.bytes,
            state.item_count,
            stamp.at,
            stamp.by,
        )
        .await?;
        tx.commit().await?;
        Ok(saved)
    }

    pub(crate) async fn version_delete(
        &self,
        cx: &Ctx,
        key: &str,
        version: Uuid,
    ) -> Result<(), Failure> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(BoardsError::NotFound)?;
        let hint = self.archived_hint(cx, which, Action::Delete).await;
        let mut tx = self.begin_write(cx).await?;
        // Deleting history is a delete for the agent ceiling; editors may do it.
        let loaded = self
            .authorize_known(&mut tx, cx, which, Action::Delete, Need::Write, false, hint)
            .await?;
        live(&loaded)?;
        let done = sqlx::query("DELETE FROM boards.version WHERE id = $1 AND board_id = $2")
            .bind(version)
            .bind(loaded.row.id)
            .execute(&mut *tx)
            .await?;
        if done.rows_affected() == 0 {
            return Err(BoardsError::NotFound.into());
        }
        tx.commit().await?;
        Ok(())
    }

    #[tracing::instrument(skip_all, fields(board = %key))]
    pub(crate) async fn version_restore(
        &self,
        cx: &Ctx,
        key: &str,
        version: Uuid,
    ) -> Result<RestoreOutcome, Failure> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(BoardsError::NotFound)?;
        // Restore can remove items (everything the version lacks), so it is gated by the delete
        // action: an agent's delete ceiling refuses it (ADR-0009, ADR-0103).
        // Phase 1: authorize and read the version, then let go of the board row. The document
        // operations run in the collaboration leader's own transaction, which locks the same
        // row; holding it here across the call would deadlock.
        let hint = self.archived_hint(cx, which, Action::Delete).await;
        let mut tx = self.begin_write(cx).await?;
        let Loaded { row, .. } = self
            .authorize_known(&mut tx, cx, which, Action::Delete, Need::Write, false, hint)
            .await?;
        if row.deleted_at.is_some() {
            return Err(BoardsError::NotFound.into());
        }
        if row.archived_at.is_some() {
            return Err(
                BoardsError::Conflict("The board is archived; unarchive it first.".into()).into(),
            );
        }
        self.agent_write(cx, row.agent_policy)?;
        let state: Vec<u8> =
            sqlx::query_scalar("SELECT state FROM boards.version WHERE id = $1 AND board_id = $2")
                .bind(version)
                .bind(row.id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(BoardsError::NotFound)?;
        tx.rollback().await?;
        let target = self.deps.docs.decode_state(&decompress(&state)?).await?;
        let live_items = self.deps.docs.load_items(row.id).await?;
        let Diff {
            ops,
            restored,
            changed,
            removed,
        } = diff(&live_items, &target);
        let mut outcome = RestoreOutcome {
            version_id: version,
            restored,
            changed,
            removed,
            doc_seq: None,
        };
        if ops.is_empty() {
            return Ok(outcome);
        }
        // Phase 2: the forward transaction through the actor (exactly once, ordered against live
        // edits; edits that landed since phase 1 merge, they are not overwritten).
        let seq = self.deps.docs.apply_ops_as_caller(row.id, ops, cx).await?;
        outcome.doc_seq = Some(seq);
        // Phase 3: the restore is an edit by the caller: stamp the board, move the sequence
        // forward. The role is checked again, the board may have changed in between.
        let hint = self.archived_hint(cx, which, Action::Write).await;
        let mut tx = self.begin_write(cx).await?;
        let Loaded { row, .. } = self
            .authorize_known(&mut tx, cx, which, Action::Write, Need::Write, true, hint)
            .await?;
        let saved = repo::save(&mut tx, &row, &stamp(cx)?).await?;
        sqlx::query("UPDATE boards.board SET doc_seq = GREATEST(doc_seq, $2) WHERE id = $1")
            .bind(saved.id)
            .bind(seq)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.project_after(row.id).await;
        Ok(outcome)
    }

    /// The daily job: one automatic version of each live board whose document moved since its
    /// newest version, unless it already has one from the last 24 hours. At the cap the oldest
    /// automatic version makes room; a board whose versions are all named takes none. Returns
    /// how many versions were taken.
    pub(crate) async fn take_auto_versions(&self, batch: i64) -> Result<u32, Failure> {
        let cx = Ctx::system("boards.autoversion", self.deps.clock.clone());
        let now = cx.now();
        let since = Timestamp::from_jiff(
            now.as_jiff()
                .checked_sub(jiff::SignedDuration::from_hours(24))
                .unwrap_or_else(|_| now.as_jiff()),
        );
        let mut taken = 0;
        let mut after = Uuid::nil();
        // Pages by keyset on the board id, so boards that stay eligible (or become ineligible)
        // between pages cannot hold the later ones back; the run is bounded.
        for _ in 0..crate::housekeeping::MAX_AUTO_PAGES {
            let mut tx = self.begin(&cx).await?;
            let due: Vec<(Uuid, Uuid)> = sqlx::query_as(
                "SELECT b.id, b.updated_by FROM boards.board b
                 WHERE b.id > $3 AND b.deleted_at IS NULL AND b.archived_at IS NULL
                   AND b.doc_seq > COALESCE(
                       (SELECT max(v.doc_seq) FROM boards.version v WHERE v.board_id = b.id), 0)
                   AND NOT EXISTS (SELECT 1 FROM boards.version v
                                   WHERE v.board_id = b.id AND v.kind = 'auto'
                                     AND v.created_at > $1)
                 ORDER BY b.id LIMIT $2",
            )
            .bind(since)
            .bind(batch)
            .bind(after)
            .fetch_all(&mut *tx)
            .await?;
            tx.rollback().await?;
            let Some(&(last, _)) = due.last() else {
                break;
            };
            for (board, editor) in due {
                match self.take_auto_version(&cx, board, editor).await {
                    Ok(true) => taken += 1,
                    Ok(false) => {}
                    // The plugin purge's fence is set: nothing more is taken.
                    Err(Failure::Fenced) => return Ok(taken),
                    // One board's failure (a document that cannot be read) must not stop the rest.
                    Err(error) => {
                        tracing::warn!(%board, ?error, "an automatic version was not taken");
                    }
                }
            }
            after = last;
        }
        Ok(taken)
    }

    async fn take_auto_version(
        &self,
        cx: &Ctx,
        board: Uuid,
        editor: Uuid,
    ) -> Result<bool, Failure> {
        // Read the document without holding the board row (the leader locks it in its own
        // transaction), then take the row, check again and insert.
        let mut tx = self.begin_write(cx).await?;
        let open: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM boards.board
             WHERE id = $1 AND deleted_at IS NULL AND archived_at IS NULL",
        )
        .bind(board)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        if open.is_none() {
            return Ok(false);
        }
        let state = self.deps.docs.full_state(board).await?;
        let mut tx = self.begin_write(cx).await?;
        let locked: Option<i64> = sqlx::query_scalar(
            "SELECT doc_seq FROM boards.board
             WHERE id = $1 AND deleted_at IS NULL AND archived_at IS NULL FOR UPDATE",
        )
        .bind(board)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(board_seq) = locked else {
            return Ok(false);
        };
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM boards.version WHERE board_id = $1")
                .bind(board)
                .fetch_one(&mut *tx)
                .await?;
        if usize::try_from(count).unwrap_or(usize::MAX) >= MAX_VERSIONS {
            let made_room = sqlx::query(
                "DELETE FROM boards.version WHERE id = (
                    SELECT id FROM boards.version WHERE board_id = $1 AND kind = 'auto'
                    ORDER BY created_at, id LIMIT 1)",
            )
            .bind(board)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if made_room == 0 {
                return Ok(false);
            }
        }
        insert_version(
            &mut tx,
            board,
            VersionKind::Auto,
            None,
            board_seq.max(state.seq),
            &state.bytes,
            state.item_count,
            cx.now(),
            editor,
        )
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Deletes automatic versions older than `cutoff`, except those of boards under a legal hold
    /// (`held`); named versions stay.
    pub(crate) async fn prune_auto_versions(
        &self,
        cutoff: Timestamp,
        held: &[Uuid],
    ) -> Result<u64, Failure> {
        let cx = Ctx::system("boards.privacy", self.deps.clock.clone());
        let mut tx = self.begin_write(&cx).await?;
        let done = sqlx::query(
            "DELETE FROM boards.version
             WHERE kind = 'auto' AND created_at < $1 AND board_id <> ALL($2)",
        )
        .bind(cutoff)
        .bind(held)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected())
    }
}

fn live(loaded: &Loaded) -> Result<(), BoardsError> {
    if loaded.row.deleted_at.is_some() {
        Err(BoardsError::NotFound)
    } else {
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_version(
    tx: &mut Tx,
    board: Uuid,
    kind: VersionKind,
    label: Option<&str>,
    doc_seq: i64,
    state: &[u8],
    item_count: i32,
    at: Timestamp,
    by: Uuid,
) -> Result<BoardVersion, Failure> {
    let id = Uuid::now_v7();
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO boards.version (id, board_id, kind, label, doc_seq, state, item_count,
            created_at, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING {VERSION_COLS}"
    )))
    .bind(id)
    .bind(board)
    .bind(kind.as_str())
    .bind(label)
    .bind(doc_seq)
    .bind(compress(state)?)
    .bind(item_count)
    .bind(at)
    .bind(by)
    .fetch_one(&mut **tx)
    .await?;
    to_version(&row)
}
