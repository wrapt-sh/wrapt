//! Resume after `hello` (KR8 plan D8): what a reconnecting client missed.
//!
//! [`Replayer::finish_hello`] runs on the connection's task right after
//! [`WsHub::register_hello`](crate::hub::WsHub::register_hello) returned the position `P`, with
//! the connection holding. For a resume point `R`:
//!
//! * `R >= P`: nothing to replay (`R` above the feed's head is `resync resume_invalid`);
//! * otherwise the items of `(R, P]` come from the ring when it covers `R`
//!   (`R >= max(base, max_missing)`), else the database part `(R, base]` is read in pages and
//!   must contain exactly `base - R` events (so any removed row, rolled-back gap or undecodable
//!   row is noticed), followed by the ring part `(base, P]`. If the ring evicted past `base`
//!   while the database was read, the next segment is read from the database too, under the
//!   same counting rule and the same overall limit;
//! * the items are turned into frames exactly as live delivery does, with the ACL changes
//!   folded (see `derive`): the latest `acl_changed` snapshot per ref is the override, earlier
//!   ones of the same ref produce nothing;
//! * the frames are coalesced; if they do not fit in half the outbound queue the replay is
//!   replaced by `resync resume_too_old`.
//!
//! All database work happens outside the hub lock; the frames are handed to
//! [`WsHub::finish_replay`](crate::hub::WsHub::finish_replay) in one step, which re-judges them
//! against anything the hub dispatched in the meantime.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use wrapt_core::Ctx;
use wrapt_core::refs::Ref;
use wrapt_core::time::Clock;
use wrapt_db::Db;
use wrapt_events::EventsError;
use wrapt_events::feed::{self, Payloads};

use crate::acl::VisInputs;
use crate::config::RealtimeConfig;
use crate::derive::{ConnView, derive_frames};
use crate::error::HubError;
use crate::feed::FeedItem;
use crate::hub::{ConnId, SubId, WsHub};
use crate::outbound::{QueuedFrame, coalesce_replay};
use crate::protocol::ResyncReason;
use crate::tailer::{SharedRing, lock_ring};
use crate::topic::Topic;

/// Events per database page.
const PAGE: usize = 500;

/// What a resume did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayOutcome {
    /// The `hello` had no resume point.
    NoResume,
    /// The client is at or ahead of this instance's position: nothing to replay.
    NothingToReplay,
    /// The missed items were turned into this many frames.
    Replayed(usize),
    /// The client must refetch: an unscoped `resync` with this reason was queued.
    Resync(ResyncReason),
}

/// Why a resume could not be completed.
#[derive(Debug, thiserror::Error)]
pub enum ReplayError {
    /// A database failure (transient: the connection closes with `1013`).
    #[error(transparent)]
    Db(#[from] EventsError),
    /// The hub refused (the connection is gone, or its queue overflowed: `4008`).
    #[error(transparent)]
    Hub(#[from] HubError),
}

#[cfg(feature = "testing")]
/// A test hook: called with a page number or 0, awaited by the replay.
pub type Hook = Arc<dyn Fn(usize) -> futures_util::future::BoxFuture<'static, ()> + Send + Sync>;

struct Inner {
    db: Db,
    hub: Arc<WsHub>,
    ring: SharedRing,
    cx: Ctx,
    db_events: usize,
    queue_frames: usize,
    queue_bytes: usize,
    page: AtomicUsize,
    #[cfg(feature = "testing")]
    page_hook: std::sync::Mutex<Option<Hook>>,
    #[cfg(feature = "testing")]
    read_hook: std::sync::Mutex<Option<Hook>>,
}

/// Completes a connection's `hello`: replays what it missed and releases it into live mode.
#[derive(Clone)]
pub struct Replayer {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Replayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Replayer").finish_non_exhaustive()
    }
}

enum Assembled {
    Frames(Vec<QueuedFrame>),
    Resync(ResyncReason),
    NothingToReplay,
}

impl Replayer {
    /// A replayer over the tailer's `ring`.
    #[must_use]
    pub fn new(
        db: Db,
        hub: Arc<WsHub>,
        ring: SharedRing,
        config: &RealtimeConfig,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                cx: Ctx::system("realtime", clock),
                db,
                hub,
                ring,
                db_events: config.limits.replay_db_events,
                queue_frames: config.limits.queue_frames,
                queue_bytes: config.limits.queue_bytes,
                page: AtomicUsize::new(PAGE),
                #[cfg(feature = "testing")]
                page_hook: std::sync::Mutex::new(None),
                #[cfg(feature = "testing")]
                read_hook: std::sync::Mutex::new(None),
            }),
        }
    }

    /// Smaller database pages, so a test can act between two of them.
    #[cfg(feature = "testing")]
    pub fn set_page_size(&self, size: usize) {
        self.inner
            .page
            .store(size.max(1), std::sync::atomic::Ordering::Relaxed);
    }

    /// Runs `hook(n)` after the database page number `n` (from 0) was read and before the next.
    #[cfg(feature = "testing")]
    pub fn on_db_page(&self, hook: Hook) {
        *self
            .inner
            .page_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hook);
    }

    /// Runs `hook(0)` after the items were read (database and ring) and before the frames are
    /// built and handed to the hub.
    #[cfg(feature = "testing")]
    pub fn on_read_done(&self, hook: Hook) {
        *self
            .inner
            .read_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hook);
    }

    /// Replays for `resume` (the client's last `feed_seq`) and releases the connection.
    /// `subs` are the subscriptions that were registered; `p` is the position
    /// `register_hello` returned.
    ///
    /// # Errors
    /// [`ReplayError::Db`] on a database failure (the connection should close with `1013`;
    /// it is still holding), [`ReplayError::Hub`] when the hub refuses.
    pub async fn finish_hello(
        &self,
        conn: ConnId,
        subs: &[(SubId, Topic)],
        p: u64,
        resume: Option<u64>,
    ) -> Result<ReplayOutcome, ReplayError> {
        let hub = &self.inner.hub;
        let Some(resume) = resume else {
            hub.finish_replay(conn, Vec::new())?;
            return Ok(ReplayOutcome::NoResume);
        };
        match self.assemble(conn, subs, p, resume).await? {
            Assembled::NothingToReplay => {
                hub.finish_replay(conn, Vec::new())?;
                Ok(ReplayOutcome::NothingToReplay)
            }
            Assembled::Resync(reason) => {
                hub.finish_replay(conn, vec![QueuedFrame::resync(None, reason)])?;
                Ok(ReplayOutcome::Resync(reason))
            }
            Assembled::Frames(frames) => {
                let n = frames.len();
                hub.finish_replay(conn, frames)?;
                Ok(ReplayOutcome::Replayed(n))
            }
        }
    }

    async fn assemble(
        &self,
        conn: ConnId,
        subs: &[(SubId, Topic)],
        p: u64,
        r: u64,
    ) -> Result<Assembled, ReplayError> {
        if r >= p {
            if r > p {
                let head = feed::head(&self.inner.db, &self.inner.cx)
                    .await?
                    .and_then(|h| u64::try_from(h).ok())
                    .unwrap_or(0);
                if r > head {
                    return Ok(Assembled::Resync(ResyncReason::ResumeInvalid));
                }
            }
            return Ok(Assembled::NothingToReplay);
        }
        let items = match self.read_range(r, p).await? {
            Ok(items) => items,
            Err(reason) => return Ok(Assembled::Resync(reason)),
        };
        #[cfg(feature = "testing")]
        self.run_hook(true, 0).await;
        let principal = self
            .inner
            .hub
            .principal(conn)
            .ok_or(HubError::UnknownConnection)?;
        let sub_map: HashMap<String, Topic> = subs.iter().cloned().collect();

        // The latest known ACL of every ref that has an `acl_changed` item in the range.
        let mut latest: HashMap<Ref, (u64, VisInputs)> = HashMap::new();
        for item in items.iter().filter(|i| i.is_acl_changed()) {
            latest.insert(item.subject.clone(), (item.feed_seq, item.vis.clone()));
        }
        let overrides: HashMap<Ref, VisInputs> = latest
            .iter()
            .map(|(r, (_, vis))| (r.clone(), vis.clone()))
            .collect();
        let view = ConnView {
            principal: &principal,
            subs: &sub_map,
            acl_overrides: Some(&overrides),
        };
        let mut frames: Vec<QueuedFrame> = Vec::new();
        for item in &items {
            if item.is_acl_changed()
                && latest
                    .get(&item.subject)
                    .is_some_and(|(seq, _)| *seq != item.feed_seq)
            {
                continue;
            }
            let derived = derive_frames(item, &view);
            for (reference, id) in &derived.purge {
                frames.retain(|f| !f.names_entity(reference, *id));
            }
            frames.extend(derived.frames);
        }
        let frames = coalesce_replay(frames);
        let bytes: usize = frames.iter().map(QueuedFrame::bytes).sum();
        if frames.len() * 2 > self.inner.queue_frames || bytes * 2 > self.inner.queue_bytes {
            return Ok(Assembled::Resync(ResyncReason::ResumeTooOld));
        }
        Ok(Assembled::Frames(frames))
    }

    /// The items of `(r, p]`, or the reason they cannot be delivered.
    async fn read_range(
        &self,
        r: u64,
        p: u64,
    ) -> Result<Result<Vec<Arc<FeedItem>>, ResyncReason>, ReplayError> {
        let too_old = Ok(Err(ResyncReason::ResumeTooOld));
        let page = self.inner.page.load(std::sync::atomic::Ordering::Relaxed);
        let mut items: Vec<Arc<FeedItem>> = Vec::new();
        let mut cursor = r;
        #[cfg(feature = "testing")]
        let mut number = 0;
        loop {
            // The ring covers everything above the cursor, or its start moves us on.
            let (base, max_missing) = {
                let ring = lock_ring(&self.inner.ring);
                if let Some(rest) = ring.range(cursor, p) {
                    items.extend(rest);
                    return Ok(Ok(items));
                }
                (ring.base(), ring.max_missing())
            };
            if cursor < max_missing {
                return too_old;
            }
            // The ring starts above the cursor: read `(cursor, target]` from the database. If
            // the ring has moved on by the next round (it evicts while we read), read on.
            let target = base.min(p);
            if target <= cursor {
                return too_old;
            }
            let need = usize::try_from(target - cursor).unwrap_or(usize::MAX);
            if items.len().saturating_add(need) > self.inner.db_events {
                return too_old;
            }
            let mut got: Vec<FeedItem> = Vec::with_capacity(need);
            let mut at = cursor;
            loop {
                let events = match feed::read_after(
                    &self.inner.db,
                    &self.inner.cx,
                    i64::try_from(at).unwrap_or(i64::MAX),
                    u32::try_from(page).unwrap_or(u32::MAX),
                    Payloads::With,
                )
                .await
                {
                    Ok(events) => events,
                    Err(EventsError::Decode { .. }) => return too_old,
                    Err(error) => return Err(error.into()),
                };
                let mut done = events.len() < page;
                for event in &events {
                    let item = FeedItem::from_event(event, &self.inner.hub.registry());
                    if item.feed_seq > target {
                        done = true;
                        break;
                    }
                    at = item.feed_seq;
                    got.push(item);
                }
                if done || at >= target {
                    break;
                }
                #[cfg(feature = "testing")]
                {
                    self.run_hook(false, number).await;
                    number += 1;
                }
            }
            // Counting (D8): `need` events were expected, exactly.
            if got.len() != need {
                return too_old;
            }
            items.extend(got.into_iter().map(Arc::new));
            cursor = target;
        }
    }

    #[cfg(feature = "testing")]
    async fn run_hook(&self, read_done: bool, n: usize) {
        let slot = if read_done {
            &self.inner.read_hook
        } else {
            &self.inner.page_hook
        };
        let hook = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(hook) = hook {
            hook(n).await;
        }
    }
}
