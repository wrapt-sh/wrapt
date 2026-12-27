//! The collaboration runtime (ADR-0032; plan WK2a D6 to D9): leader election and fencing
//! ([`leader`]), the shared document loader ([`loader`]), the document actors and their registry
//! ([`actor`], [`registry`]) with acknowledgements, limits and the write barrier, and compaction
//! ([`compact`]).
//!
//! # What the socket (E4) builds on
//!
//! * [`CollabRuntime`] owns the election (`run(token)`), the `/api/v1/collab` route and the
//!   [`DocRegistry`]. A process leads when [`CollabRuntime::is_leader`] is true; every write
//!   transaction of the leader goes through [`Fence::begin`] (a [`FencedTx`]).
//! * A socket registers each joined note with [`DocRegistry::join`], giving a [`SessionHandle`]
//!   (its outbound channel of [`SessionOut`] messages) and the writer flag, and then sends
//!   [`Inbound`] messages through the returned [`DocHandle`].
//! * The actor answers a client's SyncStep1 with [`SessionOut::Sync`], relays the updates it
//!   accepts to the note's other sessions, and sends [`SessionOut::Persisted`] with the highest
//!   frame number a committed flush covers (D7). A document it can no longer serve ends the
//!   note's session with [`SessionOut::Closed`] or the whole socket with
//!   [`SessionOut::CloseSocket`] (1012 on leader change, 1013 when the document is unavailable).
//!
//! Document contents are never logged.

mod access;
pub mod actor;
pub mod compact;
pub mod config;
pub mod leader;
mod listen;
pub mod loader;
pub mod ops;
pub mod registry;
mod requests;
pub mod session;
mod socket;
pub mod wire;

pub use actor::{DocGone, DocHandle, JoinInfo};
pub(crate) use compact::compact_note_exempt;
pub use compact::{
    COMPACT_KIND, CompactError, CompactOutcome, MIN_ROW_AGE, candidates, compact_job, compact_note,
    compact_schedule,
};
pub use config::{
    CollabConfig, CollabHooks, CommitFault, CommitSite, FlushEvent, NoProjection, ProjectionTrigger,
};
pub use leader::{
    CollabRuntime, Fence, FenceError, FencedTx, LeaderState, StepDown, UpdateGate, UpdateHold,
    WS_PATH,
};
pub use loader::{LoadError, LoadOptions, LoadedDocument, load_document};
pub use ops::{Caller, DocOps, DocRequest, OpError, purge_requests};
pub use registry::{DocRegistry, OpenError, OpenPurpose, Retire};
pub use session::{
    AwarenessEntry, ClosedReason, Inbound, ReadOnlyReason, SessionHandle, SessionId, SessionOut,
    SyncOut,
};
