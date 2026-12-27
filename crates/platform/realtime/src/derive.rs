//! The frames one feed item produces for one connection (KR8 plan D9).
//!
//! [`derive_frames`] is a pure function of the item and a [`ConnView`] (the connection's
//! subscriptions, its principal and, for a replay, the latest known ACL of some refs). The live
//! fan-out ([`WsHub::dispatch`](crate::hub::WsHub::dispatch)) and the resume replay (T9) both
//! call it, so live and replayed deliveries apply identical rules.
//!
//! **For T9.** A replay builds its frames by calling `derive_frames` for each item of `(R, P]`
//! in `feed_seq` order, with `acl_overrides` set to the latest known ACL of each ref that has a
//! `graph.entity.acl_changed` item in the range (D8: the last of them, or a newer one the hub
//! recorded while the connection was holding), skipping every `acl_changed` item except the
//! last one of its ref. For each result: apply [`Derived::purge`] to the frames assembled so far
//! (frames whose `refs()` contain the ref, and activity notices naming the entity by id), then append [`Derived::frames`]. Finally coalesce
//! with [`coalesce_replay`](crate::outbound::coalesce_replay) and hand the frames to
//! [`WsHub::finish_replay`](crate::hub::WsHub::finish_replay), which re-judges them against any
//! newer snapshot the hub recorded in the meantime.
//!
//! The rules, in the order the frames are produced:
//!
//! * `graph.entity.acl_changed` for `R`, judged against the item's (new) snapshot: when the
//!   viewer cannot see `R`, purge `R` and name the connection's `entity:R` subscriptions in a
//!   `resync acl_changed`; always one unscoped `resync graph_changed`; never a `change` frame.
//! * `graph.entity.merged`: one unscoped `resync graph_changed`, then, to a viewer who may see
//!   the merge, the `change` frame on the loser's `entity:` and `collection:` subscriptions.
//! * `graph.link.created|deleted`: a `resync graph_changed` naming the connection's
//!   `collection:` subscriptions of both endpoints' collections (and, when the item is hidden
//!   from the viewer, also its `links:` subscriptions of both endpoints), then, when the item
//!   is visible, the `change` frame on its `links:` subscriptions.
//! * any other item with op `deleted` or `restored`: an unscoped `resync graph_changed` to a
//!   viewer who can see the entity exist, then the `change` frame when visible.
//! * any other item: the `change` frame on the matching `entity:` and `collection:`
//!   subscriptions when visible; a `projects.*` item also on the `project:` subscription of
//!   its project (its snapshot names the project, so only members see it).
//! * `identity.*` items produce nothing (they trigger re-authentication, D9, D11).

use std::collections::HashMap;
use std::sync::Arc;

use uuid::Uuid;
use wrapt_authz::Visible;
use wrapt_core::principal::Principal;
use wrapt_core::refs::Ref;

use crate::acl::{VisInputs, can_see_content, can_see_inputs};
use crate::feed::FeedItem;
use crate::outbound::QueuedFrame;
use crate::protocol::{ChangeOp, ResyncReason};
use crate::topic::Topic;

/// What the rules need to know about one connection.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ConnView<'a> {
    /// The connection's current principal.
    pub principal: &'a Principal,
    /// Its active subscriptions, by id.
    pub subs: &'a HashMap<String, Topic>,
    /// The latest known ACL of refs whose ACL changed after the item's own snapshot (replay
    /// assembly, D8). An item about such a ref is visible only if it is also visible under
    /// that ACL.
    pub acl_overrides: Option<&'a HashMap<Ref, VisInputs>>,
}

/// The frames of one item for one connection.
#[derive(Debug, Default)]
pub(crate) struct Derived {
    /// Entities (ref and id) whose queued and held frames are removed first: `change` frames
    /// naming the ref, and activity `notify` frames about the entity or naming it as a related
    /// entity.
    pub purge: Vec<(Ref, Uuid)>,
    /// The frames to enqueue, in order: reconciliation frames before the item's `change` frame.
    pub frames: Vec<QueuedFrame>,
}

/// The frames `item` produces for the connection `view`. See the module documentation.
pub(crate) fn derive_frames(item: &Arc<FeedItem>, view: &ConnView<'_>) -> Derived {
    let mut d = Derived::default();
    if item.is_identity() {
        return d;
    }
    if item.is_acl_changed() {
        if !can_see_content(view.principal, &item.vis) {
            d.purge.push((item.subject.clone(), item.subject_id));
            let held = subs_where(
                view,
                |t| matches!(t, Topic::Entity(r) if *r == item.subject),
            );
            if !held.is_empty() {
                d.frames
                    .push(QueuedFrame::resync(Some(held), ResyncReason::AclChanged));
            }
        }
        d.frames
            .push(QueuedFrame::resync(None, ResyncReason::GraphChanged));
        return d;
    }
    if item.is_link() {
        link_frames(item, view, &mut d);
        return d;
    }
    match item.op {
        ChangeOp::Merged => {
            d.frames
                .push(QueuedFrame::resync(None, ResyncReason::GraphChanged));
        }
        ChangeOp::Deleted | ChangeOp::Restored if visible(view, item, Visible::Existence) => {
            d.frames
                .push(QueuedFrame::resync(None, ResyncReason::GraphChanged));
        }
        _ => {}
    }
    if visible(view, item, Visible::Content) {
        let subs = subs_where(view, |t| match t {
            Topic::Entity(r) => *r == item.subject,
            Topic::Collection(name) => item.collection.as_deref() == Some(name.as_str()),
            Topic::Project(key) => item.is_projects_event() && *key == item.subject_id.to_string(),
            _ => false,
        });
        if !subs.is_empty() {
            d.frames.push(QueuedFrame::change(Arc::clone(item), subs));
        }
    }
    d
}

fn link_frames(item: &Arc<FeedItem>, view: &ConnView<'_>, d: &mut Derived) {
    let visible = visible(view, item, Visible::Content);
    let is_endpoint = |r: &Ref| *r == item.subject || item.other_ref.as_ref() == Some(r);
    let collection_of_endpoint = |name: &str| {
        item.collection.as_deref() == Some(name) || item.other_collection.as_deref() == Some(name)
    };
    let link_subs = subs_where(view, |t| matches!(t, Topic::Links(r) if is_endpoint(r)));
    let mut named = subs_where(
        view,
        |t| matches!(t, Topic::Collection(name) if collection_of_endpoint(name)),
    );
    if !visible {
        named.extend(link_subs.iter().cloned());
        named.sort_unstable();
        named.dedup();
    }
    if !named.is_empty() {
        d.frames
            .push(QueuedFrame::resync(Some(named), ResyncReason::GraphChanged));
    }
    if visible && !link_subs.is_empty() {
        d.frames
            .push(QueuedFrame::change(Arc::clone(item), link_subs));
    }
}

/// The ids of the connection's subscriptions whose topic satisfies `pred`, sorted.
fn subs_where(view: &ConnView<'_>, pred: impl Fn(&Topic) -> bool) -> Vec<String> {
    let mut ids: Vec<String> = view
        .subs
        .iter()
        .filter(|(_, t)| pred(t))
        .map(|(id, _)| id.clone())
        .collect();
    ids.sort_unstable();
    ids
}

/// Whether the viewer may see the item at `level`: under its own snapshot and, for each ref it
/// names that has a newer known ACL, under that ACL too.
fn visible(view: &ConnView<'_>, item: &FeedItem, level: Visible) -> bool {
    if !can_see_inputs(view.principal, &item.vis, level) {
        return false;
    }
    let Some(overrides) = view.acl_overrides else {
        return true;
    };
    std::iter::once(&item.subject)
        .chain(item.other_ref.as_ref())
        .all(|r| {
            overrides
                .get(r)
                .is_none_or(|ov| can_see_inputs(view.principal, ov, level))
        })
}
