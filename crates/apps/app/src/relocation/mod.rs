//! The app's side of the move (OV4f, ADR-0125 section 5): the hooks the freeze runs over the
//! services, and the handles the gates share. `wrapt-relocation` may not depend on the services
//! (ADR-0002), so everything that touches jobs, loops, threads, collaboration and privacy lives
//! here, behind [`wrapt_relocation::freeze::FreezeHooks`].

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_db::Db;
use wrapt_jobs::{Jobs, JobsError};
use wrapt_loops_api::{LoopsError, LoopsService};
use wrapt_relocation::freeze::{FreezeHooks, FreezeOptions, Freezer, QueueState};
use wrapt_threads_api::{ThreadsError, ThreadsService};

pub mod checks;
pub mod export;
pub mod follow;
pub mod host_cli;
pub mod keys;
pub mod left_homes;
pub mod moved;
pub mod paired;
mod plugins;
pub mod reconnect;
pub mod restore;
pub mod reverse;
pub mod serve;
pub mod servers;
pub mod source;
mod space;
pub mod startup;
pub mod storage;
pub mod target;

pub use storage::StorageInventory;
pub use target::MoveHooks;

/// The seams the server installs (plan D8): a restart signal for the re-exec, the restore
/// pipeline (the finish step runs as a child process of this binary, so the app is built fresh
/// against the restored database with the key overlay) and the emptying a discard performs.
#[must_use]
pub fn server_hooks(restart: &serve::RestartSignal) -> MoveHooks {
    MoveHooks {
        reexec: Arc::new(restart.clone()),
        ..host_hooks()
    }
}

/// The restore and the emptying without a restart signal: what the host's own commands
/// (`move discard`) use.
#[must_use]
pub fn host_hooks() -> MoveHooks {
    let source: Arc<dyn restore::AppSource> = Arc::new(restore::EnvAppSource);
    MoveHooks {
        restore: Arc::new(restore::AppRestore::new(
            Arc::clone(&source),
            Arc::new(restore::ChildFinish),
        )),
        discard: Arc::new(restore::AppDiscard::new(source)),
        ..MoveHooks::default()
    }
}

/// The timeout of the move protocol's routes (`/api/move/v1`). A restore start or a commit does
/// more than the ordinary 10 s allow on a slow machine, where the request was cut off and answered
/// 503 every time it was sent again. A discard, which empties the database and runs every
/// migration again, goes on without its request; the longer limit only gets it its answer at once.
/// The source's own request timeout is 60 s, so the target answers before it.
const MOVE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(55);

/// The limits of the move protocol's requests on `cx`, for every server that answers them: the
/// whole application, and the one that serves only the move while it receives.
///
/// Parts are up to 8 MiB of ciphertext (plus its tag); every other protocol body is far smaller
/// and the handler bounds it itself.
#[must_use]
pub fn protocol_limits(cx: wrapt_http::HttpContext) -> wrapt_http::HttpContext {
    cx.with_route_timeout("/api/move/v1", MOVE_TIMEOUT)
        .with_route_body_limit(
            "/api/move/v1/receives",
            wrapt_relocation::protocol::PART_BODY_LIMIT,
        )
}

use crate::App;

/// The kinds that keep running while the instance is moving: they finish an open erasure, which
/// the freeze waits for before it pauses the `privacy` queue last (plan D2 step 5).
#[must_use]
pub fn runs_while_moving(kind: &str) -> bool {
    matches!(kind, "privacy.ledger" | "privacy.handle_request")
}

/// The kinds a fenced target runs while it finishes a restore (plan D6 step 9): what
/// replays and completes erasures, and the file sweep that removes the bytes they leave. Nothing
/// in them sends outside the instance.
#[must_use]
pub fn runs_while_restoring(kind: &str) -> bool {
    runs_while_moving(kind) || kind == "files.sweep"
}

/// A way to close one runtime's sockets after flushing its documents.
type Closer = Arc<dyn Fn() -> futures_core::future::BoxFuture<'static, ()> + Send + Sync>;

/// The collaboration runtimes of this process, which the freeze closes. The modules register
/// theirs when they build them.
#[derive(Clone, Default)]
pub struct CollabRuntimes(Arc<Mutex<Vec<(usize, Closer)>>>);

impl std::fmt::Debug for CollabRuntimes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CollabRuntimes")
            .field("runtimes", &self.all().len())
            .finish()
    }
}

impl CollabRuntimes {
    fn add(&self, key: usize, closer: Closer) -> bool {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if all.iter().any(|(known, _)| *known == key) {
            return false;
        }
        all.push((key, closer));
        true
    }

    /// Registers the Notes runtime (once) and installs the update gate that counts its updates
    /// and refuses them while the instance is moving.
    #[cfg(feature = "bundled-plugins")]
    pub fn register_notes(
        &self,
        runtime: &Arc<wrapt_notes::CollabRuntime>,
        mode: &wrapt_relocation::mode::ModeWatcher,
    ) {
        let rt = Arc::clone(runtime);
        let closer: Closer = Arc::new(move || {
            let rt = Arc::clone(&rt);
            Box::pin(async move { rt.registry().close_for_move().await })
        });
        if self.add(Arc::as_ptr(runtime) as usize, closer) {
            let mode = mode.clone();
            runtime.set_update_gate(Arc::new(move || {
                mode.admit()
                    .ok()
                    .map(|guard| Box::new(guard) as wrapt_notes::UpdateHold)
            }));
        }
    }

    /// Registers the Boards runtime (once), like [`register_notes`](Self::register_notes).
    pub fn register_boards(
        &self,
        runtime: &Arc<wrapt_collab::CollabRuntime>,
        mode: &wrapt_relocation::mode::ModeWatcher,
    ) {
        let rt = Arc::clone(runtime);
        let closer: Closer = Arc::new(move || {
            let rt = Arc::clone(&rt);
            Box::pin(async move { rt.registry().close_for_move().await })
        });
        if self.add(Arc::as_ptr(runtime) as usize, closer) {
            let mode = mode.clone();
            runtime.set_update_gate(Arc::new(move || {
                mode.admit()
                    .ok()
                    .map(|guard| Box::new(guard) as wrapt_collab::UpdateHold)
            }));
        }
    }

    fn all(&self) -> Vec<Closer> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(_, closer)| Arc::clone(closer))
            .collect()
    }
}

/// The freeze hooks over this app's services.
pub struct AppFreezeHooks {
    db: Db,
    clock: Arc<dyn Clock>,
    jobs: Jobs,
    privacy: wrapt_privacy::Privacy,
    loops: Option<Arc<dyn LoopsService>>,
    threads: Arc<dyn ThreadsService>,
    collab: CollabRuntimes,
}

impl AppFreezeHooks {
    /// The hooks over `platform`'s services and the jobs handle.
    #[must_use]
    pub fn new(platform: &crate::Platform, jobs: Jobs) -> Self {
        Self {
            db: platform.db.clone(),
            clock: Arc::clone(&platform.clock),
            jobs,
            privacy: platform.privacy.clone(),
            loops: platform.loops_link.service(),
            threads: wrapt_threads::service(crate::modules::threads::deps(platform)),
            collab: platform.collab.clone(),
        }
    }
}

impl std::fmt::Debug for AppFreezeHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppFreezeHooks").finish_non_exhaustive()
    }
}

impl AppFreezeHooks {
    fn cx(&self) -> Ctx {
        Ctx::system("relocation.freeze", Arc::clone(&self.clock))
    }
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// Whether `queue` belongs to the server; the others are those of plugins.
fn own_queue(jobs: &Jobs, queue: &str) -> bool {
    jobs.queues().iter().any(|own| own.name == queue)
}

/// Holds a queue or lets it go, one of the server or one of a plugin.
async fn hold_queue(
    jobs: &Jobs,
    db: &Db,
    cx: &Ctx,
    queue: &str,
    held: bool,
) -> Result<(), JobsError> {
    match (own_queue(jobs, queue), held) {
        (true, true) => jobs.pause_queue(db, cx, queue).await,
        (true, false) => jobs.resume_queue(db, cx, queue).await,
        (false, held) => jobs.hold_plugin_queue(db, cx, queue, held).await,
    }
}

#[async_trait]
impl FreezeHooks for AppFreezeHooks {
    async fn queue_states(&self) -> Result<Vec<QueueState>, String> {
        let (db, cx) = (&self.db, &self.cx());
        let own = self.jobs.queue_statuses(db, cx).await.map_err(text)?;
        let of_plugins = self.jobs.plugin_queues(db, cx).await.map_err(text)?;
        let queues = own.into_iter().map(|s| (s.name, s.paused));
        Ok(queues
            .chain(of_plugins)
            .map(|(name, paused)| QueueState { name, paused })
            .collect())
    }

    async fn pause_queue(&self, name: &str) -> Result<(), String> {
        hold_queue(&self.jobs, &self.db, &self.cx(), name, true)
            .await
            .map_err(text)
    }

    async fn resume_queue(&self, name: &str) -> Result<(), String> {
        hold_queue(&self.jobs, &self.db, &self.cx(), name, false)
            .await
            .map_err(text)
    }

    async fn freeze_loops(&self) -> Result<u32, String> {
        let Some(loops) = &self.loops else {
            return Ok(0);
        };
        match loops.freeze_for_move(&self.cx()).await {
            Ok(result) => Ok(result.changed),
            // A switched-off module has nothing running.
            Err(LoopsError::Disabled) => Ok(0),
            Err(error) => Err(text(error)),
        }
    }

    async fn unfreeze_loops(&self) -> Result<u32, String> {
        let Some(loops) = &self.loops else {
            return Ok(0);
        };
        match loops.unfreeze_after_move(&self.cx()).await {
            Ok(result) => Ok(result.changed),
            Err(LoopsError::Disabled) => Ok(0),
            Err(error) => Err(text(error)),
        }
    }

    async fn close_collab(&self) {
        for close in self.collab.all() {
            close().await;
        }
    }

    async fn end_marked_threads(&self) -> Result<u32, String> {
        // The administrator's decisions of the worktree check (plan D13): "end" ends the thread
        // through the threads service at the freeze, "leave suspended" is left to the suspension
        // that follows.
        let keys = wrapt_relocation::checks::threads_to_end(&self.db, &self.cx())
            .await
            .map_err(text)?;
        if keys.is_empty() {
            return Ok(0);
        }
        match self.threads.end_threads_for_move(&self.cx(), &keys).await {
            Ok(ended) => Ok(ended),
            Err(ThreadsError::Disabled) => Ok(0),
            Err(error) => Err(text(error)),
        }
    }

    async fn stop_threads(&self) -> Result<u32, String> {
        match self.threads.stop_all_for_move(&self.cx()).await {
            Ok(stopped) => Ok(stopped),
            Err(ThreadsError::Disabled) => Ok(0),
            Err(error) => Err(text(error)),
        }
    }

    async fn settling_sandboxes(&self) -> Result<u32, String> {
        match self.threads.sandboxes_settling_for_move(&self.cx()).await {
            Ok(settling) => Ok(settling),
            Err(ThreadsError::Disabled) => Ok(0),
            Err(error) => Err(text(error)),
        }
    }

    async fn running_job_kinds(&self) -> Result<Vec<String>, String> {
        self.jobs
            .running_kinds(&self.db, &self.cx())
            .await
            .map_err(text)
    }

    async fn open_erasures(&self) -> Result<u32, String> {
        self.privacy
            .open_erasure_count(&self.cx())
            .await
            .map_err(text)
    }
}

impl App {
    /// The freezer of this process with the production options (`[relocation] freeze_timeout_s`).
    #[must_use]
    pub fn freezer(&self) -> Freezer {
        self.freezer_with(FreezeOptions::new(Duration::from_secs(
            self.relocation.freeze_timeout_s,
        )))
    }

    /// The freezer of this process with `options` (tests shorten the waits).
    #[must_use]
    pub fn freezer_with(&self, options: FreezeOptions) -> Freezer {
        let platform = &self.platform;
        Freezer::new(
            platform.db.clone(),
            Arc::clone(&platform.clock),
            platform.mode.clone(),
            self.freeze_hooks(),
            options,
        )
    }

    /// The hooks of the freeze over this app's services (a test wraps them to watch the order).
    #[must_use]
    pub fn freeze_hooks(&self) -> Arc<dyn FreezeHooks> {
        let platform = &self.platform;
        Arc::new(AppFreezeHooks {
            db: platform.db.clone(),
            clock: Arc::clone(&platform.clock),
            jobs: self.jobs.clone(),
            privacy: platform.privacy.clone(),
            loops: platform.loops_link.service(),
            threads: wrapt_threads::service(crate::modules::threads::deps(platform)),
            collab: platform.collab.clone(),
        })
    }
}

/// The task that runs this process's [`wrapt_relocation::mode::ModeWatcher`].
#[must_use]
pub fn mode_task(mode: wrapt_relocation::mode::ModeWatcher) -> crate::supervise::Task {
    crate::supervise::Task::new(
        "relocation.mode",
        move |token: tokio_util::sync::CancellationToken| async move {
            mode.run(token.cancelled_owned()).await;
            Ok::<(), std::convert::Infallible>(())
        },
    )
}

/// The task that tells every realtime socket about the move's state when it changes.
#[must_use]
pub fn banner_task(
    mode: wrapt_relocation::mode::ModeWatcher,
    realtime: wrapt_realtime::Realtime,
) -> crate::supervise::Task {
    crate::supervise::Task::new(
        "relocation.banner",
        move |token: tokio_util::sync::CancellationToken| async move {
            let mut changes = mode.subscribe();
            let mut announce_normal = false;
            loop {
                let snapshot = changes.borrow_and_update().clone();
                announce_normal |= snapshot.mode != wrapt_relocation_api::Mode::Normal;
                crate::realtime::apply_move_state(&realtime, &snapshot, announce_normal);
                tokio::select! {
                    () = token.cancelled() => break,
                    changed = changes.changed() => {
                        if changed.is_err() {
                            break;
                        }
                    }
                }
            }
            Ok::<(), std::convert::Infallible>(())
        },
    )
}
