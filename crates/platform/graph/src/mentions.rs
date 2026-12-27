//! Mention links and user mentions (plan D6, "Mentions"; ADR-0008 "Write path").
//!
//! `sync_mentions` replaces the `mention:<field>` links of one entity with the refs of its text.
//! It locks the `from` row `FOR UPDATE` first, which serialises two writers of one field (the
//! result is one writer's set, never the union), and then the readable target rows `FOR SHARE`
//! (live, merged or deleted) ordered by id, which orders it against a concurrent merge, purge or
//! erase of a target (those lock the sources of a target's mention links first, in the same
//! order). A row the viewer cannot read is never locked: visibility is decided from plain reads
//! first.

use std::collections::{HashMap, HashSet};

use sqlx::{FromRow, Postgres, QueryBuilder, query, query_scalar};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::refs::{Ref, extract};
use wrapt_db::Tx;

use crate::entity::{Lock, actor_columns, lock_entity};
use crate::lookup::{find_entities, follow_merges};
use crate::model::{anchor_columns, validate_field};
use crate::sql::push_visible;
use crate::{Access, EntityState, Graph, GraphError, GraphEvent};
use wrapt_authz::Visible;

/// Rounds of resolve and lock before a target that keeps being merged under us is ignored.
const MAX_RESOLVE_ROUNDS: usize = 3;

/// What a mention sync changed, one event per change. Under `Access::Viewer` only links whose
/// target the viewer can read are created or deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MentionDiff {
    /// Links created.
    pub added: usize,
    /// Links deleted.
    pub removed: usize,
}

/// What a user-mention sync changed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UserMentionDiff {
    /// Users newly mentioned (each emitted a [`GraphEvent::UserMentioned`]).
    pub added: Vec<UserId>,
    /// Users no longer mentioned.
    pub removed: Vec<UserId>,
}

/// A target row with its state and whether the viewer may read its content; read with or
/// without `FOR SHARE`.
#[derive(Debug, FromRow)]
struct TargetRow {
    id: Uuid,
    state: String,
    readable: bool,
}

/// Reads the rows in one statement ordered by id and reports, per row, its state and whether the
/// viewer may read its content. With `lock`, the rows are locked `FOR SHARE`; callers pass only
/// rows the viewer is known to read, so that no lock wait depends on a row it cannot see.
async fn read_targets(
    tx: &mut Tx,
    access: &Access<'_>,
    ids: &[Uuid],
    lock: bool,
) -> Result<HashMap<Uuid, (EntityState, bool)>, GraphError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut qb = QueryBuilder::<Postgres>::new("SELECT e.id, e.state, ");
    match access {
        Access::Viewer(v) => {
            // a null (a row with no project under a project term) is "not readable"
            qb.push("coalesce(");
            push_visible(&mut qb, v, "e", Visible::Content)?;
            qb.push(", false)");
        }
        Access::System => {
            qb.push("true");
        }
    }
    qb.push(" AS readable FROM graph.entity e WHERE e.id = ANY(");
    qb.push_bind(ids.to_vec());
    qb.push(") ORDER BY e.id");
    if lock {
        qb.push(" FOR SHARE OF e");
    }
    let rows = qb
        .build_query_as::<TargetRow>()
        .fetch_all(&mut **tx)
        .await?;
    rows.into_iter()
        .map(|r| {
            let state = EntityState::parse(&r.state).ok_or_else(|| {
                GraphError::Registry(format!("entity {} has state `{}`", r.id, r.state))
            })?;
            Ok((r.id, (state, r.readable)))
        })
        .collect()
}

/// The ids among `ids` the viewer may see at `level` (`Access::System` sees all).
async fn visible_ids(
    tx: &mut Tx,
    access: &Access<'_>,
    level: Visible,
    ids: &[Uuid],
) -> Result<HashSet<Uuid>, GraphError> {
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let Access::Viewer(v) = access else {
        return Ok(ids.iter().copied().collect());
    };
    let mut qb = QueryBuilder::<Postgres>::new("SELECT e.id FROM graph.entity e WHERE e.id = ANY(");
    qb.push_bind(ids.to_vec());
    qb.push(") AND ");
    push_visible(&mut qb, v, "e", level)?;
    let rows: Vec<Uuid> = qb.build_query_scalar().fetch_all(&mut **tx).await?;
    Ok(rows.into_iter().collect())
}

/// Whether the viewer may read the content of `id` (`Access::System` always may).
async fn content_readable(tx: &mut Tx, access: &Access<'_>, id: Uuid) -> Result<bool, GraphError> {
    let Access::Viewer(v) = access else {
        return Ok(true);
    };
    let mut qb = QueryBuilder::<Postgres>::new("SELECT ");
    push_visible(&mut qb, v, "e", Visible::Content)?;
    qb.push(" FROM graph.entity e WHERE e.id = ");
    qb.push_bind(id);
    let readable: Option<bool> = qb.build_query_scalar().fetch_optional(&mut **tx).await?;
    Ok(readable == Some(true))
}

type Key = (Uuid, String);

impl Graph {
    /// Replaces the mention links `mention:<field>` of `from` with the given refs.
    ///
    /// Refs resolve as the read API's resolve does (aliases and merges followed to the
    /// survivor, children and externals included); unresolvable refs and `from` itself are
    /// ignored. A target is **linkable** when it is active or archived and readable under
    /// `access`; a *mentioned* deleted target is **kept**: all its existing links survive,
    /// whatever their anchor (an unmentioned readable one loses its link, as under
    /// `Access::System`). A mentioned live target the viewer could not read at the first read is
    /// kept too, so its link survives an ACL that opens mid-call. A ref that reaches its target
    /// through a merged loser whose existence the viewer cannot see behaves exactly like an
    /// unknown ref. Missing links are inserted, other links
    /// are deleted, one event per change. Idempotent.
    ///
    /// Under `Access::Viewer` a link whose target the viewer cannot read (content level) is
    /// never created and never deleted, whatever the text says: the link set after a viewer's
    /// save is independent of refs the viewer cannot see, and so is the lock footprint of later
    /// saves. Such links are left for a sync by someone who can read the target, or for
    /// `Access::System`. The counts cover only links the viewer can read, which are all the
    /// links this call changes under a viewer.
    ///
    /// Visibility is decided from plain reads and only targets the viewer can read are locked
    /// `FOR SHARE` (live, merged or deleted ones, so a concurrent change of any of them is
    /// ordered against this call): a lock another transaction holds on a row the viewer cannot
    /// read never makes the call wait.
    ///
    /// # Errors
    /// [`GraphError::NotFound`] for an unknown `from` or, with `Access::Viewer`, one the viewer
    /// cannot read; [`GraphError::InvalidState`] for a merged, erased or purged one;
    /// [`GraphError::Invalid`] for a bad field; [`GraphError::NoActor`].
    #[tracing::instrument(skip_all, fields(from = %from, field = field, refs = refs.len()))]
    pub async fn sync_mentions(
        &self,
        tx: &mut Tx,
        access: Access<'_>,
        from: Uuid,
        field: &str,
        refs: &[Ref],
    ) -> Result<MentionDiff, GraphError> {
        validate_field(field)?;
        let (created_by, created_via) = actor_columns(tx.actor())?;
        let source = format!("mention:{field}");
        // a viewer who cannot read `from` learns nothing and never waits for its lock
        if !content_readable(tx, &access, from).await? {
            return Err(GraphError::NotFound);
        }
        let row = lock_entity(tx, from, Lock::Update)
            .await?
            .ok_or(GraphError::NotFound)?;
        // re-check under the lock: the ACL may have changed while waiting
        if !content_readable(tx, &access, from).await? {
            return Err(GraphError::NotFound);
        }
        if matches!(
            row.state,
            EntityState::Merged | EntityState::Erased | EntityState::Purged
        ) {
            return Err(GraphError::InvalidState(format!(
                "entity {from} is {}",
                row.state.as_str()
            )));
        }

        // Resolve, lock the targets and re-check: a target merged between resolving and locking
        // is resolved again to its survivor.
        let mut round = 0;
        let (wanted, locked) = loop {
            let found = find_entities(tx, refs).await?;
            let direct: Vec<Uuid> = found.iter().flatten().map(|f| f.id).collect();
            let survivors = follow_merges(tx, &direct).await?;
            // a ref reached through a merged loser is open only when the viewer can see the
            // loser exist, as `resolve` requires; otherwise it is treated as unreadable
            let losers: Vec<Uuid> = found
                .iter()
                .flatten()
                .filter(|f| survivors.get(&f.id).is_some_and(|s| *s != f.id))
                .map(|f| f.id)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            let visible_losers = visible_ids(tx, &access, Visible::Existence, &losers).await?;
            let mut wanted: HashMap<Key, Option<serde_json::Value>> = HashMap::new();
            for (r, f) in refs.iter().zip(&found) {
                let Some(id) = f.and_then(|f| survivors.get(&f.id).copied()) else {
                    continue;
                };
                if id == from {
                    continue;
                }
                let via_hidden_loser =
                    f.is_some_and(|f| f.id != id && !visible_losers.contains(&f.id));
                if via_hidden_loser {
                    // acts as an unknown ref: neither linked nor kept
                    continue;
                }
                let anchor = match r {
                    Ref::Key(k) => k.anchor.as_ref(),
                    Ref::External(_) => None,
                };
                let (json, key) = anchor_columns(anchor);
                wanted.insert((id, key), json);
            }
            let ids: Vec<Uuid> = wanted
                .keys()
                .map(|k| k.0)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            // Decide visibility from plain reads first and lock only the linkable candidates
            // (readable and live), so a lock held on a row the viewer cannot read is never
            // observable as a wait; the locked read then re-checks what the plain read saw.
            let mut locked = read_targets(tx, &access, &ids, false).await?;
            let mut to_lock: Vec<Uuid> = wanted
                .keys()
                .map(|k| k.0)
                .collect::<HashSet<_>>()
                .into_iter()
                .filter(|id| {
                    matches!(locked.get(id),
                        Some((s, true)) if s.is_live()
                            || matches!(s, EntityState::Merged | EntityState::Deleted))
                })
                .collect();
            to_lock.sort_unstable();
            let rechecked = read_targets(tx, &access, &to_lock, true).await?;
            for id in &to_lock {
                match rechecked.get(id) {
                    Some(row) => locked.insert(*id, *row),
                    None => locked.remove(id),
                };
            }
            round += 1;
            if round < MAX_RESOLVE_ROUNDS && locked.values().any(|(s, _)| *s == EntityState::Merged)
            {
                continue;
            }
            break (wanted, locked);
        };

        // `kept` holds the ids of mentioned targets whose links must not be deleted: deleted ones
        // (all their links survive, whatever their anchor) and live ones the first plain read
        // found unreadable, so a link to a target whose ACL opens before the stale filter's second
        // read survives (it only prevents deletion; nothing is created or counted for it).
        // Links to targets the viewer cannot read that the text does not mention are left alone
        // below, whatever the text says.
        let mut linkable: HashSet<Key> = HashSet::new();
        let mut kept: HashSet<Uuid> = HashSet::new();
        for key in wanted.keys() {
            match locked.get(&key.0) {
                Some((s, true)) if s.is_live() => {
                    linkable.insert(key.clone());
                }
                Some((s, _)) if s.is_live() || *s == EntityState::Deleted => {
                    kept.insert(key.0);
                }
                _ => {}
            }
        }

        let existing = query!(
            "SELECT id, to_id, anchor_key FROM graph.link \
             WHERE from_id = $1 AND kind = 'mentions' AND source = $2",
            from,
            source
        )
        .fetch_all(&mut **tx)
        .await?;
        let have: HashSet<Key> = existing
            .iter()
            .map(|l| (l.to_id, l.anchor_key.clone()))
            .collect();

        let mut diff = MentionDiff::default();
        let mut to_add: Vec<&Key> = linkable.difference(&have).collect();
        to_add.sort();
        for key in to_add {
            let (to, anchor_key) = key;
            let anchor = wanted.get(key).cloned().flatten();
            let created = query_scalar!(
                "INSERT INTO graph.link (id, from_id, to_id, kind, source, anchor, anchor_key, \
                 created_by, created_via) VALUES ($1, $2, $3, 'mentions', $4, $5, $6, $7, $8) \
                 ON CONFLICT DO NOTHING RETURNING id",
                Uuid::now_v7(),
                from,
                to,
                source,
                anchor,
                anchor_key,
                created_by,
                created_via,
            )
            .fetch_optional(&mut **tx)
            .await?;
            if let Some(link_id) = created {
                diff.added += 1;
                self.emit(
                    tx,
                    GraphEvent::LinkCreated {
                        link_id,
                        from,
                        to: *to,
                        kind: "mentions".to_owned(),
                        source: source.clone(),
                    },
                )
                .await?;
            }
        }
        // a viewer never deletes a link to a target they cannot read (content level), so the link
        // set after their save does not depend on refs they cannot see; `Access::System` reads
        // everything and so cleans such links up
        let existing_targets: Vec<Uuid> = existing.iter().map(|l| l.to_id).collect();
        let readable = visible_ids(tx, &access, Visible::Content, &existing_targets).await?;
        let stale: Vec<&_> = existing
            .iter()
            .filter(|l| {
                let key = (l.to_id, l.anchor_key.clone());
                readable.contains(&l.to_id) && !linkable.contains(&key) && !kept.contains(&l.to_id)
            })
            .collect();
        for l in stale {
            // delete only while the link still points where the decision was taken for; a
            // link a concurrent writer re-pointed or already deleted is left alone and not
            // announced
            let deleted = query_scalar!(
                "DELETE FROM graph.link WHERE id = $1 AND to_id = $2 RETURNING id",
                l.id,
                l.to_id
            )
            .fetch_optional(&mut **tx)
            .await?;
            if deleted.is_none() {
                continue;
            }
            diff.removed += 1;
            self.emit(
                tx,
                GraphEvent::LinkDeleted {
                    link_id: l.id,
                    from,
                    to: l.to_id,
                    kind: "mentions".to_owned(),
                    source: source.clone(),
                },
            )
            .await?;
        }
        Ok(diff)
    }

    /// Extracts the refs of `markdown` (explicit `[[ref]]` everywhere outside code and URLs,
    /// bare keys only for auto-detect prefixes) and calls
    /// [`sync_mentions`](Graph::sync_mentions).
    ///
    /// # Errors
    /// As [`sync_mentions`](Graph::sync_mentions).
    #[tracing::instrument(skip_all, fields(from = %from, field = field, chars = markdown.len()))]
    pub async fn sync_mentions_in_markdown(
        &self,
        tx: &mut Tx,
        access: Access<'_>,
        from: Uuid,
        field: &str,
        markdown: &str,
    ) -> Result<MentionDiff, GraphError> {
        let refs: Vec<Ref> = extract(markdown, |p| self.registry().autodetect(p))
            .into_iter()
            .map(|e| e.reference)
            .collect();
        self.sync_mentions(tx, access, from, field, &refs).await
    }

    /// Replaces the users mentioned in `field` of `entity` (`graph.user_mention`) and emits
    /// [`GraphEvent::UserMentioned`] for each newly mentioned user. The Inbox consumer checks
    /// read access (ADR-0008). Locks the entity `FOR UPDATE`.
    ///
    /// # Errors
    /// [`GraphError::NotFound`]; [`GraphError::InvalidState`] for a merged, erased or purged
    /// entity; [`GraphError::Invalid`] for a bad field.
    #[tracing::instrument(skip_all, fields(entity = %entity, field = field, users = users.len()))]
    pub async fn sync_user_mentions(
        &self,
        tx: &mut Tx,
        entity: Uuid,
        field: &str,
        users: &[UserId],
    ) -> Result<UserMentionDiff, GraphError> {
        validate_field(field)?;
        let row = lock_entity(tx, entity, Lock::Update)
            .await?
            .ok_or(GraphError::NotFound)?;
        if matches!(
            row.state,
            EntityState::Merged | EntityState::Erased | EntityState::Purged
        ) {
            return Err(GraphError::InvalidState(format!(
                "entity {entity} is {}",
                row.state.as_str()
            )));
        }
        let want: HashSet<Uuid> = users.iter().map(UserId::as_uuid).collect();
        let have: HashSet<Uuid> = query_scalar!(
            "SELECT user_id FROM graph.user_mention WHERE entity_id = $1 AND field = $2",
            entity,
            field
        )
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .collect();
        let mut added: Vec<Uuid> = want.difference(&have).copied().collect();
        let mut removed: Vec<Uuid> = have.difference(&want).copied().collect();
        added.sort_unstable();
        removed.sort_unstable();
        if !added.is_empty() {
            query!(
                "INSERT INTO graph.user_mention (entity_id, user_id, field) \
                 SELECT $1, u, $2 FROM unnest($3::uuid[]) AS u ON CONFLICT DO NOTHING",
                entity,
                field,
                &added
            )
            .execute(&mut **tx)
            .await?;
        }
        if !removed.is_empty() {
            query!(
                "DELETE FROM graph.user_mention \
                 WHERE entity_id = $1 AND field = $2 AND user_id = ANY($3)",
                entity,
                field,
                &removed
            )
            .execute(&mut **tx)
            .await?;
        }
        for user in &added {
            self.emit(
                tx,
                GraphEvent::UserMentioned {
                    entity_id: entity,
                    user_id: *user,
                    field: field.to_owned(),
                },
            )
            .await?;
        }
        Ok(UserMentionDiff {
            added: added.into_iter().map(UserId::from_uuid).collect(),
            removed: removed.into_iter().map(UserId::from_uuid).collect(),
        })
    }
}
