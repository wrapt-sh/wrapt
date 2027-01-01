//! The adapter of the Boards module (module author guide §1).

use std::convert::Infallible;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_core::future::BoxFuture;
use tokio_util::sync::CancellationToken;
use wrapt_boards::collab::{
    Availability, CollabRuntime, DocOps, JobTrigger, NoProjection, SocketDeps, YrsDocs,
    collab_routes, collab_runtime, collab_runtime_gated, queue_docs,
};
use wrapt_boards::{
    BoardDocs, BoardsDeps, BoardsPluginPurge, BoardsPrivacy, FilesEraseError, FilesEraser,
    FilesErasure, LateBoards, LateBoardsTools, LateComments, LateEditHandler, LateGate,
    THUMBNAIL_FILE_NAME,
};
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::time::Clock;
use wrapt_files::{FilesDeps, FilesPrivacy};
use wrapt_realtime::handshake::RecheckTarget;
use wrapt_realtime::{CollectionSpec, RealtimeConfig};

use crate::plugin_gate::PluginGate;
use crate::supervise::Task;
use crate::{AppBuilder, Platform, ServerExtension};

/// Erases a purged board's files through the files service's privacy operations with a system
/// context, so Boards depends only on its own interface.
struct FilesBridge {
    privacy: FilesPrivacy,
    clock: Arc<dyn Clock>,
}

impl FilesEraser for FilesBridge {
    fn erase_owners<'a>(
        &'a self,
        owner_ids: &'a [uuid::Uuid],
    ) -> BoxFuture<'a, Result<FilesErasure, FilesEraseError>> {
        Box::pin(async move {
            let cx = Ctx::system("boards.purge", self.clock.clone());
            self.privacy
                .erase_owners(&cx, owner_ids)
                .await
                .map(|done| FilesErasure {
                    erased: done.erased,
                    retained_on_hold: done.retained_on_hold,
                    pending: done.purge_pending,
                    tracked_until: done.tracked_until,
                })
                .map_err(|e| FilesEraseError(e.to_string()))
        })
    }

    fn retire<'a>(
        &'a self,
        file_id: uuid::Uuid,
    ) -> BoxFuture<'a, Result<FilesErasure, FilesEraseError>> {
        Box::pin(async move {
            let cx = Ctx::system("boards.thumbnail", self.clock.clone());
            self.privacy
                .retire_file(&cx, file_id)
                .await
                .map(|done| FilesErasure {
                    erased: done.erased,
                    retained_on_hold: done.retained_on_hold,
                    pending: done.purge_pending,
                    tracked_until: done.tracked_until,
                })
                .map_err(|e| FilesEraseError(e.to_string()))
        })
    }

    fn is_board_thumbnail<'a>(
        &'a self,
        file_id: uuid::Uuid,
        board_key: &'a str,
    ) -> BoxFuture<'a, Result<bool, FilesEraseError>> {
        Box::pin(async move {
            let cx = Ctx::system("boards.thumbnail", self.clock.clone());
            self.privacy
                .is_ready_image_of(&cx, file_id, board_key, THUMBNAIL_FILE_NAME)
                .await
                .map_err(|e| FilesEraseError(e.to_string()))
        })
    }
}

/// The handles the shell adapter fills or reads: the attachment/comment handle (filled when the
/// routes are built), the proposal gate and the shell's comment service (filled when the shell's
/// deps exist), the `boards.edit` and `boards.create` apply handlers' dependencies and the agent
/// tools' (both filled by a job factory in every process role).
#[derive(Clone, Default)]
pub(crate) struct BoardsLate {
    pub(crate) handle: LateBoards,
    pub(crate) gate: LateGate,
    pub(crate) comments: LateComments,
    pub(crate) handler: LateEditHandler,
    pub(crate) tools: LateBoardsTools,
    /// The rollout gate's report (ADR-0112), bound with the deps by the backfill job's factory.
    pub(crate) adoption: wrapt_boards::LateAdoption,
}

/// What the module takes from the platform handles; `docs` is how this process reaches the
/// boards' documents: the collaboration runtime where it runs, the request queue elsewhere.
pub(super) fn deps(p: &Platform, docs: Arc<dyn BoardDocs>, late: &BoardsLate) -> BoardsDeps {
    BoardsDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        people: Arc::new(p.identity.clone()),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        docs,
        // Bound by the shell's job factory (the proposal gate and the comment service).
        gate: late.gate.clone(),
        comments: late.comments.clone(),
        directory: Arc::new(p.projects.clone()),
        files_eraser: Arc::new(FilesBridge {
            privacy: FilesPrivacy::new(FilesDeps {
                db: p.db.clone(),
                graph: p.graph.clone(),
                events: p.events.clone(),
                clock: p.clock.clone(),
                store: p.files.store.clone(),
                config: p.files.config.clone(),
                policies: p.attachment_policies.clone(),
                media_toolchain: p.files.media_toolchain.clone(),
            }),
            clock: p.clock.clone(),
        }),
    }
}

/// Whether the Boards plugin is enabled, asked of the plugin gate (PL7).
fn available(gate: &PluginGate) -> Availability {
    let gate = gate.clone();
    Arc::new(move || gate.module_enabled(wrapt_boards_api::MODULE))
}

/// The collaboration runtime of this process (one per process).
fn runtime(p: &Platform) -> Arc<CollabRuntime> {
    // The projection job (`boards.project`) is enqueued from the flush hook, two seconds out.
    collab_runtime_gated(
        p.db.clone(),
        p.clock.clone(),
        p.settings.clone(),
        Arc::new(JobTrigger::new(p.late_jobs.clone())),
        p.events.clone(),
        Arc::new(p.projects.clone()),
        available(&p.plugin_gate),
    )
}

/// Documents reached through the queue: for jobs, which may run in a worker.
fn queued(p: &Platform) -> Arc<dyn BoardDocs> {
    Arc::new(queue_docs(p.db.clone(), p.clock.clone()))
}

/// Cancels its token when dropped, so a temporary runtime stops even when the run that started it
/// is cancelled (a dropped request) before `stop` is reached.
struct CancelOnDrop(CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// A temporary collaboration runtime: its cancel-on-drop guard and its task.
struct Temporary {
    guard: CancelOnDrop,
    task: tokio::task::JoinHandle<()>,
}

/// How long a temporary runtime waits to become leader before the request queue serves instead.
const LEADER_WAIT: Duration = Duration::from_secs(10);

/// The documents of one seed or demo run. A running server hands over its own collaboration
/// runtime, which already leads, and nothing is started. Only a process without one (the `seed`
/// command runs no server) starts a temporary runtime; where another process leads, the request
/// queue serves the documents instead.
struct RunDocs {
    docs: Arc<dyn BoardDocs>,
    temporary: Option<Temporary>,
}

impl RunDocs {
    async fn start(p: &Platform, server: Option<Arc<dyn BoardDocs>>) -> Self {
        Self::start_with(
            server,
            LEADER_WAIT,
            || {
                collab_runtime(
                    p.db.clone(),
                    p.clock.clone(),
                    p.settings.clone(),
                    Arc::new(NoProjection),
                    p.events.clone(),
                    Arc::new(p.projects.clone()),
                )
            },
            || queued(p),
        )
        .await
    }

    /// `leader_wait` bounds the wait for a temporary runtime to lead; `runtime` and `queue` build
    /// the temporary runtime and the queue fallback, neither is called when `server` is given.
    async fn start_with(
        server: Option<Arc<dyn BoardDocs>>,
        leader_wait: Duration,
        runtime: impl FnOnce() -> Arc<CollabRuntime>,
        queue: impl FnOnce() -> Arc<dyn BoardDocs>,
    ) -> Self {
        if let Some(docs) = server {
            return Self {
                docs,
                temporary: None,
            };
        }
        let runtime = runtime();
        let token = CancellationToken::new();
        let guard = CancelOnDrop(token.clone());
        let task = {
            let rt = Arc::clone(&runtime);
            tokio::spawn(async move { stopped(rt.run(token).await) })
        };
        let polls = leader_wait.as_millis() / 100;
        for _ in 0..polls {
            if runtime.is_leader() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let docs: Arc<dyn BoardDocs> = if runtime.is_leader() {
            Arc::new(YrsDocs::new(DocOps::with_runtime((*runtime).clone())))
        } else {
            queue()
        };
        Self {
            docs,
            temporary: Some(Temporary { guard, task }),
        }
    }

    async fn stop(self) {
        if let Some(Temporary { guard, task }) = self.temporary {
            guard.0.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(10), task).await;
        }
    }
}

/// Says in the log what a stop could not save. Pages that are open send it again.
fn stopped(ended: Result<(), impl std::fmt::Display>) {
    if let Err(error) = ended {
        tracing::warn!(%error, "the boards stopped before everything was saved");
    }
}

/// Seeds the fictional boards. The sample retrospective is built through the document store, so
/// the seed starts a collaboration runtime of its own for the run.
async fn seed(p: &Platform, cx: &Ctx, late: &BoardsLate) -> Result<(), String> {
    let run = RunDocs::start(p, None).await;
    let result = wrapt_boards::seed(&deps(p, run.docs.clone(), late), cx)
        .await
        .map_err(|e| e.to_string());
    run.stop().await;
    result
}

/// A demo failure as the registry reports it: a fenced module answers `unavailable`.
fn demo_error(e: wrapt_boards_api::BoardsError) -> String {
    match e {
        wrapt_boards_api::BoardsError::Unavailable => crate::demo::UNAVAILABLE.to_owned(),
        other => other.to_string(),
    }
}

/// The demo board is built through the document store, like the seed.
async fn demo_apply(
    p: &Platform,
    cx: &Ctx,
    late: &BoardsLate,
    server: Option<Arc<dyn BoardDocs>>,
) -> Result<crate::demo::DemoApplied, String> {
    let run = RunDocs::start(p, server).await;
    let result = wrapt_boards::apply_demo(&deps(p, run.docs.clone(), late), cx)
        .await
        .map(|created| crate::demo::DemoApplied {
            created,
            skipped: None,
        })
        .map_err(demo_error);
    run.stop().await;
    result
}

/// Registers the module: stores the handles it makes in `late` and reads the ones it needs.
pub(crate) fn register(app: &mut AppBuilder, late: &super::lates::Lates) {
    late.boards.set(build(app));
}

/// What Boards adds to the shell: the kinds of the agent edits and board creations it holds back
/// for review, its Inbox types, who may comment on a board (role at least commenter), and the
/// shell's proposal gate and comments (`include_comments` reads through them).
pub(crate) fn shell(parts: &mut super::shell_parts::ShellParts, late: &super::lates::Lates) {
    let boards = late.boards.get();
    parts.proposals(wrapt_boards::apply_handlers(boards.handler.clone()));
    parts.inbox(
        wrapt_boards_api::MODULE,
        wrapt_boards::inbox_types(),
        wrapt_boards::inbox_describers(),
    );
    parts.comments(
        wrapt_boards_api::MODULE,
        wrapt_boards_api::PREFIX,
        wrapt_boards::comment_policy(boards.handle.clone()),
    );
    parts.bind(move |_, shell| {
        boards
            .gate
            .set(Arc::new(wrapt_boards::ProposalGate(shell.proposals())));
        boards.comments.set(shell.comments());
    });
}

/// Feeds the module's registration items to the builder; returns the handle the comment policy
/// shares with the attachment policy (filled when the routes are built).
fn build(app: &mut AppBuilder) -> BoardsLate {
    app.module(wrapt_boards_api::MODULE, wrapt_boards::SCHEMA)
        .migrations(wrapt_boards::migrator_spec())
        .graph(wrapt_boards::module_graph())
        .events(wrapt_boards::module_events());
    for spec in wrapt_boards::settings() {
        app.setting(spec);
    }
    // The C15 handler: its document rewrites go through the leader's request queue (a privacy
    // task may run in a worker); `boards.trash`, `boards.auto_version` and `boards.agent_edit`
    // are sweeper rules run through its `expire`.
    let boards_late = BoardsLate::default();
    let privacy_late = boards_late.clone();
    app.privacy_with(move |p| {
        wrapt_boards::privacy_entry(Arc::new(BoardsPrivacy::new(deps(
            p,
            queued(p),
            &privacy_late,
        ))))
    });
    // The agent tools (ADR-0103): registered now, their dependencies filled by a job factory.
    for tool in wrapt_boards::mcp_tools(boards_late.tools.clone()) {
        app.mcp_tool(tool);
    }
    // Files on boards (ADR-0014): the policy is registered now and filled when the routes are
    // built; the shell's comment policy shares the handle.
    let late = boards_late.handle.clone();
    app.attachment_policy(
        wrapt_boards_api::MODULE,
        wrapt_boards::attachment_policy_gated(late.clone(), available(&app.plugin_gate)),
    );
    let routes_late = late.clone();
    app.registry_source_with(|db| wrapt_boards::registry_source(db.clone()));
    app.search_provider_with(|db| wrapt_boards::search_provider(db.clone()));
    // One collaboration runtime per process: the routes (server operations on documents) and
    // the server extension (the socket and the leader task) share it. A worker-only process
    // never builds it.
    let shared: Arc<OnceLock<Arc<CollabRuntime>>> = Arc::new(OnceLock::new());
    let routes_runtime = Arc::clone(&shared);
    let routes_cells = boards_late.clone();
    // The documents of this server's own runtime, which the demo apply uses as they are.
    let server_docs: Arc<OnceLock<Arc<dyn BoardDocs>>> = Arc::new(OnceLock::new());
    let routes_server_docs = Arc::clone(&server_docs);
    app.routes_with(move |p| {
        let rt = routes_runtime.get_or_init(|| runtime(p));
        let docs = YrsDocs::new(DocOps::with_runtime((**rt).clone()));
        let _ = routes_server_docs.set(Arc::new(docs.clone()));
        // A server's tools reach its own leader directly; a worker's go through the queue.
        routes_cells.tools.set_docs(Arc::new(docs.clone()));
        routes_late.set(deps(p, Arc::new(docs.clone()), &routes_cells));
        wrapt_boards::routes(deps(p, Arc::new(docs), &routes_cells))
    });
    app.server_extension_with(wrapt_boards_api::MODULE, move |p| {
        let rt = Arc::clone(shared.get_or_init(|| runtime(p)));
        // The move's freeze closes this runtime's sockets and counts its updates (OV4f D2).
        p.collab.register_boards(&rt, &p.mode);
        let identity = p.identity.clone();
        let evict = p.identity.clone();
        let socket = SocketDeps {
            authenticator: Arc::new(identity),
            realtime: RealtimeConfig {
                app_origin: p.http.app_origin.clone(),
                session_cookie: p.identity.session_cookie_name().to_owned(),
                ..RealtimeConfig::default()
            },
            recheck: p.user_recheck.clone(),
            evict_cached_user: Arc::new(move |user: UserId| evict.evict_cached_user(user)),
        };
        let router = p
            .plugin_gate
            .guard_router(collab_routes(&rt, socket), wrapt_boards_api::MODULE);
        // Open sessions re-evaluate at once when the plugin state changes (the 10 s
        // re-authentication tick is the fallback).
        let (gate, recheck) = (p.plugin_gate.clone(), p.user_recheck.clone());
        ServerExtension {
            router,
            tasks: vec![
                Task::new("boards.collab", move |token| async move {
                    stopped(rt.run(token).await);
                    Ok::<(), Infallible>(())
                }),
                Task::new("boards.collab.nudge", move |token| async move {
                    let mut last = gate.module_enabled(wrapt_boards_api::MODULE);
                    loop {
                        tokio::select! {
                            () = token.cancelled() => break,
                            () = tokio::time::sleep(Duration::from_millis(250)) => {}
                        }
                        let now = gate.module_enabled(wrapt_boards_api::MODULE);
                        if now != last {
                            last = now;
                            recheck.notify(RecheckTarget::All);
                        }
                    }
                    Ok::<(), Infallible>(())
                }),
            ],
        }
    });
    // The projection sweep and the request ledger, and the daily automatic version. (The trash
    // purge and the retention of versions and agent edits are privacy-sweeper rules.) Jobs may
    // run in a worker, so their documents go through the leader's request queue.
    let housekeeping_late = boards_late.clone();
    app.job_kind_with(move |p| {
        wrapt_boards::housekeeping_job(deps(p, queued(p), &housekeeping_late))
    });
    app.schedule(wrapt_boards::housekeeping_schedule());
    let autoversion_late = boards_late.clone();
    app.job_kind_with(move |p| {
        wrapt_boards::autoversion_job(deps(p, queued(p), &autoversion_late))
    });
    // The projection of a board's document: index, links, count, the compaction watermark. Job
    // factories run in every process role, so the apply handlers of `boards.edit` and
    // `boards.create` (the shell's reconciliation runs in workers) and the agent tools are bound
    // here too.
    let project_late = boards_late.clone();
    app.job_kind_with(move |p| {
        let boards = deps(p, queued(p), &project_late);
        project_late.handler.set_deps(boards.clone());
        let search = Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            projects: None,
        }));
        project_late.tools.set(boards.clone(), search.clone());
        // The purge handler (PL7, ADR-0115): the platform's plugin purges call it for `boards`.
        p.plugin_purges.register(Arc::new(BoardsPluginPurge::new(
            boards.clone(),
            search,
            wrapt_files::service(p.files_deps()),
            p.late_jobs.clone(),
        )));
        // The purge fence is cleared when the plugin is enabled again; the gate opens after it.
        let for_enable = boards.clone();
        p.plugin_gate.on_enable(
            wrapt_boards_api::MODULE,
            Arc::new(move |started| {
                let deps = for_enable.clone();
                Box::pin(async move {
                    let cx = Ctx::system("boards.enable", deps.clock.clone());
                    // Only a fence set before this enable began: a later purge keeps it.
                    wrapt_boards::clear_purge_fence_before(&deps, &cx, started)
                        .await
                        .map_err(|e| e.to_string())
                })
            }),
        );
        wrapt_boards::project_job(boards)
    });
    app.schedule(wrapt_boards::autoversion_schedule());
    // Projects (ADR-0112): the backfills of `project_id` and the report the rollout gate reads.
    let adoption_late = boards_late.clone();
    app.job_kind_with(move |p| {
        let boards = deps(p, queued(p), &adoption_late);
        adoption_late.adoption.bind(boards.clone());
        wrapt_boards::projects_backfill_job(boards)
    });
    app.schedule(wrapt_boards::projects_backfill_schedule());
    app.project_adoption(boards_late.adoption.report());
    // The periodic folding of update rows into the snapshot (ADR-0101 section 3), which the
    // projection's watermark gates.
    app.job_kind_with(|p| wrapt_boards::compact_job(p.clock.clone()));
    app.schedule(wrapt_boards::compact_schedule());
    app.collection(CollectionSpec::new(
        wrapt_boards_api::COLLECTION,
        wrapt_boards_api::PREFIX,
    ));
    let apply_server_docs = Arc::clone(&server_docs);
    let (apply_late, remove_late, status_late) = (
        boards_late.clone(),
        boards_late.clone(),
        boards_late.clone(),
    );
    app.demo_seeder(
        wrapt_boards_api::MODULE,
        move |p, cx| {
            let late = apply_late.clone();
            let server = apply_server_docs.get().cloned();
            Box::pin(async move { demo_apply(p, cx, &late, server).await })
        },
        move |p, cx| {
            let late = remove_late.clone();
            Box::pin(async move {
                wrapt_boards::remove_demo(&deps(p, queued(p), &late), cx)
                    .await
                    .map(|r| crate::demo::DemoRemoved {
                        removed: r.removed,
                        kept: r.kept,
                    })
                    .map_err(demo_error)
            })
        },
        move |p, _cx| {
            let late = status_late.clone();
            Box::pin(async move {
                wrapt_boards::demo_status(&deps(p, queued(p), &late))
                    .await
                    .map_err(demo_error)
            })
        },
    );
    let seed_late = boards_late.clone();
    app.seeder(wrapt_boards_api::MODULE, move |p, cx| {
        let seed_late = seed_late.clone();
        Box::pin(async move { seed(p, cx, &seed_late).await })
    });
    boards_late
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A running server's own documents are used at once: nothing is spawned, no leader wait.
    #[tokio::test]
    async fn the_servers_own_documents_are_used_without_a_temporary_runtime() {
        let server: Arc<dyn BoardDocs> = Arc::new(wrapt_boards::NoDocs);
        let run = RunDocs::start_with(
            Some(Arc::clone(&server)),
            // The old wait: the test would take this long if the leader loop were awaited.
            Duration::from_secs(3600),
            || unreachable!("no temporary runtime when the server has one"),
            || unreachable!("no queue fallback when the server has one"),
        )
        .await;
        assert!(run.temporary.is_none());
        assert!(Arc::ptr_eq(&run.docs, &server));
        run.stop().await;
    }

    /// Dropping the guard (a cancelled request) cancels the temporary runtime's token.
    #[test]
    fn dropping_the_guard_cancels_the_token() {
        let token = CancellationToken::new();
        let guard = CancelOnDrop(token.clone());
        assert!(!token.is_cancelled());
        drop(guard);
        assert!(token.is_cancelled());
    }
}
