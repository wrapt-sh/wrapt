//! The document-agnostic collaboration runtime (ADR-0101 section 3, lifted from the Notes
//! collaboration of ADR-0032): leader election with epoch fencing, document actors, flush and
//! compaction, the request queue and the socket.
//!
//! A module plugs in by implementing:
//!
//! * [`CollabStore`]: its tables, as methods (one per SQL statement of the runtime);
//! * [`CollabAuthority`]: access decisions, in a batch for the 10 s re-evaluation and inside the
//!   fenced transaction for writes;
//! * optionally [`CollabHooks`] (test seams and `after_flush`), [`DocumentHook`] (the normalizer)
//!   and [`RequestHandler`] (queued requests of module-defined kinds).
//!
//! The module mounts [`routes`] at its own path and runs [`CollabRuntime::run`] in the server
//! process; [`DocOps`] is the caller's side of server operations.
//!
//! ```
//! use wrapt_collab::CollabConfig;
//! let config = CollabConfig::default();
//! assert_eq!(config.flush_interval.as_millis(), 250);
//! ```

pub mod actor;
pub mod authority;
pub mod caller;
pub mod compact;
pub mod config;
#[cfg(feature = "contract")]
pub mod contract;
pub mod ddl;
pub mod deps;
pub mod error;
pub mod hooks;
pub mod leader;
mod listen;
pub mod loader;
pub mod ops;
pub mod pg;
pub mod registry;
mod requests;
pub mod session;
pub mod socket;
pub mod store;
#[cfg(test)]
mod testing;
pub mod wire;

pub use actor::{DocGone, DocHandle, JoinInfo};
pub use authority::{
    AccessEvent, AuthzError, ClosedReason, CollabAuthority, DocAccess, DocId, Need, Verdict,
};
pub use caller::Caller;
pub use compact::{
    CompactOutcome, MIN_ROW_AGE, candidates, compact_doc, compact_job, compact_kind,
    compact_schedule,
};
pub use config::CollabConfig;
pub use ddl::ddl;
pub use deps::CollabDeps;
pub use error::{CollabError, NotSaved};
pub use hooks::{
    CollabHooks, CommitFault, CommitSite, DocumentHook, FlushEvent, HandledRequest, RequestCx,
    RequestHandler, SessionCounts, SyntheticAwareness,
};
pub use leader::{
    CollabRuntime, Fence, FenceError, FencedTx, LeaderState, StepDown, UpdateGate, UpdateHold,
};
pub use loader::{LoadOptions, LoadedDocument, build_document, load_document, unzip};
pub use ops::{DocOps, DocRequest, OpError, purge_requests};
pub use pg::{DocMeta, PgCollabStore, Watermark};
pub use registry::{DocRegistry, OpenError, Retire};
pub use socket::{SocketDeps, routes};
pub use store::{
    AppendRow, CandidateRule, ClientHint, CollabStore, FoldWindow, NewRequest, QueuedRequest,
    StoredDoc, StoredSnapshot, UpdateRow,
};
