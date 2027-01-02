//! The collaboration of Boards (plan task 9, ADR-0101 sections 2 and 3): Boards' side of the
//! `wrapt-collab` runtime. The document is a `yrs` document of items; this module supplies the
//! store facts, the access rules, the flush hook, the normalizer, the server operations and the
//! `yrs`-backed [`BoardDocs`](crate::BoardDocs).

mod agent_ops;
mod authority;
pub(crate) mod erase;
mod hooks;
pub(crate) mod model;
mod normalizer;
mod requests;
mod store;
pub(crate) mod text;

#[cfg(test)]
mod convergence_tests;

use std::sync::Arc;
use std::time::Duration;

pub use wrapt_collab::CollabRuntime;
use wrapt_collab::{CollabAuthority, CollabConfig, CollabDeps, CollabStore, PgCollabStore};
use wrapt_core::time::Clock;
use wrapt_db::Db;
use wrapt_settings::Settings;

use crate::SCHEMA;
use crate::viewers::ViewerSampler;

pub use crate::projection::JobTrigger;
pub use authority::{Availability, BoardsAuthority};
pub use hooks::{BoardsHooks, NoProjection, ProjectionTrigger};
pub use normalizer::BoardNormalizer;
pub use requests::{BoardRequests, YrsDocs};
pub use store::BoardMeta;
pub use wrapt_collab::{DocOps, SocketDeps};

/// The size at which a document raises a warning (ADR-0101: soft 32 MB).
pub const SOFT_DOC_BYTES: usize = 32 * 1024 * 1024;
/// The size over which a document is read-only (ADR-0101: hard 64 MB).
pub const HARD_DOC_BYTES: usize = 64 * 1024 * 1024;

/// The store of Boards: `PgCollabStore` over the canonical tables of the `boards` schema.
#[must_use]
pub fn collab_store() -> Arc<dyn CollabStore> {
    Arc::new(PgCollabStore::new(SCHEMA, Arc::new(BoardMeta)))
}

/// The runtime configuration of Boards: the defaults of Notes with the document limits of
/// ADR-0101 (one update frame 2 MB, soft 32 MB, hard 64 MB), the flush hook, the normalizer and
/// the request handler.
#[must_use]
pub fn collab_config(
    projection: Arc<dyn ProjectionTrigger>,
    events: wrapt_events::Events,
) -> CollabConfig {
    config_with(BoardsHooks::new(projection), events)
}

/// [`collab_config`] that also records the viewer count history through `viewers`.
#[must_use]
pub fn collab_config_with_viewers(
    projection: Arc<dyn ProjectionTrigger>,
    events: wrapt_events::Events,
    viewers: ViewerSampler,
) -> CollabConfig {
    config_with(BoardsHooks::new(projection).with_viewers(viewers), events)
}

fn config_with(hooks: BoardsHooks, events: wrapt_events::Events) -> CollabConfig {
    CollabConfig {
        max_update_bytes: wrapt_boards_api::MAX_UPDATE_BYTES,
        soft_doc_bytes: SOFT_DOC_BYTES,
        hard_doc_bytes: HARD_DOC_BYTES,
        hooks: Some(Arc::new(hooks)),
        document_hook: Some(Arc::new(BoardNormalizer)),
        request_handler: Some(Arc::new(BoardRequests::new(events))),
        ..CollabConfig::default()
    }
}

/// The collaboration runtime of Boards. One per process; the composition root runs it in the
/// server and mounts the socket (`/api/v1/boards/collab`).
#[must_use]
pub fn collab_runtime(
    db: Db,
    clock: Arc<dyn Clock>,
    settings: Settings,
    projection: Arc<dyn ProjectionTrigger>,
    events: wrapt_events::Events,
    directory: Arc<dyn wrapt_projects_api::ProjectDirectory>,
) -> Arc<CollabRuntime> {
    collab_runtime_gated(
        db,
        clock,
        settings,
        projection,
        events,
        directory,
        Arc::new(|| true),
    )
}

/// [`collab_runtime`] gated by the plugin's state: while `available` answers `false` every
/// document is hidden and the authority is not enabled (PL7).
#[must_use]
pub fn collab_runtime_gated(
    db: Db,
    clock: Arc<dyn Clock>,
    settings: Settings,
    projection: Arc<dyn ProjectionTrigger>,
    events: wrapt_events::Events,
    directory: Arc<dyn wrapt_projects_api::ProjectDirectory>,
    available: Availability,
) -> Arc<CollabRuntime> {
    runtime(
        db,
        clock,
        settings,
        projection,
        events,
        directory,
        available,
        CollabConfig::default().graceful_flush_timeout,
    )
}

/// [`collab_runtime`] of a program of its own. Wrapt waits for it when it pauses the program, so a
/// stop has less time to save than that of the server.
#[must_use]
pub fn collab_runtime_in_a_program(
    db: Db,
    clock: Arc<dyn Clock>,
    settings: Settings,
    projection: Arc<dyn ProjectionTrigger>,
    events: wrapt_events::Events,
    directory: Arc<dyn wrapt_projects_api::ProjectDirectory>,
) -> Arc<CollabRuntime> {
    runtime(
        db,
        clock,
        settings,
        projection,
        events,
        directory,
        Arc::new(|| true),
        Duration::from_secs(5),
    )
}

#[allow(clippy::too_many_arguments)]
fn runtime(
    db: Db,
    clock: Arc<dyn Clock>,
    settings: Settings,
    projection: Arc<dyn ProjectionTrigger>,
    events: wrapt_events::Events,
    directory: Arc<dyn wrapt_projects_api::ProjectDirectory>,
    available: Availability,
    graceful_flush_timeout: Duration,
) -> Arc<CollabRuntime> {
    let authority: Arc<dyn CollabAuthority> = Arc::new(
        BoardsAuthority::new(db.clone(), clock.clone(), settings)
            .with_directory(directory)
            .with_availability(available),
    );
    let viewers = ViewerSampler::new(db.clone(), clock.clone());
    Arc::new(CollabRuntime::with_config(
        CollabDeps {
            db,
            clock,
            store: collab_store(),
            authority,
        },
        CollabConfig {
            graceful_flush_timeout,
            ..collab_config_with_viewers(projection, events, viewers)
        },
    ))
}

/// The path of the collaboration socket: `GET /api/v1/boards/collab` (ADR-0101 section 3).
pub const COLLAB_PATH: &str = "/api/v1/boards/collab";

/// The route of the collaboration socket for `runtime`. A standby answers `503` with
/// `Retry-After`; the composition root merges the router into the public one.
pub fn collab_routes(runtime: &CollabRuntime, socket: SocketDeps) -> axum::Router {
    wrapt_collab::routes(runtime.clone(), socket, COLLAB_PATH)
}

/// Server operations from a process that runs no collaboration runtime (a worker): always
/// through the leader's request queue.
#[must_use]
pub fn queue_docs(db: Db, clock: Arc<dyn Clock>) -> YrsDocs {
    YrsDocs::new(DocOps::queue_only(
        db,
        clock,
        collab_store(),
        CollabConfig::default().request_deadline,
    ))
}

/// The items of a Yjs document of a board, in the flat form (tests and tools that hold a copy).
#[must_use]
pub fn board_items(doc: &yrs::Doc) -> Vec<wrapt_boards_api::BoardItem> {
    model::read_items(doc)
}

/// The `boards.compact` job kind and its handler: folds the update rows of boards into their
/// snapshots (ADR-0101 section 3), on the maintenance queue.
#[must_use]
pub fn compact_job(
    clock: Arc<dyn Clock>,
) -> (wrapt_jobs::JobSpec, Arc<dyn wrapt_jobs::JobHandler>) {
    wrapt_collab::compact_job(collab_store(), clock)
}

/// The schedule of `boards.compact`: every five minutes, never overlapping.
#[must_use]
pub fn compact_schedule() -> wrapt_jobs::StaticSchedule {
    wrapt_collab::compact_schedule(&*collab_store())
}
