//! The platform crates' own registrations (plan D5), made before any module's.
//!
//! * migrators: `wrapt-identity`, `wrapt-graph`, `wrapt-events` (`events`, `audit`),
//!   `wrapt-jobs`, `wrapt-settings`, `wrapt-http` (`api`), `wrapt-plugin-db` and `wrapt-mail`; `MigrationPlan::declared` orders them by
//!   `migrators.toml`;
//! * events: the `graph.*` and `identity.*` types (`activity` and `audit.domain_writes` are registered by
//!   `EventsBuilder::build`);
//! * jobs: `events.partitions` (over the lazy DDL pool), `graph.consistency` (over every
//!   registered `RegistrySource`), `graph.mentions.rederive` and `jobs.purge`, and the three
//!   schedules, and `http.idempotency.purge` with its daily schedule (plan D5), and
//!   `identity.tokens.prune` with its daily schedule (AG3);
//! * mail: the `mail` queue, `mail.send` and `mail.purge` kinds and the daily purge schedule
//!   (ADR-0015 D11), registered as a platform service, outside the bootstrap modules;
//! * search: its migrator, backfill job, schedules and route (`search.rs`).

use wrapt_events::maintenance::{PartitionsConfig, partitions_job_for_events, partitions_schedule};

use crate::AppBuilder;

/// Registers the platform's migrators, events, job kinds and schedules.
pub(crate) fn register(app: &mut AppBuilder) {
    app.set_origin(crate::builder::PLATFORM_ORIGIN);

    app.migrations(wrapt_identity::migrator_spec())
        .migrations(wrapt_graph::migrator_spec());
    for spec in wrapt_events::migrator_specs() {
        app.migrations(spec);
    }
    app.migrations(wrapt_jobs::migrator_spec())
        .migrations(wrapt_settings::migrator_spec())
        .migrations(wrapt_http::migrator_spec());
    for spec in wrapt_plugin_db::migrator_specs() {
        app.migrations(spec);
    }

    for spec in crate::settings::specs() {
        app.setting(spec);
    }

    app.events(wrapt_graph::events::module_events());
    app.events(wrapt_identity::domain_events::module_events());

    app.job_kind_with(|p| {
        partitions_job_for_events(p.ddl.clone(), PartitionsConfig::default(), p.events.clone())
    });
    app.job_kind_with(|p| {
        wrapt_events::project_backfill::activity_project_backfill_job(
            crate::services::projects::graph_project_lookup(p.db.clone(), p.graph.clone()),
        )
    });
    app.job_kind_with(|p| {
        let (built_in, plugins) = (p.registry_sources.clone(), p.plugins.clone());
        wrapt_graph::consistency_job(p.graph.clone(), move || {
            let installed = plugins
                .process_plugins()
                .map(wrapt_plugins::Programs::registry_sources);
            let installed = installed.into_iter().flatten();
            built_in.iter().cloned().chain(installed).collect()
        })
    });
    let (rederive_spec, rederive_handler) = wrapt_graph::mentions_rederive_job();
    app.job_kind(rederive_spec, rederive_handler);
    let (dedupe_spec, dedupe_handler) = wrapt_events::retention::processed_event_purge_job();
    app.job_kind(dedupe_spec, dedupe_handler);
    let (purge_spec, purge_handler) = wrapt_jobs::purge::purge_job();
    app.job_kind(purge_spec, purge_handler);

    let (idempotency_spec, idempotency_handler) = crate::http::purge::idempotency_purge_job();
    app.job_kind(idempotency_spec, idempotency_handler);

    app.job_kind_with(|p| crate::identity_prune::job(p.identity.clone(), p.clock.clone()));
    // Retention of logs and dead credentials (retention plan D1, D2); the horizons are the
    // `[retention]` settings.
    app.job_kind_with(|p| wrapt_jobs::retention::retention_job((*p.retention).clone()));
    app.job_kind_with(|p| {
        wrapt_events::retention_logs::retention_job(p.ddl.clone(), (*p.retention).clone())
    });
    app.job_kind_with(|p| {
        crate::identity_prune::retention_job(
            p.identity.clone(),
            p.clock.clone(),
            (*p.retention).clone(),
        )
    });

    app.schedule(partitions_schedule())
        .schedule(wrapt_events::retention::processed_event_purge_schedule())
        .schedule(wrapt_events::project_backfill::activity_project_backfill_schedule())
        .schedule(wrapt_graph::consistency_schedule())
        .schedule(wrapt_jobs::purge::purge_schedule())
        .schedule(crate::http::purge::idempotency_purge_schedule())
        .schedule(crate::identity_prune::schedule())
        .schedule(wrapt_jobs::retention::retention_schedule())
        .schedule(wrapt_events::retention_logs::retention_schedule())
        .schedule(crate::identity_prune::retention_schedule());

    crate::search::register(app);
    crate::mail::register(app);
    crate::privacy::register(app);
}
