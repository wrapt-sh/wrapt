//! The per-connection outbound queue (KR8 plan D12).
//!
//! One queue per connection holds the frames the writer task sends, in order. It is bounded
//! by frames and by bytes of serialized text; a frame that does not fit, or a queue that stays
//! full for too long, is an [`Overflow`], and the owner closes the connection with `4008`
//! (dropping a `change` frame would let a later one advance the client's `feed_seq` past it).
//! The client resumes from its own `feed_seq`.
//!
//! * **Coalescing.** Above half full, a new entity-class `change` frame replaces an older
//!   queued frame of the same ref: the older one is removed, the newer one is appended with
//!   the union of both `subs`. The subscriptions an entity item matches are a function of its
//!   ref, so the newer frame reaches every topic the removed one did, and appending (never
//!   replacing in place) keeps queued `change` frames in `feed_seq` order. Link frames
//!   never coalesce: the topics a link matches depend on its other endpoint.
//! * **Holding.** While a `hello` assembles its replay the queue is in held mode: frames from
//!   the dispatch path go to a held list behind a barrier (counted against the limits) and
//!   [`OutboundQueue::release`] appends the replay frames, then the held ones.
//!   [`OutboundQueue::push_direct`] is for the connection's own frames (`error`, `welcome`,
//!   `pong`), which go to the live queue even while holding.
//! * **Re-judging.** Each `change` and activity `notify` frame keeps the inputs it was judged
//!   with, so [`OutboundQueue::purge_ref`] and [`OutboundQueue::recheck`] can remove frames
//!   after the fact (D9's revocation, D11's principal change).
//!
//! The queue is plain data: the owner locks it, and wakes the writer through
//! [`OutboundQueue::waker`].

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;
use uuid::Uuid;
use wrapt_core::refs::Ref;

use crate::acl::VisInputs;
use crate::feed::FeedItem;
use crate::protocol::{ResyncReason, ServerFrame};

/// The queue limits (`Limits::queue_frames`, `Limits::queue_bytes`,
/// `Timings::full_queue_close`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueLimits {
    /// The most frames queued and held together.
    pub frames: usize,
    /// The most bytes of serialized text queued and held together.
    pub bytes: usize,
    /// How long the queue may stay full before it overflows.
    pub full_close: Duration,
}

impl Default for QueueLimits {
    fn default() -> Self {
        Self {
            frames: 2_000,
            bytes: 1 << 20,
            full_close: Duration::from_secs(10),
        }
    }
}

/// The queue cannot take a frame: the connection is a slow consumer and must be closed with
/// `4008`. Once returned, every later push returns it too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the outbound queue overflowed")]
pub struct Overflow;

/// What a queued frame is, beyond its wire form.
#[derive(Debug, Clone)]
enum Meta {
    /// `welcome`, `error`, `pong`, `reconnect`, ...
    Plain,
    /// A `change` frame, with the item it was built from.
    Change(Arc<FeedItem>),
    /// An activity `notify`, with the entry's subject and the inputs it was judged with.
    Activity { subject: Ref, vis: VisInputs },
    /// A `user:me` `notify`. When it names a ref, `vis` holds the inputs the connection was
    /// judged with; a swap that makes the ref invisible downgrades it to kind-only.
    UserNotify { vis: Option<VisInputs> },
    /// A `resync`.
    Resync,
}

/// A frame waiting to be written: the frame, its serialized text (what the queue counts) and
/// what is needed to judge it again.
#[derive(Debug, Clone)]
pub struct QueuedFrame {
    frame: ServerFrame,
    text: String,
    meta: Meta,
}

impl QueuedFrame {
    fn new(frame: ServerFrame, meta: Meta) -> Self {
        let text = render(&frame);
        Self { frame, text, meta }
    }

    /// A frame the queue never edits or re-judges (`welcome`, `error`, `pong`, `reconnect`).
    #[must_use]
    pub fn plain(frame: ServerFrame) -> Self {
        let meta = match &frame {
            ServerFrame::Resync { .. } => Meta::Resync,
            _ => Meta::Plain,
        };
        let mut f = Self::new(frame, meta);
        f.normalize();
        f
    }

    /// A `change` frame for `item` on the subscriptions `subs`.
    #[must_use]
    pub fn change(item: Arc<FeedItem>, subs: Vec<String>) -> Self {
        let frame = ServerFrame::Change(Box::new(item.change_frame(subs)));
        Self::new(frame, Meta::Change(item))
    }

    /// A `resync`. The subscription ids are sorted and deduplicated so that two frames that
    /// name the same subscriptions are equal.
    #[must_use]
    pub fn resync(subs: Option<Vec<String>>, reason: ResyncReason) -> Self {
        Self::plain(ServerFrame::Resync { subs, reason })
    }

    /// A `notify` on an `activity:*` subscription, judged by the entry's own inputs.
    #[must_use]
    pub fn activity_notify(
        sub: String,
        kind: String,
        subject: Ref,
        id: Option<String>,
        vis: VisInputs,
    ) -> Self {
        let frame = ServerFrame::Notify {
            sub,
            kind,
            reference: Some(subject.to_string()),
            id,
        };
        Self::new(frame, Meta::Activity { subject, vis })
    }

    /// A `notify` on a `user:me` subscription. `vis` is the inputs the named ref was judged
    /// with (`Some` only when `reference` or `id` is present).
    #[must_use]
    pub fn user_notify(
        sub: String,
        kind: String,
        reference: Option<String>,
        id: Option<String>,
        vis: Option<VisInputs>,
    ) -> Self {
        let frame = ServerFrame::Notify {
            sub,
            kind,
            reference,
            id,
        };
        Self::new(frame, Meta::UserNotify { vis })
    }

    fn normalize(&mut self) {
        if let ServerFrame::Resync {
            subs: Some(subs), ..
        } = &mut self.frame
        {
            subs.sort_unstable();
            subs.dedup();
            self.text = render(&self.frame);
        }
    }

    /// The frame.
    #[must_use]
    pub const fn frame(&self) -> &ServerFrame {
        &self.frame
    }

    /// The serialized text the writer sends.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The size the queue counts: the length of [`text`](Self::text).
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.text.len()
    }

    /// For a `change` frame: its position in the feed.
    #[must_use]
    pub fn feed_seq(&self) -> Option<u64> {
        match &self.meta {
            Meta::Change(item) => Some(item.feed_seq),
            _ => None,
        }
    }

    /// For a `change` frame: the item it was built from.
    #[must_use]
    pub fn item(&self) -> Option<&Arc<FeedItem>> {
        match &self.meta {
            Meta::Change(item) => Some(item),
            _ => None,
        }
    }

    /// The item of an entity-class `change` frame (anything but `graph.link.*`).
    pub(crate) fn entity_item(&self) -> Option<&Arc<FeedItem>> {
        self.item().filter(|item| !item.is_link())
    }

    /// The inputs the frame was judged with (`change` and activity `notify` frames).
    #[must_use]
    pub fn vis(&self) -> Option<&VisInputs> {
        match &self.meta {
            Meta::Change(item) => Some(&item.vis),
            Meta::Activity { vis, .. } => Some(vis),
            _ => None,
        }
    }

    /// The refs the frame names, for purging: a `change`'s subject and `other_ref`, an
    /// activity `notify`'s subject. The related entities of an activity `notify` are known by
    /// id only; see [`names_entity`](Self::names_entity).
    pub fn refs(&self) -> impl Iterator<Item = &Ref> {
        let (a, b) = match &self.meta {
            Meta::Change(item) => (Some(&item.subject), item.other_ref.as_ref()),
            Meta::Activity { subject, .. } => (Some(subject), None),
            _ => (None, None),
        };
        a.into_iter().chain(b)
    }

    /// Whether the frame is about the entity `reference` with id `id`: it names the ref (see
    /// [`refs`](Self::refs)) or, for an activity `notify`, the id is its subject's or one of
    /// its related entities'.
    pub(crate) fn names_entity(&self, reference: &Ref, id: Uuid) -> bool {
        self.refs().any(|r| r == reference)
            || matches!(&self.meta, Meta::Activity { vis, .. }
                if vis.id == Some(id) || vis.related.iter().any(|e| e.id == id))
    }

    /// Whether the frame is a `change` or any `notify`: what a feed gap purges.
    fn is_change_or_notify(&self) -> bool {
        matches!(
            self.meta,
            Meta::Change(_) | Meta::Activity { .. } | Meta::UserNotify { .. }
        )
    }

    /// Strips the ref and id from a `user:me` `notify`.
    fn downgrade_user_notify(&mut self) {
        if let ServerFrame::Notify { reference, id, .. } = &mut self.frame {
            *reference = None;
            *id = None;
        }
        self.meta = Meta::UserNotify { vis: None };
        self.text = render(&self.frame);
    }

    /// Removes `id` from the frame's subscriptions. [`Edit::Empty`] when nothing is left.
    fn remove_sub(&mut self, id: &str) -> Edit {
        let changed = match &mut self.frame {
            ServerFrame::Change(c) => remove_id(&mut c.subs, id).map(|left| left == 0),
            ServerFrame::Resync {
                subs: Some(subs), ..
            } => remove_id(subs, id).map(|left| left == 0),
            ServerFrame::Notify { sub, .. }
            | ServerFrame::Chunk { sub, .. }
            | ServerFrame::Gap { sub, .. }
                if sub == id =>
            {
                Some(true)
            }
            _ => None,
        };
        match changed {
            None => Edit::Unchanged,
            Some(true) => Edit::Empty,
            Some(false) => {
                self.text = render(&self.frame);
                Edit::Changed
            }
        }
    }
}

enum Edit {
    Unchanged,
    Changed,
    Empty,
}

/// Removes `id`; the number of ids left when something was removed.
fn remove_id(ids: &mut Vec<String>, id: &str) -> Option<usize> {
    let before = ids.len();
    ids.retain(|s| s != id);
    (ids.len() != before).then_some(ids.len())
}

fn render(frame: &ServerFrame) -> String {
    serde_json::to_string(frame).unwrap_or_default()
}

/// The frames of a replay, coalesced by D12's rule without regard to how full the queue is:
/// of the entity-class `change` frames of one ref only the newest remains (unless its version
/// is lower than the older one's, then both stay), carrying the union of their `subs`, and it
/// stays in `feed_seq` position. Everything else keeps its order.
#[must_use]
pub fn coalesce_replay(frames: Vec<QueuedFrame>) -> Vec<QueuedFrame> {
    let mut out: Vec<QueuedFrame> = Vec::with_capacity(frames.len());
    for frame in frames {
        match merge_target(out.iter(), &frame) {
            Some(index) => {
                let older = out.remove(index);
                out.push(merged(older, frame));
            }
            None => out.push(frame),
        }
    }
    out
}

/// The index of the latest queued entity frame the new entity frame may replace: the latest
/// one of the same ref, provided the new frame's version is not lower.
fn merge_target<'a>(
    list: impl DoubleEndedIterator<Item = &'a QueuedFrame> + ExactSizeIterator,
    frame: &QueuedFrame,
) -> Option<usize> {
    let item = frame.entity_item()?;
    list.enumerate()
        .rev()
        .find(|(_, f)| {
            f.entity_item()
                .is_some_and(|older| older.subject == item.subject)
        })
        // ADR-0006 lets versions of one subject arrive out of `feed_seq` order: a frame whose
        // version is lower than the older one's (or missing where the older has one) would
        // discard the highest version, so both stay.
        .filter(|(_, f)| {
            f.entity_item()
                .is_some_and(|older| item.version >= older.version)
        })
        .map(|(i, _)| i)
}

/// `newer` with the union of both frames' subscriptions.
fn merged(older: QueuedFrame, mut newer: QueuedFrame) -> QueuedFrame {
    if let (ServerFrame::Change(old), ServerFrame::Change(new)) = (older.frame, &mut newer.frame) {
        new.subs.extend(old.subs);
        new.subs.sort_unstable();
        new.subs.dedup();
        newer.text = render(&newer.frame);
    }
    newer
}

/// A connection's outbound queue. See the module documentation.
#[derive(Debug)]
pub struct OutboundQueue {
    limits: QueueLimits,
    main: VecDeque<QueuedFrame>,
    held: VecDeque<QueuedFrame>,
    holding: bool,
    main_bytes: usize,
    held_bytes: usize,
    full_since: Option<Instant>,
    overflowed: bool,
    waker: Arc<Notify>,
}

impl OutboundQueue {
    /// An empty queue.
    #[must_use]
    pub fn new(limits: QueueLimits) -> Self {
        Self {
            limits,
            main: VecDeque::new(),
            held: VecDeque::new(),
            holding: false,
            main_bytes: 0,
            held_bytes: 0,
            full_since: None,
            overflowed: false,
            waker: Arc::new(Notify::new()),
        }
    }

    /// The waker the writer task awaits: a permit is stored on every push to the live queue.
    #[must_use]
    pub fn waker(&self) -> Arc<Notify> {
        Arc::clone(&self.waker)
    }

    /// The number of frames queued and held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.main.len() + self.held.len()
    }

    /// Whether the queue holds at most half of its frame limit and of its byte limit. Replays
    /// push only while this holds, and a push coalesces only when it does not.
    #[must_use]
    pub fn at_most_half(&self) -> bool {
        self.len() * 2 <= self.limits.frames && self.bytes() * 2 <= self.limits.bytes
    }

    /// Whether nothing is queued or held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The number of frames the writer can pop.
    #[must_use]
    pub fn queued_len(&self) -> usize {
        self.main.len()
    }

    /// The number of frames held behind the barrier.
    #[must_use]
    pub fn held_len(&self) -> usize {
        self.held.len()
    }

    /// The bytes of text queued and held.
    #[must_use]
    pub const fn bytes(&self) -> usize {
        self.main_bytes + self.held_bytes
    }

    /// Whether the queue is in held mode.
    #[must_use]
    pub const fn is_holding(&self) -> bool {
        self.holding
    }

    /// Whether a push has overflowed the queue.
    #[must_use]
    pub const fn is_overflowed(&self) -> bool {
        self.overflowed
    }

    /// Enters held mode: [`push`](Self::push) goes to the held list until
    /// [`release`](Self::release).
    pub const fn hold(&mut self) {
        self.holding = true;
    }

    /// Queues a frame from the dispatch path: behind the barrier while holding, else live.
    ///
    /// # Errors
    /// [`Overflow`] when the frame does not fit, or the queue has been full for too long.
    pub fn push(&mut self, frame: QueuedFrame, now: Instant) -> Result<(), Overflow> {
        self.push_to(self.holding, frame, now)
    }

    /// Queues one of the connection's own frames on the live queue, even while holding.
    ///
    /// # Errors
    /// [`Overflow`], as for [`push`](Self::push).
    pub fn push_direct(&mut self, frame: QueuedFrame, now: Instant) -> Result<(), Overflow> {
        self.push_to(false, frame, now)
    }

    fn push_to(
        &mut self,
        held: bool,
        mut frame: QueuedFrame,
        now: Instant,
    ) -> Result<(), Overflow> {
        self.tick(now)?;
        if matches!(frame.meta, Meta::Resync) && self.has_resync(&frame) {
            return Ok(());
        }
        let above_half = !self.at_most_half();
        let list = if held { &self.held } else { &self.main };
        let target = if above_half {
            merge_target(list.iter(), &frame)
        } else {
            None
        };
        let freed_bytes = target.map_or(0, |i| list[i].bytes());
        let freed_frames = usize::from(target.is_some());
        if self.len() - freed_frames + 1 > self.limits.frames
            || self.bytes() - freed_bytes + frame.bytes() > self.limits.bytes
        {
            self.overflowed = true;
            return Err(Overflow);
        }
        if let Some(index) = target {
            let list = if held { &mut self.held } else { &mut self.main };
            if let Some(older) = list.remove(index) {
                if held {
                    self.held_bytes -= older.bytes();
                } else {
                    self.main_bytes -= older.bytes();
                }
                frame = merged(older, frame);
            }
        }
        if held {
            self.held_bytes += frame.bytes();
            self.held.push_back(frame);
        } else {
            self.main_bytes += frame.bytes();
            self.main.push_back(frame);
            self.waker.notify_one();
        }
        self.update_full(now);
        Ok(())
    }

    fn has_resync(&self, frame: &QueuedFrame) -> bool {
        self.main
            .iter()
            .chain(self.held.iter())
            .any(|f| matches!(f.meta, Meta::Resync) && f.frame == frame.frame)
    }

    fn is_full(&self) -> bool {
        self.len() >= self.limits.frames || self.bytes() >= self.limits.bytes
    }

    fn update_full(&mut self, now: Instant) {
        if self.is_full() {
            self.full_since.get_or_insert(now);
        } else {
            self.full_since = None;
        }
    }

    /// Checks the full-queue timer.
    ///
    /// # Errors
    /// [`Overflow`] when the queue has been full for longer than
    /// [`QueueLimits::full_close`].
    pub fn tick(&mut self, now: Instant) -> Result<(), Overflow> {
        if self.overflowed {
            return Err(Overflow);
        }
        if let Some(since) = self.full_since
            && now.saturating_duration_since(since) > self.limits.full_close
        {
            self.overflowed = true;
            return Err(Overflow);
        }
        Ok(())
    }

    /// The next frame to write, if any. Held frames are not poppable.
    pub fn pop(&mut self) -> Option<QueuedFrame> {
        let frame = self.main.pop_front()?;
        self.main_bytes -= frame.bytes();
        if !self.is_full() {
            self.full_since = None;
        }
        Some(frame)
    }

    /// Leaves held mode: appends `replay`, then the held frames, to the live queue.
    ///
    /// # Errors
    /// [`Overflow`] when they do not fit.
    pub fn release(&mut self, replay: Vec<QueuedFrame>, now: Instant) -> Result<(), Overflow> {
        self.holding = false;
        let held = std::mem::take(&mut self.held);
        self.held_bytes = 0;
        for frame in replay.into_iter().chain(held) {
            self.push_to(false, frame, now)?;
        }
        Ok(())
    }

    /// Removes every queued and held frame for which `keep` returns `false`; `keep` may edit
    /// the frame. Recomputes the byte counts.
    fn retain_frames(&mut self, mut keep: impl FnMut(&mut QueuedFrame) -> bool) -> usize {
        let before = self.len();
        self.main.retain_mut(&mut keep);
        self.held.retain_mut(&mut keep);
        self.main_bytes = self.main.iter().map(QueuedFrame::bytes).sum();
        self.held_bytes = self.held.iter().map(QueuedFrame::bytes).sum();
        if !self.is_full() {
            self.full_since = None;
        }
        before - self.len()
    }

    /// Removes the queued and held `change` and activity `notify` frames that name `reference`
    /// as their ref or `other_ref`. Returns how many were removed.
    pub fn purge_ref(&mut self, reference: &Ref) -> usize {
        self.retain_frames(|f| !f.refs().any(|r| r == reference))
    }

    /// Removes the frames [`purge_ref`](Self::purge_ref) removes and also the activity `notify`
    /// frames that name the entity by id as a related entity (an `acl_changed` that hides
    /// `reference`, whose id is `id`). Returns how many were removed.
    pub fn purge_entity(&mut self, reference: &Ref, id: Uuid) -> usize {
        self.retain_frames(|f| !f.names_entity(reference, id))
    }

    /// Removes every queued and held `change` and `notify` frame (a feed gap, D7). Returns how
    /// many were removed.
    pub fn purge_changes_and_notifies(&mut self) -> usize {
        self.retain_frames(|f| !f.is_change_or_notify())
    }

    /// Removes the queued and held `change` and activity `notify` frames whose inputs `keep`
    /// refuses. A `user:me` `notify` naming a ref that `keep` refuses is not removed but
    /// downgraded to kind-only. Returns how many frames were removed.
    pub fn recheck(&mut self, mut keep: impl FnMut(&VisInputs) -> bool) -> usize {
        self.retain_frames(|f| {
            if let Meta::UserNotify { vis: Some(vis) } = &f.meta {
                if !keep(vis) {
                    f.downgrade_user_notify();
                }
                return true;
            }
            f.vis().is_none_or(&mut keep)
        })
    }

    /// Removes the subscription `id` from every queued and held frame, and the frames left
    /// without subscriptions. Returns how many frames were removed.
    pub fn drop_sub(&mut self, id: &str) -> usize {
        self.retain_frames(|f| !matches!(f.remove_sub(id), Edit::Empty))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::str::FromStr;
    use std::sync::Arc;
    use std::time::Duration;

    use proptest::prelude::*;
    use tokio::time::Instant;
    use wrapt_core::refs::Ref;
    use wrapt_events::AclSnapshot;

    use super::*;
    use crate::acl::VisInputs;
    use crate::feed::FeedItem;
    use crate::feed::testing::{link, update, update_v};
    use crate::protocol::{ErrorCode, ResyncReason, ServerFrame};

    fn limits(frames: usize, bytes: usize) -> QueueLimits {
        QueueLimits {
            frames,
            bytes,
            full_close: Duration::from_secs(10),
        }
    }

    fn big() -> QueueLimits {
        limits(2_000, 1 << 20)
    }

    fn subs(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|s| (*s).to_owned()).collect()
    }

    fn change(item: &Arc<FeedItem>, ids: &[&str]) -> QueuedFrame {
        QueuedFrame::change(Arc::clone(item), subs(ids))
    }

    fn seq(f: &QueuedFrame) -> u64 {
        f.feed_seq().expect("a change frame")
    }

    fn drain(q: &mut OutboundQueue) -> Vec<QueuedFrame> {
        std::iter::from_fn(|| q.pop()).collect()
    }

    fn seqs(frames: &[QueuedFrame]) -> Vec<u64> {
        frames.iter().filter_map(QueuedFrame::feed_seq).collect()
    }

    fn change_subs(f: &QueuedFrame) -> Vec<String> {
        match f.frame() {
            ServerFrame::Change(c) => c.subs.clone(),
            other => panic!("not a change: {other:?}"),
        }
    }

    fn r(s: &str) -> Ref {
        Ref::from_str(s).expect("ref")
    }

    fn resync(ids: Option<&[&str]>, reason: ResyncReason) -> QueuedFrame {
        QueuedFrame::resync(ids.map(subs), reason)
    }

    #[test]
    fn frames_come_out_in_the_order_they_went_in() {
        let now = Instant::now();
        let mut q = OutboundQueue::new(big());
        let a = update(1, "WG-1");
        let b = update(2, "WG-2");
        q.push(change(&a, &["s1"]), now).expect("fits");
        q.push(QueuedFrame::plain(ServerFrame::Pong), now)
            .expect("fits");
        q.push(change(&b, &["s1"]), now).expect("fits");
        assert_eq!(q.len(), 3);
        let out = drain(&mut q);
        assert_eq!(seqs(&out), vec![1, 2]);
        assert!(matches!(out[1].frame(), ServerFrame::Pong));
        assert!(q.is_empty() && q.bytes() == 0);
    }

    #[test]
    fn the_text_is_the_serialized_frame_and_counts_as_bytes() {
        let now = Instant::now();
        let mut q = OutboundQueue::new(big());
        q.push(QueuedFrame::plain(ServerFrame::Pong), now)
            .expect("fits");
        assert_eq!(q.bytes(), r#"{"t":"pong"}"#.len());
        let f = q.pop().expect("one");
        assert_eq!(f.text(), r#"{"t":"pong"}"#);
        assert_eq!(f.bytes(), 12);
        assert_eq!(q.bytes(), 0);
    }

    #[test]
    fn the_frame_limit_overflows() {
        let now = Instant::now();
        let mut q = OutboundQueue::new(limits(3, 1 << 20));
        for n in 1..=3 {
            q.push(change(&update(n, &format!("WG-{n}")), &["s"]), now)
                .expect("fits");
        }
        assert_eq!(
            q.push(change(&update(4, "WG-4"), &["s"]), now),
            Err(Overflow)
        );
        assert!(q.is_overflowed());
        assert_eq!(
            q.push(QueuedFrame::plain(ServerFrame::Pong), now),
            Err(Overflow),
            "overflow is final"
        );
    }

    #[test]
    fn the_byte_limit_overflows() {
        let now = Instant::now();
        let probe = change(&update(1, "WG-1"), &["s"]);
        let one = probe.bytes();
        let mut q = OutboundQueue::new(limits(100, one * 2 + one / 2));
        q.push(probe, now).expect("fits");
        q.push(change(&update(2, "WG-2"), &["s"]), now)
            .expect("fits");
        assert_eq!(
            q.push(change(&update(3, "WG-3"), &["s"]), now),
            Err(Overflow)
        );
    }

    #[test]
    fn at_most_half_is_true_at_exactly_half_and_false_one_above_by_frames_and_by_bytes() {
        let now = Instant::now();
        // frames: limit 4, so two frames are exactly half
        let mut q = OutboundQueue::new(limits(4, 1 << 20));
        assert!(q.at_most_half());
        for n in 1..=2 {
            q.push(change(&update(n, &format!("WG-{n}")), &["s"]), now)
                .expect("fits");
        }
        assert!(q.at_most_half(), "two of four frames");
        q.push(change(&update(3, "WG-3"), &["s"]), now)
            .expect("fits");
        assert!(!q.at_most_half(), "three of four frames");

        // bytes: a limit of twice the size of two frames makes two frames exactly half
        let one = change(&update(1, "WG-1"), &["s"]).bytes();
        let mut q = OutboundQueue::new(limits(100, one * 4));
        q.push(change(&update(1, "WG-1"), &["s"]), now)
            .expect("fits");
        q.push(change(&update(2, "WG-2"), &["s"]), now)
            .expect("fits");
        assert_eq!(q.bytes() * 2, one * 4, "the test assumes equal frame sizes");
        assert!(q.at_most_half(), "exactly half the bytes");
        q.push(change(&update(3, "WG-3"), &["s"]), now)
            .expect("fits");
        assert!(!q.at_most_half(), "above half the bytes");
    }

    #[test]
    fn above_half_an_entity_frame_of_the_same_ref_is_replaced_by_the_newer_one() {
        let now = Instant::now();
        let mut q = OutboundQueue::new(limits(10, 1 << 20));
        // fill past half with other refs
        for n in 1..=6 {
            q.push(change(&update(n, &format!("WG-{}", n + 10)), &["s1"]), now)
                .expect("fits");
        }
        let a = update(7, "WG-1");
        let b = update(8, "WG-1");
        q.push(change(&a, &["s1", "s2"]), now).expect("fits");
        assert_eq!(q.len(), 7);
        q.push(change(&b, &["s2", "s3"]), now).expect("fits");
        assert_eq!(q.len(), 7, "the older frame was removed");
        let out = drain(&mut q);
        assert_eq!(seqs(&out), vec![1, 2, 3, 4, 5, 6, 8]);
        assert_eq!(
            change_subs(&out[6]),
            subs(&["s1", "s2", "s3"]),
            "union of both"
        );
    }

    #[test]
    fn a_lower_version_never_replaces_a_higher_one_in_the_live_queue() {
        let now = Instant::now();
        let mut q = OutboundQueue::new(limits(10, 1 << 20));
        for n in 1..=6 {
            q.push(change(&update(n, &format!("WG-{}", n + 10)), &["s1"]), now)
                .expect("fits");
        }
        q.push(change(&update_v(10, "WG-1", 8), &["s1"]), now)
            .expect("fits");
        q.push(change(&update_v(11, "WG-1", 7), &["s2"]), now)
            .expect("fits");
        let out = drain(&mut q);
        assert_eq!(seqs(&out), vec![1, 2, 3, 4, 5, 6, 10, 11], "both kept");
        assert_eq!(change_subs(&out[6]), subs(&["s1"]));
        assert_eq!(change_subs(&out[7]), subs(&["s2"]));
        // a later, higher version coalesces with the nearest older frame again
        let mut q = OutboundQueue::new(limits(10, 1 << 20));
        for n in 1..=6 {
            q.push(change(&update(n, &format!("WG-{}", n + 10)), &["s1"]), now)
                .expect("fits");
        }
        for (seq, v) in [(10, 8), (11, 7), (12, 9)] {
            q.push(change(&update_v(seq, "WG-1", v), &["s1"]), now)
                .expect("fits");
        }
        assert_eq!(seqs(&drain(&mut q)), vec![1, 2, 3, 4, 5, 6, 10, 12]);
    }

    #[test]
    fn a_replay_keeps_both_frames_when_the_version_regresses() {
        let frames = vec![
            change(&update_v(10, "WG-1", 8), &["s"]),
            change(&update_v(11, "WG-1", 7), &["s"]),
            change(&update_v(12, "WG-2", 1), &["s"]),
            change(&update_v(13, "WG-2", 2), &["s"]),
        ];
        assert_eq!(seqs(&coalesce_replay(frames)), vec![10, 11, 13]);
    }

    #[test]
    fn below_half_nothing_is_coalesced() {
        let now = Instant::now();
        let mut q = OutboundQueue::new(limits(10, 1 << 20));
        q.push(change(&update(1, "WG-1"), &["s1"]), now)
            .expect("fits");
        q.push(change(&update(2, "WG-1"), &["s1"]), now)
            .expect("fits");
        assert_eq!(seqs(&drain(&mut q)), vec![1, 2]);
    }

    fn filled(n: u64, cap: usize) -> OutboundQueue {
        let now = Instant::now();
        let mut q = OutboundQueue::new(limits(cap, 1 << 20));
        for i in 1..=n {
            q.push(change(&update(i, &format!("WG-{}", i + 100)), &["x"]), now)
                .expect("fits");
        }
        q
    }

    #[test]
    fn link_frames_never_coalesce_with_each_other_or_with_an_entity_frame() {
        let now = Instant::now();
        let l1 = link(21, "graph.link.created", "WG-1", "GD-1");
        let l2 = link(22, "graph.link.deleted", "WG-1", "GD-1");
        let e1 = update(23, "WG-1");
        let e2 = update(24, "WG-1");
        // link, link
        let mut q = filled(8, 10);
        q.push(change(&l1, &["l"]), now).expect("fits");
        q.push(change(&l2, &["l"]), now).expect("fits");
        assert_eq!(seqs(&drain(&mut q)), vec![1, 2, 3, 4, 5, 6, 7, 8, 21, 22]);
        // link then entity of the same ref
        let mut q = filled(6, 10);
        q.push(change(&l1, &["l"]), now).expect("fits");
        q.push(change(&e1, &["e"]), now).expect("fits");
        assert_eq!(seqs(&drain(&mut q)), vec![1, 2, 3, 4, 5, 6, 21, 23]);
        // entity then link of the same ref
        let mut q = filled(6, 10);
        q.push(change(&e1, &["e"]), now).expect("fits");
        q.push(change(&l1, &["l"]), now).expect("fits");
        assert_eq!(seqs(&drain(&mut q)), vec![1, 2, 3, 4, 5, 6, 23, 21]);
        // and the entity frames still coalesce around links
        let mut q = filled(6, 10);
        q.push(change(&e1, &["e"]), now).expect("fits");
        q.push(change(&l1, &["l"]), now).expect("fits");
        q.push(change(&e2, &["e"]), now).expect("fits");
        assert_eq!(seqs(&drain(&mut q)), vec![1, 2, 3, 4, 5, 6, 21, 24]);
    }

    #[test]
    fn a_coalescing_push_into_a_full_queue_fits_but_a_new_ref_does_not() {
        let now = Instant::now();
        let mut q = filled(9, 10);
        q.push(change(&update(50, "WG-1"), &["s"]), now)
            .expect("fits");
        assert_eq!(q.len(), 10);
        q.push(change(&update(51, "WG-1"), &["s"]), now)
            .expect("replaces the older frame of WG-1");
        assert_eq!(q.len(), 10);
        assert_eq!(
            q.push(change(&update(52, "WG-2"), &["s"]), now),
            Err(Overflow)
        );
    }

    #[test]
    fn full_for_ten_seconds_overflows_at_the_next_push_or_tick_and_not_before() {
        let t0 = Instant::now();
        let mut q = filled(10, 10);
        // `filled` pushed at its own `now`; refill at t0 so the timer starts there
        let mut q2 = OutboundQueue::new(limits(10, 1 << 20));
        for i in 1..=10 {
            q2.push(change(&update(i, &format!("WG-{}", i + 100)), &["x"]), t0)
                .expect("fits");
        }
        assert_eq!(q2.tick(t0 + Duration::from_secs(9)), Ok(()));
        assert_eq!(
            q2.tick(t0 + Duration::from_secs(10)),
            Ok(()),
            "not longer than 10 s yet"
        );
        assert_eq!(q2.tick(t0 + Duration::from_millis(10_001)), Err(Overflow));
        assert!(q2.is_overflowed());
        // at the next push: a coalescing push would fit, the timer decides
        let mut q3 = OutboundQueue::new(limits(10, 1 << 20));
        for i in 1..=9 {
            q3.push(change(&update(i, &format!("WG-{}", i + 100)), &["x"]), t0)
                .expect("fits");
        }
        q3.push(change(&update(20, "WG-1"), &["x"]), t0)
            .expect("fits");
        assert_eq!(
            q3.push(
                change(&update(21, "WG-1"), &["x"]),
                t0 + Duration::from_secs(5)
            ),
            Ok(())
        );
        assert_eq!(
            q3.push(
                change(&update(22, "WG-1"), &["x"]),
                t0 + Duration::from_secs(11)
            ),
            Err(Overflow)
        );
        // draining below full resets the timer
        let _ = q.pop();
        assert_eq!(q.tick(Instant::now() + Duration::from_secs(60)), Ok(()));
    }

    #[test]
    fn held_mode_buffers_behind_a_barrier_and_releases_replay_then_held() {
        let now = Instant::now();
        let mut q = OutboundQueue::new(big());
        q.hold();
        assert!(q.is_holding());
        q.push_direct(QueuedFrame::plain(ServerFrame::Pong), now)
            .expect("fits");
        q.push(change(&update(10, "WG-1"), &["s"]), now)
            .expect("held");
        q.push(change(&update(11, "WG-2"), &["s"]), now)
            .expect("held");
        assert_eq!(q.queued_len(), 1);
        assert_eq!(q.held_len(), 2);
        assert_eq!(q.len(), 3, "held frames count against the limit");
        assert!(q.bytes() > 12);
        assert!(matches!(
            q.pop().expect("direct").frame(),
            ServerFrame::Pong
        ));
        assert!(q.pop().is_none(), "held frames are not poppable");
        let replay = vec![
            change(&update(5, "WG-1"), &["s"]),
            change(&update(6, "WG-2"), &["s"]),
        ];
        q.release(replay, now).expect("fits");
        assert!(!q.is_holding());
        assert_eq!(seqs(&drain(&mut q)), vec![5, 6, 10, 11]);
        q.push(change(&update(12, "WG-3"), &["s"]), now)
            .expect("live");
        assert_eq!(q.queued_len(), 1);
    }

    #[test]
    fn held_frames_count_against_the_limits() {
        let now = Instant::now();
        let mut q = OutboundQueue::new(limits(3, 1 << 20));
        q.hold();
        for n in 1..=3 {
            q.push(change(&update(n, &format!("WG-{n}")), &["s"]), now)
                .expect("held");
        }
        assert_eq!(
            q.push(change(&update(4, "WG-4"), &["s"]), now),
            Err(Overflow)
        );
    }

    #[test]
    fn release_overflows_when_replay_and_held_do_not_fit() {
        let now = Instant::now();
        let mut q = OutboundQueue::new(limits(3, 1 << 20));
        q.hold();
        q.push(change(&update(10, "WG-1"), &["s"]), now)
            .expect("held");
        q.push(change(&update(11, "WG-2"), &["s"]), now)
            .expect("held");
        let replay = vec![
            change(&update(5, "WG-3"), &["s"]),
            change(&update(6, "WG-4"), &["s"]),
        ];
        assert_eq!(q.release(replay, now), Err(Overflow));
    }

    #[test]
    fn purge_ref_removes_queued_and_held_frames_naming_the_ref() {
        let now = Instant::now();
        let mut q = OutboundQueue::new(big());
        q.push(change(&update(1, "WG-1"), &["s"]), now)
            .expect("fits");
        q.push(change(&update(2, "WG-2"), &["s"]), now)
            .expect("fits");
        q.push(
            change(&link(3, "graph.link.created", "WG-2", "WG-1"), &["l"]),
            now,
        )
        .expect("fits");
        q.push(
            change(&link(4, "graph.link.created", "WG-3", "GD-1"), &["l"]),
            now,
        )
        .expect("fits");
        let vis = VisInputs::new(AclSnapshot::org(), "tasks");
        q.push(
            QueuedFrame::activity_notify(
                "a1".into(),
                "activity.entry.created".into(),
                r("WG-1"),
                Some("e1".into()),
                vis.clone(),
            ),
            now,
        )
        .expect("fits");
        q.push(
            QueuedFrame::user_notify(
                "u1".into(),
                "inbox.item.created".into(),
                Some("WG-1".into()),
                None,
                None,
            ),
            now,
        )
        .expect("fits");
        q.push(resync(None, ResyncReason::GraphChanged), now)
            .expect("fits");
        q.hold();
        q.push(change(&update(5, "WG-1"), &["s"]), now)
            .expect("held");
        q.push(change(&update(6, "WG-9"), &["s"]), now)
            .expect("held");
        let before = q.bytes();
        assert_eq!(
            q.purge_ref(&r("WG-1")),
            4,
            "update, link as other_ref, activity, held update"
        );
        assert!(q.bytes() < before);
        q.release(vec![], now).expect("fits");
        let out = drain(&mut q);
        assert_eq!(seqs(&out), vec![2, 4, 6]);
        assert_eq!(out.len(), 5, "the user notice and the resync stay");
    }

    #[test]
    fn recheck_removes_frames_whose_inputs_the_predicate_refuses() {
        let now = Instant::now();
        let mut q = OutboundQueue::new(big());
        let restricted = AclSnapshot::restricted(vec![uuid::Uuid::from_u128(1)]);
        let hidden = crate::feed::testing::item_with(
            &crate::registry::fixtures::registry(),
            2,
            "fx.widget.updated",
            "WG-2",
            serde_json::Value::Null,
            restricted.clone(),
        );
        q.push(change(&update(1, "WG-1"), &["s"]), now)
            .expect("fits");
        q.push(change(&hidden, &["s"]), now).expect("fits");
        q.push(
            QueuedFrame::activity_notify(
                "a".into(),
                "activity.entry.created".into(),
                r("WG-1"),
                None,
                VisInputs::new(restricted.clone(), "tasks"),
            ),
            now,
        )
        .expect("fits");
        q.push(
            QueuedFrame::activity_notify(
                "a".into(),
                "activity.entry.created".into(),
                r("WG-1"),
                None,
                VisInputs::new(AclSnapshot::org(), "tasks"),
            ),
            now,
        )
        .expect("fits");
        q.push(
            QueuedFrame::user_notify("u".into(), "k".into(), None, None, None),
            now,
        )
        .expect("fits");
        q.push(resync(None, ResyncReason::GraphChanged), now)
            .expect("fits");
        q.hold();
        q.push(change(&hidden, &["s"]), now).expect("held");
        q.push(change(&update(3, "WG-3"), &["s"]), now)
            .expect("held");
        let removed = q.recheck(|v| v.acl.visibility != wrapt_events::Visibility::Restricted);
        assert_eq!(
            removed, 3,
            "a queued change, a queued activity notice, a held change"
        );
        q.release(vec![], now).expect("fits");
        let out = drain(&mut q);
        assert_eq!(out.len(), 5);
        assert_eq!(seqs(&out), vec![1, 3]);
    }

    #[test]
    fn drop_sub_edits_frames_and_removes_the_ones_left_empty() {
        let now = Instant::now();
        let mut q = OutboundQueue::new(big());
        q.push(change(&update(1, "WG-1"), &["s1", "s2"]), now)
            .expect("fits");
        q.push(change(&update(2, "WG-2"), &["s1"]), now)
            .expect("fits");
        q.push(
            QueuedFrame::user_notify("s1".into(), "k".into(), None, None, None),
            now,
        )
        .expect("fits");
        q.push(resync(Some(&["s1", "s3"]), ResyncReason::GraphChanged), now)
            .expect("fits");
        q.push(resync(Some(&["s1"]), ResyncReason::AclChanged), now)
            .expect("fits");
        q.push(resync(None, ResyncReason::GraphChanged), now)
            .expect("fits");
        q.push(
            QueuedFrame::plain(ServerFrame::Error {
                sub: Some("s1".into()),
                code: ErrorCode::Forbidden,
                message: None,
            }),
            now,
        )
        .expect("fits");
        let before = q.bytes();
        assert_eq!(q.drop_sub("s1"), 3);
        assert!(q.bytes() < before);
        let out = drain(&mut q);
        assert_eq!(out.len(), 4);
        assert_eq!(change_subs(&out[0]), subs(&["s2"]));
        assert_eq!(
            out[0].text().matches("s1").count(),
            0,
            "re-serialized: {}",
            out[0].text()
        );
        assert!(matches!(
            out[1].frame(),
            ServerFrame::Resync { subs: Some(s), .. } if s == &subs(&["s3"])
        ));
        assert!(matches!(
            out[2].frame(),
            ServerFrame::Resync { subs: None, .. }
        ));
        assert!(
            matches!(out[3].frame(), ServerFrame::Error { .. }),
            "an error stays"
        );
    }

    #[test]
    fn an_identical_queued_resync_is_not_queued_twice() {
        let now = Instant::now();
        let mut q = OutboundQueue::new(big());
        q.push(resync(None, ResyncReason::GraphChanged), now)
            .expect("fits");
        q.push(resync(None, ResyncReason::GraphChanged), now)
            .expect("deduped");
        q.push(resync(Some(&["b", "a"]), ResyncReason::GraphChanged), now)
            .expect("fits");
        q.push(resync(Some(&["a", "b"]), ResyncReason::GraphChanged), now)
            .expect("deduped");
        q.push(resync(Some(&["a", "b"]), ResyncReason::AclChanged), now)
            .expect("different reason");
        q.hold();
        q.push(resync(None, ResyncReason::GraphChanged), now)
            .expect("deduped against the queue");
        q.push(resync(None, ResyncReason::NotifyLost), now)
            .expect("held");
        q.push(resync(None, ResyncReason::NotifyLost), now)
            .expect("deduped in held");
        assert_eq!(q.len(), 4);
        // once popped, an identical one is queued again
        let _ = q.pop();
        q.push(resync(None, ResyncReason::GraphChanged), now)
            .expect("held again");
        assert_eq!(q.len(), 4);
    }

    #[test]
    fn purging_changes_and_notifies_leaves_everything_else() {
        let now = Instant::now();
        let mut q = OutboundQueue::new(big());
        q.push(change(&update(1, "WG-1"), &["s"]), now)
            .expect("fits");
        q.push(
            QueuedFrame::user_notify("u".into(), "k".into(), None, None, None),
            now,
        )
        .expect("fits");
        q.push(resync(None, ResyncReason::GraphChanged), now)
            .expect("fits");
        q.push(QueuedFrame::plain(ServerFrame::Pong), now)
            .expect("fits");
        q.hold();
        q.push(change(&update(2, "WG-1"), &["s"]), now)
            .expect("held");
        assert_eq!(q.purge_changes_and_notifies(), 3);
        q.release(vec![], now).expect("fits");
        assert_eq!(drain(&mut q).len(), 2);
    }

    #[tokio::test]
    async fn pushing_to_the_live_queue_wakes_the_writer() {
        let now = Instant::now();
        let mut q = OutboundQueue::new(big());
        let waker = q.waker();
        q.push(QueuedFrame::plain(ServerFrame::Pong), now)
            .expect("fits");
        tokio::time::timeout(Duration::from_secs(1), waker.notified())
            .await
            .expect("a permit was stored by the push");
    }

    // ---- properties -------------------------------------------------------------------------

    /// What a generated item is: a ref index, a class and, for links, the other endpoint.
    #[derive(Debug, Clone)]
    struct Spec {
        r: usize,
        link: bool,
        other: usize,
        sub_mask: u8,
        ver: u64,
    }

    fn spec() -> impl Strategy<Value = Spec> {
        (
            0usize..5,
            prop::bool::weighted(0.3),
            0usize..5,
            1u8..8,
            1u64..6,
        )
            .prop_map(|(r, link, other, sub_mask, ver)| Spec {
                r,
                link,
                other,
                sub_mask,
                ver,
            })
    }

    fn ref_name(i: usize) -> String {
        if i < 3 {
            format!("WG-{}", i + 1)
        } else {
            format!("GD-{}", i - 2)
        }
    }

    fn coll(i: usize) -> &'static str {
        if i < 3 { "cw" } else { "cg" }
    }

    fn build(specs: &[Spec], by_ref: bool) -> Vec<(Arc<FeedItem>, Vec<String>, Spec)> {
        specs
            .iter()
            .enumerate()
            .map(|(n, s)| {
                let seq = n as u64 + 1;
                if s.link {
                    let it = link(
                        seq,
                        "graph.link.created",
                        &ref_name(s.r),
                        &ref_name(s.other),
                    );
                    let ids: BTreeSet<String> =
                        [format!("l{}", s.r), format!("l{}", s.other)].into();
                    (it, ids.into_iter().collect(), s.clone())
                } else {
                    let it = update_v(seq, &ref_name(s.r), s.ver);
                    let ids: Vec<String> = if by_ref {
                        let mut v = vec![format!("e{}", s.r), coll(s.r).to_owned()];
                        v.sort();
                        v
                    } else {
                        ["p", "q", "r"]
                            .iter()
                            .enumerate()
                            .filter(|(b, _)| s.sub_mask & (1 << b) != 0)
                            .map(|(_, n)| (*n).to_owned())
                            .collect()
                    };
                    (it, ids, s.clone())
                }
            })
            .collect()
    }

    fn push_all(items: &[(Arc<FeedItem>, Vec<String>, Spec)]) -> Vec<QueuedFrame> {
        let now = Instant::now();
        let mut q = OutboundQueue::new(limits(60, 1 << 20));
        for (it, ids, _) in items {
            q.push(QueuedFrame::change(Arc::clone(it), ids.clone()), now)
                .expect("the queue is large enough");
        }
        drain(&mut q)
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        #[test]
        fn popped_feed_seqs_increase_links_survive_and_coalescing_keeps_every_sub(
            specs in prop::collection::vec(spec(), 1..40)
        ) {
            let items = build(&specs, false);
            let popped = push_all(&items);
            let ps = seqs(&popped);
            prop_assert!(ps.windows(2).all(|w| w[0] < w[1]), "increasing: {:?}", ps);
            // every link frame pushed is popped, unchanged
            let popped_by_seq: BTreeMap<u64, &QueuedFrame> =
                popped.iter().map(|f| (seq(f), f)).collect();
            for (it, ids, s) in &items {
                if s.link {
                    let f = popped_by_seq.get(&it.feed_seq);
                    prop_assert!(f.is_some(), "link {} lost", it.feed_seq);
                    prop_assert_eq!(&change_subs(f.expect("checked")), ids);
                }
            }
            // for every ref the last popped entity frame is the newest, and every sub id of every
            // entity item is carried by a popped entity frame of that ref that is not older
            let mut newest: BTreeMap<usize, u64> = BTreeMap::new();
            for (it, _, s) in &items {
                if !s.link {
                    newest.insert(s.r, it.feed_seq);
                }
            }
            for (rf, want) in &newest {
                let last = popped.iter().rfind(|f| {
                    f.entity_item()
                        .is_some_and(|i| i.subject_text == ref_name(*rf))
                });
                prop_assert_eq!(last.map(seq), Some(*want));
            }
            // the highest version of every ref is delivered (ADR-0006: versions of one subject
            // may arrive out of feed_seq order)
            let mut highest: BTreeMap<usize, u64> = BTreeMap::new();
            for (_, _, s) in &items {
                if !s.link {
                    let v = highest.entry(s.r).or_insert(0);
                    *v = (*v).max(s.ver);
                }
            }
            for (rf, want) in &highest {
                let got = popped
                    .iter()
                    .filter_map(|f| f.entity_item())
                    .filter(|i| i.subject_text == ref_name(*rf))
                    .filter_map(|i| i.version)
                    .max();
                prop_assert_eq!(got, Some(*want), "highest version of ref {}", rf);
            }
            for (it, ids, s) in &items {
                if s.link { continue; }
                for id in ids {
                    let carried = popped.iter().any(|f| {
                        f.entity_item().is_some_and(|i| i.subject_text == ref_name(s.r) && i.feed_seq >= it.feed_seq)
                            && change_subs(f).contains(id)
                    });
                    prop_assert!(carried, "sub {} of item {} was lost", id, it.feed_seq);
                }
            }
        }

        #[test]
        fn resuming_between_coalesced_frames_reaches_every_topic(
            specs in prop::collection::vec(spec(), 1..40)
        ) {
            // the subs of an item are a function of its ref (the model of D9's matching)
            let items = build(&specs, true);
            let popped = push_all(&items);
            let all_topics: BTreeSet<String> =
                items.iter().flat_map(|(_, ids, _)| ids.iter().cloned()).collect();
            for k in 0..=popped.len() {
                let last = if k == 0 { 0 } else { seq(&popped[k - 1]) };
                let mut reached: BTreeSet<String> = popped[..k]
                    .iter()
                    .flat_map(change_subs)
                    .collect();
                // a replay from `last` produces every item above it
                for (it, ids, _) in &items {
                    if it.feed_seq > last {
                        reached.extend(ids.iter().cloned());
                    }
                }
                prop_assert_eq!(&reached, &all_topics, "prefix {}, resume from {}", k, last);
            }
        }
    }
}
