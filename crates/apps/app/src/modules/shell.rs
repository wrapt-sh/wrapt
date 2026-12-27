//! The adapter of the shell module, `wrapt-shell` (ADR-0090): the Inbox, proposals,
//! comments, notifications, saved views and the small shell endpoints (module author guide §1).

use std::sync::Arc;

use wrapt_shell::{AskDeps, AskRuntime, LateDeps, ShellDeps, ShellRegistry};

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
            console: if p.console.gateway_url.is_some() || p.console.local_gateway_url.is_some() {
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
    build(
        app,
        late.tasks.clone(),
        &late.notes.get(),
        &late.boards.get(),
        late.threads.get(),
        &late.loops.get(),
        &late.crm.get(),
        &late.campaigns.get(),
        &late.outreach.get(),
        &late.ab.get(),
        late.meetings.get(),
        &late.revenue,
        &late.product_tools,
        &late.web_tools,
    );
}

/// Feeds the module's registration items to the builder.
#[allow(clippy::too_many_arguments)]
fn build(
    app: &mut AppBuilder,
    tasks_late: wrapt_tasks::LateTasks,
    notes_late: &super::notes::NotesLate,
    boards_late: &super::boards::BoardsLate,
    threads_late: wrapt_threads::LateThreads,
    loops_late: &super::loops::LoopsLate,
    crm_late: &wrapt_crm::LateCrm,
    campaigns_late: &wrapt_campaigns::LateCampaigns,
    outreach_late: &wrapt_outreach::LateOutreach,
    ab_late: &wrapt_ab::LateAb,
    meetings_late: wrapt_meetings::LateMeetings,
    revenue_late: &super::revenue::RevenueLate,
    product_tools: &wrapt_analytics::LateProductTools,
    web_tools: &wrapt_web::LateWebTools,
) {
    app.module("shell", wrapt_shell::SCHEMA)
        .migrations(wrapt_shell::migrator_spec())
        .graph(wrapt_shell::module_graph());
    // Home's Ask (ADR-0129): the `shell.ask` route and its hash-locked prompt.
    app.ai_route(&wrapt_shell::ASK_ROUTE, wrapt_shell::ASK_PROMPTS);
    app.registry_source_with(|db| wrapt_shell::review_registry_source(db.clone()));
    for events in wrapt_shell::module_events() {
        app.events(events);
    }

    // The Inbox registry: the shell's own types and describers. A module that raises Inbox items
    // adds its types and describers here (module author guide section 5), through the builder.
    // A module's ApplyHandlers are added here with ShellRegistryBuilder::apply_handler (module
    // author guide section 5); a handler that needs platform handles fills its own late cell in
    // a job factory (every process role) or in its routes.
    let mut builder = wrapt_shell::register_shell_types(ShellRegistry::builder());
    // Agent edits that Notes holds back for review are applied and reverted by this handler.
    builder = builder.apply_handler(wrapt_notes::edit_handler(notes_late.handler.clone()));
    for handler in wrapt_notes::write_handlers(notes_late.handler.clone()) {
        builder = builder.apply_handler(handler);
    }
    // Agent edits and board creations that Boards holds back for review are applied by these.
    for handler in wrapt_boards::apply_handlers(boards_late.handler.clone()) {
        builder = builder.apply_handler(handler);
    }
    for handler in wrapt_tasks::apply_handlers(tasks_late.clone()) {
        builder = builder.apply_handler(handler);
    }
    for spec in wrapt_tasks::inbox_types() {
        builder = builder.inbox_type(spec);
    }
    for (kind, describer) in wrapt_tasks::inbox_describers() {
        builder = builder.describer_of(wrapt_tasks_api::MODULE, kind, describer);
    }
    for spec in wrapt_notes::inbox_types() {
        builder = builder.inbox_type(spec);
    }
    for (kind, describer) in wrapt_notes::inbox_describers() {
        builder = builder.describer_of(wrapt_notes_api::MODULE, kind, describer);
    }
    for spec in wrapt_boards::inbox_types() {
        builder = builder.inbox_type(spec);
    }
    for (kind, describer) in wrapt_boards::inbox_describers() {
        builder = builder.describer_of(wrapt_boards_api::MODULE, kind, describer);
    }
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
    for spec in wrapt_meetings::inbox_types() {
        builder = builder.inbox_type(spec);
    }
    for (kind, describer) in wrapt_meetings::inbox_describers() {
        builder = builder.describer_of(wrapt_meetings_api::MODULE, kind, describer);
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
    // Who may comment on a page is Notes' rule (plan D20): role at least commenter.
    builder = builder.comment_policy(
        wrapt_notes_api::PREFIX,
        wrapt_notes::comment_policy(notes_late.handle.clone()),
    );
    // Who may comment on a board is Boards' rule: role at least commenter.
    builder = builder.comment_policy(
        wrapt_boards_api::PREFIX,
        wrapt_boards::comment_policy(boards_late.handle.clone()),
    );
    // Campaigns' comment rule: the access check is the shell's; the policy names the plugin.
    builder = builder.comment_policy(
        wrapt_campaigns_api::PREFIX,
        wrapt_campaigns::comment_policy(),
    );
    // The CRM's comment rules: companies and deals while the module is on, never persons.
    for (prefix, policy) in wrapt_crm::comment_policies(crm_late.clone()) {
        builder = builder.comment_policy(prefix, policy);
    }
    // The CRM's proposal kinds: crm.field, crm.deal_close and crm.create.
    for handler in wrapt_crm::apply_handlers(crm_late) {
        builder = builder.apply_handler(handler);
    }
    // The A/B tests proposal kind: ab.change (agent extend, re-plan, stop, decision and flag
    // changes; always held for review).
    for handler in wrapt_ab::apply_handlers(ab_late) {
        builder = builder.apply_handler(handler);
    }
    // Meetings' proposal kinds: meetings.set_recording and meetings.add_draft.
    for handler in wrapt_meetings::apply_handlers(meetings_late) {
        builder = builder.apply_handler(handler);
    }
    // Revenue's proposal kinds: revenue.mapping and revenue.mrr_override.
    for handler in wrapt_revenue::apply_handlers(&revenue_late.deps) {
        builder = builder.apply_handler(handler);
    }
    // Analytics' proposal kind: product.event_definition (an agent's proposed event).
    for handler in wrapt_analytics::apply_handlers(product_tools) {
        builder = builder.apply_handler(handler);
    }
    // The CRM's Inbox vocabulary: deal assignment, the missing next action and the company
    // suggestion.
    for spec in wrapt_crm::inbox_types() {
        builder = builder.inbox_type(spec);
    }
    for (kind, describer) in wrapt_crm::inbox_describers() {
        builder = builder.describer_of(wrapt_crm_api::MODULE, kind, describer);
    }
    // Campaigns' proposal kinds: campaigns.commitment and campaigns.transition.
    for handler in wrapt_campaigns::apply_handlers(campaigns_late) {
        builder = builder.apply_handler(handler);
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
    // Outreach's proposal kind: outreach.send (an agent's mail draft; class outbound_action).
    for handler in wrapt_outreach::apply_handlers(outreach_late) {
        builder = builder.apply_handler(handler);
    }
    // Campaigns' Inbox vocabulary: the new owner and the date that has passed.
    for spec in wrapt_campaigns::inbox_types() {
        builder = builder.inbox_type(spec);
    }
    for (kind, describer) in wrapt_campaigns::inbox_describers() {
        builder = builder.describer_of(wrapt_campaigns_api::MODULE, kind, describer);
    }
    for (kind, check) in wrapt_campaigns::condition_checks(campaigns_late.clone()) {
        builder = builder.condition(kind, check);
    }
    // The web module's Inbox vocabulary: the tracking anomaly (B7).
    for spec in wrapt_web::inbox_types() {
        builder = builder.inbox_type(spec);
    }
    for (kind, describer) in wrapt_web::inbox_describers() {
        builder = builder.describer_of(wrapt_web_api::MODULE, kind, describer);
    }
    // Analytics' tracking-health alert for an event's owner (DT6b I4, PA-FR-48).
    for spec in wrapt_analytics::inbox_types() {
        builder = builder.inbox_type(spec);
    }
    for (kind, describer) in wrapt_analytics::inbox_describers() {
        builder = builder.describer_of(wrapt_analytics_api::MODULE, kind, describer);
    }
    for (kind, check) in wrapt_crm::condition_checks(crm_late.clone()) {
        builder = builder.condition(kind, check);
    }
    // The A/B tests' review request: reaches the reviewers, resolves when decided.
    for spec in wrapt_ab::inbox_types() {
        builder = builder.inbox_type(spec);
    }
    for (kind, describer) in wrapt_ab::inbox_describers() {
        builder = builder.describer_of(wrapt_ab_api::MODULE, kind, describer);
    }
    for (kind, check) in wrapt_ab::condition_checks(ab_late.clone()) {
        builder = builder.condition(kind, check);
    }
    // Revenue's alerts and weekly digest (DT7c J3).
    for spec in wrapt_revenue::inbox_types() {
        builder = builder.inbox_type(spec);
    }
    for (kind, check) in wrapt_revenue::condition_checks(revenue_late.deps.clone()) {
        builder = builder.condition(kind, check);
    }
    for (kind, check) in wrapt_tasks::condition_checks(tasks_late.clone()) {
        builder = builder.condition(kind, check);
    }
    let setup_threads = threads_late.clone();
    for (kind, check) in wrapt_threads::condition_checks(threads_late) {
        builder = builder.condition(kind, check);
    }
    let registry = match builder.build() {
        Ok(registry) => Arc::new(registry),
        Err(error) => {
            app.problems
                .push(format!("the shell's Inbox registry is invalid: {error}"));
            return;
        }
    };

    app.review_kinds = registry.apply_handler_kinds();
    {
        // A kind of a plugin that is not enabled is neither creatable nor applied (ADR-0115 A6).
        let gate = app.plugin_gate.clone();
        registry.set_kind_gate(Arc::new(move |kind| gate.name_enabled(kind)));
        // Comments on retained subjects of a module that is not enabled are refused as
        // unavailable without asking the module's policy (PL7-0).
        let gate = app.plugin_gate.clone();
        registry.set_prefix_gate(Arc::new(move |prefix| {
            let module = if prefix == wrapt_notes_api::PREFIX {
                wrapt_notes_api::MODULE
            } else if prefix == wrapt_boards_api::PREFIX {
                wrapt_boards_api::MODULE
            } else if prefix == wrapt_campaigns_api::PREFIX {
                wrapt_campaigns_api::MODULE
            } else {
                wrapt_crm_api::MODULE
            };
            gate.module_enabled(module)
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

    let notes_tools = notes_late.tools.clone();
    let boards_cells = boards_late.clone();
    let fill = (
        late.clone(),
        Arc::clone(&registry),
        notes_late.gate.clone(),
        loops_late.proposals.clone(),
        crm_late.clone(),
        campaigns_late.clone(),
        outreach_late.clone(),
        ab_late.clone(),
        revenue_late.gate.clone(),
        revenue_late.inbox.clone(),
        product_tools.clone(),
        web_tools.clone(),
    );
    app.job_kind_with(move |p| {
        let _ = connector_names.set(p.integrations.clone());
        let (
            late,
            registry,
            notes_gate,
            loops_proposals,
            crm_late,
            campaigns_late,
            outreach_late,
            ab_late,
            revenue_gate,
            revenue_inbox,
            product_tools,
            web_tools,
        ) = fill;
        // A service plugin's write tool files its call at the same gate (PL8 A2).
        p.plugins
            .bind_proposals(wrapt_shell::proposal_service(deps(p, &registry)));
        // Analytics' `product.propose_event` files its proposals through the same gate.
        product_tools.set_gate(wrapt_shell::proposal_service(deps(p, &registry)));
        // The first-run gate asks the shell whether any step is required (OS6e).
        p.identity
            .set_onboarding_requirement(wrapt_shell::onboarding_requirement(&deps(p, &registry)));
        // `web.define_event` files the same proposal kind through the same gate.
        web_tools.set_gate(wrapt_shell::proposal_service(deps(p, &registry)));
        late.set(deps(p, &registry));
        // Threads ends a removed bucket's "seat is unhealthy" alert through the same Inbox.
        p.inbox_link
            .bind(Arc::new(ThreadsInbox(wrapt_shell::inbox_service(deps(
                p, &registry,
            )))));
        p.meetings_inbox
            .bind(wrapt_shell::inbox_service(deps(p, &registry)));
        // Meetings' agent write tools submit through the same proposal gate.
        p.meetings_proposals
            .bind(wrapt_shell::proposal_service(deps(p, &registry)));
        notes_tools.set_comments(wrapt_shell::comment_service(deps(p, &registry)));
        // Boards' agent writes held for review go through the shell's proposal gate, and
        // `include_comments` reads through its comment service.
        boards_cells.gate.set(Arc::new(wrapt_boards::ProposalGate(
            wrapt_shell::proposal_service(deps(p, &registry)),
        )));
        boards_cells
            .comments
            .set(wrapt_shell::comment_service(deps(p, &registry)));
        // Agent edits that Notes holds back for review go through the shell's proposal gate.
        notes_gate.set(Arc::new(wrapt_notes::ProposalGate(
            wrapt_shell::proposal_service(deps(p, &registry)),
        )));
        // Loops' runs propose changes through the same gate.
        loops_proposals.set(wrapt_shell::proposal_service(deps(p, &registry)));
        // The CRM's dependencies, proposal gate and Inbox service (its Inbox types, handlers and
        // checks arrive with its next steps).
        crm_late.set(super::crm::deps(p, &crm_late));
        crm_late
            .gate()
            .set(wrapt_shell::proposal_service(deps(p, &registry)));
        crm_late
            .inbox()
            .set(wrapt_shell::inbox_service(deps(p, &registry)));
        // Campaigns' date reminders raise through the same Inbox, and an agent's commitments are
        // held at the same proposal gate.
        campaigns_late
            .inbox()
            .set(wrapt_shell::inbox_service(deps(p, &registry)));
        campaigns_late
            .gate()
            .set(wrapt_shell::proposal_service(deps(p, &registry)));
        // Outreach files an agent's mail draft at the same proposal gate.
        outreach_late
            .gate()
            .set(wrapt_shell::proposal_service(deps(p, &registry)));
        // The A/B tests' proposal gate (its dependencies are filled by its own job factory).
        ab_late
            .gate()
            .set(wrapt_shell::proposal_service(deps(p, &registry)));
        // Revenue's agent tool files its changes through the same gate.
        revenue_gate.set(wrapt_shell::proposal_service(deps(p, &registry)));
        revenue_inbox.bind(
            wrapt_shell::inbox_service(deps(p, &registry)),
            Arc::new(super::revenue::IdentityRevenueAdmins {
                identity: p.identity.clone(),
                clock: p.clock.clone(),
            }),
        );
        // Job factories run in every process role, including workers with no HTTP routes.
        // Tasks' own job factory fills the cell's dependencies; the gate is the shell's.
        tasks_late
            .gate()
            .set(wrapt_shell::proposal_service(deps(p, &registry)));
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
