//! Ref resolution for chips (plan D7, "Resolve"; ADR-0008 "Reading").

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sqlx::{FromRow, Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_core::refs::{ChildKey, HumanKey, KeyRef, Prefix, Ref};
use wrapt_db::Tx;

use crate::apart::{RECORDS, RECORDS_END};
use crate::entity_acl::openers_of;
use crate::lookup::{Found, find_entities};
use crate::registry::GraphRegistry;
use crate::sql::push_visible;
use crate::{EntityState, Graph, GraphError};
use wrapt_authz::{ProjectFacts, Resource, Visible, contact_opens_in_crm};
use wrapt_core::principal::Principal;

/// What a viewer may know about a reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolveState {
    /// Live; a full chip.
    Active,
    /// Put away; a full chip with an archived marker.
    Archived,
    /// A merged loser whose survivor is fully visible; `canonical_ref` is the survivor.
    Merged,
    /// In the trash, purged or erased; a bare key, no title.
    Deleted,
    /// The viewer can see the entity exist but not its content (a data class they lack).
    Restricted,
    /// Unknown, or not visible to the viewer; identical in every case.
    Unavailable,
}

/// The result of resolving one reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolution {
    /// The reference as given (anchor included).
    pub reference: Ref,
    /// The key of the entity the reference ends at (survivor or alias target), without an anchor.
    pub canonical_ref: Option<Ref>,
    /// The entity id (full chips and tombstones only).
    pub id: Option<Uuid>,
    /// The owning module.
    pub module: Option<String>,
    /// The entity type.
    pub entity_type: Option<String>,
    /// The title (full chips only).
    pub title: Option<String>,
    /// The module's chip state (full chips only).
    pub chip_state: Option<String>,
    /// The mapping.
    pub state: ResolveState,
    /// The route to the entity (full chips only).
    pub url: Option<String>,
    /// The reference as given, when it was an alias or a merged loser.
    pub redirected_from: Option<Ref>,
    /// The entity's project (`graph.entity.project_id`), for full chips only: set when the viewer
    /// may read the entity's content, `None` for an entity with no project and for every other
    /// state. A caller that shows it must still check the viewer reaches the project
    /// (`principal.projects`); the visibility predicate already hides other projects' entities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Uuid>,
    /// The other projects the entity is shared with (`graph.entity.shared_project_ids`, PJ4S), for
    /// full chips only; empty for every other state and for entities that are not shared. A
    /// caller that shows them must keep only the projects the viewer reaches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_project_ids: Vec<Uuid>,
}

impl Resolution {
    /// The same while the plugins of `modules` are off: a record of theirs is the same answer as
    /// one that nobody can see.
    #[must_use]
    pub fn without(self, modules: &[String]) -> Self {
        match &self.module {
            Some(module) if modules.contains(module) => unavailable(&self.reference),
            _ => self,
        }
    }
}

/// A `graph.entity` row with what the viewer may see of it.
#[derive(Debug, FromRow)]
struct Row {
    id: Uuid,
    prefix: Option<String>,
    number: Option<i64>,
    external_key: Option<String>,
    child_kind: Option<String>,
    child_number: Option<i64>,
    parent_number: Option<i64>,
    module: String,
    entity_type: String,
    /// `None` in the program of a plugin for a record of another module.
    title: Option<String>,
    chip_state: Option<String>,
    state: String,
    project_id: Option<Uuid>,
    shared_project_ids: Vec<Uuid>,
    openers: Option<Vec<String>>,
    can_exist: bool,
    can_read: bool,
}

/// Reads the rows in one statement with the viewer's two predicates evaluated in SQL, so the
/// mapping never disagrees with `wrapt_authz::visibility_predicate`.
async fn fetch_rows(
    tx: &mut Tx,
    viewer: &Principal,
    ids: &[Uuid],
    apart: bool,
) -> Result<HashMap<Uuid, Row>, GraphError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut qb = QueryBuilder::<Postgres>::new(
        "SELECT e.id, e.prefix, e.number, e.external_key, e.child_kind, e.child_number, \
         e.module, e.entity_type, e.state, e.project_id, e.shared_project_ids, e.openers, ",
    );
    qb.push(if apart {
        "e.parent_number, m.title, m.chip_state, "
    } else {
        "p.number AS parent_number, e.title, e.chip_state, "
    });
    // coalesce: a row with no project under a project term gives null, which is "not visible"
    qb.push("coalesce(");
    push_visible(&mut qb, viewer, "e", Visible::Existence)?;
    qb.push(", false) AS can_exist, coalesce(");
    push_visible(&mut qb, viewer, "e", Visible::Content)?;
    qb.push(", false) AS can_read ");
    let (from, end) = if apart {
        (RECORDS, RECORDS_END)
    } else {
        (
            "FROM graph.entity e LEFT JOIN graph.entity p ON p.id = e.parent_id WHERE e.id = ANY(",
            ")",
        )
    };
    qb.push(from);
    qb.push_bind(ids.to_vec());
    qb.push(end);
    let rows = qb.build_query_as::<Row>().fetch_all(&mut **tx).await?;
    Ok(rows.into_iter().map(|r| (r.id, r)).collect())
}

fn number(n: i64) -> Result<u64, GraphError> {
    u64::try_from(n).map_err(|_| GraphError::Registry(format!("negative key number {n}")))
}

fn bad_row(id: Uuid, what: &str) -> GraphError {
    GraphError::Registry(format!("entity {id} has an inconsistent {what}"))
}

impl Row {
    /// The canonical key of the row, without an anchor.
    fn canonical(&self) -> Result<Ref, GraphError> {
        let bad = |_| bad_row(self.id, "key");
        if let Some(ext) = &self.external_key {
            return ext.parse::<Ref>().map_err(bad);
        }
        let (Some(prefix), Some(parent_or_own)) =
            (&self.prefix, self.parent_number.or(self.number))
        else {
            return Err(bad_row(self.id, "key"));
        };
        let key = HumanKey::new(
            Prefix::try_new(prefix).map_err(bad)?,
            number(parent_or_own)?,
        )
        .map_err(bad)?;
        let child = match (&self.child_kind, self.child_number) {
            (Some(kind), Some(n)) => Some(ChildKey::new(kind, number(n)?).map_err(bad)?),
            _ => None,
        };
        Ok(Ref::Key(KeyRef {
            key,
            child,
            anchor: None,
        }))
    }

    /// Whether the row is a contact that something other than the CRM opens for `viewer`, who
    /// may read it. Its registered route is a page of the CRM, which would answer "not found".
    fn opens_beside_the_crm(&self, viewer: &Principal) -> bool {
        let openers = openers_of(self.openers.clone());
        self.module == "directory"
            && !contact_opens_in_crm(
                viewer,
                // the row's own terms (visibility, ACL, limit) are already satisfied
                &Resource {
                    id: self.id,
                    module: &self.module,
                    visibility: wrapt_authz::Visibility::Org,
                    acl_principals: &viewer.principal_ids,
                    data_class: None,
                },
                openers.as_deref(),
                &ProjectFacts {
                    project: self.project_id,
                    ..ProjectFacts::in_project(Uuid::nil())
                },
            )
    }

    /// The route of the row from the registry templates; `None` when its prefix, child kind or
    /// namespace is not registered. A contact that the CRM does not open for `viewer` leads to its
    /// panel, which opens over any page.
    fn url(
        &self,
        registry: &GraphRegistry,
        viewer: &Principal,
    ) -> Result<Option<String>, GraphError> {
        Ok(match self.canonical()? {
            Ref::External(e) => registry
                .namespace(e.namespace())
                .map(|n| n.route.replace("{id}", &percent_encode(e.id()))),
            Ref::Key(k) => {
                let Some(spec) = registry.prefix(&k.key.prefix()) else {
                    return Ok(None);
                };
                let key = k.key.to_string();
                match k.child {
                    None if self.can_read && self.opens_beside_the_crm(viewer) => {
                        Some(format!("/?peek={key}"))
                    }
                    None => Some(spec.route.replace("{key}", &key)),
                    Some(c) => spec.children.iter().find(|s| s.kind == c.kind()).map(|s| {
                        s.route
                            .replace("{key}", &key)
                            .replace("{number}", &c.number().to_string())
                    }),
                }
            }
        })
    }
}

/// Percent-encodes everything except the RFC 3986 unreserved characters.
fn percent_encode(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

pub(crate) fn unavailable(reference: &Ref) -> Resolution {
    Resolution {
        reference: reference.clone(),
        canonical_ref: None,
        id: None,
        module: None,
        entity_type: None,
        title: None,
        chip_state: None,
        state: ResolveState::Unavailable,
        url: None,
        redirected_from: None,
        project_id: None,
        shared_project_ids: Vec::new(),
    }
}

/// The mapping of one input (plan D7): `found` is the row the ref names, `survivors` the merge
/// targets, `rows` everything fetched.
fn map_one(
    registry: &GraphRegistry,
    viewer: &Principal,
    reference: &Ref,
    found: Option<Found>,
    rows: &HashMap<Uuid, Row>,
    apart: bool,
) -> Result<Resolution, GraphError> {
    let Some(found) = found else {
        return Ok(unavailable(reference));
    };
    let Some(named) = rows.get(&found.id) else {
        return Ok(unavailable(reference));
    };
    let state = EntityState::parse(&named.state).ok_or_else(|| bad_row(named.id, "state"))?;
    // a merged loser: visible existence of the loser, then the survivor's own mapping
    let (target, merged_loser) = if state == EntityState::Merged {
        if !named.can_exist {
            return Ok(unavailable(reference));
        }
        let Some(survivor) = found.survivor.and_then(|s| rows.get(&s)) else {
            return Ok(unavailable(reference));
        };
        (survivor, true)
    } else {
        (named, false)
    };
    if !target.can_exist {
        return Ok(unavailable(reference));
    }
    let url = target.url(registry, viewer)?;
    if url.is_none() && !apart {
        // the prefix, child kind or namespace is no longer registered
        return Ok(unavailable(reference));
    }
    let redirected_from = (merged_loser || found.via_alias).then(|| reference.clone());
    let canonical_ref = Some(target.canonical()?);
    let target_state =
        EntityState::parse(&target.state).ok_or_else(|| bad_row(target.id, "state"))?;
    let mut res = Resolution {
        reference: reference.clone(),
        canonical_ref,
        id: None,
        module: Some(target.module.clone()),
        entity_type: Some(target.entity_type.clone()),
        title: None,
        chip_state: None,
        state: ResolveState::Restricted,
        url: None,
        redirected_from,
        project_id: None,
        shared_project_ids: Vec::new(),
    };
    if !target.can_read {
        return Ok(res);
    }
    res.id = Some(target.id);
    match target_state {
        EntityState::Active | EntityState::Archived => {
            res.title.clone_from(&target.title);
            res.chip_state.clone_from(&target.chip_state);
            res.url = url;
            res.project_id = target.project_id;
            res.shared_project_ids
                .clone_from(&target.shared_project_ids);
            res.state = if merged_loser {
                ResolveState::Merged
            } else if target_state == EntityState::Active {
                ResolveState::Active
            } else {
                ResolveState::Archived
            };
        }
        EntityState::Deleted | EntityState::Erased | EntityState::Purged => {
            res.state = ResolveState::Deleted;
        }
        // a survivor that is itself merged cannot be reached: the chain is followed to its end
        EntityState::Merged => return Ok(unavailable(reference)),
    }
    Ok(res)
}

impl Graph {
    /// Resolves references for a viewer, in input order. The statements are one per lookup kind
    /// (keys, children, externals, aliases), one per merge hop and one that reads every row
    /// involved, whatever the number of references.
    ///
    /// The mapping (ADR-0008 "Reading"): not existence-visible, unknown or no longer registered
    /// is `unavailable`, identical in every case; existence-visible but not content-visible is
    /// `restricted`; deleted, purged and erased rows are `deleted` without a title; a merged
    /// loser resolves to the survivor's own mapping, `merged` when that is a full chip; an alias
    /// resolves to its target. `redirected_from` is set for aliases and merged losers.
    ///
    /// In the program of a plugin, Wrapt says what the records of other modules are; while it does
    /// not answer they have no title and no url.
    ///
    /// # Errors
    /// [`GraphError::Db`] on a database failure; [`GraphError::Registry`] for a row whose columns
    /// are inconsistent.
    #[tracing::instrument(skip_all, fields(refs = refs.len()))]
    pub async fn resolve(
        &self,
        tx: &mut Tx,
        viewer: &Principal,
        refs: &[Ref],
    ) -> Result<Vec<Resolution>, GraphError> {
        let found = find_entities(tx, refs).await?;
        let mut ids: Vec<Uuid> = found
            .iter()
            .flatten()
            .flat_map(|f| std::iter::once(f.id).chain(f.survivor))
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let apart = self.wrapt.is_some();
        let rows = fetch_rows(tx, viewer, &ids, apart).await?;
        let found = refs
            .iter()
            .zip(found)
            .map(|(r, f)| map_one(self.registry(), viewer, r, f, &rows, apart))
            .collect::<Result<_, _>>()?;
        Ok(self.complete(viewer, found).await)
    }

    /// Resolves one reference.
    ///
    /// # Errors
    /// As [`Graph::resolve`].
    #[tracing::instrument(skip_all)]
    pub async fn resolve_one(
        &self,
        tx: &mut Tx,
        viewer: &Principal,
        r: &Ref,
    ) -> Result<Resolution, GraphError> {
        let mut v = self.resolve(tx, viewer, std::slice::from_ref(r)).await?;
        v.pop()
            .ok_or_else(|| GraphError::Registry("resolve returned no result".into()))
    }
}
