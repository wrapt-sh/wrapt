//! Order, move, trash and restore (plan D4). Every hierarchy write takes
//! `pg_advisory_xact_lock('notes.tree:<space>')` for each space it touches, in ascending id order,
//! BEFORE it validates parents or descendants or enumerates a subtree; rows are locked after, in
//! id order, all inside `retry_tx`. So two moves that would each make the other page an ancestor,
//! or a child created while its parent's subtree moves or goes to the trash, serialize: the second
//! one sees the first one's result.

use std::collections::HashMap;

use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::Ctx;
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_events::AclSnapshot;
use wrapt_notes_api::{
    FieldChange, MoveNote, NoteMovedV1, NoteTrashBatchV1, NoteUpdatedV1, NotesError, PREFIX,
    SpaceKind,
};

use crate::SCHEMA;
use crate::events::{NOTE_MOVED, NOTE_RESTORED, NOTE_TRASHED, NOTE_UPDATED};
use crate::page_sql::{self, Group, Life, Loaded, NoteRow, Relocation, Which, parse_key};
use crate::pages::{
    Done, bad_anchor, base_acl, note_draft, require_row, row_acl, space_role, space_write_role,
};
use crate::repo::{self, SpaceRow};
use crate::roles::{Need, allows};
use crate::service::{Failure, Service, require_module, stamp, unavailable};
use crate::shares;
use crate::spaces::role_in;

/// The most pages one move or trash handles.
pub(crate) const MAX_SUBTREE: i64 = 1_000;
/// How long a trashed batch can be restored.
pub(crate) const RESTORE_WINDOW_DAYS: i64 = 30;

fn invalid(pointer: &str, code: &str, message: &str) -> NotesError {
    NotesError::Invalid(vec![wrapt_core::FieldError::new(pointer, code, message)])
}

pub(crate) fn too_many() -> NotesError {
    invalid(
        "/key",
        "too_many",
        "The page has more than 1,000 live pages below it; move or trash them in parts.",
    )
}

/// A space the caller must be able to write pages in.
pub(crate) async fn writable_space(
    tx: &mut Tx,
    cx: &Ctx,
    space: Uuid,
) -> Result<SpaceRow, Failure> {
    let principal = cx.principal();
    require_module(principal, Action::Read, space)?;
    let loaded = repo::read_space_shared(tx, principal.user_id.as_uuid(), space)
        .await?
        .ok_or(NotesError::NotFound)?;
    let role = role_in(principal, &loaded).ok_or(NotesError::NotFound)?;
    require_module(principal, Action::Write, space)?;
    if !allows(Some(role), Need::Write) {
        return Err(NotesError::Forbidden.into());
    }
    Ok(loaded.space)
}

impl Service {
    /// Moves a page (and, to another space, its whole live subtree) or reorders it.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn page_move(
        &self,
        cx: &Ctx,
        key: &str,
        input: MoveNote,
        client_key: Option<&str>,
    ) -> Result<Done, Failure> {
        self.begin_mutation(cx)?;
        let which = parse_key(key).ok_or(NotesError::NotFound)?;
        if input.after.is_some() && input.before.is_some() {
            return Err(
                invalid("/before", "conflict", "Give `after` or `before`, not both.").into(),
            );
        }
        let (service, caller) = (self.clone(), cx.clone());
        let client_key = client_key.map(str::to_owned);
        retry_tx(
            &self.deps.db,
            SCHEMA,
            cx,
            &RetryPolicy::default(),
            move |tx| {
                let (service, cx, input, client_key) = (
                    service.clone(),
                    caller.clone(),
                    input.clone(),
                    client_key.clone(),
                );
                Box::pin(async move {
                    service
                        .move_in(tx, &cx, which, &input, client_key.as_deref())
                        .await
                })
            },
        )
        .await
    }

    #[allow(clippy::too_many_lines)]
    async fn move_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        input: &MoveNote,
        client_key: Option<&str>,
    ) -> Result<Done, Failure> {
        let principal = cx.principal();
        let caller = principal.user_id.as_uuid();
        // The unlocked read only learns which spaces to lock.
        let peek = page_sql::load(tx, principal, which, Life::Live, false)
            .await?
            .ok_or(NotesError::NotFound)?;
        space_write_role(principal, &peek)?;
        let old_space = peek.row.space_id;
        let new_space = input.space_id.map_or(old_space, |s| s.as_uuid());
        if new_space != old_space {
            require_module(principal, Action::Read, new_space)?;
            let early = repo::read_space(tx, caller, new_space, false)
                .await?
                .ok_or(NotesError::NotFound)?;
            role_in(principal, &early).ok_or(NotesError::NotFound)?;
        }
        page_sql::lock_tree(tx, &[old_space, new_space]).await?;

        let loaded = page_sql::load(tx, principal, which, Life::Live, true)
            .await?
            .ok_or(NotesError::NotFound)?;
        if loaded.row.space_id != old_space {
            // Moved by someone else while this waited for the tree lock.
            return Err(Failure::Restart);
        }
        space_write_role(principal, &loaded)?;
        self.project_writable(cx, loaded.row.project_id).await?;
        // Ascending space order, like every other writer of two spaces.
        let mut spaces = vec![old_space, new_space];
        spaces.sort_unstable();
        spaces.dedup();
        let mut target: Option<SpaceRow> = None;
        for id in spaces {
            let row = writable_space(tx, cx, id).await?;
            if id == new_space {
                target = Some(row);
            }
        }
        let target = target.ok_or(NotesError::NotFound)?;
        let cross = new_space != old_space;
        // The in-space move never changes a page's project (ADR-0112); `:moveToProject` does.
        if cross && !crate::project_scope::same_project(target.project_id, loaded.row.project_id) {
            return Err(crate::project_scope::cross_project_move().into());
        }
        let page = &loaded.row;

        let new_parent: Option<NoteRow> = match &input.parent {
            None if !cross => match page.parent_id {
                Some(id) => page_sql::row(tx, id).await?,
                None => None,
            },
            None | Some(None) => None,
            Some(Some(parent)) => {
                let which = parse_key(parent)
                    .ok_or_else(|| invalid("/parent", "invalid", "Not the key of a page."))?;
                Some(
                    page_sql::read_in_space(tx, principal, which, new_space)
                        .await?
                        .ok_or_else(|| {
                            invalid(
                                "/parent",
                                "invalid",
                                "The parent must be a live page of the target space.",
                            )
                        })?,
                )
            }
        };
        let new_parent_id = new_parent.as_ref().map(|p| p.id);
        if let Some(parent) = new_parent_id
            && page_sql::is_in_subtree(tx, page.id, parent).await?
        {
            return Err(invalid(
                "/parent",
                "cycle",
                "A page cannot be moved under itself or one of its own descendants.",
            )
            .into());
        }

        let group = Group {
            space: new_space,
            parent: new_parent_id,
        };
        let same_group = !cross && new_parent_id == page.parent_id;
        let rank = if let Some(k) = &input.after {
            let anchor = anchor(tx, principal, k, group, page.id, "/after").await?;
            page_sql::rank_after_anchor(tx, group, Some(page.id), &anchor.rank).await?
        } else if let Some(k) = &input.before {
            let anchor = anchor(tx, principal, k, group, page.id, "/before").await?;
            page_sql::rank_before_anchor(tx, group, Some(page.id), &anchor.rank).await?
        } else if same_group {
            page.rank.clone()
        } else {
            page_sql::last_rank(tx, group, Some(page.id)).await?
        };

        let stamp = stamp(cx)?;
        let old_acl = row_acl(page)?;
        if !cross {
            if same_group && rank == page.rank {
                return self.present(tx, principal, &loaded).await;
            }
            page_sql::reposition(tx, page.id, new_parent_id, &rank, &stamp).await?;
            if !same_group {
                // Under, or out of, a shared page: the people it is shared with gain or lose it.
                let changed = shares::refresh(tx, &target, page.id).await?;
                self.change_access(tx, cx, &changed, input.confirm_visibility_change, || {
                    "Moving this page changes who can see it, because a page above it is shared; \
                     repeat the request with confirm_visibility_change to proceed."
                        .to_owned()
                })
                .await?;
            }
            return self
                .finish_move(
                    tx,
                    cx,
                    which,
                    &loaded,
                    new_parent.as_ref(),
                    1,
                    old_acl,
                    client_key,
                    None,
                )
                .await;
        }

        // A cross-space move: the whole live subtree, with the Share decision on every page.
        let ids = page_sql::live_subtree(tx, page.id, MAX_SUBTREE).await?;
        if i64::try_from(ids.len()).unwrap_or(i64::MAX) > MAX_SUBTREE {
            return Err(too_many().into());
        }
        let rows = page_sql::lock_rows(tx, &ids).await?;
        for row in &rows {
            require_row(principal, Action::Share, row)?;
        }
        let descendants: Vec<Uuid> = ids.iter().copied().filter(|id| *id != page.id).collect();
        page_sql::relocate(
            tx,
            page.id,
            &descendants,
            &Relocation {
                space_id: new_space,
                parent_id: new_parent_id,
                rank: &rank,
                project: None,
            },
            &stamp,
        )
        .await?;
        // The pages keep their own shares and gain those of the new parent.
        let changed = shares::refresh(tx, &target, page.id).await?;
        self.change_access(tx, cx, &changed, input.confirm_visibility_change, || {
            cross_space_message(loaded.space.kind, target.kind)
        })
        .await?;
        // The root's `notes.note.moved` (below) triggers its indexing. Every descendant gets a
        // `notes.note.updated` naming its new space, in this transaction, so the search index
        // never keeps a descendant under the old space facet when the ACLs did not change. The
        // event carries the descendant's own version and the conjunction of its old and new ACLs,
        // and has no activity entry (only the root's move is an activity).
        if !descendants.is_empty() {
            let after = page_sql::lock_rows(tx, &descendants).await?;
            let before: HashMap<Uuid, &NoteRow> = rows.iter().map(|r| (r.id, r)).collect();
            let mut drafts = Vec::with_capacity(after.len());
            for row in &after {
                let Some(before) = before.get(&row.id) else {
                    continue;
                };
                let acl = AclSnapshot::conjunction(&row_acl(before)?, &row_acl(row)?);
                drafts.push(note_draft(
                    NOTE_UPDATED,
                    row,
                    target.kind,
                    &NoteUpdatedV1 {
                        changes: std::collections::BTreeMap::from([(
                            "space_id".to_owned(),
                            FieldChange {
                                from: Some(before.space_id.to_string()),
                                to: Some(row.space_id.to_string()),
                            },
                        )]),
                    },
                    acl,
                    None,
                )?);
            }
            self.emit_notes(tx, drafts).await?;
        }
        // Open collaboration sessions of every moved page are re-evaluated (plan D9).
        page_sql::notify_notes(tx, &ids).await?;
        let moved = i64::try_from(ids.len()).unwrap_or(i64::MAX);
        self.finish_move(
            tx,
            cx,
            which,
            &loaded,
            new_parent.as_ref(),
            moved,
            old_acl,
            client_key,
            None,
        )
        .await
    }

    /// After a move rewrote the ACL of the pages `changed`: a move that changes who can open a page
    /// is a Share decision on it (never an agent's) and has to be confirmed. An error undoes the
    /// move with its transaction; else the graph and the open editors follow.
    pub(crate) async fn change_access(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        changed: &[Uuid],
        confirmed: bool,
        message: impl FnOnce() -> String,
    ) -> Result<(), Failure> {
        if changed.is_empty() {
            return Ok(());
        }
        for row in page_sql::lock_rows(tx, changed).await? {
            require_row(cx.principal(), Action::Share, &row)?;
        }
        if !confirmed {
            return Err(NotesError::Conflict(message()).into());
        }
        self.publish_acl(tx, changed).await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn finish_move(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        before: &Loaded,
        new_parent: Option<&NoteRow>,
        pages_moved: i64,
        old_acl: AclSnapshot,
        client_key: Option<&str>,
        destination: Option<Uuid>,
    ) -> Result<Done, Failure> {
        let principal = cx.principal();
        let after = page_sql::load(tx, principal, which, Life::Live, false)
            .await?
            .ok_or_else(|| unavailable("a page vanished inside its transaction"))?;
        // A reader of only one side of the move sees nothing: the conjunction of both ACLs.
        let mut acl = AclSnapshot::conjunction(&old_acl, &row_acl(&after.row)?);
        if let Some(project) = destination {
            // `:moveToProject`: the destination project alone (PJ1b's conjunction contract).
            acl = acl.in_project(Some(project));
        }
        // The payload is shown to whoever can read the page, now or after a later share (activity,
        // the audit log's detail), and such a reader may not know the pages above it. So it names
        // the parents only where the whole project reads them.
        let parents_known = before.row.visibility == "org" && after.row.visibility == "org";
        let payload = NoteMovedV1 {
            from_space: before.row.space_id,
            to_space: after.row.space_id,
            from_parent: before
                .parent_number
                .filter(|_| parents_known)
                .map(|n| format!("{PREFIX}-{n}")),
            to_parent: new_parent.filter(|_| parents_known).map(NoteRow::key),
            pages_moved,
        };
        self.emit_note(
            tx,
            NOTE_MOVED,
            &after.row,
            after.space.kind,
            &payload,
            acl,
            client_key,
        )
        .await?;
        self.present(tx, principal, &after).await
    }

    /// Puts a page and its live subtree in the trash.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn page_trash(
        &self,
        cx: &Ctx,
        key: &str,
        client_key: Option<&str>,
    ) -> Result<(), Failure> {
        self.begin_mutation(cx)?;
        let which = parse_key(key).ok_or(NotesError::NotFound)?;
        let (service, caller) = (self.clone(), cx.clone());
        let client_key = client_key.map(str::to_owned);
        retry_tx(
            &self.deps.db,
            SCHEMA,
            cx,
            &RetryPolicy::default(),
            move |tx| {
                let (service, cx, client_key) =
                    (service.clone(), caller.clone(), client_key.clone());
                Box::pin(async move {
                    service
                        .trash_in(tx, &cx, which, client_key.as_deref())
                        .await
                })
            },
        )
        .await
    }

    pub(crate) async fn trash_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        client_key: Option<&str>,
    ) -> Result<(), Failure> {
        let principal = cx.principal();
        let peek = page_sql::load(tx, principal, which, Life::Live, false)
            .await?
            .ok_or(NotesError::NotFound)?;
        space_write_role(principal, &peek)?;
        let space = peek.row.space_id;
        page_sql::lock_tree(tx, &[space]).await?;
        let loaded = page_sql::load(tx, principal, which, Life::Live, true)
            .await?
            .ok_or(NotesError::NotFound)?;
        if loaded.row.space_id != space {
            return Err(Failure::Restart);
        }
        space_write_role(principal, &loaded)?;
        require_row(principal, Action::Delete, &loaded.row)?;
        self.project_writable(cx, loaded.row.project_id).await?;
        let ids = page_sql::live_subtree(tx, loaded.row.id, MAX_SUBTREE).await?;
        if i64::try_from(ids.len()).unwrap_or(i64::MAX) > MAX_SUBTREE {
            return Err(too_many().into());
        }
        let rows = page_sql::lock_rows(tx, &ids).await?;
        let batch = Uuid::now_v7();
        // In the trash a page is the space's alone: the people it was shared with lose it.
        let (_, acl) = base_acl(loaded.space.kind, space, loaded.space.owner_id);
        let shared: Vec<Uuid> = rows
            .iter()
            .filter(|r| r.acl_principals != acl)
            .map(|r| r.id)
            .collect();
        page_sql::trash(tx, &ids, batch, &acl, &stamp(cx)?).await?;
        self.publish_acl(tx, &shared).await?;
        self.deps.graph.delete_many(tx, &ids).await?;
        page_sql::notify_notes(tx, &ids).await?;
        let root = page_sql::row(tx, loaded.row.id)
            .await?
            .ok_or_else(|| unavailable("a page vanished inside its transaction"))?;
        let pages = i64::try_from(ids.len()).unwrap_or(i64::MAX);
        self.emit_note(
            tx,
            NOTE_TRASHED,
            &root,
            loaded.space.kind,
            &NoteTrashBatchV1 { batch, pages },
            // Who had the page hears that it is gone.
            row_acl(&loaded.row)?,
            client_key,
        )
        .await
    }

    /// Restores a trashed batch (within 30 days) into its own space.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn page_restore(
        &self,
        cx: &Ctx,
        key: &str,
        client_key: Option<&str>,
    ) -> Result<Done, Failure> {
        self.begin_mutation(cx)?;
        let which = parse_key(key).ok_or(NotesError::NotFound)?;
        let (service, caller) = (self.clone(), cx.clone());
        let client_key = client_key.map(str::to_owned);
        retry_tx(
            &self.deps.db,
            SCHEMA,
            cx,
            &RetryPolicy::default(),
            move |tx| {
                let (service, cx, client_key) =
                    (service.clone(), caller.clone(), client_key.clone());
                Box::pin(async move {
                    service
                        .restore_in(tx, &cx, which, client_key.as_deref())
                        .await
                })
            },
        )
        .await
    }

    async fn restore_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        client_key: Option<&str>,
    ) -> Result<Done, Failure> {
        let principal = cx.principal();
        let peek = page_sql::load(tx, principal, which, Life::Trashed, false)
            .await?
            .ok_or(NotesError::NotFound)?;
        space_role(principal, &peek.space).ok_or(NotesError::NotFound)?;
        let (space, batch) = (
            peek.row.space_id,
            peek.row
                .trash_batch
                .ok_or_else(|| unavailable("a trashed page without a batch"))?,
        );
        page_sql::lock_tree(tx, &[space]).await?;
        let rows = page_sql::lock_batch(tx, batch).await?;
        if rows.is_empty() {
            return Err(NotesError::NotFound.into());
        }
        // The rows are locked: a purge that claims a page of this group waits for us, and one that
        // already did has its claim visible here.
        let claimed: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM notes.note WHERE trash_batch = $1 AND purge_claimed_at IS NOT NULL)",
        )
        .bind(batch)
        .fetch_one(&mut **tx)
        .await?;
        if claimed {
            return Err(NotesError::Conflict(
                "A page of this group is being deleted permanently; try again shortly.".into(),
            )
            .into());
        }
        let in_batch: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
        let root = rows
            .iter()
            .find(|r| r.parent_id.is_none_or(|p| !in_batch.contains(&p)))
            .ok_or_else(|| unavailable("a trash batch without a root"))?
            .clone();
        let loaded_root = page_sql::load(tx, principal, Which::Id(root.id), Life::Trashed, false)
            .await?
            .ok_or(NotesError::NotFound)?;
        space_write_role(principal, &loaded_root)?;
        require_row(principal, Action::Delete, &root)?;
        self.project_writable(cx, root.project_id).await?;
        let deleted_at = root
            .deleted_at
            .ok_or_else(|| unavailable("a trashed page without a time"))?;
        let cutoff = cx
            .now()
            .as_jiff()
            .checked_sub(jiff::SignedDuration::from_hours(24 * RESTORE_WINDOW_DAYS))
            .map_err(unavailable)?;
        if deleted_at.as_jiff() < cutoff {
            return Err(NotesError::Conflict(
                "The page has been in the trash for more than 30 days.".into(),
            )
            .into());
        }
        let space_row = writable_space(tx, cx, space).await?;
        // The old parent is kept only while it is live and in the same space.
        let parent_id = match root.parent_id {
            Some(p) => page_sql::row(tx, p)
                .await?
                .filter(|p| p.deleted_at.is_none() && p.space_id == space)
                .map(|p| p.id),
            None => None,
        };
        let group = Group {
            space,
            parent: parent_id,
        };
        // Ranks of trashed pages sit outside the uniqueness index and may have been reused: the
        // root gets a new one, after its former previous sibling when that is live in the same
        // group, else last. Pages below it keep theirs (their groups hold only batch pages).
        let rank = match page_sql::rank_after_previous_of(tx, group, None, &root.rank).await? {
            Some(rank) => rank,
            None => page_sql::last_rank(tx, group, None).await?,
        };
        page_sql::restore(
            tx,
            root.id,
            batch,
            &Relocation {
                space_id: space,
                parent_id,
                rank: &rank,
                project: None,
            },
            &stamp(cx)?,
        )
        .await?;
        self.deps.graph.restore_many(tx, &in_batch).await?;
        // Shared as before, and as the page it comes back under.
        let changed = shares::refresh(tx, &space_row, root.id).await?;
        self.publish_acl(tx, &changed).await?;
        let after = page_sql::load(tx, principal, Which::Id(root.id), Life::Live, false)
            .await?
            .ok_or_else(|| unavailable("a page vanished inside its transaction"))?;
        self.emit_note(
            tx,
            NOTE_RESTORED,
            &after.row,
            after.space.kind,
            &NoteTrashBatchV1 {
                batch,
                pages: i64::try_from(in_batch.len()).unwrap_or(i64::MAX),
            },
            row_acl(&after.row)?,
            client_key,
        )
        .await?;
        self.present(tx, principal, &after).await
    }
}

/// Why a move to another space has to be confirmed.
pub(crate) fn cross_space_message(from: SpaceKind, to: SpaceKind) -> String {
    format!(
        "Moving this page from a {} space to a {} space changes who can see it; \
         repeat the request with confirm_visibility_change to proceed.",
        from.as_str(),
        to.as_str()
    )
}

async fn anchor(
    tx: &mut Tx,
    principal: &wrapt_core::principal::Principal,
    key: &str,
    group: Group,
    exclude: Uuid,
    pointer: &str,
) -> Result<NoteRow, Failure> {
    let which = parse_key(key).ok_or_else(|| bad_anchor(pointer))?;
    page_sql::read_sibling(tx, principal, which, group, exclude)
        .await?
        .ok_or_else(|| bad_anchor(pointer).into())
}
