//! Backlinks and outlinks of one entity (plan D7, "Links"; ADR-0008 "Reading").

use std::collections::{HashMap, HashSet};

use sqlx::{FromRow, Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_core::refs::{Anchor, ChildKey, Fragment, HumanKey, KeyRef, Prefix, Ref};
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use crate::apart::push_links;
use crate::sql::push_visible;
use crate::{EntityState, Graph, GraphError, GraphRegistry};
use wrapt_authz::{Visible, require_admin};
use wrapt_core::principal::Principal;

/// Which links of the target to list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkDirection {
    /// Links that point at the target (the other end is the source).
    In,
    /// Links from the target.
    Out,
    /// Both. On an item, `Both` marks a symmetric kind.
    Both,
}

/// Where the next page starts: the last item of the previous page. In the program of a plugin it
/// can also name a place that says nothing by itself; it counts for the same reader and record, as
/// long as the program runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkCursor {
    /// `created_at` of the last item.
    pub created_at: Timestamp,
    /// Its link id.
    pub id: Uuid,
}

/// What to list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinksQuery {
    /// Which direction.
    pub direction: LinkDirection,
    /// Only this link kind.
    pub kind: Option<String>,
    /// Only other ends with this key prefix.
    pub prefix: Option<Prefix>,
    /// Include deleted, merged and other inactive other ends (admins only).
    pub include_inactive: bool,
    /// The cursor of the previous page.
    pub after: Option<LinkCursor>,
    /// Page size, 1 to 200.
    pub limit: u32,
}

impl LinksQuery {
    /// The page size when none is given.
    pub const DEFAULT_LIMIT: u32 = 50;
    /// The largest page size.
    pub const MAX_LIMIT: u32 = 200;
}

impl Default for LinksQuery {
    fn default() -> Self {
        Self {
            direction: LinkDirection::Both,
            kind: None,
            prefix: None,
            include_inactive: false,
            after: None,
            limit: Self::DEFAULT_LIMIT,
        }
    }
}

/// The other end of a link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntitySummary {
    /// The entity id.
    pub id: Uuid,
    /// Its key.
    pub canonical_ref: Ref,
    /// The owning module.
    pub module: String,
    /// The entity type.
    pub entity_type: String,
    /// The title.
    pub title: String,
    /// The module's chip state.
    pub chip_state: Option<String>,
    /// The lifecycle state.
    pub state: EntityState,
}

/// One link seen from the target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkItem {
    /// The link id.
    pub link_id: Uuid,
    /// The link kind.
    pub kind: String,
    /// `user`, `agent`, `system`, `mention:<field>` or `fk:<field>`.
    pub source: String,
    /// The anchor inside the link's target.
    pub anchor: Option<Anchor>,
    /// When the link was created.
    pub created_at: Timestamp,
    /// `In`, `Out`, or `Both` for a symmetric kind.
    pub direction: LinkDirection,
    /// The other end.
    pub other: EntitySummary,
}

/// A page of links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinksPage {
    /// The items, newest first.
    pub items: Vec<LinkItem>,
    /// The cursor of the next page, if there is one.
    pub next: Option<LinkCursor>,
}

/// One result row: the target check, then the link and its other end (all `None` when the
/// target has no matching links).
#[derive(Debug, FromRow)]
struct Row {
    target_id: Uuid,
    target_ok: bool,
    link_id: Option<Uuid>,
    kind: Option<String>,
    source: Option<String>,
    anchor: Option<serde_json::Value>,
    link_created_at: Option<Timestamp>,
    symmetric: Option<bool>,
    incoming: Option<bool>,
    other_id: Option<Uuid>,
    prefix: Option<String>,
    number: Option<i64>,
    external_key: Option<String>,
    child_kind: Option<String>,
    child_number: Option<i64>,
    parent_number: Option<i64>,
    module: Option<String>,
    entity_type: Option<String>,
    title: Option<String>,
    chip_state: Option<String>,
    state: Option<String>,
}

fn inconsistent(link: Uuid, what: &str) -> GraphError {
    GraphError::Registry(format!("link {link} has an inconsistent {what}"))
}

fn invalid<E>(link: Uuid, what: &'static str) -> impl Fn(E) -> GraphError {
    move |_| inconsistent(link, what)
}

fn anchor_from_json(link: Uuid, v: &serde_json::Value) -> Result<Anchor, GraphError> {
    let bad = || inconsistent(link, "anchor");
    if let Some(t) = v.get("t").and_then(serde_json::Value::as_u64) {
        return u32::try_from(t).map(Anchor::Time).map_err(|_| bad());
    }
    let f = v
        .get("fragment")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(bad)?;
    Fragment::new(f).map(Anchor::Fragment).map_err(|_| bad())
}

impl Row {
    /// Converts a row that carries an item; `None` for the empty-page row.
    fn item(self) -> Result<Option<LinkItem>, GraphError> {
        let Some(link_id) = self.link_id else {
            return Ok(None);
        };
        let missing = |what: &str| inconsistent(link_id, what);
        let canonical_ref = if let Some(ext) = &self.external_key {
            ext.parse::<Ref>()
                .map_err(invalid(link_id, "external key"))?
        } else {
            let own = self
                .parent_number
                .or(self.number)
                .ok_or_else(|| missing("key"))?;
            let prefix = self.prefix.as_deref().ok_or_else(|| missing("prefix"))?;
            let key = HumanKey::new(
                Prefix::try_new(prefix).map_err(invalid(link_id, "prefix"))?,
                u64::try_from(own).map_err(invalid(link_id, "number"))?,
            )
            .map_err(invalid(link_id, "number"))?;
            let child = match (&self.child_kind, self.child_number) {
                (Some(kind), Some(n)) => Some(
                    ChildKey::new(
                        kind,
                        u64::try_from(n).map_err(invalid(link_id, "child number"))?,
                    )
                    .map_err(invalid(link_id, "child key"))?,
                ),
                _ => None,
            };
            Ref::Key(KeyRef {
                key,
                child,
                anchor: None,
            })
        };
        let state = self
            .state
            .as_deref()
            .and_then(EntityState::parse)
            .ok_or_else(|| missing("state"))?;
        let direction = if self.symmetric.ok_or_else(|| missing("kind"))? {
            LinkDirection::Both
        } else if self.incoming.ok_or_else(|| missing("direction"))? {
            LinkDirection::In
        } else {
            LinkDirection::Out
        };
        Ok(Some(LinkItem {
            link_id,
            kind: self.kind.ok_or_else(|| missing("kind"))?,
            source: self.source.ok_or_else(|| missing("source"))?,
            anchor: self
                .anchor
                .as_ref()
                .map(|a| anchor_from_json(link_id, a))
                .transpose()?,
            created_at: self.link_created_at.ok_or_else(|| missing("created_at"))?,
            direction,
            other: EntitySummary {
                id: self.other_id.ok_or_else(|| missing("other end"))?,
                canonical_ref,
                module: self.module.ok_or_else(|| missing("module"))?,
                entity_type: self.entity_type.ok_or_else(|| missing("entity type"))?,
                // `NULL` only in the program of a plugin, which then asks for it.
                title: self.title.unwrap_or_default(),
                chip_state: self.chip_state,
                state,
            },
        }))
    }
}

/// The targets of one links statement.
#[derive(Clone, Copy)]
enum Targets<'a> {
    /// One target, bound inside the statement.
    One(Uuid),
    /// Many targets; the page of each is cut by the lateral join.
    Many(&'a [Uuid]),
}

/// The links statement: one row per link of each target, or one row for a target without links.
///
/// `apart` is the registry of a plugin whose login may not read the tables: then the names stand for
/// what the interface for plugins says.
fn links_sql(
    viewer: &Principal,
    targets: Targets<'_>,
    q: &LinksQuery,
    apart: Option<&GraphRegistry>,
) -> Result<QueryBuilder<Postgres>, GraphError> {
    // The target as seen inside the lateral join: a bound id, or the outer row's id.
    fn push_target(qb: &mut QueryBuilder<Postgres>, targets: Targets<'_>) {
        match targets {
            Targets::One(id) => {
                qb.push_bind(id);
            }
            Targets::Many(_) => {
                qb.push("t.id");
            }
        }
    }
    let mut qb = QueryBuilder::<Postgres>::new("");
    let graph = if let Some(registry) = apart {
        match targets {
            Targets::One(id) => push_links(&mut qb, registry, &[id]),
            Targets::Many(ids) => push_links(&mut qb, registry, ids),
        }
        ""
    } else {
        "graph."
    };
    qb.push(
        "SELECT t.id AS target_id, t.ok AS target_ok, i.link_id, i.kind, i.source, i.anchor, \
         i.link_created_at, i.symmetric, i.incoming, i.other_id, i.prefix, i.number, \
         i.external_key, i.child_kind, i.child_number, i.parent_number, i.module, i.entity_type, \
         i.title, i.chip_state, i.state FROM (SELECT t0.id, ",
    );
    if !q.include_inactive {
        qb.push(format!("t0.state IN {LIVE} AND "));
    }
    push_visible(&mut qb, viewer, "t0", Visible::Content)?;
    qb.push(format!(" AS ok FROM {graph}entity t0 WHERE "));
    match targets {
        Targets::One(id) => {
            qb.push("t0.id = ");
            qb.push_bind(id);
        }
        Targets::Many(ids) => {
            qb.push("t0.id = ANY(");
            qb.push_bind(ids.to_vec());
            qb.push(")");
        }
    }
    qb.push(
        ") t LEFT JOIN LATERAL (SELECT l.id AS link_id, l.kind, l.source, l.anchor, \
         l.created_at AS link_created_at, k.symmetric, (l.to_id = ",
    );
    push_target(&mut qb, targets);
    let (parent, join) = if apart.is_some() {
        ("e.parent_number", "")
    } else {
        (
            "p.number AS parent_number",
            " LEFT JOIN graph.entity p ON p.id = e.parent_id",
        )
    };
    qb.push(format!(
        ") AS incoming, e.id AS other_id, e.prefix, e.number, e.external_key, e.child_kind, \
         e.child_number, {parent}, e.module, e.entity_type, e.title, e.chip_state, e.state \
         FROM {graph}link l JOIN {graph}link_kind k ON k.kind = l.kind \
         JOIN {graph}entity e ON e.id = CASE WHEN l.to_id = ",
    ));
    push_target(&mut qb, targets);
    qb.push(format!(
        " THEN l.from_id ELSE l.to_id END{join} WHERE t.ok AND "
    ));
    let (mine, theirs) = match q.direction {
        LinkDirection::In => ("l.to_id", Some("l.from_id")),
        LinkDirection::Out => ("l.from_id", Some("l.to_id")),
        LinkDirection::Both => ("", None),
    };
    if let Some(theirs) = theirs {
        qb.push(format!("({mine} = "));
        push_target(&mut qb, targets);
        qb.push(format!(" OR (k.symmetric AND {theirs} = "));
        push_target(&mut qb, targets);
        qb.push("))");
    } else {
        qb.push("(l.to_id = ");
        push_target(&mut qb, targets);
        qb.push(" OR l.from_id = ");
        push_target(&mut qb, targets);
        qb.push(")");
    }
    if let Some(kind) = &q.kind {
        qb.push(" AND l.kind = ");
        qb.push_bind(kind.clone());
    }
    if let Some(prefix) = &q.prefix {
        qb.push(" AND e.prefix = ");
        qb.push_bind(prefix.as_str().to_owned());
    }
    if !q.include_inactive {
        qb.push(format!(" AND e.state IN {LIVE}"));
    }
    qb.push(" AND ");
    push_visible(&mut qb, viewer, "e", Visible::Content)?;
    if let Some(after) = &q.after {
        qb.push(" AND (l.created_at, l.id) < (");
        qb.push_bind(after.created_at);
        qb.push(", ");
        qb.push_bind(after.id);
        qb.push(")");
    }
    // A page has one row more than its size, to know whether another page follows.
    let rows = match targets {
        Targets::One(_) => i64::from(q.limit) + 1,
        Targets::Many(_) => i64::from(q.limit),
    };
    qb.push(" ORDER BY l.created_at DESC, l.id DESC LIMIT ");
    qb.push_bind(rows);
    qb.push(") i ON true ORDER BY t.id, i.link_created_at DESC NULLS LAST, i.link_id DESC");
    Ok(qb)
}

const LIVE: &str = "('active', 'archived')";

/// How often one page looks on when Wrapt hides what a plugin found.
const LOOKS: u32 = 10;
/// How many links it looks at then.
const LOOK: u32 = 100;

impl Graph {
    /// Lists the links of `target` as `viewer` may see them, newest first (`created_at desc,
    /// id desc`), as one statement: the target check and the page are the same query, so they see
    /// one snapshot. The other end must be readable by the viewer (content level) and, unless
    /// `include_inactive`, active or archived. Unreadable items are omitted without a trace.
    /// A symmetric link shows in every direction, with direction `Both`. In the program of a plugin,
    /// Wrapt gives the titles of other modules' records, which are empty while it does not answer. It
    /// can hide some there, and the page is filled with those that follow. After about a thousand
    /// hidden ones a page ends with what it has, and is still followed by another.
    ///
    /// # Errors
    /// [`GraphError::Forbidden`] for `include_inactive` unless the viewer passes `wrapt_authz::require_admin`;
    /// [`GraphError::Invalid`] for a limit outside 1 to 200; [`GraphError::NotFound`] when the
    /// target does not exist, the viewer cannot read it, or it is not active or archived
    /// (`include_inactive` lifts the last); [`GraphError::Db`] on a database failure.
    #[tracing::instrument(skip_all, fields(target = %target, direction = ?q.direction, limit = q.limit))]
    pub async fn links(
        &self,
        tx: &mut Tx,
        viewer: &Principal,
        target: Uuid,
        q: &LinksQuery,
    ) -> Result<LinksPage, GraphError> {
        if q.include_inactive && require_admin(viewer).is_err() {
            return Err(GraphError::Forbidden);
        }
        if !(1..=LinksQuery::MAX_LIMIT).contains(&q.limit) {
            return Err(GraphError::Invalid(format!(
                "limit must be between 1 and {}",
                LinksQuery::MAX_LIMIT
            )));
        }
        let limit = q.limit as usize;
        let mut look = q.clone();
        if let (Some(after), Some(_)) = (q.after, self.apart()) {
            look.after = Some(self.places.find(viewer, target, after)?);
        }
        let mut items: Vec<LinkItem> = Vec::with_capacity(limit + 1);
        let mut looks = 0;
        let next = loop {
            let mut qb = links_sql(viewer, Targets::One(target), &look, self.apart())?;
            let rows = qb.build_query_as::<Row>().fetch_all(&mut **tx).await?;
            if !rows.first().is_some_and(|r| r.target_ok) {
                return Err(GraphError::NotFound);
            }
            let mut found = Vec::with_capacity(rows.len());
            for row in rows {
                if let Some(item) = row.item()? {
                    found.push(item);
                }
            }
            // The page ends at something the viewer sees. So it is cut after Wrapt has hidden what
            // they do not.
            let follow = found.len() > look.limit as usize;
            let reached = found.last().map(place_of);
            self.add_titles(viewer, vec![&mut found]).await;
            items.append(&mut found);
            looks += 1;
            if items.len() > limit {
                items.truncate(limit);
                break items.last().map(place_of);
            }
            let Some(reached) = reached.filter(|_| follow) else {
                break None;
            };
            if looks == LOOKS {
                break Some(self.places.keep(viewer, target, reached));
            }
            look.after = Some(reached);
            look.limit = look.limit.max(LOOK);
        };
        Ok(LinksPage { items, next })
    }

    /// [`links`](Self::links) for many targets at once, in one statement whatever their
    /// number: the newest `q.limit` links of each target the viewer can read, newest first, under
    /// the same visibility, direction, kind and prefix rules as `links`. Every distinct readable
    /// target is a key of the result (with an empty list when it has no visible links); a target
    /// that does not exist, is unreadable or is inactive (without `include_inactive`) is
    /// absent, where `links` answers `NotFound`. In the program of a plugin, where Wrapt can hide
    /// some, only the newest [`MAX_LIMIT`](LinksQuery::MAX_LIMIT) links of a target are looked at.
    ///
    /// # Errors
    /// [`GraphError::Forbidden`] for `include_inactive` unless the viewer passes
    /// `wrapt_authz::require_admin`; [`GraphError::Invalid`] for a limit outside 1 to 200 or for
    /// a cursor (`after`), which belongs to one target; [`GraphError::Db`] on a database failure.
    #[tracing::instrument(skip_all, fields(targets = targets.len(), direction = ?q.direction, limit = q.limit))]
    pub async fn links_for_many(
        &self,
        tx: &mut Tx,
        viewer: &Principal,
        targets: &[Uuid],
        q: &LinksQuery,
    ) -> Result<HashMap<Uuid, Vec<LinkItem>>, GraphError> {
        if q.include_inactive && require_admin(viewer).is_err() {
            return Err(GraphError::Forbidden);
        }
        if !(1..=LinksQuery::MAX_LIMIT).contains(&q.limit) {
            return Err(GraphError::Invalid(format!(
                "limit must be between 1 and {}",
                LinksQuery::MAX_LIMIT
            )));
        }
        if q.after.is_some() {
            return Err(GraphError::Invalid(
                "a cursor belongs to one target; use links".to_owned(),
            ));
        }
        let mut distinct: Vec<Uuid> = Vec::with_capacity(targets.len());
        let mut seen = HashSet::new();
        for id in targets {
            if seen.insert(*id) {
                distinct.push(*id);
            }
        }
        let mut out = HashMap::with_capacity(distinct.len());
        if distinct.is_empty() {
            return Ok(out);
        }
        let limit = q.limit as usize;
        self.look_at_many(tx, viewer, &distinct, q, &mut out)
            .await?;
        let full: Vec<Uuid> = out
            .iter()
            .filter(|(_, items)| items.len() >= limit)
            .map(|(target, _)| *target)
            .collect();
        self.add_titles(viewer, out.values_mut().collect()).await;
        // What Wrapt hides makes room for those that follow.
        let again: Vec<Uuid> = full
            .into_iter()
            .filter(|target| out[target].len() < limit)
            .collect();
        if !again.is_empty() && q.limit < LinksQuery::MAX_LIMIT {
            let more = LinksQuery {
                limit: LinksQuery::MAX_LIMIT,
                ..q.clone()
            };
            let mut longer = HashMap::with_capacity(again.len());
            self.look_at_many(tx, viewer, &again, &more, &mut longer)
                .await?;
            self.add_titles(viewer, longer.values_mut().collect()).await;
            for (target, mut items) in longer {
                items.truncate(limit);
                out.insert(target, items);
            }
        }
        Ok(out)
    }

    /// Reads the newest links of `targets` into `out`.
    async fn look_at_many(
        &self,
        tx: &mut Tx,
        viewer: &Principal,
        targets: &[Uuid],
        q: &LinksQuery,
        out: &mut HashMap<Uuid, Vec<LinkItem>>,
    ) -> Result<(), GraphError> {
        let mut qb = links_sql(viewer, Targets::Many(targets), q, self.apart())?;
        let rows = qb.build_query_as::<Row>().fetch_all(&mut **tx).await?;
        for row in rows {
            if !row.target_ok {
                continue;
            }
            let items = out.entry(row.target_id).or_default();
            if let Some(item) = row.item()? {
                items.push(item);
            }
        }
        Ok(())
    }
}

const fn place_of(item: &LinkItem) -> LinkCursor {
    LinkCursor {
        created_at: item.created_at,
        id: item.link_id,
    }
}
