//! Boards as a plugin that is a program of its own.
//!
//! The work is that of the module in `crates/modules/boards`. This crate gives it what it gets in
//! the server from the composition root: the database, the document engine, the people, the files
//! and the questions to Wrapt. The engine is the only one, so whoever changes a board, a browser, an
//! agent, a job or the erasure of a person, does it there.
//!
//! What only the module in the server has: demo boards and seeds, the purge that leaves the tables,
//! and the adoption of boards that are older than projects.

use std::sync::{Arc, OnceLock};

use wrapt_boards::collab::{
    COLLAB_PATH, CollabRuntime, DocOps, JobTrigger, SocketDeps, YrsDocs, collab_routes,
    collab_runtime_in_a_program,
};
use wrapt_boards::{
    BoardsDeps, BoardsPrivacy, LateBoards, LateBoardsTools, LateComments, LateEditHandler,
    LateGate, ProposalGate,
};
use wrapt_boards_api::{COLLECTION, MODULE, PREFIX};
use wrapt_jobs::{JobHandler, JobSpec, QueueSpec, StaticSchedule};
use wrapt_mcp_api::Access;
use wrapt_plugin_runtime::{Host, NotSaved, PluginBuilder, WebSockets};
use wrapt_realtime::CollectionSpec;

/// How many of its jobs run at once.
const JOBS: u32 = 4;

/// The open boards, shared by everything that changes one.
#[derive(Clone, Default)]
struct OpenBoards(Arc<OnceLock<Arc<CollabRuntime>>>);

impl OpenBoards {
    fn engine(&self, host: &Host) -> Arc<CollabRuntime> {
        let engine = || {
            collab_runtime_in_a_program(
                host.db.clone(),
                host.clock.clone(),
                host.settings.clone(),
                Arc::new(JobTrigger::new(host.jobs.clone())),
                host.events.clone(),
                host.projects(),
            )
        };
        self.0.get_or_init(engine).clone()
    }

    fn deps(&self, host: &Host) -> BoardsDeps {
        let (gate, comments) = (LateGate::new(), LateComments::new());
        gate.set(Arc::new(ProposalGate(host.proposals())));
        comments.set(host.comment_counts());
        let engine = CollabRuntime::clone(&self.engine(host));
        BoardsDeps {
            db: host.db.clone(),
            graph: host.graph.clone(),
            events: host.events.clone(),
            people: host.people(),
            settings: host.settings.clone(),
            clock: host.clock.clone(),
            docs: Arc::new(YrsDocs::new(DocOps::in_process(engine))),
            files_eraser: wrapt_boards::board_files(host.record_files(), host.clock.clone()),
            gate,
            comments,
            directory: host.projects(),
        }
    }

    /// The sockets of the browsers, and the engine.
    fn live(&self, host: &Host) -> WebSockets {
        let engine = self.engine(host);
        let sign_in = host.sign_in.clone();
        let socket = SocketDeps {
            realtime: sign_in.realtime(),
            recheck: sign_in.recheck(),
            evict_cached_user: Arc::new(|_| {}),
            authenticator: Arc::new(sign_in),
        };
        WebSockets {
            routes: collab_routes(&engine, socket),
            run: Arc::new(move |end| {
                let engine = engine.clone();
                Box::pin(async move { engine.run(end).await.map_err(|_| NotSaved) })
            }),
        }
    }
}

/// Registers everything Boards offers. It is what the adapter in the server registers, and the
/// manifest in `package/` must say the same.
pub fn register(plugin: &mut PluginBuilder) {
    let boards = OpenBoards::default();
    // What registers before there is a `Host` gets its surroundings with the routes, which are
    // made before the program answers or works on anything.
    let (tools, edits) = (LateBoardsTools::new(), LateEditHandler::new());
    let (own, tool_cell, edit_cell) = (boards.clone(), tools.clone(), edits.clone());
    plugin
        .graph(wrapt_boards::module_graph())
        .events(wrapt_boards::module_events())
        .routes_with(move |host| {
            let deps = own.deps(host);
            tool_cell.set(deps.clone(), host.search());
            edit_cell.set_deps(deps.clone());
            wrapt_boards::routes(deps)
        })
        .collection(CollectionSpec::new(COLLECTION, PREFIX));
    for setting in wrapt_boards::settings() {
        plugin.setting(setting);
    }
    for tool in wrapt_boards::mcp_tools(tools) {
        if tool.access == Access::Read {
            plugin.mcp_tool_with(|_| tool);
        } else {
            // Every one of them files a proposal when the agent's changes need a review.
            plugin.reviewed_tool_with(|_| tool);
        }
    }
    plugin.apply_handlers_with(|_| wrapt_boards::apply_handlers(edits));
    for kind in wrapt_boards::inbox_types() {
        plugin.inbox_type(kind);
    }
    // A new comment on a board is told to its owner.
    plugin.reads_event("comments.comment.created", 1);
    for (event, describer) in wrapt_boards::inbox_describers() {
        plugin.inbox_describer(event, describer);
    }
    work(plugin, &boards);

    let (live, files, comments, care) = (boards.clone(), boards.clone(), boards.clone(), boards);
    plugin
        .websocket_with(COLLAB_PATH, move |host| live.live(host))
        .search_provider_with(|host| wrapt_boards::search_provider(host.db.clone()))
        .registry_source_with(|host| wrapt_boards::registry_source(host.db.clone()))
        .attachment_policy_with(move |host| wrapt_boards::attachment_policy(late(files.deps(host))))
        .comment_policy_with(&["B"], move |host| {
            wrapt_boards::comment_policy(late(comments.deps(host)))
        })
        .privacy_with(move |host| {
            wrapt_boards::privacy_entry(Arc::new(BoardsPrivacy::new(care.deps(host))))
        });
}

fn late(deps: BoardsDeps) -> LateBoards {
    let late = LateBoards::new();
    late.set(deps);
    late
}

/// The jobs with their schedules.
fn work(plugin: &mut PluginBuilder, boards: &OpenBoards) {
    plugin.queue(QueueSpec::new(MODULE, JOBS));
    let of = |make: fn(BoardsDeps) -> Job| {
        let boards = boards.clone();
        move |host: &Host| make(boards.deps(host))
    };
    job(plugin, of(wrapt_boards::project_job));
    job(plugin, of(wrapt_boards::housekeeping_job));
    job(plugin, of(wrapt_boards::autoversion_job));
    job(plugin, |host| wrapt_boards::compact_job(host.clock.clone()));
    for schedule in [
        wrapt_boards::housekeeping_schedule(),
        wrapt_boards::autoversion_schedule(),
        wrapt_boards::compact_schedule(),
    ] {
        plugin.schedule(StaticSchedule {
            queue: None,
            ..schedule
        });
    }
}

type Job = (JobSpec, Arc<dyn JobHandler>);

/// A job. In the server it waits in a queue that others use as well, here in the plugin's own.
fn job(plugin: &mut PluginBuilder, make: impl FnOnce(&Host) -> Job + 'static) {
    plugin.job_kind_with(|host| {
        let (spec, handler) = make(host);
        let queue = MODULE;
        (JobSpec { queue, ..spec }, handler)
    });
}
