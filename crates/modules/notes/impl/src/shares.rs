//! Sharing one page with people (NTS-FR-91; ADR-0009, amendment of 2026-12-20).
//!
//! A row of `notes.page_share` gives one person a role on a page and its sub-pages. Its id is a
//! membership set: [`refresh`] puts it into `acl_principals` of the page and of every live page
//! below, and [`crate::membership`] gives it to the person, so the ordinary predicate of ADR-0009
//! decides who can read. A share only adds access: what the space gives is always in the ACL too.
//!
//! Every change of a share, and every write that changes where a page hangs, computes the ACL
//! again under the tree lock of the space, in its own transaction.

use std::collections::BTreeMap;

use serde::Serialize;
use sqlx::{QueryBuilder, Row};
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::Timestamp;
use wrapt_core::{Ctx, FieldError};
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_graph::Acl;
use wrapt_notes_api::{
    AddShare, Breadcrumb, NoteId, NoteShare, NoteShareRoleChangedV1, NoteSharedV1, NoteShares,
    NotesError, PREFIX, SharePatch, ShareRole, SharedBy, SharedNode, SpaceId, SpaceKind, SpaceRole,
};

use crate::SCHEMA;
use crate::events::{NOTE_SHARE_ROLE_CHANGED, NOTE_SHARED, NOTE_UNSHARED};
use crate::page_sql::{self, Life, Loaded, Which, parse_key};
use crate::pages::{page_acl, read_role, require_row, row_acl, space_role, unversioned_draft};
use crate::repo::{self, SpaceRow};
use crate::roles::{Need, allows};
use crate::service::{Failure, Service, is_agent, unavailable};

/// The most people one page can be shared with directly.
pub(crate) const MAX_SHARES: i64 = 100;
/// How many pages one graph write or one batch of notifications names.
const BATCH: usize = 1_000;

fn invalid(pointer: &str, code: &str, message: &str) -> NotesError {
    NotesError::Invalid(vec![FieldError::new(pointer, code, message)])
}

fn role_of(text: &str) -> Result<ShareRole, NotesError> {
    ShareRole::parse(text).ok_or_else(|| unavailable(format!("unknown stored role `{text}`")))
}

/// Writes the ACL of the live page `root` and of its live sub-pages: what `space` gives, and the
/// ids of the shares on the page itself and on the pages above it. Returns the pages whose ACL
/// changed. There is no size limit, so a share can always be removed. The caller holds the tree
/// lock and hands the result to [`Service::publish_acl`].
pub(crate) async fn refresh(
    tx: &mut Tx,
    space: &SpaceRow,
    root: Uuid,
) -> Result<Vec<Uuid>, sqlx::Error> {
    let (visibility, base) = page_acl(space);
    sqlx::query_scalar(
        "WITH RECURSIVE up AS (
            SELECT n.id, n.parent_id FROM notes.note n WHERE n.id = $1
            UNION ALL
            SELECT p.id, p.parent_id FROM notes.note p JOIN up ON p.id = up.parent_id
             WHERE p.deleted_at IS NULL)
         CYCLE id SET is_cycle USING path,
         down AS (
            SELECT n.id, ARRAY(SELECT s.id FROM notes.page_share s JOIN up ON up.id = s.note_id
                                WHERE NOT up.is_cycle) AS shares
              FROM notes.note n WHERE n.id = $1 AND n.deleted_at IS NULL
            UNION ALL
            SELECT c.id, down.shares || ARRAY(SELECT s.id FROM notes.page_share s
                                               WHERE s.note_id = c.id)
              FROM notes.note c JOIN down ON c.parent_id = down.id
             WHERE c.deleted_at IS NULL),
         wanted AS (
            SELECT down.id, ARRAY(SELECT DISTINCT x FROM unnest($3::uuid[] || down.shares) AS t(x)
                                   ORDER BY x) AS acl
              FROM down)
         UPDATE notes.note n SET visibility = $2, acl_principals = w.acl
           FROM wanted w
          WHERE n.id = w.id AND (n.visibility <> $2 OR n.acl_principals <> w.acl)
         RETURNING n.id",
    )
    .bind(root)
    .bind(visibility)
    .bind(base)
    .fetch_all(&mut **tx)
    .await
}

/// The live pages a share reaches.
async fn reached(tx: &mut Tx, share: Uuid) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM notes.note WHERE acl_principals @> ARRAY[$1]::uuid[]
            AND deleted_at IS NULL ORDER BY id",
    )
    .bind(share)
    .fetch_all(&mut **tx)
    .await
}

/// One stored share of a page.
struct ShareRow {
    id: Uuid,
    role: ShareRole,
    created_at: Timestamp,
    created_by: Uuid,
}

async fn share_of(tx: &mut Tx, note: Uuid, user: Uuid) -> Result<Option<ShareRow>, Failure> {
    let row: Option<(Uuid, String, Timestamp, Uuid)> = sqlx::query_as(
        "SELECT id, role, created_at, created_by FROM notes.page_share
          WHERE note_id = $1 AND user_id = $2",
    )
    .bind(note)
    .bind(user)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(|(id, role, created_at, created_by)| {
        Ok(ShareRow {
            id,
            role: role_of(&role)?,
            created_at,
            created_by,
        })
    })
    .transpose()
}

fn to_share(user: Uuid, row: &ShareRow) -> NoteShare {
    NoteShare {
        user_id: UserId::from_uuid(user),
        role: row.role,
        created_at: row.created_at,
        created_by: UserId::from_uuid(row.created_by),
        inherited: false,
        from: None,
    }
}

/// Whether the caller may share the page: whoever manages the space's people (the owner of a
/// private space, the admins of a teamspace), never an agent and never through a share.
pub(crate) fn may_manage(cx: &Ctx, loaded: &Loaded) -> bool {
    let principal = cx.principal();
    !is_agent(cx)
        && allows(space_role(principal, &loaded.space), Need::Admin)
        && require_row(principal, Action::Share, &loaded.row).is_ok()
}

impl Service {
    /// Copies the ACL the pages have now to the graph (search, chips, links, comments and the
    /// live connection read it there) and has their open editors checked again.
    pub(crate) async fn publish_acl(&self, tx: &mut Tx, pages: &[Uuid]) -> Result<(), Failure> {
        let rows: Vec<(Uuid, String, Vec<Uuid>, Option<String>)> = sqlx::query_as(
            "SELECT id, visibility, acl_principals, data_class FROM notes.note
              WHERE id = ANY($1) ORDER BY id",
        )
        .bind(pages)
        .fetch_all(&mut **tx)
        .await?;
        let mut groups: BTreeMap<(String, Vec<Uuid>, Option<String>), Vec<Uuid>> = BTreeMap::new();
        for (id, visibility, principals, class) in rows {
            groups
                .entry((visibility, principals, class))
                .or_default()
                .push(id);
        }
        for ((visibility, principals, class), ids) in groups {
            let acl = Acl {
                visibility: wrapt_authz::Visibility::parse(&visibility)
                    .ok_or_else(|| unavailable("a page visibility"))?,
                principals,
                data_class: class
                    .as_deref()
                    .map(str::parse)
                    .transpose()
                    .map_err(unavailable)?,
            };
            for batch in ids.chunks(BATCH) {
                self.deps.graph.update_acl_many(tx, batch, &acl).await?;
            }
        }
        for batch in pages.chunks(BATCH) {
            page_sql::notify_notes(tx, batch).await?;
        }
        Ok(())
    }

    /// Who the page is shared with, here and above. Anybody who can read the page may ask, as
    /// for the members of a space.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn shares_list(&self, cx: &Ctx, key: &str) -> Result<NoteShares, Failure> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(NotesError::NotFound)?;
        let principal = cx.principal();
        let mut tx = self.begin(cx).await?;
        let loaded = page_sql::load(&mut tx, principal, which, Life::Live, false)
            .await?
            .ok_or(NotesError::NotFound)?;
        read_role(principal, &loaded)?;
        let items = Self::shares_of(&mut tx, principal, loaded.row.id).await?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(NoteShares {
            items,
            can_manage: may_manage(cx, &loaded),
            private_owner_id: loaded
                .space
                .owner_id
                .filter(|_| loaded.space.kind == SpaceKind::Private)
                .map(UserId::from_uuid),
        })
    }

    /// The shares that reach a page. The page above is named only when the caller can read it:
    /// somebody who got one sub-page must not learn what is above it.
    async fn shares_of(
        tx: &mut Tx,
        principal: &Principal,
        note: Uuid,
    ) -> Result<Vec<NoteShare>, Failure> {
        let mut q = QueryBuilder::<sqlx::Postgres>::new(
            "WITH RECURSIVE up AS (
                SELECT n.id, n.parent_id, 0 AS depth FROM notes.note n WHERE n.id = ",
        );
        q.push_bind(note).push(
            " AND n.deleted_at IS NULL
                UNION ALL
                SELECT p.id, p.parent_id, up.depth + 1 FROM notes.note p
                  JOIN up ON p.id = up.parent_id WHERE p.deleted_at IS NULL)
              CYCLE id SET is_cycle USING path
             SELECT s.user_id, s.role, s.created_at, s.created_by, up.depth > 0 AS inherited,
                    a.number, a.title, (",
        );
        page_sql::visible(&mut q, principal, "a")?;
        q.push(
            ") AS readable
               FROM up JOIN notes.page_share s ON s.note_id = up.id
                       JOIN notes.note a ON a.id = up.id
              WHERE NOT up.is_cycle ORDER BY up.depth, s.created_at, s.id",
        );
        let rows = q.build().fetch_all(&mut **tx).await?;
        rows.iter()
            .map(|row| {
                let inherited: bool = row.try_get("inherited")?;
                let readable: bool = row.try_get("readable")?;
                let from = if inherited && readable {
                    Some(Breadcrumb {
                        key: format!("{PREFIX}-{}", row.try_get::<i64, _>("number")?),
                        title: row.try_get("title")?,
                    })
                } else {
                    None
                };
                Ok(NoteShare {
                    user_id: UserId::from_uuid(row.try_get("user_id")?),
                    role: role_of(row.try_get("role")?)?,
                    created_at: row.try_get("created_at")?,
                    created_by: UserId::from_uuid(row.try_get("created_by")?),
                    inherited,
                    from,
                })
            })
            .collect()
    }

    /// Locks the page for a change of its shares: the caller reads it, manages its space and may
    /// share it. Takes the tree lock first, like every other writer of the hierarchy.
    async fn lock_shared(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
    ) -> Result<(Loaded, SpaceRow), Failure> {
        let principal = cx.principal();
        let peek = page_sql::load(tx, principal, which, Life::Live, false)
            .await?
            .ok_or(NotesError::NotFound)?;
        read_role(principal, &peek)?;
        let space = peek.row.space_id;
        page_sql::lock_tree(tx, &[space]).await?;
        let loaded = page_sql::load(tx, principal, which, Life::Live, true)
            .await?
            .ok_or(NotesError::NotFound)?;
        if loaded.row.space_id != space {
            return Err(Failure::Restart);
        }
        read_role(principal, &loaded)?;
        require_row(principal, Action::Share, &loaded.row)?;
        // The space row is held shared, so taking away the caller's role there waits for this.
        let held = repo::read_space_shared(tx, principal.user_id.as_uuid(), space)
            .await?
            .ok_or(NotesError::Forbidden)?;
        if !allows(crate::spaces::role_in(principal, &held), Need::Admin) {
            return Err(NotesError::Forbidden.into());
        }
        self.project_writable(cx, loaded.row.project_id).await?;
        Ok((loaded, held.space))
    }

    /// Writes one of the share events. It carries the page's ACL after the change and no version.
    async fn emit_share(
        &self,
        tx: &mut Tx,
        event_type: &str,
        note: Uuid,
        kind: SpaceKind,
        payload: &impl Serialize,
        client_key: Option<&str>,
    ) -> Result<(), Failure> {
        let row = page_sql::row(tx, note)
            .await?
            .ok_or_else(|| unavailable("a page vanished inside its transaction"))?;
        let draft = unversioned_draft(event_type, &row, kind, payload, row_acl(&row)?, client_key)?;
        self.deps.events.emit(tx, draft).await?;
        Ok(())
    }

    /// Shares a page, and its sub-pages with it, with one person of the page's project.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn share_add(
        &self,
        cx: &Ctx,
        key: &str,
        input: AddShare,
        client_key: Option<&str>,
    ) -> Result<(Uuid, NoteShare), Failure> {
        self.begin_mutation(cx)?;
        let which = parse_key(key).ok_or(NotesError::NotFound)?;
        // Asked before the transaction holds a connection, and judged only once the caller is
        // known to manage the page.
        let person = self
            .deps
            .identity
            .principal_for(input.user_id, PrincipalKind::Session)
            .await
            .map_err(unavailable)?;
        let (service, caller) = (self.clone(), cx.clone());
        let (user, role) = (input.user_id.as_uuid(), input.role);
        let client_key = client_key.map(str::to_owned);
        let done = retry_tx(
            &self.deps.db,
            SCHEMA,
            cx,
            &RetryPolicy::default(),
            move |tx| {
                let (service, cx, person, client_key) = (
                    service.clone(),
                    caller.clone(),
                    person.clone(),
                    client_key.clone(),
                );
                Box::pin(async move {
                    service
                        .share_add_in(
                            tx,
                            &cx,
                            which,
                            (user, person.as_ref()),
                            role,
                            client_key.as_deref(),
                        )
                        .await
                })
            },
        )
        .await?;
        self.evict(user);
        Ok(done)
    }

    async fn share_add_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        (user, person): (Uuid, Option<&Principal>),
        role: ShareRole,
        client_key: Option<&str>,
    ) -> Result<(Uuid, NoteShare), Failure> {
        let (loaded, space) = self.lock_shared(tx, cx, which).await?;
        let person =
            person.ok_or_else(|| invalid("/user_id", "unknown_user", "No such person."))?;
        if person.role == Role::Guest {
            return Err(invalid(
                "/user_id",
                "guest",
                "A page cannot be shared with a guest yet.",
            )
            .into());
        }
        if user == cx.principal().user_id.as_uuid() || space.owner_id == Some(user) {
            return Err(invalid(
                "/user_id",
                "has_access",
                "This person already has full access to the page.",
            )
            .into());
        }
        if loaded
            .row
            .project_id
            .is_some_and(|project| !person.projects.contains(project))
        {
            return Err(invalid(
                "/user_id",
                "not_in_project",
                "This person is not a member of the page's project.",
            )
            .into());
        }
        let note = loaded.row.id;
        let people: i64 =
            sqlx::query_scalar("SELECT count(*) FROM notes.page_share WHERE note_id = $1")
                .bind(note)
                .fetch_one(&mut **tx)
                .await?;
        if people >= MAX_SHARES {
            return Err(invalid(
                "/user_id",
                "too_many",
                "A page can be shared with at most 100 people; use a teamspace for more.",
            )
            .into());
        }
        let stamp = self.stamp(cx)?;
        let inserted = sqlx::query(
            "INSERT INTO notes.page_share (id, note_id, user_id, role, created_at, created_by)
             VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (note_id, user_id) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(note)
        .bind(user)
        .bind(role.as_str())
        .bind(stamp.at)
        .bind(stamp.by)
        .execute(&mut **tx)
        .await?
        .rows_affected();
        if inserted == 0 {
            return Err(NotesError::Conflict(
                "The page is already shared with this person.".into(),
            )
            .into());
        }
        let changed = refresh(tx, &space, note).await?;
        self.publish_acl(tx, &changed).await?;
        self.emit_share(
            tx,
            NOTE_SHARED,
            note,
            space.kind,
            &NoteSharedV1 {
                user_id: user,
                role,
            },
            client_key,
        )
        .await?;
        let row = share_of(tx, note, user)
            .await?
            .ok_or_else(|| unavailable("a share vanished inside its transaction"))?;
        Ok((note, to_share(user, &row)))
    }

    /// Changes the role a share gives.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn share_update(
        &self,
        cx: &Ctx,
        key: &str,
        user: Uuid,
        patch: SharePatch,
        client_key: Option<&str>,
    ) -> Result<(Uuid, NoteShare), Failure> {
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
                        .share_update_in(tx, &cx, which, user, patch.role, client_key.as_deref())
                        .await
                })
            },
        )
        .await
    }

    async fn share_update_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        user: Uuid,
        role: ShareRole,
        client_key: Option<&str>,
    ) -> Result<(Uuid, NoteShare), Failure> {
        let (loaded, space) = self.lock_shared(tx, cx, which).await?;
        let note = loaded.row.id;
        let mut share = share_of(tx, note, user)
            .await?
            .ok_or(NotesError::NotFound)?;
        if share.role == role {
            return Ok((note, to_share(user, &share)));
        }
        sqlx::query("UPDATE notes.page_share SET role = $2 WHERE id = $1")
            .bind(share.id)
            .bind(role.as_str())
            .execute(&mut **tx)
            .await?;
        // The ACL stays; what the person may do in the open editors of these pages does not.
        for batch in reached(tx, share.id).await?.chunks(BATCH) {
            page_sql::notify_notes(tx, batch).await?;
        }
        let from = std::mem::replace(&mut share.role, role);
        self.emit_share(
            tx,
            NOTE_SHARE_ROLE_CHANGED,
            note,
            space.kind,
            &NoteShareRoleChangedV1 {
                user_id: user,
                from,
                to: role,
            },
            client_key,
        )
        .await?;
        Ok((note, to_share(user, &share)))
    }

    /// Removes a share. The person loses the page and its sub-pages when this commits, unless
    /// another share or the space gives them.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn share_remove(
        &self,
        cx: &Ctx,
        key: &str,
        user: Uuid,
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
                    let (loaded, space) = service.lock_shared(tx, &cx, which).await?;
                    let share = share_of(tx, loaded.row.id, user)
                        .await?
                        .ok_or(NotesError::NotFound)?;
                    service
                        .drop_share(
                            tx,
                            &space,
                            loaded.row.id,
                            user,
                            share,
                            client_key.as_deref(),
                        )
                        .await
                })
            },
        )
        .await?;
        self.evict(user);
        Ok(())
    }

    /// Deletes a share of a live page, takes its id off the pages and tells everybody.
    async fn drop_share(
        &self,
        tx: &mut Tx,
        space: &SpaceRow,
        note: Uuid,
        user: Uuid,
        share: ShareRow,
        client_key: Option<&str>,
    ) -> Result<(), Failure> {
        sqlx::query("DELETE FROM notes.page_share WHERE id = $1")
            .bind(share.id)
            .execute(&mut **tx)
            .await?;
        let changed = refresh(tx, space, note).await?;
        self.publish_acl(tx, &changed).await?;
        self.emit_share(
            tx,
            NOTE_UNSHARED,
            note,
            space.kind,
            &NoteSharedV1 {
                user_id: user,
                role: share.role,
            },
            client_key,
        )
        .await
    }

    /// Removes every share given to one of `people` (a privacy erasure of the person's own
    /// records), page by page. Returns how many went. The shares of a page in the trash are only
    /// rows: nothing lists them.
    pub(crate) async fn drop_shares_of(&self, cx: &Ctx, people: &[Uuid]) -> Result<u64, Failure> {
        let mut tx = self.begin(cx).await?;
        let notes: Vec<Uuid> = sqlx::query_scalar(
            "SELECT DISTINCT note_id FROM notes.page_share WHERE user_id = ANY($1) ORDER BY note_id",
        )
        .bind(people)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await.map_err(unavailable)?;
        let mut dropped = 0_u64;
        for note in notes {
            let (service, people) = (self.clone(), people.to_vec());
            dropped += retry_tx(
                &self.deps.db,
                SCHEMA,
                cx,
                &RetryPolicy::default(),
                move |tx| {
                    let (service, people) = (service.clone(), people.clone());
                    Box::pin(async move { service.drop_shares_of_note(tx, note, &people).await })
                },
            )
            .await?;
        }
        Ok(dropped)
    }

    async fn drop_shares_of_note(
        &self,
        tx: &mut Tx,
        note: Uuid,
        people: &[Uuid],
    ) -> Result<u64, Failure> {
        // An erasure stays possible under a purge fence (ADR-0115).
        crate::fence::exempt(tx).await?;
        let Some(peek) = page_sql::row(tx, note).await? else {
            return Ok(0);
        };
        page_sql::lock_tree(tx, &[peek.space_id]).await?;
        let Some(row) = page_sql::lock_rows(tx, &[note]).await?.into_iter().next() else {
            return Ok(0);
        };
        if row.space_id != peek.space_id {
            return Err(Failure::Restart);
        }
        let space = repo::reload_space(tx, row.space_id).await?;
        let mut dropped = 0;
        for user in people {
            let Some(share) = share_of(tx, note, *user).await? else {
                continue;
            };
            dropped += 1;
            if row.deleted_at.is_some() {
                sqlx::query("DELETE FROM notes.page_share WHERE id = $1")
                    .bind(share.id)
                    .execute(&mut **tx)
                    .await?;
            } else {
                self.drop_share(tx, &space, note, *user, share, None)
                    .await?;
            }
        }
        Ok(dropped)
    }

    /// The Shared section: pages others shared with the caller that no teamspace of theirs gives,
    /// and the caller's own private pages that are shared. Sub-pages are in the list too.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn shared_pages(
        &self,
        cx: &Ctx,
        project: Option<&str>,
    ) -> Result<Vec<SharedNode>, Failure> {
        self.enabled(cx)?;
        let principal = cx.principal();
        let me = principal.user_id.as_uuid();
        let named = self.list_project(cx, project).await?;
        let mut tx = self.begin(cx).await?;
        // `mine`: the page is in the caller's own private space. Otherwise it is listed when the
        // space gives the caller no role, as `effective_role` says it.
        let mut q = QueryBuilder::<sqlx::Postgres>::new(
            "SELECT n.id, n.number, n.title, n.icon, n.parent_id, n.rank, n.space_id,
                    s.owner_id IS NOT NULL AND s.owner_id = ",
        );
        q.push_bind(me)
            .push(" AS mine, ")
            .push(page_sql::SHARE_ROLE_HEAD)
            .push_bind(me)
            .push(page_sql::SHARE_ROLE_TAIL)
            .push(
                " AS share_role,
                    (SELECT count(DISTINCT ps.user_id) FROM notes.page_share ps
                      WHERE ps.id = ANY(n.acl_principals)) AS people,
                    d.by, d.at
               FROM notes.note n
               JOIN notes.space s ON s.id = n.space_id AND s.archived_at IS NULL
               LEFT JOIN notes.space_member m ON m.space_id = s.id AND m.user_id = ",
            )
            .push_bind(me)
            .push(
                "
               LEFT JOIN LATERAL (
                    SELECT ps.created_by AS by, ps.created_at AS at FROM notes.page_share ps
                     WHERE ps.note_id = n.id AND (ps.user_id = ",
            )
            .push_bind(me)
            .push(" OR s.owner_id = ")
            .push_bind(me)
            .push(
                ") ORDER BY ps.created_at DESC, ps.id LIMIT 1) d ON true
              WHERE n.deleted_at IS NULL
                AND EXISTS (SELECT 1 FROM notes.page_share ps
                             WHERE ps.id = ANY(n.acl_principals) AND (ps.user_id = ",
            )
            .push_bind(me)
            .push(" OR s.owner_id = ")
            .push_bind(me)
            .push(
                "))
                AND CASE s.kind WHEN 'private' THEN true
                                WHEN 'restricted' THEN m.user_id IS NULL
                                ELSE m.user_id IS NULL AND ",
            )
            .push_bind(principal.role == Role::Guest)
            .push(" END");
        if let Some(project) = named {
            q.push(" AND n.project_id = ").push_bind(project);
        }
        q.push(" AND ");
        page_sql::visible(&mut q, principal, "n")?;
        q.push(" ORDER BY n.space_id, n.rank, n.id");
        let rows = q.build().fetch_all(&mut *tx).await?;
        tx.rollback().await.map_err(unavailable)?;
        shared_nodes(&rows)
    }
}

/// Links the rows of [`Service::shared_pages`] into a tree: a page whose parent is not in the list
/// is at the top, and says who shared it.
fn shared_nodes(rows: &[sqlx::postgres::PgRow]) -> Result<Vec<SharedNode>, Failure> {
    let mut numbers: BTreeMap<Uuid, i64> = BTreeMap::new();
    let mut children: BTreeMap<Uuid, i64> = BTreeMap::new();
    for row in rows {
        numbers.insert(row.try_get("id")?, row.try_get("number")?);
        if let Some(parent) = row.try_get::<Option<Uuid>, _>("parent_id")? {
            *children.entry(parent).or_default() += 1;
        }
    }
    rows.iter()
        .map(|row| {
            let id: Uuid = row.try_get("id")?;
            let mine: bool = row.try_get("mine")?;
            let role = if mine {
                SpaceRole::Admin
            } else {
                let role: Option<String> = row.try_get("share_role")?;
                role_of(role.as_deref().unwrap_or_default())?.role()
            };
            let by: Option<Uuid> = row.try_get("by")?;
            let at: Option<Timestamp> = row.try_get("at")?;
            Ok(SharedNode {
                id: NoteId::from_uuid(id),
                key: format!("{PREFIX}-{}", row.try_get::<i64, _>("number")?),
                title: row.try_get("title")?,
                icon: row.try_get("icon")?,
                parent: row
                    .try_get::<Option<Uuid>, _>("parent_id")?
                    .and_then(|parent| numbers.get(&parent))
                    .map(|number| format!("{PREFIX}-{number}")),
                rank: row.try_get("rank")?,
                child_count: children.get(&id).copied().unwrap_or_default(),
                space_id: SpaceId::from_uuid(row.try_get("space_id")?),
                role,
                mine,
                share: match (by, at) {
                    (Some(by), Some(at)) => Some(SharedBy {
                        by: UserId::from_uuid(by),
                        at,
                        people: row.try_get("people")?,
                    }),
                    _ => None,
                },
            })
        })
        .collect()
}
