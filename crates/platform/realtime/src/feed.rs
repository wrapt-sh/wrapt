//! Feed items and the ring buffer (KR8 plan D6, D7).
//!
//! The tailer reads each published event with its payload and immediately reduces it to a
//! [`FeedItem`]: the parts of the envelope a `change` frame needs, the names (never the
//! values) of the changed fields, the other endpoint of a link or merge, the ACL snapshot and
//! the modules that own the refs the item names. The payload is not kept. The [`FeedRing`]
//! holds items for ten minutes or 50,000 events, whichever is less, so a reconnecting client
//! can resume without touching the database.

use std::collections::VecDeque;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::time::Instant;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_core::refs::Ref;
use wrapt_events::Event;

use crate::acl::VisInputs;
use crate::protocol::{ChangeFrame, ChangeOp, WireActor, wire_time};
use crate::registry::RealtimeRegistry;

/// The most field names a `change` frame lists.
pub const MAX_FIELDS: usize = 64;

/// The event type of an ACL change (`wrapt_graph::events::ENTITY_ACL_CHANGED`).
const ACL_CHANGED: &str = wrapt_graph::events::ENTITY_ACL_CHANGED;
const LINK_PREFIX: &str = "graph.link.";
const IDENTITY_PREFIX: &str = "identity.";
const PROJECTS_PREFIX: &str = "projects.";

/// One published event, reduced to what delivery needs. Holds no payload value.
#[derive(Debug, Clone)]
pub struct FeedItem {
    /// The position in the change feed.
    pub feed_seq: u64,
    /// The event id.
    pub event_id: Uuid,
    /// The domain event type (`tasks.task.updated`).
    pub event_type: String,
    /// The verb of the event type.
    pub op: ChangeOp,
    /// The subject's canonical ref.
    pub subject: Ref,
    /// The canonical text of `subject` (what the frame carries).
    pub subject_text: String,
    /// The subject's id.
    pub subject_id: Uuid,
    /// The subject's version after the change.
    pub version: Option<u64>,
    /// The sorted names of the changed fields, at most [`MAX_FIELDS`]; `None` when the payload
    /// has no non-empty `changes` object.
    pub fields: Option<Vec<String>>,
    /// The other endpoint: `payload.to.ref` for `graph.link.*`, `payload.winner.ref` for
    /// `graph.entity.merged`. `None` when absent or unparsable.
    pub other_ref: Option<Ref>,
    /// Who made the change, as clients see it.
    pub actor: WireActor,
    /// When the event occurred.
    pub occurred_at: Timestamp,
    /// The event that caused this one.
    pub causation_id: Option<Uuid>,
    /// The `Idempotency-Key` of the request that caused the change.
    pub client_key: Option<String>,
    /// What decides who may see the item: the ACL snapshot and the owning modules.
    pub vis: VisInputs,
    /// The registered collection of the subject, if any.
    pub collection: Option<Arc<str>>,
    /// The registered collection of `other_ref`, if any.
    pub other_collection: Option<Arc<str>>,
}

impl FeedItem {
    /// Reduces `event` (read with its payload) to an item.
    ///
    /// Ownership comes from `registry`. A link or merge whose other endpoint cannot be read
    /// from the payload gets `vis.other_module == Some("")`, which scoped principals cannot
    /// read: an item that should name two refs is never judged on one.
    #[must_use]
    pub fn from_event(event: &Event, registry: &RealtimeRegistry) -> Self {
        let event_type = event.event_type.clone();
        let op = ChangeOp::from_event_type(&event_type);
        let names_other = event_type.starts_with(LINK_PREFIX) || op == ChangeOp::Merged;
        let other_ref = if event_type.starts_with(LINK_PREFIX) {
            ref_at(&event.payload, "to")
        } else if op == ChangeOp::Merged {
            ref_at(&event.payload, "winner")
        } else {
            None
        };
        let other_key = if event_type.starts_with(LINK_PREFIX) {
            "to"
        } else {
            "winner"
        };
        let other_id = id_at(&event.payload, other_key);
        let module = registry.module_str(&event.subject.reference);
        let mut acl = event.acl.clone();
        if event_type.starts_with(PROJECTS_PREFIX) && acl.project_id.is_none() {
            // a registry event is about its project (the subject id): only people who reach the
            // project may see it (ADR-0112 "Realtime"), which also purges queued frames after a
            // member is removed
            acl.project_id = Some(event.subject.id);
        }
        let mut vis = VisInputs::new(acl, module).with_id(event.subject.id);
        if event_type.starts_with(PROJECTS_PREFIX) {
            vis = vis.as_registry();
        }
        if names_other {
            vis = vis
                .with_other_module(other_ref.as_ref().map_or("", |r| registry.module_str(r)))
                .with_other_id(other_id);
        }
        Self {
            feed_seq: u64::try_from(event.feed_seq).unwrap_or(0),
            event_id: event.id.as_uuid(),
            event_type,
            op,
            subject: event.subject.reference.clone(),
            subject_text: event.subject.reference.to_string(),
            subject_id: event.subject.id,
            version: event
                .subject
                .version
                .and_then(|v| u64::try_from(v.get()).ok()),
            fields: field_names(&event.payload),
            collection: registry
                .collection_of(&event.subject.reference)
                .map(Arc::from),
            other_collection: other_ref
                .as_ref()
                .and_then(|r| registry.collection_of(r))
                .map(Arc::from),
            other_ref,
            actor: WireActor::from(&event.actor),
            occurred_at: event.occurred_at,
            causation_id: event.causation_id,
            client_key: event.client_key.clone(),
            vis,
        }
    }

    /// `graph.link.created` or `graph.link.deleted`.
    #[must_use]
    pub fn is_link(&self) -> bool {
        self.event_type.starts_with(LINK_PREFIX)
    }

    /// A registry event (`projects.*`): its subject id is the project, and it is delivered to the
    /// `project:` subscriptions of that project.
    #[must_use]
    pub fn is_projects_event(&self) -> bool {
        self.event_type.starts_with(PROJECTS_PREFIX)
    }

    /// `graph.entity.acl_changed`.
    #[must_use]
    pub fn is_acl_changed(&self) -> bool {
        self.event_type == ACL_CHANGED
    }

    /// An `identity.*` event: it triggers re-authentication and is never fanned out.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.event_type.starts_with(IDENTITY_PREFIX)
    }

    /// The `change` frame for the connection's matching subscriptions `subs`.
    #[must_use]
    pub fn change_frame(&self, subs: Vec<String>) -> ChangeFrame {
        ChangeFrame {
            subs,
            reference: self.subject_text.clone(),
            event_type: self.event_type.clone(),
            op: self.op,
            version: self.version,
            fields: self.fields.clone(),
            actor: self.actor.clone(),
            at: wire_time(self.occurred_at.as_jiff()),
            feed_seq: self.feed_seq,
            event_id: self.event_id.hyphenated().to_string(),
            causation_id: self.causation_id.map(|u| u.hyphenated().to_string()),
            client_key: self.client_key.clone(),
            data: None,
        }
    }
}

/// `payload[key].ref` as a ref.
fn ref_at(payload: &Value, key: &str) -> Option<Ref> {
    payload
        .get(key)?
        .get("ref")?
        .as_str()
        .and_then(|s| Ref::from_str(s).ok())
}

/// `payload[key].id` as a uuid.
fn id_at(payload: &Value, key: &str) -> Option<Uuid> {
    payload
        .get(key)?
        .get("id")?
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
}

/// The sorted keys of `payload.changes`, at most [`MAX_FIELDS`], never the values.
fn field_names(payload: &Value) -> Option<Vec<String>> {
    let changes = payload.get("changes")?.as_object()?;
    let mut names: Vec<String> = changes.keys().cloned().collect();
    names.sort_unstable();
    names.truncate(MAX_FIELDS);
    (!names.is_empty()).then_some(names)
}

/// The recent feed, in `feed_seq` order.
///
/// `base` is the position below which items have been evicted (initially the head the tailer
/// started at); `max_missing` is the highest `feed_seq` above `base` that the tailer found
/// missing between consecutive items (a rolled-back publisher batch, or a row removed before
/// it was read). The ring covers `(R, P]` exactly when `R >= max(base, max_missing)`.
#[derive(Debug)]
pub struct FeedRing {
    items: VecDeque<(Instant, Arc<FeedItem>)>,
    max_items: usize,
    max_age: Duration,
    base: u64,
    max_missing: u64,
    last_seq: u64,
}

impl FeedRing {
    /// An empty ring that starts after `base` (the feed head the tailer started at).
    #[must_use]
    pub const fn new(max_items: usize, max_age: Duration, base: u64) -> Self {
        Self {
            items: VecDeque::new(),
            max_items,
            max_age,
            base,
            max_missing: 0,
            last_seq: base,
        }
    }

    /// Appends `item` (read at `now`) and evicts what is too many or too old. Returns the
    /// highest `feed_seq` found missing between the previous item and this one, if any: the
    /// caller (the tailer) treats that as a feed gap (D7). An item at or below the last one
    /// is ignored.
    pub fn push(&mut self, item: Arc<FeedItem>, now: Instant) -> Option<u64> {
        if item.feed_seq <= self.last_seq {
            return None;
        }
        let gap = (item.feed_seq > self.last_seq + 1).then(|| item.feed_seq - 1);
        if let Some(missing) = gap {
            self.note_missing(missing);
        }
        self.last_seq = item.feed_seq;
        self.items.push_back((now, item));
        self.evict(now);
        gap
    }

    /// Evicts items beyond the count limit or older than the age limit as of `now`.
    pub fn evict(&mut self, now: Instant) {
        while let Some((at, item)) = self.items.front() {
            let too_many = self.items.len() > self.max_items;
            let too_old = now.saturating_duration_since(*at) > self.max_age;
            if !(too_many || too_old) {
                break;
            }
            self.base = self.base.max(item.feed_seq);
            self.items.pop_front();
        }
    }

    /// Records that `feed_seq` (and possibly lower values) was found missing.
    pub fn note_missing(&mut self, feed_seq: u64) {
        self.max_missing = self.max_missing.max(feed_seq);
    }

    /// The position below which items have been evicted.
    #[must_use]
    pub const fn base(&self) -> u64 {
        self.base
    }

    /// The highest `feed_seq` found missing.
    #[must_use]
    pub const fn max_missing(&self) -> u64 {
        self.max_missing
    }

    /// The `feed_seq` of the newest item (the start head when the ring is empty).
    #[must_use]
    pub const fn last_seq(&self) -> u64 {
        self.last_seq
    }

    /// The number of items held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether the ring holds no item.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The newest item (for the feed-lag gauge).
    #[must_use]
    pub fn newest(&self) -> Option<&Arc<FeedItem>> {
        self.items.back().map(|(_, i)| i)
    }

    /// The items with `r < feed_seq <= p`, in order, when the ring covers that range: `None`
    /// when `r < max(base, max_missing)`. A client ahead of `p` gets an empty list.
    #[must_use]
    pub fn range(&self, r: u64, p: u64) -> Option<Vec<Arc<FeedItem>>> {
        if r < self.base.max(self.max_missing) {
            return None;
        }
        let start = self.items.partition_point(|(_, i)| i.feed_seq <= r);
        Some(
            self.items
                .iter()
                .skip(start)
                .take_while(|(_, i)| i.feed_seq <= p)
                .map(|(_, i)| Arc::clone(i))
                .collect(),
        )
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! Builders for feed items in unit tests.

    use std::str::FromStr;
    use std::sync::Arc;

    use serde_json::{Value, json};
    use uuid::Uuid;
    use wrapt_core::Timestamp;
    use wrapt_core::actor::Actor;
    use wrapt_core::id::{CorrelationId, UserId};
    use wrapt_core::refs::Ref;
    use wrapt_events::{AclSnapshot, Event, EventId, Subject};

    use super::FeedItem;
    use crate::registry::RealtimeRegistry;
    use crate::registry::fixtures::registry;

    /// The entity id the test builders give a ref: stable, so a test can name it in a grant's
    /// resource limit.
    pub(crate) fn id_of(reference: &str) -> Uuid {
        let hash = reference.bytes().fold(0xcbf2_9ce4_8422_2325_u128, |h, b| {
            (h ^ u128::from(b)).wrapping_mul(0x0000_0100_0000_01b3_0000_0000_0000_013b)
        });
        Uuid::from_u128(hash | 1)
    }

    /// An event with the given type, subject, payload and ACL.
    pub(crate) fn event(
        seq: u64,
        event_type: &str,
        subject: &str,
        payload: Value,
        acl: AclSnapshot,
    ) -> Event {
        Event {
            id: EventId::new(),
            event_type: event_type.to_owned(),
            schema_version: 1,
            occurred_at: Timestamp::from_jiff(
                "2026-10-23T10:00:00.123456Z".parse().expect("timestamp"),
            ),
            actor: Actor::User {
                user_id: UserId::new(),
            },
            subject: Subject {
                reference: Ref::from_str(subject).expect("ref"),
                id: id_of(subject),
                version: Some(wrapt_core::Version::try_from(7).expect("version")),
            },
            payload,
            facets: None,
            causation_id: Some(Uuid::now_v7()),
            correlation_id: CorrelationId::new(),
            client_key: Some("key-1".to_owned()),
            traceparent: None,
            acl,
            feed_seq: i64::try_from(seq).expect("seq"),
            known: true,
        }
    }

    /// An item built from [`event`] against the fixture registry.
    pub(crate) fn item_with(
        reg: &RealtimeRegistry,
        seq: u64,
        event_type: &str,
        subject: &str,
        payload: Value,
        acl: AclSnapshot,
    ) -> Arc<FeedItem> {
        Arc::new(FeedItem::from_event(
            &event(seq, event_type, subject, payload, acl),
            reg,
        ))
    }

    /// An org-visible update of `subject`.
    pub(crate) fn update(seq: u64, subject: &str) -> Arc<FeedItem> {
        item_with(
            &registry(),
            seq,
            "fx.widget.updated",
            subject,
            Value::Null,
            AclSnapshot::org(),
        )
    }

    /// An org-visible update of `subject` that leaves it at `version`.
    pub(crate) fn update_v(seq: u64, subject: &str, version: u64) -> Arc<FeedItem> {
        let mut e = event(
            seq,
            "fx.widget.updated",
            subject,
            Value::Null,
            AclSnapshot::org(),
        );
        e.subject.version = Some(
            wrapt_core::Version::try_from(i64::try_from(version).expect("small")).expect("version"),
        );
        Arc::new(FeedItem::from_event(&e, &registry()))
    }

    /// An org-visible link event between `subject` and `other`.
    pub(crate) fn link(seq: u64, event_type: &str, subject: &str, other: &str) -> Arc<FeedItem> {
        item_with(
            &registry(),
            seq,
            event_type,
            subject,
            json!({"to": {"id": Uuid::now_v7(), "ref": other}}),
            AclSnapshot::org(),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;
    use std::sync::Arc;
    use std::time::Duration;

    use serde_json::{Value, json};
    use tokio::time::Instant;
    use uuid::Uuid;
    use wrapt_core::Timestamp;
    use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
    use wrapt_core::id::{CorrelationId, GrantId, UserId};
    use wrapt_core::refs::Ref;
    use wrapt_events::{AclSnapshot, Event, EventId, Subject};

    use super::*;
    use crate::protocol::ChangeOp;
    use crate::registry::fixtures::{GADGETS, WIDGETS, registry};

    fn event(seq: i64, event_type: &str, subject: &str, payload: Value) -> Event {
        let reference = Ref::from_str(subject).expect("ref");
        Event {
            id: EventId::new(),
            event_type: event_type.to_owned(),
            schema_version: 1,
            occurred_at: Timestamp::from_jiff(
                "2026-10-23T10:00:00.123456Z".parse().expect("timestamp"),
            ),
            actor: Actor::User {
                user_id: UserId::new(),
            },
            subject: Subject {
                reference,
                id: Uuid::now_v7(),
                version: Some(wrapt_core::Version::try_from(7).expect("version")),
            },
            payload,
            facets: None,
            causation_id: Some(Uuid::now_v7()),
            correlation_id: CorrelationId::new(),
            client_key: Some("key-1".to_owned()),
            traceparent: None,
            acl: AclSnapshot::org(),
            feed_seq: seq,
            known: true,
        }
    }

    fn item(seq: u64) -> Arc<FeedItem> {
        Arc::new(FeedItem::from_event(
            &event(seq as i64, "fx.widget.updated", "WG-1", Value::Null),
            &registry(),
        ))
    }

    #[test]
    fn an_update_keeps_the_sorted_field_names_and_no_values() {
        let payload = json!({"changes": {
            "title": {"from": "hunter2-secret", "to": "another-secret"},
            "status": {"from": "a", "to": "b"},
            "assignee": {"from": null, "to": "u"},
        }});
        let it = FeedItem::from_event(
            &event(10, "fx.widget.updated", "WG-1", payload),
            &registry(),
        );
        assert_eq!(it.feed_seq, 10);
        assert_eq!(it.event_type, "fx.widget.updated");
        assert_eq!(it.op, ChangeOp::Updated);
        assert_eq!(it.subject_text, "WG-1");
        assert_eq!(it.version, Some(7));
        assert_eq!(
            it.fields.as_deref(),
            Some(
                &[
                    "assignee".to_owned(),
                    "status".to_owned(),
                    "title".to_owned()
                ][..]
            )
        );
        assert_eq!(it.client_key.as_deref(), Some("key-1"));
        assert!(it.causation_id.is_some());
        assert_eq!(it.actor.kind, "user");
        assert!(it.other_ref.is_none());
        let debug = format!("{it:?}");
        assert!(!debug.contains("secret"), "no value in Debug: {debug}");
        let frame =
            serde_json::to_string(&it.change_frame(vec!["s1".to_owned()])).expect("serializes");
        assert!(!frame.contains("secret"), "no value in the frame: {frame}");
        assert!(
            frame.contains(r#""at":"2026-10-23T10:00:00.123Z""#),
            "{frame}"
        );
    }

    #[test]
    fn fields_are_capped_at_64_names_and_absent_without_changes() {
        let changes: serde_json::Map<String, Value> = (0..100)
            .map(|i| (format!("f{i:03}"), json!({"from": 1, "to": 2})))
            .collect();
        let it = FeedItem::from_event(
            &event(1, "fx.widget.updated", "WG-1", json!({"changes": changes})),
            &registry(),
        );
        let fields = it.fields.expect("fields");
        assert_eq!(fields.len(), 64);
        assert_eq!(fields[0], "f000");
        assert_eq!(fields[63], "f063");
        for payload in [
            Value::Null,
            json!({}),
            json!({"changes": "nope"}),
            json!({"changes": {}}),
        ] {
            let it =
                FeedItem::from_event(&event(1, "fx.widget.created", "WG-1", payload), &registry());
            assert_eq!(it.fields, None);
        }
    }

    #[test]
    fn link_events_name_the_other_endpoint() {
        let payload = json!({
            "link_id": Uuid::now_v7(), "kind": "relates_to", "source": "user",
            "from": {"id": Uuid::now_v7(), "ref": "WG-1"},
            "to": {"id": Uuid::now_v7(), "ref": "GD-2"},
        });
        for t in ["graph.link.created", "graph.link.deleted"] {
            let it = FeedItem::from_event(&event(3, t, "WG-1", payload.clone()), &registry());
            assert_eq!(
                it.other_ref.as_ref().map(ToString::to_string).as_deref(),
                Some("GD-2")
            );
            assert_eq!(it.vis.module, WIDGETS);
            assert_eq!(it.vis.other_module, Some(GADGETS));
            assert_eq!(it.collection.as_deref(), Some("widgets"));
            assert_eq!(it.other_collection.as_deref(), Some("gadgets"));
            assert!(it.is_link());
        }
    }

    #[test]
    fn a_merge_names_the_winner() {
        let payload = json!({
            "loser": {"id": Uuid::now_v7(), "ref": "WG-1"},
            "winner": {"id": Uuid::now_v7(), "ref": "GD-9"},
        });
        let it = FeedItem::from_event(
            &event(4, "graph.entity.merged", "WG-1", payload),
            &registry(),
        );
        assert_eq!(it.op, ChangeOp::Merged);
        assert_eq!(
            it.other_ref.as_ref().map(ToString::to_string).as_deref(),
            Some("GD-9")
        );
        assert_eq!(it.vis.other_module, Some(GADGETS));
        assert!(!it.is_link());
    }

    #[test]
    fn a_missing_other_endpoint_is_unreadable_for_scoped_principals() {
        let it = FeedItem::from_event(
            &event(
                5,
                "graph.link.created",
                "WG-1",
                json!({"to": {"ref": "not a ref"}}),
            ),
            &registry(),
        );
        assert!(it.other_ref.is_none());
        assert_eq!(it.vis.other_module, Some(""));
    }

    #[test]
    fn entity_ids_come_from_the_subject_and_the_payload() {
        let other = Uuid::from_u128(77);
        let link = event(
            1,
            "graph.link.created",
            "WG-1",
            json!({"to": {"ref": "GD-9", "id": other}}),
        );
        let it = FeedItem::from_event(&link, &registry());
        assert_eq!(it.vis.id, Some(link.subject.id));
        assert_eq!(it.vis.other_id, Some(other));
        let merged = event(
            2,
            "graph.entity.merged",
            "WG-1",
            json!({"winner": {"ref": "WG-2", "id": other}}),
        );
        assert_eq!(
            FeedItem::from_event(&merged, &registry()).vis.other_id,
            Some(other)
        );
        let unparsable = event(
            3,
            "graph.link.created",
            "WG-1",
            json!({"to": {"ref": "GD-9", "id": "nope"}}),
        );
        assert_eq!(
            FeedItem::from_event(&unparsable, &registry()).vis.other_id,
            None
        );
    }

    #[test]
    fn owning_modules_come_from_the_graph_registry() {
        let known = FeedItem::from_event(
            &event(1, "fx.widget.updated", "WG-1/part-2", Value::Null),
            &registry(),
        );
        assert_eq!(known.vis.module, WIDGETS);
        assert_eq!(known.collection.as_deref(), Some("widget-parts"));
        let unknown = FeedItem::from_event(
            &event(2, "zz.thing.updated", "ZZ-1", Value::Null),
            &registry(),
        );
        assert_eq!(unknown.vis.module, "");
        assert_eq!(unknown.collection, None);
    }

    #[test]
    fn ops_actors_and_kinds() {
        for (t, op) in [
            ("fx.widget.created", ChangeOp::Created),
            ("fx.widget.archived", ChangeOp::Archived),
            ("fx.widget.restored", ChangeOp::Restored),
            ("fx.widget.deleted", ChangeOp::Deleted),
            ("fx.widget.renamed", ChangeOp::Updated),
        ] {
            let it = FeedItem::from_event(&event(1, t, "WG-1", Value::Null), &registry());
            assert_eq!(it.op, op, "{t}");
        }
        let mut e = event(1, "graph.entity.acl_changed", "WG-1", Value::Null);
        e.actor = Actor::Agent {
            user_id: UserId::new(),
            agent: AgentInfo {
                kind: AgentKind::Thread,
                reference: Ref::from_str("TH-1").expect("ref"),
                grant_id: GrantId::new(),
                provider: "claude_code".to_owned(),
            },
        };
        let it = FeedItem::from_event(&e, &registry());
        assert!(it.is_acl_changed());
        assert_eq!(
            it.actor.agent.as_ref().map(|a| a.reference.as_str()),
            Some("TH-1")
        );
        let identity = FeedItem::from_event(
            &event(1, "identity.session.revoked", "WG-1", Value::Null),
            &registry(),
        );
        assert!(identity.is_identity());
    }

    fn ring(max_items: usize, base: u64) -> FeedRing {
        FeedRing::new(max_items, Duration::from_secs(600), base)
    }

    fn seqs(items: &[Arc<FeedItem>]) -> Vec<u64> {
        items.iter().map(|i| i.feed_seq).collect()
    }

    #[test]
    fn the_ring_evicts_by_count_and_advances_base() {
        let now = Instant::now();
        let mut r = ring(3, 100);
        for seq in 101..=105 {
            assert_eq!(r.push(item(seq), now), None);
        }
        assert_eq!(r.len(), 3);
        assert_eq!(r.base(), 102, "evicted 101 and 102");
        assert_eq!(r.last_seq(), 105);
        assert_eq!(
            seqs(&r.range(102, 105).expect("covered")),
            vec![103, 104, 105]
        );
        assert!(r.range(101, 105).is_none(), "below base");
    }

    #[test]
    fn the_ring_evicts_by_age() {
        let t0 = Instant::now();
        let mut r = FeedRing::new(100, Duration::from_secs(600), 0);
        r.push(item(1), t0);
        r.push(item(2), t0 + Duration::from_secs(300));
        r.push(item(3), t0 + Duration::from_secs(599));
        assert_eq!(r.base(), 0);
        r.evict(t0 + Duration::from_secs(601));
        assert_eq!(r.base(), 1, "item 1 is older than 10 minutes");
        r.evict(t0 + Duration::from_secs(901));
        assert_eq!(r.base(), 2);
        assert_eq!(seqs(&r.range(2, 3).expect("covered")), vec![3]);
        r.evict(t0 + Duration::from_secs(1300));
        assert_eq!(r.len(), 0);
        assert_eq!(r.base(), 3);
        assert!(r.range(3, 3).expect("empty").is_empty());
        assert!(r.range(2, 3).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn the_ring_ages_with_paused_time() {
        let mut r = FeedRing::new(100, Duration::from_secs(600), 0);
        r.push(item(1), Instant::now());
        tokio::time::advance(Duration::from_secs(601)).await;
        r.push(item(2), Instant::now());
        assert_eq!(r.base(), 1, "push evicts what has aged out");
    }

    #[test]
    fn range_is_exact() {
        let now = Instant::now();
        let mut r = ring(100, 0);
        for seq in 1..=9 {
            r.push(item(seq), now);
        }
        assert_eq!(
            seqs(&r.range(0, 9).expect("whole")),
            (1..=9).collect::<Vec<_>>()
        );
        assert_eq!(seqs(&r.range(2, 5).expect("middle")), vec![3, 4, 5]);
        assert_eq!(seqs(&r.range(3, 4).expect("one")), vec![4]);
        assert_eq!(seqs(&r.range(5, 9).expect("tail")), vec![6, 7, 8, 9]);
        assert!(r.range(9, 9).expect("empty").is_empty());
        assert!(r.range(7, 3).expect("client ahead").is_empty());
    }

    #[test]
    fn a_gap_in_the_ring_sets_max_missing() {
        let now = Instant::now();
        let mut r = ring(100, 0);
        assert_eq!(r.push(item(1), now), None);
        assert_eq!(r.push(item(2), now), None);
        assert_eq!(
            r.push(item(5), now),
            Some(4),
            "3 and 4 are missing: highest is 4"
        );
        assert_eq!(r.push(item(6), now), None);
        assert_eq!(r.max_missing(), 4);
        assert!(r.range(3, 6).is_none(), "from below the gap: not covered");
        assert!(r.range(0, 6).is_none());
        assert_eq!(
            seqs(&r.range(4, 6).expect("from above the gap")),
            vec![5, 6]
        );
        r.note_missing(5);
        assert_eq!(r.max_missing(), 5);
        r.note_missing(2);
        assert_eq!(r.max_missing(), 5, "never lowered");
    }

    #[test]
    fn the_first_item_after_the_start_head_is_checked_for_a_gap() {
        let now = Instant::now();
        let mut r = ring(100, 10);
        assert_eq!(r.push(item(11), now), None);
        let mut r = ring(100, 10);
        assert_eq!(r.push(item(14), now), Some(13));
    }

    #[test]
    fn duplicate_or_old_pushes_are_ignored() {
        let now = Instant::now();
        let mut r = ring(100, 0);
        r.push(item(3), now);
        assert_eq!(r.push(item(3), now), None);
        assert_eq!(r.push(item(2), now), None);
        assert_eq!(r.len(), 1);
    }
}
