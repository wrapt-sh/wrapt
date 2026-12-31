//! The adapter of the Notes module (module author guide §1).

use std::convert::Infallible;
use std::sync::{Arc, OnceLock};

use futures_core::future::BoxFuture;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_files::{FilesDeps, FilesPrivacy};
use wrapt_notes::collab::DocOps;
use wrapt_notes::{CollabRuntime, FilesEraseError, FilesEraser, FilesErasure, NotesDeps};
use wrapt_realtime::{CollectionSpec, RealtimeConfig};

use crate::supervise::Task;
use crate::{AppBuilder, Platform, ServerExtension};

/// Erases a purged page's files through the files service's privacy operations with a system
/// context (module author guide section 13), so Notes depends only on its own interface.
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
            let cx = Ctx::system("notes.purge", self.clock.clone());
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
}

/// The handles the shell adapter fills or reads: Notes' attachment/comment handle (filled when
/// the routes are built), the proposal gate (filled when the shell's deps exist) and the
/// `notes.edit` apply handler's dependencies (filled by a job factory in every process role, its
/// collaboration operations by the routes of a server).
#[derive(Clone)]
pub(crate) struct NotesLate {
    pub(crate) handle: wrapt_notes::LateAttachments,
    pub(crate) gate: wrapt_notes::LateGate,
    pub(crate) handler: wrapt_notes::LateEditHandler,
    pub(crate) tools: wrapt_notes::LateNotesTools,
}

/// What the module takes from the platform handles.
/// A demo failure as the registry reports it: a fenced module answers `unavailable`.
fn demo_error(e: wrapt_notes_api::NotesError) -> String {
    match e {
        wrapt_notes_api::NotesError::Unavailable => crate::demo::UNAVAILABLE.to_owned(),
        other => other.to_string(),
    }
}

pub(super) fn deps(p: &Platform, gate: &wrapt_notes::LateGate) -> NotesDeps {
    NotesDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        people: Arc::new(p.identity.clone()),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        authenticator: Arc::new(p.identity.clone()),
        recheck: p.user_recheck.clone(),
        realtime: RealtimeConfig {
            app_origin: p.http.app_origin.clone(),
            session_cookie: p.identity.session_cookie_name().to_owned(),
            ..RealtimeConfig::default()
        },
        jobs: p.late_jobs.clone(),
        gate: gate.clone(),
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
        directory: Arc::new(p.projects.clone()),
        // The collaboration socket, the leader and the Files policy ask the plugin gate (PL7).
        probe: Arc::new(p.plugin_gate.clone()),
    }
}

/// Registers the module: stores the handles it makes in `late` and reads the ones it needs.
pub(crate) fn register(app: &mut AppBuilder, late: &super::lates::Lates) {
    late.notes.set(build(app));
}

/// What Notes adds to the shell: the kinds of the agent edits it holds back for review, its Inbox
/// types, who may comment on a page (role at least commenter, plan D20), and the shell's proposal
/// gate and comments, which its edits and tools go through.
pub(crate) fn shell(parts: &mut super::shell_parts::ShellParts, late: &super::lates::Lates) {
    let notes = late.notes.get();
    parts.proposals([wrapt_notes::edit_handler(notes.handler.clone())]);
    parts.proposals(wrapt_notes::write_handlers(notes.handler.clone()));
    parts.inbox(
        wrapt_notes_api::MODULE,
        wrapt_notes::inbox_types(),
        wrapt_notes::inbox_describers(),
    );
    parts.comments(
        wrapt_notes_api::MODULE,
        wrapt_notes_api::PREFIX,
        wrapt_notes::comment_policy(notes.handle.clone()),
    );
    parts.bind(move |_, shell| {
        notes.tools.set_comments(shell.comments());
        notes
            .gate
            .set(Arc::new(wrapt_notes::ProposalGate(shell.proposals())));
    });
}

/// Feeds the module's registration items to the builder.
fn build(app: &mut AppBuilder) -> NotesLate {
    app.module(wrapt_notes_api::MODULE, wrapt_notes::SCHEMA)
        .migrations(wrapt_notes::migrator_spec())
        .graph(wrapt_notes::module_graph())
        .events(wrapt_notes::module_events());
    for spec in wrapt_notes::settings() {
        app.setting(spec);
    }
    app.registry_source_with(|db| wrapt_notes::registry_source(db.clone()));
    app.search_provider_with(|db| wrapt_notes::search_provider(db.clone()));
    // Restricted spaces are principal sets: their pages are visible to members through the
    // ordinary ADR-0009 predicate (plan D3).
    app.membership_provider_with(|db| wrapt_notes::membership_provider(db.clone()));
    // One collaboration runtime per process (plan D1): the routes (for `min_version` reads),
    // the server extension below and later the apply handler share it through this cell. A
    // worker-only process never builds it.
    let runtime: Arc<OnceLock<Arc<CollabRuntime>>> = Arc::new(OnceLock::new());
    let routes_runtime = Arc::clone(&runtime);
    // Files on pages (plan D21): the policy is registered now and filled when the routes are built.
    let late = wrapt_notes::LateAttachments::new();
    let gate = wrapt_notes::LateGate::new();
    let handler = wrapt_notes::LateEditHandler::new();
    let tools = wrapt_notes::LateNotesTools::new();
    for tool in wrapt_notes::mcp_tools(tools.clone()) {
        app.mcp_tool(tool);
    }
    let notes_late = NotesLate {
        handle: late.clone(),
        gate: gate.clone(),
        handler: handler.clone(),
        tools: tools.clone(),
    };
    app.attachment_policy(
        wrapt_notes_api::MODULE,
        wrapt_notes::attachment_policy(late.clone()),
    );
    let routes_gate = gate.clone();
    let routes_handler = handler.clone();
    let routes_tools = tools.clone();
    app.routes_with(move |p| {
        late.set(deps(p, &routes_gate));
        let runtime =
            routes_runtime.get_or_init(|| wrapt_notes::collab_runtime(deps(p, &routes_gate)));
        let ops = DocOps::with_runtime((**runtime).clone());
        // A server reaches its own leader runtime directly (an approval runs here); a worker
        // never gets here and goes through the request queue.
        routes_handler.set_deps(deps(p, &routes_gate));
        routes_handler.set_ops(ops.clone());
        routes_tools.set_ops(ops.clone());
        wrapt_notes::routes_with_ops(deps(p, &routes_gate), ops)
    });
    let extension_gate = gate.clone();
    app.server_extension_with(wrapt_notes_api::MODULE, move |p| {
        let runtime = Arc::clone(
            runtime.get_or_init(|| wrapt_notes::collab_runtime(deps(p, &extension_gate))),
        );
        // The move's freeze closes this runtime's sockets and counts its updates (OV4f D2).
        p.collab.register_notes(&runtime, &p.mode);
        ServerExtension {
            router: runtime.router(),
            tasks: vec![Task::new("notes.collab", move |token| async move {
                runtime.run(token).await;
                Ok::<(), Infallible>(())
            })],
        }
    });
    // The projection job (plan D11): a flush of people's changes enqueues it, a worker runs it.
    let project_gate = gate.clone();
    let project_handler = handler;
    let project_attachments = notes_late.handle.clone();
    app.job_kind_with(move |p| {
        let notes = deps(p, &project_gate);
        // Job factories run in every process role: the `notes.edit` apply handler (the shell's
        // reconciliation runs in workers) is bound here too.
        project_handler.set_deps(notes.clone());
        project_attachments.set(notes.clone());
        tools.set(
            notes.clone(),
            Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
                db: p.db.clone(),
                graph: p.graph.clone(),
                // `notes.search` may name a project (ADR-0112).
                projects: Some(Arc::new(p.projects.clone())),
            })),
        );
        // The purge handler (PL7, ADR-0115): the platform's plugin purges call it for `notes`.
        let search = Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            projects: None,
        }));
        p.plugin_purges
            .register(Arc::new(wrapt_notes::NotesPluginPurge::new(
                notes.clone(),
                search,
                wrapt_files::service(p.files_deps()),
            )));
        // The purge fence is cleared when the plugin is enabled again; the gate opens after it.
        let for_enable = notes.clone();
        p.plugin_gate.on_enable(
            wrapt_notes_api::MODULE,
            Arc::new(move |started| {
                let deps = for_enable.clone();
                Box::pin(async move {
                    let cx = Ctx::system("notes.enable", deps.clock.clone());
                    // Only a fence set before this enable began: a later purge keeps it.
                    wrapt_notes::clear_purge_fence_before(&deps, &cx, started)
                        .await
                        .map_err(|e| e.to_string())
                })
            }),
        );
        wrapt_notes::project_job(notes)
    });
    // A child page's link in its parent's body (plan H5).
    let child_gate = gate.clone();
    app.job_kind_with(move |p| wrapt_notes::child_block_job(deps(p, &child_gate)));
    // Compaction runs in a worker and needs no leader (plan D7).
    app.job_kind_with(|p| wrapt_notes::compact_job(p.clock.clone()));
    app.schedule(wrapt_notes::compact_schedule());
    // Cleanup that needs no leader; later groups extend the job (plan D4, D10).
    let housekeeping_gate = gate.clone();
    app.job_kind_with(move |p| wrapt_notes::housekeeping_job(deps(p, &housekeeping_gate)));
    app.schedule(wrapt_notes::housekeeping_schedule());
    // Retention of the page-creation ledger (retention plan D1); runs fenced or disabled.
    app.job_kind_with(|p| wrapt_notes::retention_logs::retention_job((*p.retention).clone()));
    app.schedule(wrapt_notes::retention_logs::retention_schedule());
    // PJ3 (ADR-0112): the project backfill and the module's report to the rollout gate.
    let adoption = Arc::new(wrapt_notes::NotesAdoption::new());
    app.project_adoption(adoption.clone());
    let backfill_gate = gate.clone();
    app.job_kind_with(move |p| {
        let deps = deps(p, &backfill_gate);
        adoption.bind(&deps);
        wrapt_notes::project_backfill_job(&deps)
    });
    app.schedule(wrapt_notes::project_backfill_schedule());
    // The C15 privacy handler (SV7 D11): its document rewrites go through the collaboration
    // leader's request queue (a privacy task may run in a worker); `notes.trash` and
    // `notes.agent_edit` are sweeper rules run through its `expire`.
    let privacy_gate = gate.clone();
    app.privacy_with(move |p| {
        let ops = DocOps::queue_only(
            p.db.clone(),
            p.clock.clone(),
            wrapt_notes::CollabConfig::default().request_deadline,
        );
        wrapt_notes::privacy_entry(
            Arc::new(wrapt_notes::NotesPrivacy::new(deps(p, &privacy_gate), ops)),
            p.retention.notes_version_days,
        )
    });
    app.collection(CollectionSpec::new(
        wrapt_notes_api::COLLECTION,
        wrapt_notes_api::PREFIX,
    ));
    let (demo_apply, demo_remove, demo_status) = (gate.clone(), gate.clone(), gate.clone());
    app.demo_seeder(
        wrapt_notes_api::MODULE,
        move |p, cx| {
            let gate = demo_apply.clone();
            Box::pin(async move {
                wrapt_notes::apply_demo(&deps(p, &gate), cx)
                    .await
                    .map(|created| crate::demo::DemoApplied {
                        created,
                        skipped: None,
                    })
                    .map_err(demo_error)
            })
        },
        move |p, cx| {
            let gate = demo_remove.clone();
            Box::pin(async move {
                wrapt_notes::remove_demo(&deps(p, &gate), cx)
                    .await
                    .map(|r| crate::demo::DemoRemoved {
                        removed: r.removed,
                        kept: r.kept,
                    })
                    .map_err(demo_error)
            })
        },
        move |p, _cx| {
            let gate = demo_status.clone();
            Box::pin(async move {
                wrapt_notes::demo_status(&deps(p, &gate))
                    .await
                    .map_err(demo_error)
            })
        },
    );
    let seed_gate = gate;
    app.seeder(wrapt_notes_api::MODULE, move |p, cx| {
        let seed_gate = seed_gate.clone();
        Box::pin(async move {
            wrapt_notes::seed(&deps(p, &seed_gate), cx)
                .await
                .map_err(|e| e.to_string())
        })
    });
    notes_late
}
