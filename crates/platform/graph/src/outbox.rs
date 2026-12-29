//! [`OutboxSink`]: graph events become outbox rows in the writing transaction (plan D13).

use std::collections::HashMap;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_core::principal::{DataClass, DataClassSet};
use wrapt_core::refs::{ChildKey, HumanKey, KeyRef, Prefix, Ref};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, Events, Subject, Visibility};

use crate::GraphError;
use crate::entity_acl::openers_of;
use crate::events::{
    ENTITY_ACL_CHANGED, ENTITY_MERGED, ENTITY_PURGED, ENTITY_UNMERGED, EntityAclChangedV1,
    EntityMergedV1, EntityPurgedV1, EntityRefV1, EntityUnmergedV1, GraphEvent, GraphEventSink,
    LINK_CREATED, LINK_DELETED, LinkCreatedV1, USER_MENTIONED, UserMentionedV1,
};

/// A [`GraphEventSink`] that writes `graph.*` events to the outbox (ADR-0006) in the
/// transaction of the graph write, so an event commits or rolls back with its change.
///
/// Register [`module_events`](crate::events::module_events) with the [`Events`] it wraps. Each
/// event reads the entity rows it names from `graph.entity` in the same transaction, which
/// every module role may do.
#[derive(Debug, Clone)]
pub struct OutboxSink {
    events: Events,
}

impl OutboxSink {
    /// A sink that emits through `events`.
    #[must_use]
    pub fn new(events: Events) -> Self {
        Self { events }
    }
}

/// What an event needs to know about an entity: its canonical ref and its ACL snapshot.
struct Info {
    id: Uuid,
    reference: Ref,
    acl: AclSnapshot,
}

impl Info {
    fn to_ref(&self) -> EntityRefV1 {
        EntityRefV1 {
            id: self.id,
            reference: self.reference.to_string(),
        }
    }

    fn subject(&self) -> Subject {
        Subject {
            reference: self.reference.clone(),
            id: self.id,
            version: None,
        }
    }
}

fn inconsistent(id: Uuid, what: &str) -> GraphError {
    GraphError::Registry(format!("entity {id} has an inconsistent {what}"))
}

#[derive(sqlx::FromRow)]
struct InfoRow {
    id: Uuid,
    prefix: Option<String>,
    number: Option<i64>,
    external_key: Option<String>,
    child_kind: Option<String>,
    child_number: Option<i64>,
    parent_number: Option<i64>,
    visibility: String,
    acl_principals: Vec<Uuid>,
    data_class: Option<String>,
    data_classes: Vec<String>,
    project_id: Option<Uuid>,
    shared_project_ids: Vec<Uuid>,
    openers: Option<Vec<String>>,
}

/// Reads every entity in `ids` in one statement.
async fn load_many(tx: &mut Tx, ids: &[Uuid]) -> Result<HashMap<Uuid, Info>, GraphError> {
    let rows: Vec<InfoRow> = sqlx::query_as(
        "SELECT e.id, e.prefix, e.number, e.external_key, e.child_kind, e.child_number, \
                p.number AS parent_number, e.visibility, e.acl_principals, e.data_class, \
                e.data_classes, e.project_id, e.shared_project_ids, e.openers \
         FROM graph.entity e LEFT JOIN graph.entity p ON p.id = e.parent_id \
         WHERE e.id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|r| info_of(r).map(|i| (i.id, i)))
        .collect()
}

fn info_of(r: InfoRow) -> Result<Info, GraphError> {
    let id = r.id;
    let bad = |_| inconsistent(id, "key");
    let reference = if let Some(external) = &r.external_key {
        external.parse::<Ref>().map_err(bad)?
    } else {
        let (Some(prefix), Some(own)) = (&r.prefix, r.parent_number.or(r.number)) else {
            return Err(inconsistent(id, "key"));
        };
        let number = |n: i64| u64::try_from(n).map_err(|_| inconsistent(id, "key number"));
        let key =
            HumanKey::new(Prefix::try_new(prefix).map_err(bad)?, number(own)?).map_err(bad)?;
        let child = match (&r.child_kind, r.child_number) {
            (Some(kind), Some(n)) => Some(ChildKey::new(kind, number(n)?).map_err(bad)?),
            _ => None,
        };
        Ref::Key(KeyRef {
            key,
            child,
            anchor: None,
        })
    };
    let visibility = match r.visibility.as_str() {
        "org" => Visibility::Org,
        "restricted" => Visibility::Restricted,
        _ => return Err(inconsistent(id, "visibility")),
    };
    // the union of the primary class and the set, in canonical order (ADR-0009)
    let mut classes = DataClassSet::empty();
    for name in r.data_class.iter().chain(&r.data_classes) {
        classes.insert(
            name.parse::<DataClass>()
                .map_err(|_| inconsistent(id, "data class"))?,
        );
    }
    let snapshot = AclSnapshot {
        project_id: None,
        also_projects: Vec::new(),
        shared_projects: Vec::new(),
        contacts: Vec::new(),
        besides_contacts: None,
        visibility,
        principals: r.acl_principals,
        data_class: None,
        data_classes: Vec::new(),
    }
    .with_classes(classes)
    .in_project(r.project_id)
    .shared_with(r.shared_project_ids)
    .about_contact(id, openers_of(r.openers));
    Ok(Info {
        id,
        reference,
        acl: snapshot,
    })
}

/// The entities an event names.
fn named(event: &GraphEvent) -> Vec<Uuid> {
    match event {
        GraphEvent::LinkCreated { from, to, .. } | GraphEvent::LinkDeleted { from, to, .. } => {
            vec![*from, *to]
        }
        GraphEvent::EntityAclChanged { entity_id }
        | GraphEvent::EntityPurged { entity_id }
        | GraphEvent::UserMentioned { entity_id, .. } => vec![*entity_id],
        GraphEvent::EntityMerged { loser, winner }
        | GraphEvent::EntityUnmerged { loser, winner } => {
            vec![*loser, *winner]
        }
    }
}

fn get(infos: &HashMap<Uuid, Info>, id: Uuid) -> Result<&Info, GraphError> {
    infos.get(&id).ok_or(GraphError::NotFound)
}

fn draft_of(infos: &HashMap<Uuid, Info>, event: GraphEvent) -> Result<EventDraft, GraphError> {
    Ok(match event {
        GraphEvent::LinkCreated {
            link_id,
            from,
            to,
            kind,
            source,
        } => link_draft(infos, LINK_CREATED, link_id, from, to, kind, source)?,
        GraphEvent::LinkDeleted {
            link_id,
            from,
            to,
            kind,
            source,
        } => link_draft(infos, LINK_DELETED, link_id, from, to, kind, source)?,
        GraphEvent::EntityAclChanged { entity_id } => {
            let e = get(infos, entity_id)?;
            EventDraft::new(
                ENTITY_ACL_CHANGED,
                e.subject(),
                &EntityAclChangedV1 {},
                e.acl.clone(),
            )?
        }
        GraphEvent::EntityMerged { loser, winner } => {
            let l = get(infos, loser)?;
            let w = get(infos, winner)?;
            EventDraft::new(
                ENTITY_MERGED,
                l.subject(),
                &EntityMergedV1 {
                    loser: l.to_ref(),
                    winner: w.to_ref(),
                },
                AclSnapshot::conjunction(&l.acl, &w.acl),
            )?
        }
        GraphEvent::EntityUnmerged { loser, winner } => {
            let l = get(infos, loser)?;
            let w = get(infos, winner)?;
            EventDraft::new(
                ENTITY_UNMERGED,
                l.subject(),
                &EntityUnmergedV1 {
                    loser: l.to_ref(),
                    winner: w.to_ref(),
                },
                AclSnapshot::conjunction(&l.acl, &w.acl),
            )?
        }
        GraphEvent::EntityPurged { entity_id } => {
            let e = get(infos, entity_id)?;
            EventDraft::new(
                ENTITY_PURGED,
                e.subject(),
                &EntityPurgedV1 {},
                e.acl.clone(),
            )?
        }
        GraphEvent::UserMentioned {
            entity_id,
            user_id,
            field,
        } => {
            let e = get(infos, entity_id)?;
            EventDraft::new(
                USER_MENTIONED,
                e.subject(),
                &UserMentionedV1 { user_id, field },
                e.acl.clone(),
            )?
        }
    })
}

impl GraphEventSink for OutboxSink {
    fn record<'a>(
        &'a self,
        tx: &'a mut Tx,
        event: GraphEvent,
    ) -> BoxFuture<'a, Result<(), GraphError>> {
        self.record_many(tx, vec![event])
    }

    /// One read of every entity the events name and one insert of all their outbox rows, in the
    /// order of `events`.
    fn record_many<'a>(
        &'a self,
        tx: &'a mut Tx,
        events: Vec<GraphEvent>,
    ) -> BoxFuture<'a, Result<(), GraphError>> {
        Box::pin(async move {
            if events.is_empty() {
                return Ok(());
            }
            let mut ids: Vec<Uuid> = events.iter().flat_map(named).collect();
            ids.sort_unstable();
            ids.dedup();
            let infos = load_many(tx, &ids).await?;
            let drafts = events
                .into_iter()
                .map(|event| draft_of(&infos, event))
                .collect::<Result<Vec<_>, _>>()?;
            self.events.emit_platform_many(tx, drafts).await?;
            Ok(())
        })
    }
}

fn link_draft(
    infos: &HashMap<Uuid, Info>,
    event_type: &str,
    link_id: Uuid,
    from: Uuid,
    to: Uuid,
    kind: String,
    source: String,
) -> Result<EventDraft, GraphError> {
    let f = get(infos, from)?;
    let t = get(infos, to)?;
    Ok(EventDraft::new(
        event_type,
        f.subject(),
        &LinkCreatedV1 {
            link_id,
            from: f.to_ref(),
            to: t.to_ref(),
            kind,
            source,
        },
        AclSnapshot::conjunction(&f.acl, &t.acl),
    )?)
}
