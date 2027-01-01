//! The root-owned Loops adapter (module author guide §1, AG7).

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_loops::{
    Bodies, Capabilities, Hooks, LateLoops, LateProposals, LoopsDeps, LoopsEgress, SeedInputs,
};
use wrapt_loops_api::LoopRunHost;
use wrapt_mcp_api::{GateDecision, RunToolGate, ToolError, ToolOutput, ToolSpec};
use wrapt_realtime::CollectionSpec;
use wrapt_threads::LateThreads;

use crate::{AppBuilder, Platform};

/// The handles every Loops factory shares: the run bodies of this process and the proposal
/// service, which the shell adapter binds once its deps exist.
#[derive(Clone)]
pub(crate) struct LoopsLate {
    pub(crate) bodies: Bodies,
    pub(crate) proposals: LateProposals,
    /// The service the MCP tools call, bound by the first job factory (the tools are registered
    /// before the platform handles exist).
    pub(crate) service: LateLoops,
    /// The egress directory (policy lookups of loop-run subjects), bound with the platform's
    /// database and clock by the same factory.
    pub(crate) egress: LoopsEgress,
    /// The sandbox host: Threads' `LoopRunHost` (AG6d), available once Threads is bound.
    host: Arc<dyn LoopRunHost>,
    /// The run tool gate the MCP gateway calls for sandbox runs, bound with the Loops deps.
    gate: LateGate,
    /// The deps the `loops.events` consumer starts runs with, bound by the first job factory.
    events: wrapt_loops::LateEventTriggers,
    /// The rollout gate's report (ADR-0112), bound with the deps by the same factory.
    adoption: wrapt_loops::LateAdoption,
}

/// The gateway's run gate, registered before the platform exists and bound by the first Loops job
/// factory. Until then a sandbox run's tool call is refused (no run can be live before the
/// factories have run).
#[derive(Clone, Default)]
struct LateGate(Arc<OnceLock<Arc<dyn RunToolGate>>>);

fn not_ready() -> ToolError {
    ToolError::new(
        ErrorCode::ServiceUnavailable,
        "the run's tools cannot be used right now",
    )
}

#[async_trait]
impl RunToolGate for LateGate {
    async fn before_call(
        &self,
        cx: &Ctx,
        run_ref: &str,
        spec: &ToolSpec,
        args: &serde_json::Value,
    ) -> Result<GateDecision, ToolError> {
        match self.0.get() {
            Some(gate) => gate.before_call(cx, run_ref, spec, args).await,
            None => Err(not_ready()),
        }
    }

    async fn after_call(
        &self,
        cx: &Ctx,
        run_ref: &str,
        spec: &ToolSpec,
        args: &serde_json::Value,
        outcome: &Result<ToolOutput, ToolError>,
    ) {
        if let Some(gate) = self.0.get() {
            gate.after_call(cx, run_ref, spec, args, outcome).await;
        }
    }

    async fn check_proxied(
        &self,
        cx: &Ctx,
        run_ref: &str,
        wire_name: &str,
        tool: Option<&wrapt_mcp_api::ToolInfo>,
    ) -> Result<(), ToolError> {
        match self.0.get() {
            Some(gate) => gate.check_proxied(cx, run_ref, wire_name, tool).await,
            None => Err(not_ready()),
        }
    }

    async fn before_proxied_call(
        &self,
        cx: &Ctx,
        run_ref: &str,
        tool: &wrapt_mcp_api::ToolInfo,
        args: &serde_json::Value,
    ) -> Result<GateDecision, ToolError> {
        match self.0.get() {
            Some(gate) => gate.before_proxied_call(cx, run_ref, tool, args).await,
            None => Err(not_ready()),
        }
    }

    async fn after_proxied_call(
        &self,
        cx: &Ctx,
        run_ref: &str,
        tool: &wrapt_mcp_api::ToolInfo,
        args: &serde_json::Value,
        outcome: &Result<ToolOutput, ToolError>,
    ) {
        if let Some(gate) = self.0.get() {
            gate.after_proxied_call(cx, run_ref, tool, args, outcome)
                .await;
        }
    }
}

/// The tools of enabled service plugins as Loops declares them (PL8-4): read from the plugins
/// service through the plugin gate, not through the gateway's proxy source (which turns a database
/// failure into an empty list), and asked as the system principal: names of tools are not secret,
/// the person's access is enforced by the save checks and the gateway at call time.
struct GatePluginTools {
    gate: crate::plugin_gate::PluginGate,
    clock: Arc<dyn wrapt_core::time::Clock>,
}

#[async_trait]
impl wrapt_loops::PluginToolCatalog for GatePluginTools {
    async fn tools(
        &self,
        _: &Ctx,
    ) -> Result<Vec<wrapt_loops::CatalogTool>, wrapt_loops::CatalogError> {
        use wrapt_loops_api::PluginToolAccess;
        use wrapt_mcp_api::Access;
        use wrapt_plugins_api::PluginsService;
        let Some(plugins) = self.gate.service() else {
            return Err(wrapt_loops::CatalogError(
                "the plugins service is not bound".to_owned(),
            ));
        };
        let cx = Ctx::system("loops.plugin_tools", self.clock.clone());
        let offered = plugins
            .offered_tools(&cx)
            .await
            .map_err(|e| wrapt_loops::CatalogError(e.to_string()))?;
        let names: std::collections::BTreeMap<String, String> = plugins
            .list(&cx)
            .await
            .map_err(|e| wrapt_loops::CatalogError(e.to_string()))?
            .into_iter()
            .map(|p| (p.id, p.name))
            .collect();
        let mut out: Vec<wrapt_loops::CatalogTool> = offered
            .into_iter()
            // A tool no agent sees (no toolset) cannot be a loop's; an outbound tool is not a
            // plugin tool a loop may name.
            .filter(|t| t.toolset.is_some())
            .filter_map(|t| {
                let access = match t.access {
                    Access::Read => PluginToolAccess::Read,
                    Access::Write => PluginToolAccess::Write,
                    Access::Outbound => return None,
                };
                Some(wrapt_loops::CatalogTool {
                    plugin_name: names
                        .get(&t.plugin)
                        .cloned()
                        .unwrap_or_else(|| t.plugin.clone()),
                    name: t.name,
                    plugin: t.plugin,
                    title: t.title,
                    description: t.description,
                    access,
                    scopes: t.scopes,
                    data_classes: t.data_classes,
                })
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }
}

pub(super) fn deps(p: &Platform, late: &LoopsLate) -> LoopsDeps {
    let bodies = &late.bodies;
    // The integrations a loop may declare: the providers the first-party connector plugins offer
    // (`github` is the core's own). Idempotent (OS7d-1 T7, row P11).
    wrapt_loops::register_integrations(
        "connectors",
        &crate::services::plugins::connector_providers(),
    );
    LoopsDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        settings: p.settings.clone(),
        jobs: p.late_jobs.clone(),
        clock: p.clock.clone(),
        capabilities: Capabilities {
            ai_configured: p.ai.is_configured(),
            // The sandbox class is offered while the bound host is available
            // (`LoopsDeps::capabilities`); no integrations (SV3) are connected yet; the workflow
            // bodies are the ones registered in `bodies`.
            sandbox_host: true,
            integrations: std::collections::BTreeSet::new(),
            workflow_bodies: std::collections::BTreeSet::new(),
            not_installed: crate::absent::owners().map(|(module, _)| module).collect(),
        },
        // Threads implements the sandbox host (AG6d D1), behind `[loops] sandbox_runs_enabled`
        // (on by default; the switch turns the class off).
        host: if p.loops.sandbox_runs_enabled {
            late.host.clone()
        } else {
            // Only new starts are held: runs started earlier are still stopped and measured.
            Arc::new(wrapt_loops::HeldHost::wrapping(
                late.host.clone(),
                "Sandbox loop runs are switched off ([loops] sandbox_runs_enabled)",
            ))
        },
        bodies: bodies.clone(),
        // Tasks and Notes are optional neighbours (PL7-0): the handles answer `None` while the
        // plugin gate says the module is not enabled.
        #[cfg(feature = "bundled-plugins")]
        tasks: wrapt_plugins_api::Optional::bound(
            wrapt_tasks_api::MODULE,
            Arc::new(p.plugin_gate.clone()),
            wrapt_tasks::service(super::tasks::deps(p)),
        ),
        #[cfg(not(feature = "bundled-plugins"))]
        tasks: wrapt_plugins_api::Optional::bound(
            wrapt_tasks_api::MODULE,
            Arc::new(p.plugin_gate.clone()),
            Arc::new(wrapt_tasks_api::RemoteTasksService::new(Arc::new(
                p.plugins.carrier(wrapt_tasks_api::CONTRACT_VERSION),
            ))),
        ),
        // Runs create pages as their agent; the review gate is the edit path's, not create's.
        #[cfg(feature = "bundled-plugins")]
        notes: wrapt_plugins_api::Optional::bound(
            wrapt_notes_api::MODULE,
            Arc::new(p.plugin_gate.clone()),
            wrapt_notes::service(super::notes::deps(p, &wrapt_notes::LateGate::new())),
        ),
        #[cfg(not(feature = "bundled-plugins"))]
        notes: wrapt_plugins_api::Optional::new(
            wrapt_notes_api::MODULE,
            Arc::new(p.plugin_gate.clone()),
        ),
        // Mail is an optional plugin: its namespace is `outreach` (`module_enabled("mail")` always
        // passes).
        mail_probe: Arc::new(p.plugin_gate.clone()),
        plugin_tools: Arc::new(GatePluginTools {
            gate: p.plugin_gate.clone(),
            clock: p.clock.clone(),
        }),
        proposals: late.proposals.clone(),
        directory: Arc::new(p.projects.clone()),
        hooks: Hooks::default(),
    }
}

/// Registers the module: stores the handles it makes in `late` and reads the ones it needs.
pub(crate) fn register(app: &mut AppBuilder, late: &super::lates::Lates) {
    late.loops.set(build(app, &late.threads.get()));
}

/// Feeds Loops' registration items to the composition root.
fn build(app: &mut AppBuilder, threads: &LateThreads) -> LoopsLate {
    // One registry of run bodies for this process: the service starts the right workflow from it
    // and the workflows start the next queued run from it. A later group adds a body with one
    // line: `app.workflow_with(move |p| bodies.add(&deps(p, &bodies), MyBody::new(p)))`.
    let late = LoopsLate {
        bodies: Bodies::new(),
        proposals: LateProposals::new(),
        service: LateLoops::new(),
        egress: LoopsEgress::new(),
        host: threads.loop_run_host(),
        gate: LateGate::default(),
        events: wrapt_loops::LateEventTriggers::new(),
        adoption: wrapt_loops::LateAdoption::new(),
    };
    app.run_tool_gate(Arc::new(late.gate.clone()));
    // `internet.fetch` and `internet.search` ask the directory for the caller's subject; Loops
    // answers for live worker-held runs and has no sandbox entries (AG7 D11).
    app.egress_directory(std::sync::Arc::new(late.egress.clone()));
    // The agent tools (PRD-05 §9): `loops` reads and `loops-write`.
    for tool in wrapt_loops::mcp_tools(&late.service) {
        app.mcp_tool(tool);
    }
    // The Weekly work digest: the `workflow` template's body (AG7 §5.4).
    app.workflow_with({
        let late = late.clone();
        move |p| {
            late.bodies
                .add(&deps(p, &late), wrapt_loops::WeeklyDigest::new())
        }
    });
    // The Campaign pacing digest: reads the live campaigns through the gateway as the run's agent.
    app.workflow_with({
        let late = late.clone();
        move |p| {
            late.bodies.add(
                &deps(p, &late),
                wrapt_loops::CampaignsPacingDigest::new(p.tools.clone()),
            )
        }
    });
    app.module(wrapt_loops_api::MODULE, wrapt_loops::SCHEMA)
        .migrations(wrapt_loops::migrator_spec())
        .graph(wrapt_loops::module_graph())
        .events(wrapt_loops::module_events());
    // Routes belong to the module registered last, so they come after `app.module`.
    // The `agent` class (AG7 D9): the model's tool-use loop over the gateway's tools, one route
    // per effort a version can ask for.
    for (route, prompts) in wrapt_loops::agent_routes() {
        app.ai_route(route, prompts);
    }
    app.workflow_with({
        let late = late.clone();
        move |p| {
            late.bodies.add(
                &deps(p, &late),
                wrapt_loops::AgentBody::new(p.ai.service(), p.tools.clone()),
            )
        }
    });
    // The `sandbox` class (AG7 D8): hands the run to the sandbox host and waits for its report.
    app.workflow_with({
        let late = late.clone();
        move |p| {
            late.bodies
                .add(&deps(p, &late), wrapt_loops::SandboxBody::new())
        }
    });
    for spec in wrapt_loops::settings() {
        app.setting(spec);
    }
    app.search_provider_with(|db| wrapt_loops::search_provider(db.clone()));
    app.registry_source_with(|db| wrapt_loops::registry_source(db.clone()));
    app.job_kind_with({
        let b = late.clone();
        move |p| {
            let deps = deps(p, &b);
            let service = wrapt_loops::service(deps.clone());
            // Threads reports loop-run endings through the same handle (AG6d D8).
            p.loops_link.bind(service.clone());
            b.service.set(service);
            let _ = b.gate.0.set(wrapt_loops::run_tool_gate(deps.clone()));
            b.events.bind(deps.clone());
            b.adoption.bind(deps.clone());
            b.egress.bind(p.db.clone(), p.clock.clone());
            wrapt_loops::sync_job(deps)
        }
    });
    app.job_kind_with({
        let b = late.clone();
        move |p| wrapt_loops::fire_job(deps(p, &b))
    });
    app.job_kind_with({
        let b = late.clone();
        move |p| wrapt_loops::reconcile_job(deps(p, &b))
    });
    app.job_kind_with({
        let b = late.clone();
        move |p| wrapt_loops::stop_host_job(deps(p, &b))
    });
    app.schedule(wrapt_loops::reconcile_schedule());
    // Projects (ADR-0112): the backfills of `project_id` and the report the rollout gate reads.
    app.job_kind_with({
        let b = late.clone();
        move |p| wrapt_loops::projects_backfill_job(deps(p, &b))
    });
    app.schedule(wrapt_loops::projects_backfill_schedule());
    app.project_adoption(late.adoption.report());
    // The C15 privacy handler (SV7 D11): `loops.run_transcripts` is a sweeper rule run through its
    // `expire`.
    app.privacy_with({
        let b = late.clone();
        move |p| {
            wrapt_loops::privacy_entry(
                Arc::new(wrapt_loops::LoopsPrivacy::new(deps(p, &b))),
                p.retention.loops_run_days,
            )
        }
    });
    app.routes_with({
        let b = late.clone();
        move |p| wrapt_loops::routes(deps(p, &b))
    });
    for event_type in wrapt_loops::SUGGESTION_EVENTS {
        app.reads_event(event_type, 1);
    }
    app.consumer(wrapt_loops::feedback_consumer());
    // Event triggers (CM5 A): one consumer over every event; the handler matches the published
    // event triggers of the active loops.
    app.consumer(wrapt_loops::event_trigger_consumer(&late.events));
    let seed_late = late.clone();
    app.seeder(wrapt_loops_api::MODULE, move |p, cx| {
        let late = seed_late.clone();
        Box::pin(async move {
            // The first Notes space the seed admin can see, for the digest's `space` input.
            // Notes is optional (PL7-0): with it not enabled there is no space and no digest.
            let loops_deps = deps(p, &late);
            let notes_space = match loops_deps.notes.get() {
                Some(notes) => notes
                    .list_spaces(cx)
                    .await
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .next()
                    .map(|s| s.id.to_string()),
                None => None,
            };
            wrapt_loops::seed(&loops_deps, cx, SeedInputs { notes_space })
                .await
                .map_err(|e| e.to_string())
        })
    });
    // The demo dataset (OS6f): one draft digest loop that needs the first Notes space.
    let (la, lr, ls) = (late.clone(), late.clone(), late.clone());
    app.demo_seeder(
        wrapt_loops_api::MODULE,
        move |p, cx| {
            let loops_deps = deps(p, &la);
            Box::pin(async move {
                // The first Notes space the caller can see; Notes is optional (PL7-0), so with it
                // not enabled there is none and the apply skips.
                let notes_space = match loops_deps.notes.get() {
                    Some(notes) => notes
                        .list_spaces(cx)
                        .await
                        .map_err(|e| e.to_string())?
                        .into_iter()
                        .next()
                        .map(|s| s.id.to_string()),
                    None => None,
                };
                wrapt_loops::apply_demo(&loops_deps, cx, notes_space)
                    .await
                    .map(|r| crate::demo::DemoApplied {
                        created: r.created,
                        skipped: r.skipped.map(str::to_owned),
                    })
                    .map_err(|e| e.to_string())
            })
        },
        move |p, cx| {
            let loops_deps = deps(p, &lr);
            Box::pin(async move {
                wrapt_loops::remove_demo(&loops_deps, cx)
                    .await
                    .map(|r| crate::demo::DemoRemoved {
                        removed: r.removed,
                        kept: r.kept,
                    })
                    .map_err(|e| e.to_string())
            })
        },
        move |p, _cx| {
            let loops_deps = deps(p, &ls);
            Box::pin(async move {
                wrapt_loops::demo_status(&loops_deps)
                    .await
                    .map_err(|e| e.to_string())
            })
        },
    );
    app.collection(CollectionSpec::new(
        wrapt_loops_api::COLLECTION,
        wrapt_loops_api::PREFIX,
    ));
    // Run events (`loops.run.*`, subject `L-n/run-m`) reach `collection:loop_runs`, so the run
    // lists and run pages follow them (AG7b D2).
    app.collection(CollectionSpec::child(
        "loop_runs",
        wrapt_loops_api::PREFIX,
        wrapt_loops_api::RUN_CHILD,
    ));
    late
}
