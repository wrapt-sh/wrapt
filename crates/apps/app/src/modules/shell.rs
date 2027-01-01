//! The adapter of the shell module, `wrapt-shell` (ADR-0090): the Inbox, proposals,
//! comments, notifications, saved views and the small shell endpoints (module author guide §1).

use std::sync::Arc;

use wrapt_shell::{AskDeps, AskRuntime, LateDeps, ShellDeps, ShellRegistry};

use super::shell_parts::ShellParts;
use crate::supervise::Task;
use crate::{AppBuilder, Platform, ServerExtension};

/// What the shell takes from the platform handles.
fn deps(p: &Platform, registry: &Arc<ShellRegistry>) -> ShellDeps {
    ShellDeps {
        review: Default::default(),
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        clock: p.clock.clone(),
        registry: Arc::clone(registry),
        jobs: p.late_jobs.clone(),
        // Weak: the shell's `LateDeps` is held by its consumers, which `Events` holds, and
        // `ShellDeps.events` holds `Events`, so a strong sender would keep the transport alive.
        mail: p.mail.weak_sender(),
        app_origin: p.http.app_origin.clone(),
        integrations: Arc::new(p.integrations.clone()),
        zone_cache: p.zone_cache.clone(),
        projects: Arc::new(p.projects.clone()),
        modules: Arc::new(p.plugin_gate.clone()),
        setup: Arc::default(),
        step_source: p.content_steps.clone(),
    }
}

/// The shell's services with this registry.
pub(crate) fn services(
    p: &Platform,
    registry: &Arc<ShellRegistry>,
) -> super::shell_parts::ShellServices {
    super::shell_parts::ShellServices::new(deps(p, registry))
}

/// What Home's Ask takes (ADR-0129): the shell's deps, the model, the gateway's in-process tools,
/// the realtime publisher and this process's running turns.
fn ask_deps(p: &Platform, registry: &Arc<ShellRegistry>, runtime: &AskRuntime) -> AskDeps {
    AskDeps {
        shell: deps(p, registry),
        ai: p.ai.service(),
        tools: p.tools.clone(),
        publisher: Arc::new(wrapt_shell::PgPublisher),
        runtime: runtime.clone(),
        limits: wrapt_shell::AskLimits::default(),
    }
}

/// [`deps`] with the instance setup registry (OS6c): the runner and plugins steps and the preset
/// applier, reached through the Threads late handle and the plugin service.
fn routes_deps(
    p: &Platform,
    registry: &Arc<ShellRegistry>,
    threads: &wrapt_threads::LateThreads,
) -> ShellDeps {
    let settings = p.settings.clone();
    let environment = crate::setup_env::SetupEnvironment::new(
        p.host_facts.clone(),
        crate::setup_env::Statics {
            public_origin_loopback: crate::setup_env::is_loopback_url(
                &p.identity.config().public_origin,
            ),
            seat_store: p.threads.seat_key_bytes().ok().flatten().is_some(),
            vault: p.integrations.key_configured(),
            sandbox_listener: crate::setup_env::sandbox_listener(p.server.sandbox_listen),
            host_runner_file_enabled: p.threads.runners.host.enabled,
            console: if p.console.gateway_url.is_some()
                || p.console.local_gateway_url.is_some()
                || p.terminal.is_some()
            {
                wrapt_shell::ConsoleState::Available
            } else {
                wrapt_shell::ConsoleState::Unavailable
            },
        },
        p.identity.clone(),
        threads.clone(),
    );
    ShellDeps {
        setup: Arc::new(crate::setup_sources::registry(
            threads.clone(),
            Arc::new(p.plugins.clone()),
            crate::setup_sources::MailSource::new(p),
            Arc::new(environment),
            move || settings.get(&crate::settings::INSTANCE_NAME).name,
        )),
        ..deps(p, registry)
    }
}

/// Registers the module: stores the handles it makes in `late` and reads the ones it needs.
pub(crate) fn register(app: &mut AppBuilder, late: &super::lates::Lates) {
    let threads_late = late.threads.get();
    let loops_late = late.loops.get();
    app.module("shell", wrapt_shell::SCHEMA)
        .migrations(wrapt_shell::migrator_spec())
        .graph(wrapt_shell::module_graph());
    // Home's Ask (ADR-0129): the `shell.ask` route and its hash-locked prompt.
    app.ai_route(&wrapt_shell::ASK_ROUTE, wrapt_shell::ASK_PROMPTS);
    app.registry_source_with(|db| wrapt_shell::review_registry_source(db.clone()));
    for events in wrapt_shell::module_events() {
        app.events(events);
    }

    // The Inbox registry: the shell's own types and describers and the core's. A plugin that raises
    // Inbox items, has proposal kinds or lets people comment on its entities adds them in its own
    // adapter (module author guide section 5, `ShellParts`); a handler that needs platform handles
    // fills its own late cell in a job factory (every process role) or in its routes.
    let mut builder = wrapt_shell::register_shell_types(ShellRegistry::builder());
    for spec in wrapt_threads::inbox_types() {
        builder = builder.inbox_type(spec);
    }
    for (kind, describer) in wrapt_threads::inbox_describers() {
        builder = builder.describer_of(wrapt_threads_api::MODULE, kind, describer);
    }
    for spec in wrapt_loops::inbox_types() {
        builder = builder.inbox_type(spec);
    }
    for (kind, describer) in wrapt_loops::inbox_describers() {
        builder = builder.describer_of(wrapt_loops_api::MODULE, kind, describer);
    }
    // A connection that needs a person (integrations D8): the platform's own Inbox type.
    builder = builder.inbox_type(super::connection_reauth::inbox_type());
    // The describer reads connector names from the integrations handle, which exists only once
    // the platform does: the first job factory below fills this cell.
    let connector_names: Arc<std::sync::OnceLock<wrapt_integrations::Integrations>> =
        Arc::default();
    let names = Arc::clone(&connector_names);
    let (kind, describer) = super::connection_reauth::inbox_describer(move |id| {
        names
            .get()
            .and_then(|i| i.descriptor(id))
            .map(|d| d.name.clone())
    });
    builder = builder.describer(kind, describer);
    let (kind, check) = super::connection_reauth::condition_check();
    builder = builder.condition(kind, check);
    // A service plugin whose webhook deliveries were switched off after 24 hours of failures
    // (PL8 A5): an alert for the installing admin.
    builder = builder.inbox_type(super::plugin_webhooks::inbox_type());
    let (kind, describer) = super::plugin_webhooks::inbox_describer();
    builder = builder.describer(kind, describer);
    // A privacy request running out of time (SV7 D8): the day-20 notice and the day-25 escalation.
    for spec in super::privacy_due::inbox_types() {
        builder = builder.inbox_type(spec);
    }
    for (kind, describer) in super::privacy_due::inbox_describers() {
        builder = builder.describer(kind, describer);
    }
    for (kind, check) in super::privacy_due::condition_checks() {
        builder = builder.condition(kind, check);
    }
    // The plugins service's own proposal kind (PL8 A2): the forward of an approved write tool call
    // of a service plugin. Core owns and applies it; the plugin registers none.
    {
        // `plugins` is a scope module of its own; the registry accepts a kind of a registered one.
        let _ = wrapt_core::principal::register_plugin_module(wrapt_plugins_api::MODULE);
        let gate = app.plugin_gate.clone();
        builder = builder.apply_handler(wrapt_plugins::service_tool_handler(
            Arc::new(move || gate.service().cloned()),
            Arc::new(wrapt_core::time::SystemClock),
        ));
    }
    let setup_threads = threads_late.clone();
    for (kind, check) in wrapt_threads::condition_checks(threads_late) {
        builder = builder.condition(kind, check);
    }
    let mut parts = ShellParts::new(builder);
    crate::plugins_gen::shell_parts(&mut parts, late);
    let (builder, comment_owners, plugin_binds) = parts.finish();
    let registry = match builder.build() {
        Ok(registry) => Arc::new(registry),
        Err(error) => {
            app.problems
                .push(format!("the shell's Inbox registry is invalid: {error}"));
            return;
        }
    };

    app.review_kinds = registry.apply_handler_kinds();
    app.shell = Some(Arc::clone(&registry));
    {
        // A kind of a plugin that is not enabled is neither creatable nor applied (ADR-0115 A6).
        let gate = app.plugin_gate.clone();
        registry.set_kind_gate(Arc::new(move |kind| gate.name_enabled(kind)));
        // Comments on retained subjects of a module that is not enabled are refused as
        // unavailable without asking the module's policy (PL7-0).
        let gate = app.plugin_gate.clone();
        registry.set_prefix_gate(Arc::new(move |prefix| {
            comment_owners
                .get(&prefix)
                .is_none_or(|module| gate.module_enabled(module))
        }));
    }

    // The consumers are registered before `Events` exists (it is built from them), and a handler
    // sees only the database, so they reach the graph, the events handle and identity through
    // `LateDeps`. The first job factory below fills it once the platform handles exist; a
    // consumer that runs before that returns a retryable error.
    let late = LateDeps::new();
    // Comments, Inbox and Review share this cell in server and worker roles. Each toolset
    // contains its read and write tools (ADR-0012's shell toolset registry rule).
    for tool in wrapt_shell::mcp_tools(late.clone()) {
        app.mcp_tool(tool);
    }
    for consumer in wrapt_shell::inbox_consumers(late.clone(), &registry) {
        app.consumer(consumer);
    }
    app.consumer(wrapt_shell::notify_consumer(late.clone()));
    app.consumer(wrapt_shell::email_consumer(late.clone()));
    app.consumer(wrapt_shell::push::push_consumer(late.clone()));
    app.queue(wrapt_shell::push::push_queue_spec());
    app.consumer(wrapt_shell::comments_merged_consumer(late.clone()));
    app.consumer(wrapt_shell::review_acl_consumer(late.clone()));

    let fill = (
        late.clone(),
        Arc::clone(&registry),
        loops_late.proposals.clone(),
    );
    app.job_kind_with(move |p| {
        let _ = connector_names.set(p.integrations.clone());
        let (late, registry, loops_proposals) = fill;
        // A service plugin's write tool files its call at the same gate (PL8 A2).
        p.plugins
            .bind_proposals(wrapt_shell::proposal_service(deps(p, &registry)));
        // The first-run gate asks the shell whether any step is required (OS6e).
        p.identity
            .set_onboarding_requirement(wrapt_shell::onboarding_requirement(&deps(p, &registry)));
        late.set(deps(p, &registry));
        // Threads ends a removed bucket's "seat is unhealthy" alert through the same Inbox.
        p.inbox_link
            .bind(Arc::new(ThreadsInbox(wrapt_shell::inbox_service(deps(
                p, &registry,
            )))));
        // Loops' runs propose changes through the same gate.
        loops_proposals.set(wrapt_shell::proposal_service(deps(p, &registry)));
        // Job factories run in every process role, including workers with no HTTP routes.
        plugin_binds.run(p, deps(p, &registry));
        wrapt_shell::unsnooze_job(late)
    });
    app.schedule(wrapt_shell::unsnooze_schedule());
    // Existing items take the project of their subject (ADR-0112, PJ1b); idempotent.
    app.job_kind_with(|p| wrapt_shell::project_backfill_job(p.graph.clone()));
    app.schedule(wrapt_shell::project_backfill_schedule());
    // Proposals take their target's project, or the first one (ADR-0112, FU2); idempotent.
    app.job_kind_with(|p| wrapt_shell::proposal_project_backfill_job(p.graph.clone()));
    app.schedule(wrapt_shell::proposal_project_backfill_schedule());
    let late_for_deliver = late.clone();
    app.job_kind_with(move |_| wrapt_shell::deliver_job(late_for_deliver));
    let late_for_push = late.clone();
    app.job_kind_with(move |_| {
        wrapt_shell::push::push_job(
            late_for_push,
            Arc::new(wrapt_shell::push::PushSender::new(
                wrapt_shell::push::PushPolicy::strict(),
            )),
        )
    });
    let late_for_digest = late.clone();
    app.job_kind_with(move |_| wrapt_shell::digest_job(late_for_digest));
    let late_for_sweep = late.clone();
    app.job_kind_with(move |_| wrapt_shell::digest_sweep_job(late_for_sweep));
    app.schedule(wrapt_shell::digest_sweep_schedule());
    let late_for_reconcile = late.clone();
    app.job_kind_with(move |_| wrapt_shell::reconcile_job(late_for_reconcile));
    app.schedule(wrapt_shell::reconcile_schedule());
    app.job_kind_with(move |_| wrapt_shell::expire_job(late));
    app.schedule(wrapt_shell::expire_schedule());
    app.job_kind_with(|p| wrapt_shell::retention_logs::retention_job((*p.retention).clone()));
    app.schedule(wrapt_shell::retention_logs::retention_schedule());

    // The shell's retention rules are sweeper rules now (SV7 D5): `ShellPrivacy::expire` runs
    // what the `shell.retention` job ran, and honours legal holds.
    let privacy_registry = Arc::clone(&registry);
    app.privacy_with(move |p| {
        wrapt_shell::privacy_entry(
            Arc::new(wrapt_shell::ShellPrivacy::new(deps(p, &privacy_registry))),
            p.retention.shell_inbox_occurrence_days,
        )
    });

    // Home's Ask (ADR-0129): one runtime per process, shared by the routes (which start turns in
    // this process) and the shutdown task (which marks them interrupted and revokes their grants).
    let ask_runtime = AskRuntime::new();
    {
        let (registry, runtime) = (Arc::clone(&registry), ask_runtime.clone());
        app.routes_with(move |p| wrapt_shell::ask_routes(ask_deps(p, &registry, &runtime)));
    }
    {
        let (registry, runtime) = (Arc::clone(&registry), ask_runtime);
        app.server_extension_with("shell.ask", move |p| {
            let deps = ask_deps(p, &registry, &runtime);
            ServerExtension {
                router: axum::Router::new(),
                tasks: vec![Task::new("shell.ask.shutdown", move |token| async move {
                    token.cancelled().await;
                    match deps.runtime.shutdown(&deps).await {
                        Ok(0) => {}
                        Ok(marked) => tracing::info!(marked, "ask: running turns interrupted"),
                        Err(error) => tracing::warn!(%error, "ask: running turns not marked"),
                    }
                    Ok::<(), std::convert::Infallible>(())
                })],
            }
        });
    }

    app.routes_with(move |p| wrapt_shell::routes(routes_deps(p, &registry, &setup_threads)));
}

/// Lets Threads resolve an Inbox item by type and dedupe key without depending on the shell.
struct ThreadsInbox(Arc<dyn wrapt_shell_api::InboxService>);

#[async_trait::async_trait]
impl wrapt_threads::InboxResolver for ThreadsInbox {
    async fn resolve(
        &self,
        cx: &wrapt_core::Ctx,
        type_id: &str,
        dedupe_key: &str,
    ) -> Result<(), wrapt_threads_api::ThreadsError> {
        self.0
            .resolve(cx, type_id, dedupe_key)
            .await
            .map(|_| ())
            .map_err(|_| wrapt_threads_api::ThreadsError::Unavailable)
    }
}
