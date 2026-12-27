//! What a socket and a document actor say to each other (plan D7, D8). The wire encoding
//! (frames, control JSON) is E4's; these are the decoded messages.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use tokio::sync::{Notify, mpsc};
use uuid::Uuid;

/// One collaboration socket (one tab). Counters of acknowledged frames are kept per session and
/// note.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(pub u64);

impl SessionId {
    /// A session id not used before in this process.
    #[must_use]
    pub fn next() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }
}

/// A y-protocols sync message in decoded form: the state vector of a SyncStep1, the update of a
/// SyncStep2 or an Update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncOut {
    /// SyncStep1: an encoded state vector.
    Step1(Vec<u8>),
    /// SyncStep2: a Yjs v1 update with what the receiver lacks.
    Step2(Vec<u8>),
    /// An incremental Yjs v1 update.
    Update(Vec<u8>),
}

/// One client's awareness state in an awareness update (the entries of the y-protocols
/// awareness message). `json` is `"null"` when the client left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwarenessEntry {
    /// The Yjs client id the state belongs to.
    pub client: u64,
    /// The state's logical clock.
    pub clock: u32,
    /// The state as JSON text.
    pub json: String,
}

/// What a client sends for a note after `join` (decoded sync and awareness messages).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Inbound {
    /// SyncStep1: the client's encoded state vector; the actor answers with a SyncStep2.
    Step1(Vec<u8>),
    /// SyncStep2: counts as one frame; the first one after a join may be up to 20 MB.
    Step2(Vec<u8>),
    /// An Update: counts as one frame, at most 2 MB.
    Update(Vec<u8>),
    /// Awareness states the socket has already checked (the user, the size); never persisted.
    Awareness(Vec<AwarenessEntry>),
}

/// Why a note's session ended (the `closed` control message of D8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClosedReason {
    /// The note does not exist or cannot be read.
    NotFound,
    /// The user lost access.
    Removed,
    /// The note was trashed.
    Trashed,
    /// The module is turned off.
    Disabled,
    /// The server is over its memory budget.
    Capacity,
    /// A frame could not be applied: the client rejoins and resyncs.
    Resync,
}

impl ClosedReason {
    /// The wire name of the `closed` control message.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::Removed => "removed",
            Self::Trashed => "trashed",
            Self::Disabled => "disabled",
            Self::Capacity => "capacity",
            Self::Resync => "resync",
        }
    }
}

/// Why a session is read-only (the `read_only` control message of D8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadOnlyReason {
    /// The role does not allow writing.
    Role,
    /// The document is over the hard size limit.
    TooLarge,
    /// The module is turned off.
    Disabled,
}

impl ReadOnlyReason {
    /// The wire name of the `read_only` control message.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Role => "role",
            Self::TooLarge => "too_large",
            Self::Disabled => "disabled",
        }
    }
}

/// A message from a document actor to a session.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SessionOut {
    /// A sync message for `note`.
    Sync {
        /// The note.
        note: Uuid,
        /// The message.
        message: SyncOut,
    },
    /// Awareness states of other sessions on `note` (a leaving session's entries carry `"null"`).
    Awareness {
        /// The note.
        note: Uuid,
        /// The states.
        entries: Vec<AwarenessEntry>,
    },
    /// The client's frames for `note` up to and including `upto` are saved.
    Persisted {
        /// The note.
        note: Uuid,
        /// The highest frame number covered.
        upto: u64,
    },
    /// The session on `note` is read-only from now on.
    ReadOnly {
        /// The note.
        note: Uuid,
        /// Why.
        reason: ReadOnlyReason,
    },
    /// The document is large (soft limit).
    Warning {
        /// The note.
        note: Uuid,
    },
    /// The session on `note` ended; the actor holds no state for it any more.
    Closed {
        /// The note.
        note: Uuid,
        /// Why.
        reason: ClosedReason,
    },
    /// The whole socket must close with this WebSocket code (1012 leader change, 1013 the
    /// document is temporarily unavailable).
    CloseSocket {
        /// The close code.
        code: u16,
    },
}

impl SessionOut {
    /// A rough size of the message on the wire, for the output queue's byte budget.
    #[must_use]
    pub fn approx_bytes(&self) -> usize {
        const FRAME: usize = 64;
        match self {
            Self::Sync { message, .. } => {
                FRAME
                    + match message {
                        SyncOut::Step1(b) | SyncOut::Step2(b) | SyncOut::Update(b) => b.len(),
                    }
            }
            Self::Awareness { entries, .. } => {
                FRAME + entries.iter().map(|e| 16 + e.json.len()).sum::<usize>()
            }
            _ => FRAME,
        }
    }
}

/// How much a socket has queued and not yet written (plan D8 "slow consumer", ADR-0005
/// "Backpressure"): at most `max_frames` messages or `max_bytes` bytes. A message that does not
/// fit is dropped and the queue is marked overflowed; the socket then closes with 4008 so the
/// client reconnects and resynchronizes, which is why dropping loses nothing.
#[derive(Debug)]
pub struct Backlog {
    frames: AtomicUsize,
    bytes: AtomicUsize,
    max_frames: usize,
    max_bytes: usize,
    overflowed: AtomicBool,
    wake: Notify,
}

impl Backlog {
    /// A queue budget.
    #[must_use]
    pub fn new(max_frames: usize, max_bytes: usize) -> Arc<Self> {
        Arc::new(Self {
            frames: AtomicUsize::new(0),
            bytes: AtomicUsize::new(0),
            max_frames,
            max_bytes,
            overflowed: AtomicBool::new(false),
            wake: Notify::new(),
        })
    }

    /// Reserves room for a message of `size` bytes; false (and the queue is overflowed) when it
    /// does not fit.
    pub(crate) fn reserve(&self, size: usize) -> bool {
        let frames = self.frames.fetch_add(1, Ordering::SeqCst) + 1;
        let bytes = self.bytes.fetch_add(size, Ordering::SeqCst) + size;
        // The last message that fits the budget may overshoot it: a resync's SyncStep2 can be as
        // large as the document.
        if frames > self.max_frames || bytes - size > self.max_bytes {
            self.release(size);
            self.overflowed.store(true, Ordering::SeqCst);
            self.wake.notify_one();
            return false;
        }
        true
    }

    /// A reserved message left the queue.
    pub(crate) fn release(&self, size: usize) {
        self.frames.fetch_sub(1, Ordering::SeqCst);
        self.bytes.fetch_sub(size, Ordering::SeqCst);
    }

    /// Whether a message was dropped for lack of room.
    #[must_use]
    pub fn is_overflowed(&self) -> bool {
        self.overflowed.load(Ordering::SeqCst)
    }

    /// Completes when the queue overflows (immediately if it already has).
    pub(crate) async fn overflow(&self) {
        loop {
            if self.is_overflowed() {
                return;
            }
            self.wake.notified().await;
        }
    }
}

/// The actor's end of one socket: the id, the user and the channel the socket drains.
#[derive(Debug, Clone)]
pub struct SessionHandle {
    /// The socket.
    pub id: SessionId,
    /// The user whose edits this session makes (the `actor_ids` of persisted rows).
    pub user: Uuid,
    pub(crate) tx: mpsc::UnboundedSender<SessionOut>,
    pub(crate) backlog: Option<Arc<Backlog>>,
}

impl SessionHandle {
    /// A handle for `user` and the receiver the socket drains.
    #[must_use]
    pub fn channel(user: Uuid) -> (Self, mpsc::UnboundedReceiver<SessionOut>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Self {
                id: SessionId::next(),
                user,
                tx,
                backlog: None,
            },
            rx,
        )
    }

    /// As [`channel`](Self::channel), with the socket's output budget.
    #[must_use]
    pub fn channel_with(
        user: Uuid,
        backlog: Arc<Backlog>,
    ) -> (Self, mpsc::UnboundedReceiver<SessionOut>) {
        let (mut handle, rx) = Self::channel(user);
        handle.backlog = Some(backlog);
        (handle, rx)
    }

    pub(crate) fn send(&self, message: SessionOut) {
        if let Some(backlog) = &self.backlog
            && !backlog.reserve(message.approx_bytes())
        {
            // Dropped: the socket closes with 4008 and the client resyncs.
            return;
        }
        // A socket that is gone drops its receiver; the actor learns through `leave`.
        let _ = self.tx.send(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_backlog_admits_up_to_its_budget_and_one_message_past_it() {
        let backlog = Backlog::new(3, 100);
        assert!(backlog.reserve(60));
        // The queue is within budget, so one more fits even though it overshoots.
        assert!(backlog.reserve(90));
        assert!(!backlog.is_overflowed());
        // Now it is over: nothing more is admitted and the overflow is recorded.
        assert!(!backlog.reserve(1));
        assert!(backlog.is_overflowed());
        backlog.release(60);
        backlog.release(90);
        let frames = Backlog::new(2, 1_000_000);
        assert!(frames.reserve(1) && frames.reserve(1));
        assert!(!frames.reserve(1), "the frame count is bounded too");
    }
}
