//! The registry of open documents (plan D7): loads on demand, hands out mailboxes, retires every
//! actor when the leader steps down.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::watch;
use uuid::Uuid;

use super::actor::{self, ActorMsg, DocHandle, JoinInfo, Shared};
use super::config::CollabConfig;
use super::leader::{Fence, LeaderState};
use super::loader::{LoadError, LoadOptions, load_document};
use super::session::SessionHandle;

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

/// Why a document is opened (ADR-0115): an editor's session needs Notes enabled; a maintenance
/// open (privacy operations, local or queued) is allowed while the plugin is disabled or in
/// maintenance, so erasure never waits for an enable. A purged plugin has no documents to open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenPurpose {
    /// An editor's session or any ordinary caller.
    Editor,
    /// Privacy maintenance: a system caller's operation.
    Maintenance,
}

/// Why a document cannot be opened.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    /// The Notes plugin is not enabled and the open is for an editor.
    #[error("the notes plugin is not enabled")]
    Disabled,
    /// This process does not lead.
    #[error("this process is not the collaboration leader")]
    NotLeader,
    /// No live note has this id.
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
    pub(crate) fn new(fence: Fence, config: CollabConfig, deps: crate::NotesDeps) -> Self {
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

    /// The loaded document's mailbox for an editor, loading the document first when it is not
    /// open (see [`OpenPurpose::Editor`]).
    ///
    /// # Errors
    /// [`OpenError`].
    pub async fn open(&self, note: Uuid) -> Result<DocHandle, OpenError> {
        self.open_for(note, OpenPurpose::Editor).await
    }

    /// [`open`](Self::open) for a purpose: an editor open is refused with
    /// [`OpenError::Disabled`] while the plugin is not enabled; a maintenance open is not.
    ///
    /// # Errors
    /// [`OpenError`].
    pub async fn open_for(&self, note: Uuid, purpose: OpenPurpose) -> Result<DocHandle, OpenError> {
        let shared = &self.inner.shared;
        if purpose == OpenPurpose::Editor && !shared.deps.probe.enabled(wrapt_notes_api::MODULE) {
            return Err(OpenError::Disabled);
        }
        if !matches!(shared.fence.state(), LeaderState::Leader { .. }) {
            return Err(OpenError::NotLeader);
        }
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
        let loaded = load_document(shared.fence.db(), note, &options)
            .await
            .map_err(|error| match error {
                LoadError::NotFound => OpenError::NotFound,
                other => {
                    tracing::warn!(%note, error = %other, "the document cannot be loaded");
                    OpenError::Unavailable
                }
            })?;
        if !matches!(shared.fence.state(), LeaderState::Leader { .. }) {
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
