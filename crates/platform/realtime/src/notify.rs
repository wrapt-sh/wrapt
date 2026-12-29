//! Notifications (KR8 plan D15): the publishing side ([`Notifier`]) and the server-side fan-in
//! from a [`Broadcaster`] into the hub.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;

use futures_util::FutureExt;
use tokio::task::JoinHandle;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::refs::Ref;
use wrapt_core::time::Clock;
use wrapt_db::{Db, Tx};
use wrapt_events::{AclSnapshot, ActivityEntryId, ActivityNotice, ActivityNotifier, NoticeKind};
use wrapt_graph::{EntityAcl, EntityState, Graph};

use crate::broadcast::{BroadcastMessage, Broadcaster, Received};
use crate::hub::{ActivityDelivery, UserNotice, WsHub};
use crate::stream_hub::StreamHub;

/// The `notify` kind of a newly inserted activity entry.
pub const ACTIVITY_CREATED: &str = "activity.entry.created";
/// The `notify` kind of an entry another event was merged into.
pub const ACTIVITY_UPDATED: &str = "activity.entry.updated";

/// Publishes user and activity notices to every server instance. Cheap to clone.
#[derive(Clone)]
pub struct Notifier {
    broadcaster: Arc<dyn Broadcaster>,
}

impl std::fmt::Debug for Notifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Notifier").finish_non_exhaustive()
    }
}

impl Notifier {
    /// A notifier publishing through `broadcaster`.
    #[must_use]
    pub fn new(broadcaster: Arc<dyn Broadcaster>) -> Self {
        Self { broadcaster }
    }

    /// Tells the user's `user:me` subscriptions (on every instance) that something happened.
    pub fn notify_user(&self, user_id: UserId, notice: UserNotice) {
        self.broadcaster.publish(BroadcastMessage::User {
            user_id,
            kind: notice.kind,
            reference: notice.reference,
            id: notice.id,
            acl: notice.acl,
            entity_id: notice.entity_id,
        });
    }

    /// Tells `activity:<subject>` subscriptions (and `activity:home` for a notable entry) that
    /// an entry was written. Each instance judges the notice with the entry's own snapshot.
    pub fn notify_activity(&self, notice: &ActivityNotice) {
        self.broadcaster.publish(BroadcastMessage::Activity {
            id: notice.id.to_string(),
            reference: notice.subject_ref.clone(),
            kind: match notice.kind {
                NoticeKind::Created => ACTIVITY_CREATED,
                NoticeKind::Updated => ACTIVITY_UPDATED,
            }
            .to_owned(),
            notable: notice.notable,
            acl: notice.acl.clone(),
            subject_id: notice.subject_id,
            related_ids: notice.related_ids.clone(),
        });
    }
}

impl ActivityNotifier for Notifier {
    /// Does nothing: a notice needs the entry's subject, notability and ACL, which bare ids do
    /// not carry. The activity consumer calls [`entries_written`](Self::entries_written).
    fn activity_written(&self, ids: &[ActivityEntryId]) {
        tracing::debug!(
            count = ids.len(),
            "activity_written carries ids only; no notice is published"
        );
    }

    fn entries_written(&self, notices: &[ActivityNotice]) {
        for notice in notices {
            self.notify_activity(notice);
        }
    }
}

/// Starts the server-side fan-in: everything `broadcaster` receives goes to `hub`
/// ([`WsHub::deliver_user`], [`WsHub::deliver_activity`], [`WsHub::discontinuity`]).
///
/// The receiver is created before this returns, so nothing published afterwards is missed. The
/// task ends when `shutdown` resolves.
pub fn spawn_fan_in(
    broadcaster: &dyn Broadcaster,
    hub: Arc<WsHub>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> JoinHandle<()> {
    spawn_fan_in_with(broadcaster, hub, None, shutdown)
}

/// Like [`spawn_fan_in`], and chunks of channel streams go to `streams`
/// ([`StreamHub::on_chunk`]); a discontinuity also makes every persisted channel check its head.
///
/// Activity notices are judged by their own snapshot only. A server with a graph uses
/// [`spawn_fan_in_guarded`], which also applies the current access of the entities a notice names.
pub fn spawn_fan_in_with(
    broadcaster: &dyn Broadcaster,
    hub: Arc<WsHub>,
    streams: Option<StreamHub>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> JoinHandle<()> {
    spawn_fan_in_guarded(broadcaster, hub, streams, None, shutdown)
}

/// The most activity notices one lookup covers: after one notice arrives, up to this many more
/// that are already queued join its batch.
const BATCH: usize = 64;

/// The current-access check of activity notices (ADR-0005 "Activity notices", plan D8): an
/// activity notice can be published long after its event, when the activity consumer or
/// `shell.notify` lags, so the fan-in conjoins the notice's snapshot with the current ACL of the
/// subject and of every related entity. Cheap to clone.
#[derive(Clone)]
pub struct ActivityGuard {
    db: Db,
    graph: Graph,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for ActivityGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActivityGuard").finish_non_exhaustive()
    }
}

/// The lookup of current ACLs failed; the batch is dropped and a discontinuity raised.
#[derive(Debug, thiserror::Error)]
#[error("the current access of activity notices could not be read: {0}")]
pub struct GuardError(String);

impl ActivityGuard {
    /// A guard reading current ACLs through `graph` on `db` (the pool the hub's
    /// [`GraphAuthorizer`](crate::GraphAuthorizer) uses).
    #[must_use]
    pub fn new(db: Db, graph: Graph, clock: Arc<dyn Clock>) -> Self {
        Self { db, graph, clock }
    }

    /// Keeps the notices whose subject and related entities are all live (`active`, `archived`
    /// or `merged`), each with its snapshot conjoined with their current ACLs. One statement
    /// for the whole batch.
    ///
    /// # Errors
    /// [`GuardError`] when the database cannot be read.
    pub async fn judge(
        &self,
        notices: Vec<ActivityDelivery>,
    ) -> Result<Vec<ActivityDelivery>, GuardError> {
        let mut ids: Vec<Uuid> = notices
            .iter()
            .flat_map(|n| std::iter::once(n.subject_id).chain(n.related_ids.iter().copied()))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        ids.sort_unstable();
        let fail = |e: &dyn std::fmt::Display| GuardError(e.to_string());
        let cx = Ctx::system("realtime_activity", Arc::clone(&self.clock));
        let mut tx = Tx::begin(&self.db, wrapt_graph::SCHEMA, &cx)
            .await
            .map_err(|e| fail(&e))?;
        let current = self.graph.entity_acl_any(&mut tx, &ids).await;
        let _ = tx.rollback().await;
        let current = current.map_err(|e| fail(&e))?;
        Ok(notices
            .into_iter()
            .filter_map(|n| conjoin_current(n, &current))
            .collect())
    }
}

/// The notice with its snapshot conjoined with the current snapshot of every entity it names;
/// `None` when one of them is unknown or not live (a merged loser is admitted: a merge entry's
/// subject).
fn conjoin_current(
    mut notice: ActivityDelivery,
    current: &HashMap<Uuid, EntityAcl>,
) -> Option<ActivityDelivery> {
    let mut acl: AclSnapshot = notice.acl.clone();
    for id in std::iter::once(&notice.subject_id).chain(&notice.related_ids) {
        let entity = current.get(id)?;
        if !matches!(
            entity.state,
            EntityState::Active | EntityState::Archived | EntityState::Merged
        ) {
            return None;
        }
        acl = AclSnapshot::conjunction(&acl, &entity.snapshot());
    }
    notice.related_modules = notice
        .related_ids
        .iter()
        .filter_map(|id| Some((*id, current.get(id)?.module.clone())))
        .collect();
    notice.acl = acl;
    Some(notice)
}

/// Like [`spawn_fan_in_with`], and with `guard` activity notices are judged with the current ACL
/// of the entities they name: all notices already queued behind the first one (up to a batch)
/// share one lookup; a notice about an unknown or no longer live entity is dropped; a failed
/// lookup drops the batch and raises the discontinuity (`resync notify_lost`), which is
/// fail-closed because the client refetches through the REST rule.
pub fn spawn_fan_in_guarded(
    broadcaster: &dyn Broadcaster,
    hub: Arc<WsHub>,
    streams: Option<StreamHub>,
    guard: Option<ActivityGuard>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> JoinHandle<()> {
    let mut rx = broadcaster.subscribe();
    tokio::spawn(async move {
        tokio::pin!(shutdown);
        loop {
            let received = tokio::select! {
                () = &mut shutdown => return,
                r = rx.recv() => r,
            };
            let Some(first) = received else { return };
            let mut deliveries: Vec<ActivityDelivery> = Vec::new();
            let mut others: Vec<Received> = Vec::new();
            let mut closed = false;
            let mut next = Some(first);
            while let Some(received) = next.take() {
                match as_delivery(&received) {
                    Some(delivery) if guard.is_some() => deliveries.push(delivery),
                    _ => others.push(received),
                }
                if deliveries.is_empty() || deliveries.len() >= BATCH {
                    break;
                }
                match rx.recv().now_or_never() {
                    Some(Some(r)) => next = Some(r),
                    Some(None) => closed = true,
                    None => {}
                }
            }
            if let Some(guard) = &guard
                && !deliveries.is_empty()
            {
                match guard.judge(deliveries).await {
                    Ok(kept) => kept.iter().for_each(|d| hub.deliver_activity(d)),
                    Err(e) => {
                        tracing::warn!(error = %e, "activity notices dropped; raising a discontinuity");
                        hub.discontinuity();
                    }
                }
            }
            for received in others {
                match received {
                    Received::Discontinuity => {
                        hub.discontinuity();
                        if let Some(streams) = &streams {
                            streams.discontinuity();
                        }
                    }
                    Received::Message(message) => handle(&hub, streams.as_ref(), &message),
                }
            }
            if closed {
                return;
            }
        }
    })
}

/// The delivery of an activity message, if it is one with a parsable ref.
fn as_delivery(received: &Received) -> Option<ActivityDelivery> {
    let Received::Message(message) = received else {
        return None;
    };
    let BroadcastMessage::Activity {
        id,
        reference,
        kind,
        notable,
        acl,
        subject_id,
        related_ids,
    } = message.as_ref()
    else {
        return None;
    };
    let subject = reference.parse::<Ref>().ok()?;
    Some(ActivityDelivery {
        id: id.clone(),
        subject,
        kind: kind.clone(),
        notable: *notable,
        acl: acl.clone(),
        subject_id: *subject_id,
        related_ids: related_ids.clone(),
        related_modules: Vec::new(),
    })
}

fn handle(hub: &WsHub, streams: Option<&StreamHub>, message: &BroadcastMessage) {
    match message {
        BroadcastMessage::Chunk {
            channel,
            offset,
            data,
            len,
        } => {
            if let Some(streams) = streams {
                streams.on_chunk(channel, *offset, data.clone(), *len);
            }
        }
        BroadcastMessage::User {
            user_id,
            kind,
            reference,
            id,
            acl,
            entity_id,
        } => hub.deliver_user(
            *user_id,
            &UserNotice {
                kind: kind.clone(),
                reference: reference.clone(),
                id: id.clone(),
                acl: acl.clone(),
                entity_id: *entity_id,
            },
        ),
        BroadcastMessage::Activity {
            id,
            reference,
            kind,
            notable,
            acl,
            subject_id,
            related_ids,
        } => match reference.parse::<Ref>() {
            Ok(subject) => hub.deliver_activity(&ActivityDelivery {
                id: id.clone(),
                subject,
                kind: kind.clone(),
                notable: *notable,
                acl: acl.clone(),
                subject_id: *subject_id,
                related_ids: related_ids.clone(),
                related_modules: Vec::new(),
            }),
            Err(_) => tracing::warn!("an activity notice with an unparsable ref was ignored"),
        },
        // Received::Discontinuity stands in for it; a Message never carries it.
        BroadcastMessage::Lost {} => hub.discontinuity(),
    }
}

#[cfg(test)]
mod tests {
    use wrapt_core::principal::{DataClass, DataClassSet};
    use wrapt_graph::Acl;

    use super::*;

    fn delivery(subject_id: Uuid, related: &[Uuid], acl: AclSnapshot) -> ActivityDelivery {
        ActivityDelivery {
            id: "n".to_owned(),
            subject: "WG-1".parse().unwrap(),
            kind: ACTIVITY_CREATED.to_owned(),
            notable: false,
            acl,
            subject_id,
            related_ids: related.to_vec(),
            related_modules: Vec::new(),
        }
    }

    fn current(id: Uuid, state: EntityState, acl: Acl, classes: DataClassSet) -> (Uuid, EntityAcl) {
        (
            id,
            EntityAcl {
                project_id: None,
                shared_project_ids: Vec::new(),
                openers: None,
                id,
                module: "widgets".to_owned(),
                acl,
                classes,
                state,
            },
        )
    }

    #[test]
    fn the_snapshot_is_conjoined_with_every_named_entity_and_unknown_or_gone_ones_drop_it() {
        let (a, b, c) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let member = Uuid::from_u128(10);
        let both: DataClassSet = [DataClass::Revenue, DataClass::CrmPii]
            .into_iter()
            .collect();
        let map: HashMap<Uuid, EntityAcl> = [
            current(
                a,
                EntityState::Active,
                Acl {
                    visibility: wrapt_graph::Visibility::Restricted,
                    principals: vec![member],
                    data_class: None,
                },
                DataClassSet::empty(),
            ),
            current(
                b,
                EntityState::Merged,
                Acl {
                    visibility: wrapt_graph::Visibility::Restricted,
                    principals: vec![member],
                    data_class: Some(DataClass::Revenue),
                },
                both,
            ),
            current(c, EntityState::Deleted, Acl::org(), DataClassSet::empty()),
        ]
        .into_iter()
        .collect();

        // the union of the classes, the principals of the notice
        let n = delivery(a, &[b], AclSnapshot::restricted(vec![member]));
        let kept = conjoin_current(n, &map).unwrap();
        assert_eq!(kept.acl.principals, vec![member]);
        assert_eq!(kept.acl.required_classes().unwrap(), both);

        // an entity in the trash, or unknown, drops the notice, as subject or as related id
        assert!(conjoin_current(delivery(c, &[], AclSnapshot::org()), &map).is_none());
        assert!(conjoin_current(delivery(a, &[c], AclSnapshot::org()), &map).is_none());
        assert!(
            conjoin_current(delivery(Uuid::from_u128(99), &[], AclSnapshot::org()), &map).is_none()
        );
        assert!(
            conjoin_current(
                delivery(a, &[Uuid::from_u128(99)], AclSnapshot::org()),
                &map
            )
            .is_none()
        );
    }

    #[test]
    fn a_member_removed_from_the_current_acl_leaves_the_conjunction() {
        let (a, kept, removed) = (Uuid::from_u128(1), Uuid::from_u128(10), Uuid::from_u128(11));
        let map: HashMap<Uuid, EntityAcl> = [current(
            a,
            EntityState::Active,
            Acl {
                visibility: wrapt_graph::Visibility::Restricted,
                principals: vec![kept],
                data_class: None,
            },
            DataClassSet::empty(),
        )]
        .into_iter()
        .collect();
        let n = delivery(a, &[], AclSnapshot::restricted(vec![kept, removed]));
        let out = conjoin_current(n, &map).unwrap();
        assert_eq!(out.acl.principals, vec![kept]);
    }

    #[test]
    fn the_modules_of_the_related_entities_are_recorded() {
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let mut map: HashMap<Uuid, EntityAcl> = [
            current(a, EntityState::Active, Acl::org(), DataClassSet::empty()),
            current(b, EntityState::Active, Acl::org(), DataClassSet::empty()),
        ]
        .into_iter()
        .collect();
        map.get_mut(&b).unwrap().module = "notes".to_owned();
        let out = conjoin_current(delivery(a, &[b], AclSnapshot::org()), &map).unwrap();
        assert_eq!(out.related_modules, vec![(b, "notes".to_owned())]);
    }
}
