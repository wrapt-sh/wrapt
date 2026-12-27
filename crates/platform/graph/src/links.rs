//! Links: `link`, `unlink`, `unlink_by_id`, `set_fk_link` (plan D6, "Links").

use sqlx::{FromRow, Postgres, QueryBuilder, query, query_scalar};
use uuid::Uuid;
use wrapt_db::Tx;

use crate::entity::{Lock, actor_columns, lock_entity};
use crate::model::{anchor_columns, validate_field};
use crate::registry::LinkKindSpec;
use crate::sql::push_visible;
use crate::{Access, EntityState, Graph, GraphError, GraphEvent, LinkKey, NewLink};
use wrapt_authz::Visible;
use wrapt_core::principal::Principal;

/// Rounds of read, lock and re-read before `unlink_by_id` gives up on a link that keeps moving.
const MAX_UNLINK_ROUNDS: usize = 3;

/// An endpoint row, locked `FOR SHARE`, with whether the viewer may read its content.
#[derive(Debug, FromRow)]
struct Endpoint {
    id: Uuid,
    prefix: Option<String>,
    state: String,
    readable: bool,
}

impl Endpoint {
    fn state(&self) -> Result<EntityState, GraphError> {
        EntityState::parse(&self.state).ok_or_else(|| {
            GraphError::Registry(format!("entity {} has state `{}`", self.id, self.state))
        })
    }
}

/// Locks both endpoints `FOR SHARE` in one statement ordered by id and reports, per endpoint,
/// whether the viewer may read its content (D7). With `Access::Viewer`, a missing or unreadable
/// endpoint is `NotFound`, whichever it is; with `Access::System` only a missing one is.
async fn lock_endpoints(
    tx: &mut Tx,
    access: Access<'_>,
    from: Uuid,
    to: Uuid,
) -> Result<(Endpoint, Endpoint), GraphError> {
    match lock_readable_endpoints(tx, access, from, to).await? {
        Some(both) => Ok(both),
        None => Err(GraphError::NotFound),
    }
}

/// Whether both endpoints exist and the viewer may read their content, from plain reads that
/// take no row lock (`Access::System` is not asked).
async fn endpoints_readable(
    tx: &mut Tx,
    viewer: &Principal,
    from: Uuid,
    to: Uuid,
) -> Result<bool, GraphError> {
    let mut qb =
        QueryBuilder::<Postgres>::new("SELECT count(*) FROM graph.entity e WHERE e.id = ANY(");
    qb.push_bind(vec![from, to]);
    qb.push(") AND ");
    push_visible(&mut qb, viewer, "e", Visible::Content)?;
    let n: i64 = qb.build_query_scalar().fetch_one(&mut **tx).await?;
    Ok(n == 2)
}

/// As [`lock_endpoints`], but `None` instead of `NotFound` when an endpoint is missing or the
/// viewer cannot read it.
///
/// With `Access::Viewer`, visibility is decided first from plain reads and a row the viewer
/// cannot read is never locked, so a concurrent writer's lock on it cannot be observed as a
/// wait. The locked read then re-checks, since an ACL may change while the lock is awaited.
async fn lock_readable_endpoints(
    tx: &mut Tx,
    access: Access<'_>,
    from: Uuid,
    to: Uuid,
) -> Result<Option<(Endpoint, Endpoint)>, GraphError> {
    if let Access::Viewer(v) = access
        && !endpoints_readable(tx, v, from, to).await?
    {
        return Ok(None);
    }
    let mut qb = QueryBuilder::<Postgres>::new("SELECT e.id, e.prefix, e.state, ");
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
    qb.push_bind(vec![from, to]);
    qb.push(") ORDER BY e.id FOR SHARE OF e");
    let rows = qb.build_query_as::<Endpoint>().fetch_all(&mut **tx).await?;
    let (mut f, mut t) = (None, None);
    for r in rows {
        if r.id == from {
            f = Some(r);
        } else if r.id == to {
            t = Some(r);
        }
    }
    Ok(match (f, t) {
        (Some(f), Some(t)) if f.readable && t.readable => Some((f, t)),
        _ => None,
    })
}

fn allows(list: Option<&[&str]>, prefix: Option<&str>) -> bool {
    match list {
        None => true,
        Some(l) => prefix.is_some_and(|p| l.contains(&p)),
    }
}

fn check_prefixes(
    spec: &LinkKindSpec,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<(), GraphError> {
    let straight = allows(spec.allowed_from, from) && allows(spec.allowed_to, to);
    let swapped = spec.symmetric && allows(spec.allowed_from, to) && allows(spec.allowed_to, from);
    if straight || swapped {
        Ok(())
    } else {
        let name =
            |p: Option<&str>| p.map_or_else(|| "an external entity".to_owned(), str::to_owned);
        Err(GraphError::Invalid(format!(
            "link kind `{}` does not allow {} to {}",
            spec.kind,
            name(from),
            name(to)
        )))
    }
}

/// Symmetric kinds are stored with `from_id < to_id`.
fn orient(symmetric: bool, from: Uuid, to: Uuid) -> (Uuid, Uuid) {
    if symmetric && from > to {
        (to, from)
    } else {
        (from, to)
    }
}

impl Graph {
    /// The spec of a kind that user, agent and system links may use.
    fn linkable_kind(&self, kind: &str) -> Result<&LinkKindSpec, GraphError> {
        let spec = self
            .registry()
            .link_kind(kind)
            .ok_or_else(|| GraphError::Invalid(format!("unknown link kind `{kind}`")))?;
        if kind == "mentions" {
            return Err(GraphError::Invalid(
                "link kind `mentions` is reserved for mention syncing".into(),
            ));
        }
        Ok(spec)
    }

    /// Creates a link between two entities, idempotently. Returns whether a link was created
    /// and emits [`GraphEvent::LinkCreated`] when it was.
    ///
    /// Both endpoints are locked `FOR SHARE` (one statement, ordered by id) before their state
    /// is validated: a concurrent merge, purge or erase of an endpoint is either fully before
    /// this call (it fails) or fully after it (it removes the link).
    ///
    /// # Errors
    /// [`GraphError::Invalid`] for an unregistered kind, the reserved kind `mentions`, a
    /// self-link or endpoint prefixes the kind does not allow; [`GraphError::NotFound`] for a
    /// missing endpoint or, with `Access::Viewer`, one the viewer cannot read (never telling
    /// which); [`GraphError::InvalidState`] unless both are active or archived.
    #[tracing::instrument(skip_all, fields(from = %l.from, to = %l.to, kind = %l.kind))]
    pub async fn link(
        &self,
        tx: &mut Tx,
        access: Access<'_>,
        l: NewLink,
    ) -> Result<bool, GraphError> {
        let spec = self.linkable_kind(&l.kind)?;
        if l.from == l.to {
            return Err(GraphError::Invalid(
                "an entity cannot link to itself".into(),
            ));
        }
        let (created_by, created_via) = actor_columns(tx.actor())?;
        let (from, to) = lock_endpoints(tx, access, l.from, l.to).await?;
        for e in [&from, &to] {
            if !e.state()?.is_live() {
                return Err(GraphError::InvalidState(format!(
                    "entity {} is {}",
                    e.id, e.state
                )));
            }
        }
        check_prefixes(spec, from.prefix.as_deref(), to.prefix.as_deref())?;
        let (from_id, to_id) = orient(spec.symmetric, l.from, l.to);
        let (anchor, anchor_key) = anchor_columns(l.anchor.as_ref());
        let source = l.source.as_str();
        let created = query_scalar!(
            "INSERT INTO graph.link (id, from_id, to_id, kind, source, anchor, anchor_key, \
             created_by, created_via) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
             ON CONFLICT DO NOTHING RETURNING id",
            Uuid::now_v7(),
            from_id,
            to_id,
            l.kind,
            source,
            anchor,
            anchor_key,
            created_by,
            created_via,
        )
        .fetch_optional(&mut **tx)
        .await?;
        let Some(link_id) = created else {
            return Ok(false);
        };
        self.emit(
            tx,
            GraphEvent::LinkCreated {
                link_id,
                from: from_id,
                to: to_id,
                kind: l.kind,
                source: source.to_owned(),
            },
        )
        .await?;
        Ok(true)
    }

    /// Removes one `user`, `agent` or `system` link by its natural key. Returns whether a link
    /// was removed and emits [`GraphEvent::LinkDeleted`] when it was. With `Access::Viewer`, both
    /// endpoints must be readable (`NotFound` otherwise).
    ///
    /// # Errors
    /// [`GraphError::Invalid`] for an unregistered kind, [`GraphError::NotFound`] as for
    /// [`link`](Graph::link).
    #[tracing::instrument(skip_all, fields(from = %l.from, to = %l.to, kind = %l.kind))]
    pub async fn unlink(
        &self,
        tx: &mut Tx,
        access: Access<'_>,
        l: LinkKey,
    ) -> Result<bool, GraphError> {
        let spec = self
            .registry()
            .link_kind(&l.kind)
            .ok_or_else(|| GraphError::Invalid(format!("unknown link kind `{}`", l.kind)))?;
        if matches!(access, Access::Viewer(_)) {
            lock_endpoints(tx, access, l.from, l.to).await?;
        }
        let (from_id, to_id) = orient(spec.symmetric, l.from, l.to);
        let (_, anchor_key) = anchor_columns(l.anchor.as_ref());
        let source = l.source.as_str();
        let deleted = query_scalar!(
            "DELETE FROM graph.link WHERE from_id = $1 AND to_id = $2 AND kind = $3 \
             AND source = $4 AND anchor_key = $5 RETURNING id",
            from_id,
            to_id,
            l.kind,
            source,
            anchor_key,
        )
        .fetch_optional(&mut **tx)
        .await?;
        let Some(link_id) = deleted else {
            return Ok(false);
        };
        self.emit(
            tx,
            GraphEvent::LinkDeleted {
                link_id,
                from: from_id,
                to: to_id,
                kind: l.kind,
                source: source.to_owned(),
            },
        )
        .await?;
        Ok(true)
    }

    /// Removes any link by id, except those that mirror a column or text: sources `fk:<field>`
    /// and `mention:<field>` are [`GraphError::ProtectedLink`]. Returns whether a link was
    /// removed and emits [`GraphEvent::LinkDeleted`] when it was. With `Access::Viewer` an
    /// unknown id and a link with an endpoint the viewer cannot read are indistinguishable:
    /// both return `false`.
    ///
    /// # Errors
    /// [`GraphError::ProtectedLink`], only when the caller can read both endpoints;
    /// [`GraphError::Conflict`] when, with `Access::Viewer`, merges keep repointing the link.
    #[tracing::instrument(skip_all, fields(link = %link_id))]
    pub async fn unlink_by_id(
        &self,
        tx: &mut Tx,
        access: Access<'_>,
        link_id: Uuid,
    ) -> Result<bool, GraphError> {
        if matches!(access, Access::Viewer(_)) {
            // Authorise against locked endpoints: a concurrent merge may repoint the link while
            // we wait for the locks, so the link is read again once they are held.
            let mut settled = false;
            for _ in 0..MAX_UNLINK_ROUNDS {
                let Some(found) = query!(
                    "SELECT from_id, to_id FROM graph.link WHERE id = $1",
                    link_id
                )
                .fetch_optional(&mut **tx)
                .await?
                else {
                    return Ok(false);
                };
                let locked =
                    lock_readable_endpoints(tx, access, found.from_id, found.to_id).await?;
                let again = query!(
                    "SELECT from_id, to_id FROM graph.link WHERE id = $1",
                    link_id
                )
                .fetch_optional(&mut **tx)
                .await?;
                match again {
                    None => return Ok(false),
                    Some(n) if (n.from_id, n.to_id) != (found.from_id, found.to_id) => {}
                    Some(_) if locked.is_none() => return Ok(false),
                    Some(_) => {
                        settled = true;
                        break;
                    }
                }
            }
            if !settled {
                return Err(GraphError::Conflict(format!(
                    "link {link_id} keeps moving; retry"
                )));
            }
        }
        // Sources never change, so the delete itself can test them.
        let Some(gone) = query!(
            "DELETE FROM graph.link WHERE id = $1 \
             AND source NOT LIKE 'fk:%' AND source NOT LIKE 'mention:%' \
             RETURNING from_id, to_id, kind, source",
            link_id
        )
        .fetch_optional(&mut **tx)
        .await?
        else {
            let still_there = query_scalar!(
                r#"SELECT count(*) AS "n!" FROM graph.link WHERE id = $1"#,
                link_id
            )
            .fetch_one(&mut **tx)
            .await?;
            return if still_there > 0 {
                Err(GraphError::ProtectedLink(format!(
                    "link {link_id} mirrors a column or text and changes only with it"
                )))
            } else {
                Ok(false)
            };
        };
        self.emit(
            tx,
            GraphEvent::LinkDeleted {
                link_id,
                from: gone.from_id,
                to: gone.to_id,
                kind: gone.kind,
                source: gone.source,
            },
        )
        .await?;
        Ok(true)
    }

    /// Keeps exactly zero or one link of `kind` from `from` with source `fk:<field>`, mirroring
    /// a typed column of the owning module. `field` may be given with or without the `fk:`
    /// prefix. The `from` row is locked `FOR UPDATE`, which serialises writers of one field; the
    /// target is locked `FOR SHARE` and may be deleted but not merged, erased or purged.
    ///
    /// Symmetric kinds are refused: their stored orientation would make "from `from`" ambiguous.
    ///
    /// # Errors
    /// [`GraphError::NotOwner`] unless the transaction's schema owns `from`;
    /// [`GraphError::NotFound`]; [`GraphError::InvalidState`]; [`GraphError::Invalid`] for a bad
    /// kind or field, a self-link or prefixes the kind does not allow.
    #[tracing::instrument(skip_all, fields(from = %from, to = ?to, kind = %kind))]
    pub async fn set_fk_link(
        &self,
        tx: &mut Tx,
        from: Uuid,
        to: Option<Uuid>,
        kind: &str,
        field: &str,
    ) -> Result<(), GraphError> {
        let spec = self.linkable_kind(kind)?;
        if spec.symmetric {
            return Err(GraphError::Invalid(format!(
                "link kind `{kind}` is symmetric and cannot mirror a typed column"
            )));
        }
        let field = field.strip_prefix("fk:").unwrap_or(field);
        validate_field(field)?;
        let (created_by, created_via) = actor_columns(tx.actor())?;
        if to == Some(from) {
            return Err(GraphError::Invalid(
                "an entity cannot link to itself".into(),
            ));
        }
        let owner = lock_entity(tx, from, Lock::Update)
            .await?
            .ok_or(GraphError::NotFound)?;
        self.require_row_owner(tx, &owner)?;
        if matches!(
            owner.state,
            EntityState::Merged | EntityState::Erased | EntityState::Purged
        ) {
            return Err(GraphError::InvalidState(format!(
                "entity {from} is {}",
                owner.state.as_str()
            )));
        }
        if let Some(to) = to {
            let target = lock_entity(tx, to, Lock::Share)
                .await?
                .ok_or(GraphError::NotFound)?;
            if !matches!(
                target.state,
                EntityState::Active | EntityState::Archived | EntityState::Deleted
            ) {
                return Err(GraphError::InvalidState(format!(
                    "entity {to} is {}",
                    target.state.as_str()
                )));
            }
            check_prefixes(spec, owner.prefix.as_deref(), target.prefix.as_deref())?;
        }
        let source = format!("fk:{field}");
        let removed = query!(
            "DELETE FROM graph.link WHERE from_id = $1 AND kind = $2 AND source = $3 \
             AND ($4::uuid IS NULL OR to_id <> $4) RETURNING id, to_id",
            from,
            kind,
            source,
            to,
        )
        .fetch_all(&mut **tx)
        .await?;
        for r in removed {
            self.emit(
                tx,
                GraphEvent::LinkDeleted {
                    link_id: r.id,
                    from,
                    to: r.to_id,
                    kind: kind.to_owned(),
                    source: source.clone(),
                },
            )
            .await?;
        }
        if let Some(to) = to {
            let created = query_scalar!(
                "INSERT INTO graph.link (id, from_id, to_id, kind, source, anchor_key, \
                 created_by, created_via) VALUES ($1, $2, $3, $4, $5, '', $6, $7) \
                 ON CONFLICT DO NOTHING RETURNING id",
                Uuid::now_v7(),
                from,
                to,
                kind,
                source,
                created_by,
                created_via,
            )
            .fetch_optional(&mut **tx)
            .await?;
            if let Some(link_id) = created {
                self.emit(
                    tx,
                    GraphEvent::LinkCreated {
                        link_id,
                        from,
                        to,
                        kind: kind.to_owned(),
                        source,
                    },
                )
                .await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symmetric_links_are_stored_smaller_id_first() {
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        assert_eq!(orient(true, b, a), (a, b));
        assert_eq!(orient(true, a, b), (a, b));
        assert_eq!(orient(false, b, a), (b, a));
    }

    #[test]
    fn prefix_lists_follow_the_spec() {
        let spec = LinkKindSpec {
            kind: "k",
            label: "l",
            inverse_label: "i",
            symmetric: false,
            allowed_from: Some(&["WG"]),
            allowed_to: Some(&["WG", "GD"]),
        };
        assert!(check_prefixes(&spec, Some("WG"), Some("GD")).is_ok());
        assert!(check_prefixes(&spec, Some("GD"), Some("WG")).is_err());
        assert!(check_prefixes(&spec, Some("WG"), None).is_err());
        let open = LinkKindSpec {
            allowed_from: None,
            allowed_to: None,
            ..spec
        };
        assert!(check_prefixes(&open, None, None).is_ok());
    }
}
