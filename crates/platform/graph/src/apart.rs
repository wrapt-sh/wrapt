//! Reading with the database login of a plugin.
//!
//! Such a login has no right on the tables of the graph. The interface for plugins says of every
//! record who may see it, but gives titles only of the plugin's own. So the plugin decides here as
//! the server does, and then asks Wrapt for the titles of the others. When Wrapt answers for the
//! same viewer, the smaller of the two answers counts. When it does not answer, or only says what
//! the plugin itself may see, the others can be without a title, and the plugin goes on.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::future::BoxFuture;
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_core::principal::Principal;
use wrapt_core::refs::Ref;

use wrapt_core::time::Timestamp;

use crate::read::{LinkCursor, LinkItem};
use crate::resolve::{Resolution, ResolveState, unavailable};
use crate::{Graph, GraphError, GraphRegistry, RecordsError, Subject};

/// Asks Wrapt what a viewer may see of records, answered in their order. `None` is no answer about this viewer: Wrapt says what the caller of a request may see,
/// and what the plugin itself may, but not what anybody else may.
pub type AskWrapt = Arc<
    dyn Fn(&Principal, Vec<Ref>) -> BoxFuture<'static, Result<Shown, RecordsError>> + Send + Sync,
>;

/// The answers of [`AskWrapt`].
pub type Shown = Vec<Option<Resolution>>;

/// The rows `resolve` reads, as the columns of `graph.entity e` with the number of the parent.
pub(crate) const RECORDS: &str = "FROM wrapt_api_v1.source_resolve(";
/// The end of [`RECORDS`], after the ids. The title of a record of another module is `NULL`.
pub(crate) const RECORDS_END: &str = ", 'none') e LEFT JOIN LATERAL \
     (SELECT x.title, x.chip_state FROM wrapt_api_v1.my_entity x WHERE x.id = e.id LIMIT 1) m ON true";

/// Puts before the statement of `links` what stands for `graph.link`, `graph.link_kind` and
/// `graph.entity` in it: the links of `targets` and every record on them.
pub(crate) fn push_links(
    qb: &mut QueryBuilder<Postgres>,
    registry: &GraphRegistry,
    targets: &[Uuid],
) {
    let symmetric: Vec<String> = registry
        .link_kinds()
        .filter(|(kind, _)| kind.symmetric)
        .map(|(kind, _)| kind.kind.to_owned())
        .collect();
    qb.push(
        "WITH link AS MATERIALIZED (SELECT x.id, x.from_id, x.to_id, x.kind, x.source, x.anchor, \
         x.created_at FROM wrapt_api_v1.my_link x WHERE x.from_id = ANY(",
    );
    qb.push_bind(targets.to_vec());
    qb.push(") OR x.to_id = ANY(");
    qb.push_bind(targets.to_vec());
    qb.push(")), link_kind AS (SELECT DISTINCT x.kind, x.kind = ANY(");
    qb.push_bind(symmetric);
    qb.push(
        ") AS symmetric FROM link x), entity AS MATERIALIZED (SELECT e.*, m.title, m.chip_state ",
    );
    qb.push(RECORDS);
    qb.push(
        "ARRAY(SELECT x.from_id FROM link x UNION SELECT x.to_id FROM link x UNION SELECT unnest(",
    );
    qb.push_bind(targets.to_vec());
    qb.push("::uuid[]))");
    qb.push(RECORDS_END);
    qb.push(") ");
}

/// How many places are kept. The oldest one goes first, and its list begins again.
const PLACES: usize = 1000;

/// Places in lists of links that lie at a record which the reader does not see. A cursor that says
/// where that is would tell them that it is there, so it only says which place is meant.
#[derive(Default)]
pub(crate) struct Places(Mutex<VecDeque<Place>>);

struct Place {
    name: Uuid,
    /// Whose list it is, and of which record.
    reader: Uuid,
    target: Uuid,
    at: LinkCursor,
}

/// The time in every cursor that names a place: 1970. No link is that old.
fn nowhere() -> Timestamp {
    Timestamp::from_jiff(Default::default())
}

impl Places {
    pub(crate) fn keep(&self, viewer: &Principal, target: Uuid, at: LinkCursor) -> LinkCursor {
        let name = Uuid::new_v4();
        let mut places = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if places.len() >= PLACES {
            places.pop_front();
        }
        places.push_back(Place {
            name,
            reader: viewer.user_id.as_uuid(),
            target,
            at,
        });
        LinkCursor {
            created_at: nowhere(),
            id: name,
        }
    }

    /// Where a list goes on after `cursor`.
    pub(crate) fn find(
        &self,
        viewer: &Principal,
        target: Uuid,
        cursor: LinkCursor,
    ) -> Result<LinkCursor, GraphError> {
        if cursor.created_at != nowhere() {
            return Ok(cursor);
        }
        let places = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let reader = viewer.user_id.as_uuid();
        let place = places
            .iter()
            .find(|p| p.name == cursor.id && p.reader == reader && p.target == target);
        place.map(|p| p.at).ok_or_else(|| {
            GraphError::Invalid("this place in the list is not known any more".to_owned())
        })
    }
}

/// Whether the record belongs to the plugin itself.
fn is_own(registry: &GraphRegistry, reference: &Ref) -> bool {
    let subject = match reference {
        Ref::Key(k) => Subject::Prefix(k.key.prefix()),
        Ref::External(e) => Subject::Namespace(e.namespace()),
    };
    registry.module_of(subject).is_some()
}

impl Graph {
    /// The registry, when this is the graph of a plugin with a login of its own.
    pub(crate) fn apart(&self) -> Option<&GraphRegistry> {
        self.wrapt.as_ref().map(|_| self.registry())
    }

    /// What Wrapt shows of `refs`, without those of the plugin itself; one it gave no answer for is
    /// missing.
    async fn shown(
        &self,
        ask: &AskWrapt,
        viewer: &Principal,
        refs: impl Iterator<Item = &Ref>,
    ) -> HashMap<Ref, Resolution> {
        let mut others: Vec<Ref> = refs
            .filter(|r| !is_own(self.registry(), r))
            .cloned()
            .collect();
        others.sort_unstable_by_key(ToString::to_string);
        others.dedup();
        if others.is_empty() {
            return HashMap::new();
        }
        match ask(viewer, others.clone()).await {
            Ok(answers) => {
                let answers = others.into_iter().zip(answers);
                answers
                    .filter_map(|(r, answer)| Some((r, answer?)))
                    .collect()
            }
            Err(error) => {
                tracing::warn!(%error, "records of others have no title, Wrapt does not answer");
                HashMap::new()
            }
        }
    }

    /// Completes what `resolve` found with what Wrapt shows of the records of others.
    pub(crate) async fn complete(
        &self,
        viewer: &Principal,
        mut found: Vec<Resolution>,
    ) -> Vec<Resolution> {
        let Some(ask) = &self.wrapt else {
            return found;
        };
        let refs = found.iter().filter_map(|r| r.canonical_ref.as_ref());
        let shown = self.shown(ask, viewer, refs).await;
        for mine in &mut found {
            let Some(theirs) = mine.canonical_ref.as_ref().and_then(|r| shown.get(r)) else {
                continue;
            };
            let full = matches!(
                mine.state,
                ResolveState::Active | ResolveState::Archived | ResolveState::Merged
            );
            if theirs.state == ResolveState::Unavailable {
                *mine = unavailable(&mine.reference);
            } else if full && theirs.title.is_some() {
                mine.title.clone_from(&theirs.title);
                mine.chip_state.clone_from(&theirs.chip_state);
                mine.url.clone_from(&theirs.url);
            } else if full {
                let reference = mine.reference.clone();
                let redirected_from = mine.redirected_from.take();
                *mine = Resolution {
                    reference,
                    redirected_from,
                    ..theirs.clone()
                };
            }
        }
        found
    }

    /// Gives the links in `lists` the titles of the records of others, with one question for all of
    /// them, and leaves out what Wrapt does not show.
    pub(crate) async fn add_titles(&self, viewer: &Principal, mut lists: Vec<&mut Vec<LinkItem>>) {
        let Some(ask) = &self.wrapt else {
            return;
        };
        let items = lists.iter().flat_map(|items| items.iter());
        let shown = self
            .shown(ask, viewer, items.map(|i| &i.other.canonical_ref))
            .await;
        for items in &mut lists {
            items.retain_mut(|item| {
                if is_own(self.registry(), &item.other.canonical_ref) {
                    return true;
                }
                let Some(theirs) = shown.get(&item.other.canonical_ref) else {
                    return true;
                };
                let Some(title) = &theirs.title else {
                    return false;
                };
                item.other.title.clone_from(title);
                item.other.chip_state.clone_from(&theirs.chip_state);
                true
            });
        }
    }
}
