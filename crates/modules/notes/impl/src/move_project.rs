//! `POST /notes/{key}:moveToProject` (ADR-0112 "Creating and listing", PJ3 decision 8): a page and
//! its live subtree move into a space of another project, to the space root. The key, links,
//! mentions and ACL columns stay; the page, its space and the graph follow in one transaction; the
//! event names the destination project only. The collaboration tables and protocol are untouched:
//! a moved page's document is the same document, and its open sessions are re-evaluated through
//! the existing reauthorization path (`notify_note`).

use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::Ctx;
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_events::AclSnapshot;
use wrapt_notes_api::{FieldChange, NoteUpdatedV1, NotesError, SpaceId};
use wrapt_projects_api::resolve_project;

use crate::SCHEMA;
use crate::events::NOTE_UPDATED;
use crate::page_sql::{self, Life, Relocation, Which, parse_key};
use crate::pages::{Done, require_row, row_acl, space_write_role};
use crate::project_scope::{mapped, same_project, space_other_project};
use crate::repo;
use crate::service::{Failure, Service, stamp};
use crate::shares;
use crate::spaces::role_in;
use crate::tree::{MAX_SUBTREE, cross_space_message, too_many, writable_space};

/// The body of the move.
#[derive(Debug, Clone)]
pub(crate) struct MoveToProject {
    /// The target project, a slug or an id.
    pub(crate) project: String,
    /// The target space; absent means the caller's private space of the target project.
    pub(crate) space_id: Option<SpaceId>,
    /// Confirms that moving changes who can see the pages.
    pub(crate) confirm_visibility_change: bool,
}

impl Service {
    /// Moves a page and its live subtree to another project.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn page_move_to_project(
        &self,
        cx: &Ctx,
        key: &str,
        input: MoveToProject,
        client_key: Option<&str>,
    ) -> Result<Done, Failure> {
        self.begin_mutation(cx)?;
        let which = parse_key(key).ok_or(NotesError::NotFound)?;
        if input.project.trim().is_empty() {
            return Err(NotesError::Invalid(vec![wrapt_core::FieldError::new(
                "/project",
                "required",
                "Name the project to move the page to.",
            )])
            .into());
        }
        // Reachable, the module on, not archived. Unknown and unreachable are the same 404.
        let target = resolve_project(
            &*self.deps.directory,
            cx.principal(),
            Some(input.project.trim()),
            wrapt_notes_api::MODULE,
            true,
        )
        .await
        .map_err(mapped)?
        .project
        .id
        .as_uuid();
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
                        .move_to_project_in(tx, &cx, which, target, &input, client_key.as_deref())
                        .await
                })
            },
        )
        .await
    }

    #[allow(clippy::too_many_lines)]
    async fn move_to_project_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        target: Uuid,
        input: &MoveToProject,
        client_key: Option<&str>,
    ) -> Result<Done, Failure> {
        let principal = cx.principal();
        let caller = principal.user_id.as_uuid();
        let peek = page_sql::load(tx, principal, which, Life::Live, false)
            .await?
            .ok_or(NotesError::NotFound)?;
        space_write_role(principal, &peek)?;
        let old_space = peek.row.space_id;
        // The target space: named, or the caller's own private space there (made on demand).
        let new_space = match input.space_id {
            Some(id) => id.as_uuid(),
            None => {
                self.ensure_private_space(tx, cx, target, true).await?;
                repo::private_space_of(tx, caller, target)
                    .await?
                    .ok_or(NotesError::NotFound)?
            }
        };
        let early = repo::read_space(tx, caller, new_space, false)
            .await?
            .ok_or(NotesError::NotFound)?;
        role_in(principal, &early).ok_or(NotesError::NotFound)?;
        if !same_project(early.space.project_id, Some(target)) {
            return Err(space_other_project().into());
        }
        if new_space == old_space {
            // Already there: nothing changes, nothing is emitted.
            return self.present(tx, principal, &peek).await;
        }
        page_sql::lock_tree(tx, &[old_space, new_space]).await?;

        let loaded = page_sql::load(tx, principal, which, Life::Live, true)
            .await?
            .ok_or(NotesError::NotFound)?;
        if loaded.row.space_id != old_space {
            return Err(Failure::Restart);
        }
        space_write_role(principal, &loaded)?;
        self.project_writable(cx, loaded.row.project_id).await?;
        let mut spaces = vec![old_space, new_space];
        spaces.sort_unstable();
        spaces.dedup();
        let mut destination = None;
        for id in spaces {
            let row = writable_space(tx, cx, id).await?;
            if id == new_space {
                destination = Some(row);
            }
        }
        let destination = destination.ok_or(NotesError::NotFound)?;
        // Nobody's pages go into another person's private space, an administrator's included.
        if destination.owner_id.is_some_and(|owner| owner != caller) {
            return Err(NotesError::NotFound.into());
        }
        self.project_writable(cx, destination.project_id).await?;
        let page = &loaded.row;

        let group = page_sql::Group {
            space: new_space,
            parent: None,
        };
        let rank = page_sql::last_rank(tx, group, Some(page.id)).await?;
        let stamp = stamp(cx)?;
        let old_acl = row_acl(page)?;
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
                parent_id: None,
                rank: &rank,
                project: Some(target),
            },
            &stamp,
        )
        .await?;
        // The graph follows at once (the root and, by parent, its children), then the ACL when it
        // changed.
        self.deps.graph.set_project(tx, &ids, target).await?;
        // The shares stay (ADR-0112): whoever is not a member of the target project loses the page
        // by the project term until they join it.
        let changed = shares::refresh(tx, &destination, page.id).await?;
        self.change_access(tx, cx, &changed, input.confirm_visibility_change, || {
            cross_space_message(loaded.space.kind, destination.kind)
        })
        .await?;
        // Each descendant's `notes.note.updated` keeps the search copy in step; the root's
        // `notes.note.moved` (below) does it for the root. Every event names the destination
        // project alone (no `also_projects`).
        if !descendants.is_empty() {
            let after = page_sql::lock_rows(tx, &descendants).await?;
            for row in &after {
                let Some(before) = rows.iter().find(|r| r.id == row.id) else {
                    continue;
                };
                let acl = AclSnapshot::conjunction(&row_acl(before)?, &row_acl(row)?)
                    .in_project(Some(target));
                let changes = std::collections::BTreeMap::from([
                    (
                        "space_id".to_owned(),
                        FieldChange {
                            from: Some(before.space_id.to_string()),
                            to: Some(row.space_id.to_string()),
                        },
                    ),
                    (
                        "project_id".to_owned(),
                        FieldChange {
                            from: before.project_id.map(|p| p.to_string()),
                            to: Some(target.to_string()),
                        },
                    ),
                ]);
                self.emit_note(
                    tx,
                    NOTE_UPDATED,
                    row,
                    destination.kind,
                    &NoteUpdatedV1 { changes },
                    acl,
                    None,
                )
                .await?;
            }
        }
        // Open collaboration sessions of every moved page are re-evaluated by the existing
        // reauthorization path: a person outside the target project is dropped.
        for id in &ids {
            page_sql::notify_note(tx, *id).await?;
        }
        let moved = i64::try_from(ids.len()).unwrap_or(i64::MAX);
        self.finish_move(
            tx,
            cx,
            which,
            &loaded,
            None,
            moved,
            old_acl,
            client_key,
            Some(target),
        )
        .await
    }
}
