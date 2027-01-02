//! The registry of open documents (plan D7): loads on demand, hands out mailboxes, retires every
//! actor when the leader steps down.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;

use crate::actor::{self, ActorMsg, DocHandle, JoinInfo, Shared};
use crate::config::CollabConfig;
use crate::deps::CollabDeps;
use crate::error::CollabError;
use crate::leader::Fence;
use crate::loader::{LoadOptions, load_document};
use crate::session::SessionHandle;

/// Why actors end without having been asked by their sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retire {
    /// The leader stepped down or shuts down: sockets close with 1012.
    StepDown,
    /// Simulates the process dying (tests): as `StepDown`, nothing is flushed.
    Crash,
    /// A commit's outcome is unknown: sockets close with 1013.
    Uncertain,
    /// The instance is being moved (OV4f): sockets close with 1013, after a flush.
    Maintenance,
}

impl Retire {
    pub(crate) fn close_code(self) -> u16 {
        match self {
            Self::StepDown | Self::Crash => 1012,
            Self::Uncertain | Self::Maintenance => 1013,
        }
    }
}

/// Why a document cannot be opened.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    /// This process does not lead.
    #[error("this process is not the collaboration leader")]
    NotLeader,
    /// No live document has this id.
    #[error("no such note")]
    NotFound,
    /// The server is over its memory budget (`closed{capacity}`).
    #[error("the server has no room for another document")]
    Capacity,
    /// The write barrier did not open in time or the database failed (1013 or `503`, retried).
    #[error("the document is temporarily unavailable")]
    Unavailable,
}

#[derive(Default)]
struct Slot {
    handle: tokio::sync::Mutex<Option<DocHandle>>,
}

struct Inner {
    shared: Arc<Shared>,
    docs: Mutex<HashMap<Uuid, Arc<Slot>>>,
    generation: AtomicU64,
    retire: Mutex<watch::Sender<Option<Retire>>>,
    /// The leadership is about to end: no document opens any more.
    draining: AtomicBool,
}

/// The open documents of this process.
#[derive(Clone)]
pub struct DocRegistry {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for DocRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DocRegistry")
            .field("open", &self.open_documents())
            .finish_non_exhaustive()
    }
}

impl DocRegistry {
    /// A registry with no open documents.
    #[must_use]
    pub fn new(fence: Fence, config: CollabConfig, deps: CollabDeps) -> Self {
        Self {
            inner: Arc::new(Inner {
                shared: Arc::new(Shared {
                    fence,
                    config,
                    deps,
                }),
                docs: Mutex::new(HashMap::new()),
                generation: AtomicU64::new(1),
                retire: Mutex::new(watch::channel(None).0),
                draining: AtomicBool::new(false),
            }),
        }
    }

    fn slots(&self) -> Vec<(Uuid, Arc<Slot>)> {
        self.inner
            .docs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(id, slot)| (*id, Arc::clone(slot)))
            .collect()
    }

    async fn live_handles(&self) -> Vec<DocHandle> {
        let mut handles = Vec::new();
        for (_, slot) in self.slots() {
            // A slot that is locked is being loaded; its actor does not exist yet.
            if let Ok(guard) = slot.handle.try_lock()
                && let Some(handle) = guard.as_ref()
                && !handle.is_gone()
            {
                handles.push(handle.clone());
            }
        }
        handles
    }

    /// The number of loaded documents.
    #[must_use]
    pub fn open_documents(&self) -> usize {
        self.slots()
            .iter()
            .filter(|(_, slot)| {
                slot.handle
                    .try_lock()
                    .map(|g| g.as_ref().is_some_and(|h| !h.is_gone()))
                    .unwrap_or(true)
            })
            .count()
    }

    /// The memory the open documents are estimated to take (three times their encoded size).
    pub async fn estimated_bytes(&self) -> usize {
        self.live_handles()
            .await
            .iter()
            .map(|h| h.stats.bytes.load(Ordering::Relaxed).saturating_mul(3))
            .sum()
    }

    /// The loaded document's mailbox, loading the document first when it is not open.
    ///
    /// # Errors
    /// [`OpenError`].
    pub async fn open(&self, note: Uuid) -> Result<DocHandle, OpenError> {
        let shared = &self.inner.shared;
        let epoch = self.may_open().ok_or(OpenError::NotLeader)?;
        let slot = {
            let mut docs = self
                .inner
                .docs
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            Arc::clone(docs.entry(note).or_default())
        };
        let mut guard = slot.handle.lock().await;
        if let Some(handle) = guard.as_ref()
            && !handle.is_gone()
        {
            return Ok(handle.clone());
        }
        self.make_room().await?;
        let options = LoadOptions {
            lock_timeout: shared.config.load_lock_timeout,
            hard_limit: shared.config.hard_doc_bytes,
        };
        let loaded = load_document(
            shared.fence.db(),
            shared.deps.store.as_ref(),
            note,
            &options,
        )
        .await
        .map_err(|error| match error {
            CollabError::DocGone => OpenError::NotFound,
            other => {
                tracing::warn!(%note, error = %other, "the document cannot be loaded");
                OpenError::Unavailable
            }
        })?;
        // Another leadership may have written since.
        if self.may_open() != Some(epoch) {
            return Err(OpenError::NotLeader);
        }
        let generation = self.inner.generation.fetch_add(1, Ordering::Relaxed);
        let retire = self
            .inner
            .retire
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .subscribe();
        let registry = Arc::downgrade(&self.inner);
        let on_exit: Box<dyn FnOnce() + Send> = Box::new(move || {
            if let Some(inner) = registry.upgrade() {
                let mut docs = inner.docs.lock().unwrap_or_else(PoisonError::into_inner);
                if docs.get(&note).is_some_and(|s| Arc::strong_count(s) == 1) {
                    docs.remove(&note);
                }
            }
        });
        let handle = actor::spawn(
            Arc::clone(shared),
            note,
            generation,
            loaded,
            retire,
            on_exit,
        );
        *guard = Some(handle.clone());
        Ok(handle)
    }

    /// The epoch in which documents open now.
    fn may_open(&self) -> Option<i64> {
        let draining = self.inner.draining.load(Ordering::SeqCst);
        self.inner.shared.fence.held_epoch().filter(|_| !draining)
    }

    /// Frees memory by unloading idle documents; fails when none can go.
    async fn make_room(&self) -> Result<(), OpenError> {
        let budget = self.inner.shared.config.memory_budget;
        if self.estimated_bytes().await < budget {
            return Ok(());
        }
        for handle in self.live_handles().await {
            if handle.stats.sessions.load(Ordering::Relaxed) == 0
                && !handle.stats.busy.load(Ordering::Relaxed)
            {
                let _ = handle.tx.send(ActorMsg::UnloadIfIdle).await;
                let _ = tokio::time::timeout(Duration::from_secs(2), handle.tx.closed()).await;
            }
            if self.estimated_bytes().await < budget {
                return Ok(());
            }
        }
        if self.estimated_bytes().await < budget {
            Ok(())
        } else {
            Err(OpenError::Capacity)
        }
    }

    /// Opens `note` and joins `session`, reopening once if the actor ended in between.
    ///
    /// # Errors
    /// [`OpenError`].
    pub async fn join(
        &self,
        note: Uuid,
        session: SessionHandle,
        writable: bool,
    ) -> Result<(DocHandle, JoinInfo), OpenError> {
        for _ in 0..3 {
            let handle = self.open(note).await?;
            if let Ok(info) = handle.join(session.clone(), writable).await {
                return Ok((handle, info));
            }
        }
        Err(OpenError::Unavailable)
    }

    /// Flushes every open document and waits for the commits.
    pub async fn flush_all(&self) {
        let handles = self.live_handles().await;
        let flushes = handles.iter().map(DocHandle::flush);
        futures_util::future::join_all(flushes).await;
    }

    /// Saves and ends every open document before the leadership ends. Until
    /// [`drained`](Self::drained) no document opens.
    pub(crate) async fn drain(&self, patience: Duration) {
        let until = Instant::now() + patience;
        self.inner.draining.store(true, Ordering::SeqCst);
        let ends = self.slots().into_iter().map(|(_, slot)| async move {
            // A document that is being read at this moment does not open when it is there: it has
            // nothing to save.
            let handle = match timeout_at(until, slot.handle.lock()).await {
                Ok(guard) => guard.clone(),
                Err(_) => None,
            };
            if let Some(handle) = handle {
                handle.drain(until).await;
            }
        });
        futures_util::future::join_all(ends).await;
    }

    /// The leadership has ended; the next one opens documents again.
    pub(crate) fn drained(&self) {
        self.inner.draining.store(false, Ordering::SeqCst);
    }

    /// How many documents a stop cannot vouch for: they are still open although they were told to
    /// end, and may still write, or they ended without having saved everything, whenever that was,
    /// and nobody opened them since. It tells of the second kind only once.
    pub(crate) fn unsaved(&self) -> usize {
        let mut unsaved = 0;
        let mut docs = self
            .inner
            .docs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        docs.retain(|_, slot| {
            // One that is being read has nothing to save.
            let Ok(mut guard) = slot.handle.try_lock() else {
                return true;
            };
            let open = guard.as_ref().is_some_and(|h| !h.is_gone());
            if guard.as_ref().is_some_and(|h| !h.is_saved()) {
                unsaved += 1;
            }
            if !open {
                *guard = None;
            }
            drop(guard);
            open || Arc::strong_count(slot) > 1
        });
        unsaved
    }

    /// Flushes every open document, then ends every actor: sockets close with 1013 and no Yjs
    /// update arrives afterwards (the move's freeze, OV4f D2 step 1; new sockets are refused by the
    /// caller's gate). Documents opened afterwards belong to the next term.
    pub async fn close_for_move(&self) {
        self.flush_all().await;
        self.retire_all(Retire::Maintenance).await;
    }

    /// Ends every actor without flushing: sockets close with the code of `reason`. Documents
    /// opened afterwards belong to the next term.
    pub async fn retire_all(&self, reason: Retire) {
        let handles = self.live_handles().await;
        {
            let mut sender = self
                .inner
                .retire
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            sender.send_replace(Some(reason));
            *sender = watch::channel(None).0;
        }
        for handle in handles {
            let _ = tokio::time::timeout(Duration::from_secs(2), handle.tx.closed()).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{dead_db, null_deps};

    fn registry(lead: bool) -> DocRegistry {
        let deps = null_deps();
        let fence = Fence::new(dead_db(), Arc::clone(&deps.clock), Arc::clone(&deps.store));
        if lead {
            fence.lead(1);
        }
        DocRegistry::new(fence, CollabConfig::default(), deps)
    }

    #[tokio::test]
    async fn a_standby_cannot_open_documents() {
        let registry = registry(false);
        assert!(matches!(
            registry.open(Uuid::now_v7()).await,
            Err(OpenError::NotLeader)
        ));
        assert_eq!(registry.open_documents(), 0);
    }

    #[tokio::test]
    async fn a_document_that_cannot_be_read_is_unavailable_and_leaves_no_actor() {
        let registry = registry(true);
        assert!(matches!(
            registry.open(Uuid::now_v7()).await,
            Err(OpenError::Unavailable)
        ));
        assert_eq!(registry.open_documents(), 0);
        assert_eq!(registry.estimated_bytes().await, 0);
    }
}
