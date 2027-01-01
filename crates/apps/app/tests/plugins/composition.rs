//! The composition root against a real database (plan B1, B2): what `build_with` registers and
//! how collisions are reported. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use futures_core::future::BoxFuture;
use support::build::{in_this_build, of_this_build};
use support::{
    Adapter, GADGETS, MAYA, TestApp, WG, WIDGETS, app_pool, app_with, build_on, config, gadgets,
    load_fixture_people, session_cx, widgets,
};
use wrapt_app::{App, BuildError, Overrides, ProcessRole, StartupProblem, build_with};
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_events::Emitter;
use wrapt_graph::{Access, ModuleGraph, NewEntity, NewLink};
use wrapt_jobs::{Generation, JobCtx, JobDraft, JobError, JobHandler, JobSpec};
use wrapt_mail::testing::{ScriptedTransport, fresh_recipient};
use wrapt_mail_api::{EmailMessage, EmailStatus, Mailbox};
use wrapt_testkit::TestDb;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle, jobs_of_kind};

fn schemas(t: &TestApp) -> Vec<String> {
    t.app
        .plan
        .specs()
        .iter()
        .map(|s| s.schema().name().to_owned())
        .collect()
}

/// The document compaction of Boards (ADR-0101 section 3) is registered and scheduled.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn boards_registers_its_document_compaction() {
    let test = TestDb::new().await.unwrap();
    let cfg = config(&test, &[]);
    let t = build_on(test, cfg, ProcessRole::Worker, vec![]).await;
    let job = t.app.jobs.kind("boards.compact").unwrap();
    assert_eq!(
        (job.queue, job.max_attempts, job.critical),
        ("maintenance", 3, false)
    );
    let schedule = t
        .app
        .jobs
        .schedules()
        .into_iter()
        .find(|s| s.name == "boards.compact")
        .unwrap();
    assert_eq!(schedule.kind, "boards.compact");
    assert_eq!(schedule.cron, "*/5 * * * *");
    assert_eq!(schedule.timezone, "UTC");
    assert_eq!(schedule.overlap, wrapt_jobs::Overlap::Skip);
    assert_eq!(schedule.misfire, wrapt_jobs::Misfire::Skip);
}

#[tokio::test]
async fn the_platform_registrations_are_exactly_the_planned_ones() {
    for role in [ProcessRole::Server, ProcessRole::Worker] {
        let test = TestDb::new().await.unwrap();
        let cfg = config(&test, &[]);
        let t = build_on(test, cfg, role, vec![]).await;
        assert_platform_registrations(&t);
    }
}

fn assert_platform_registrations(t: &TestApp) {
    assert_eq!(
        schemas(t),
        of_this_build(&[
            "identity",
            "projects",
            "graph",
            "events",
            "audit",
            "jobs",
            "settings",
            "api",
            "wrapt_foundation_v1",
            "wrapt_api_v1",
            "files",
            "mail",
            "search",
            "ai",
            "console",
            "integrations",
            "privacy",
            "plugins",
            "relocation",
            "directory",
            "shell",
            "notes",
            "threads",
            "tasks",
            "loops",
            "meetings",
            "crm",
            "analytics",
            "experiments",
            "web",
            "product",
            "revenue",
            "boards",
            "campaigns",
            "outreach"
        ])
    );
    assert_eq!(
        t.app.module_ids(),
        of_this_build(&[
            "directory",
            "tasks",
            "ab",
            "notes",
            "boards",
            "threads",
            "loops",
            "meetings",
            "crm",
            "campaigns",
            "outreach",
            "shell",
            "analytics",
            "web",
            "product",
            "revenue"
        ])
    );

    // The ClickHouse schemas, in migration order: the A/B tests view is chained on the raw
    // exposure table, so analytics comes first (DT10 D14).
    let clickhouse: Vec<(&str, &[&str])> = t
        .app
        .clickhouse_schemas
        .iter()
        .map(|s| (s.owner, s.databases))
        .collect();
    assert_eq!(
        clickhouse,
        [
            ("analytics", ["analytics", "dim"].as_slice()),
            ("ab", ["experiments"].as_slice()),
            (
                "revenue",
                ["revenue_raw", "revenue_dict", "revenue_api"].as_slice()
            )
        ]
        .into_iter()
        .filter(|(owner, _)| in_this_build(owner))
        .collect::<Vec<_>>()
    );

    let catalog = t.app.platform.events.catalog();
    let types: Vec<&str> = catalog.iter().map(|i| &*i.event_type).collect();
    for expected in [
        "graph.link.created",
        "graph.link.deleted",
        "graph.entity.acl_changed",
        "graph.entity.merged",
        "graph.entity.purged",
        "graph.user.mentioned",
    ] {
        assert!(types.contains(&expected), "{expected} in {types:?}");
    }
    let mut review_types: Vec<_> = t
        .app
        .platform
        .events
        .catalog()
        .into_iter()
        .filter(|info| info.module == "review")
        .map(|info| {
            assert_eq!(info.emitter, Emitter::Module);
            info.event_type
        })
        .collect();
    review_types.sort_unstable();
    let mut privacy_types: Vec<_> = t
        .app
        .platform
        .events
        .catalog()
        .into_iter()
        .filter(|info| info.module == "privacy")
        .map(|info| info.event_type)
        .collect();
    privacy_types.sort_unstable();
    assert_eq!(
        privacy_types,
        [
            "privacy.request.at_risk",
            "privacy.request.completed",
            "privacy.request.due_soon",
            "privacy.request.opened",
        ]
    );
    assert_eq!(
        review_types,
        [
            "review.proposal.applied",
            "review.proposal.approved",
            "review.proposal.auto_applied",
            "review.proposal.expired",
            "review.proposal.failed",
            "review.proposal.rejected",
            "review.proposal.reverted",
            "review.proposal.submitted",
            "review.proposal.withdrawn",
        ]
    );

    let graph = t.app.platform.graph.registry();
    let review = graph
        .modules()
        .iter()
        .find(|m| m.module == "review")
        .unwrap();
    assert_eq!(review.schema, wrapt_shell::SCHEMA);
    assert_eq!(review.prefixes.len(), 1);
    let pc = graph.prefix(&wrapt_core::refs::Prefix::new("PC")).unwrap();
    assert_eq!(pc.module, "review");
    assert_eq!(pc.entity_type, "proposal");
    assert_eq!(pc.route, "/review/{key}");
    assert!(pc.autodetect);
    let sources: Vec<_> = t
        .app
        .platform
        .registry_sources
        .iter()
        .map(|source| source.module())
        .collect();
    assert_eq!(
        sources,
        of_this_build(&[
            "directory",
            "tasks",
            "ab",
            "notes",
            "boards",
            "threads",
            "loops",
            "meetings",
            "crm",
            "campaigns",
            "outreach",
            "review",
            "product"
        ])
    );
    assert_eq!(
        t.app.platform.events.consumer_names(),
        of_this_build(&[
            "activity",
            "audit.domain_writes",
            "projects.principal_cache",
            "plugins.webhooks",
            "tasks.subscriptions",
            "tasks.github",
            "tasks.thread_prs",
            "tasks.crm_merged",
            "tasks.directory_unmerged",
            "tasks.projects",
            "ab.tasks",
            "ab.meetings",
            "ab.metrics",
            "threads.agents_frozen",
            "threads.user_deactivated",
            "threads.grant_changed",
            "threads.acl_grant_changed",
            "threads.github_prs",
            "threads.github_check_suites",
            "loops.feedback",
            "loops.events",
            "meetings.granola_import",
            "meetings.calendar_ingest",
            "meetings.calendar_connected",
            "meetings.recording_ingest",
            "meetings.task_state",
            "meetings.crm_feed",
            "meetings.crm_domain",
            "meetings.crm_merged",
            "meetings.directory_unmerged",
            "meetings.project_archived",
            "crm.tasks",
            "crm.timeline",
            "crm.prices",
            "crm.projects",
            "crm.directory_adopt",
            "crm.directory_merged",
            "crm.directory_unmerged",
            "campaigns.ad_import",
            "campaigns.tasks",
            "campaigns.touch",
            "campaigns.merged",
            "campaigns.partner_merge",
            "campaigns.directory_unmerged",
            "outreach.draft_closed",
            "outreach.mail_log",
            "inbox.items",
            "shell.notify",
            "shell.email",
            "shell.push",
            "comments.merged",
            "review.acl",
            "analytics.annotations_tasks",
            "analytics.crm_sync",
            "web.goal_metrics",
            "web.company_signals",
            "web.crm_intake",
            "product.company_signals",
            "revenue.connections",
            "revenue.projections",
            "revenue.crm_merged",
            "revenue.directory_unmerged",
            "revenue.inbox",
            "revenue.signals",
            "search.indexer"
        ])
    );

    let queues: Vec<_> = t.app.jobs.queues().iter().map(|q| q.name).collect();
    assert_eq!(
        queues,
        [
            "bulk",
            "default",
            "integrations",
            "llm",
            "mail",
            "maintenance",
            "media",
            "privacy",
            "push",
            "stt",
            "sync",
            "webhooks"
        ]
    );
    let privacy_queue = t
        .app
        .jobs
        .queues()
        .into_iter()
        .find(|q| q.name == "privacy");
    assert_eq!(privacy_queue.unwrap().max_concurrency, 4);
    let kinds: Vec<_> = t.app.jobs.kinds().iter().map(|k| k.kind).collect();
    assert_eq!(
        kinds,
        of_this_build(&[
            "ab.archive_due",
            "ab.decision_follow_ups",
            "ab.flag_stale_check",
            "ab.project_backfill",
            "ab.publish_payload",
            "ab.refresh",
            "ab.retention_logs",
            "ab.start_scheduled",
            "analytics.annotations_app_version",
            "analytics.annotations_campaigns",
            "analytics.compaction",
            "analytics.crm_sync",
            "analytics.dedupe_rate",
            "analytics.directory_identifiers",
            "analytics.directory_sync",
            "analytics.erasure_delete",
            "analytics.erasure_purge",
            "analytics.identity",
            "analytics.impact_refresh",
            "analytics.metric_daily_backfill",
            "analytics.metric_daily_nightly",
            "analytics.metric_daily_today",
            "analytics.optimize",
            "analytics.peak_rates",
            "analytics.pii_scan",
            "analytics.project_backfill",
            "analytics.property_project",
            "analytics.reconcile",
            "analytics.retention_logs",
            "analytics.salts",
            "analytics.sessions",
            "analytics.sessions_nightly",
            "analytics.tracking_health",
            "boards.autoversion",
            "boards.compact",
            "boards.housekeeping",
            "boards.project",
            "boards.projects_backfill",
            "campaigns.access_reminders",
            "campaigns.annotate_launch",
            "campaigns.cancel_tasks",
            "campaigns.date_reminders",
            "campaigns.directory_merged_reconcile",
            "campaigns.directory_unmerged_reconcile",
            "campaigns.pacing",
            "campaigns.project_backfill",
            "campaigns.propagate_acl",
            "campaigns.readouts_due",
            "campaigns.retention_logs",
            "campaigns.spend_import_tick",
            "console.retention_logs",
            "crm.backfill_company",
            "crm.complete_task",
            "crm.deal_price_source_backfill",
            "crm.directory_adopt_reconcile",
            "crm.directory_backfill",
            "crm.directory_merged_reconcile",
            "crm.directory_unmerged_reconcile",
            "crm.housekeeping",
            "crm.hygiene",
            "crm.project_backfill",
            "crm.reconcile",
            "crm.retention_logs",
            "crm.signal_deliver",
            "crm.signal_resolve",
            "crm.signals_daily",
            "crm.signals_reconcile",
            "directory.drift_check",
            "directory.source_backfill",
            "events.activity_project_backfill",
            "events.partitions",
            "events.processed_event.purge",
            "events.retention_logs",
            "files.retention_logs",
            "files.sweep",
            "graph.consistency",
            "graph.mentions.rederive",
            "http.idempotency.purge",
            "identity.retention_logs",
            "identity.tokens.prune",
            "inbox.project_backfill",
            "inbox.unsnooze",
            "integrations.issued_tokens",
            "integrations.poll",
            "integrations.process_delivery",
            "integrations.reconcile",
            "integrations.refresh",
            "integrations.refresh_sweep",
            "integrations.sync",
            "jobs.purge",
            "jobs.retention_logs",
            "jobs.workflow_deadline",
            "jobs.workflow_signal",
            "loops.execute.agent",
            "loops.execute.campaigns_pacing_digest",
            "loops.execute.sandbox",
            "loops.execute.weekly_digest",
            "loops.fire",
            "loops.projects_backfill",
            "loops.reconcile_runs",
            "loops.stop_host",
            "loops.sync_schedules",
            "mail.purge",
            "mail.send",
            "meetings.calendar_event",
            "meetings.classify",
            "meetings.crm_match",
            "meetings.crm_merged_repoint",
            "meetings.crm_rematch",
            "meetings.crm_rematch_domain",
            "meetings.crm_sweep",
            "meetings.directory_merged_reconcile",
            "meetings.directory_unmerged_reconcile",
            "meetings.expand_series",
            "meetings.fetch_recording",
            "meetings.held",
            "meetings.import_note",
            "meetings.package_recording",
            "meetings.process",
            "meetings.project_backfill",
            "meetings.reconnect_google",
            "meetings.recordings_sweep",
            "meetings.restrict_tasks",
            "meetings.revoke_media",
            "meetings.series_horizon",
            "meetings.shared_projects_sync",
            "meetings.task_status_backfill",
            "meetings.zoom_host_check",
            "notes.child_block",
            "notes.compact",
            "notes.housekeeping",
            "notes.project",
            "notes.project_backfill",
            "notes.retention_logs",
            "outreach.project_backfill",
            "outreach.sweep",
            "plugins.check_health",
            "plugins.check_updates",
            "plugins.deliver_webhooks",
            "plugins.sweep_webhook_deliveries",
            "privacy.assemble_export",
            "privacy.deadlines",
            "privacy.expire",
            "privacy.handle_request",
            "privacy.ledger",
            "privacy.retention_logs",
            "privacy.sweep",
            "product.account_usage_daily",
            "product.project_backfill",
            "projects.auto_activate",
            "relocation.move_servers",
            "revenue.archive_flush",
            "revenue.backfill",
            "revenue.build",
            "revenue.build_tick",
            "revenue.catalog_refetch",
            "revenue.dict_push",
            "revenue.directory_identifiers",
            "revenue.directory_merged_reconcile",
            "revenue.directory_unmerged_reconcile",
            "revenue.drift_sweep",
            "revenue.fetch",
            "revenue.map_customers",
            "revenue.project_backfill",
            "revenue.replay",
            "revenue.retention_logs",
            "revenue.unmapped_digest",
            "review.expire",
            "review.reconcile",
            "search.backfill",
            "search.project_sync",
            "shell.deliver",
            "shell.digest",
            "shell.digest_sweep",
            "shell.proposal_project_backfill",
            "shell.push",
            "shell.retention_logs",
            "tasks.directory_merged_reconcile",
            "tasks.directory_unmerged_reconcile",
            "tasks.due",
            "tasks.housekeeping",
            "tasks.project_backfill",
            "tasks.suggestions",
            "threads.acl.sweep",
            "threads.agent_catalog.refresh",
            "threads.approval_timeout",
            "threads.cloud_servers",
            "threads.contain",
            "threads.dispatch",
            "threads.event_partitions",
            "threads.first_input.release",
            "threads.github_tokens",
            "threads.grants.reconcile",
            "threads.grants.renew",
            "threads.idle_suspend",
            "threads.loop_run.expire",
            "threads.loop_run.report",
            "threads.pool.health",
            "threads.pool.release_watchdog",
            "threads.pool.uncool",
            "threads.pr_checks",
            "threads.pr_refresh",
            "threads.projects_merge",
            "threads.retention_logs",
            "threads.tiering",
            "threads.ttl",
            "threads.waiting",
            "web.buying_signals",
            "web.company_signals",
            "web.company_visits_daily",
            "web.crm_intake",
            "web.goal_metrics_sync",
            "web.identification_handoff",
            "web.retention_logs",
            "web.sessions_rebuild",
            "web.tracking_health"
        ])
    );
    let deliver = t.app.jobs.kind("shell.deliver").unwrap();
    assert_eq!(deliver.queue, "mail");
    assert_eq!(deliver.max_attempts, 12);
    assert!(!deliver.critical);
    let digest = t.app.jobs.kind("shell.digest").unwrap();
    assert_eq!(digest.queue, "mail");
    assert_eq!(digest.max_attempts, 12);
    assert!(!digest.critical);
    let sweep = t.app.jobs.kind("shell.digest_sweep").unwrap();
    assert_eq!(sweep.queue, "maintenance");
    assert_eq!(sweep.max_attempts, 3);
    let sweep_schedule = t
        .app
        .jobs
        .schedules()
        .into_iter()
        .find(|s| s.name == "shell.digest_sweep")
        .unwrap();
    assert_eq!(sweep_schedule.kind, "shell.digest_sweep");
    assert_eq!(sweep_schedule.cron, "* * * * *");
    assert_eq!(sweep_schedule.timezone, "UTC");
    assert_eq!(sweep_schedule.misfire, wrapt_jobs::Misfire::Skip);
    assert_eq!(sweep_schedule.overlap, wrapt_jobs::Overlap::Skip);
    let schedules: Vec<_> = t.app.jobs.schedules().iter().map(|s| s.name).collect();
    assert_eq!(
        schedules,
        of_this_build(&[
            "events.partitions",
            "events.processed_event.purge",
            "events.activity_project_backfill",
            "graph.consistency",
            "jobs.purge",
            "http.idempotency.purge",
            "identity.tokens.prune",
            "jobs.retention_logs",
            "events.retention_logs",
            "identity.retention_logs",
            "search.backfill.missing",
            "search.backfill.nightly",
            "search.project_sync",
            "mail.purge",
            "files.sweep",
            "files.retention_logs",
            "console.retention_logs",
            "integrations.reconcile",
            "integrations.refresh_sweep",
            "integrations.poll",
            "integrations.issued_tokens",
            "privacy.sweep",
            "privacy.retention_logs",
            "privacy.deadlines",
            "projects.auto_activate",
            "plugins.check_health",
            "plugins.deliver_webhooks",
            "plugins.sweep_webhook_deliveries",
            "plugins.check_updates",
            "relocation.move_servers",
            "directory.drift_check.sample",
            "directory.drift_check.full",
            "tasks.suggestions",
            "tasks.due",
            "tasks.directory_merged_reconcile",
            "tasks.directory_unmerged_reconcile",
            "tasks.project_backfill",
            "tasks.housekeeping",
            "ab.archive_due",
            "ab.retention_logs",
            "ab.flag_stale_check",
            "ab.refresh",
            "ab.project_backfill",
            "notes.compact",
            "notes.housekeeping",
            "notes.retention_logs",
            "notes.project_backfill",
            "boards.housekeeping",
            "boards.autoversion",
            "boards.projects_backfill",
            "boards.compact",
            "threads.dispatch",
            "threads.pool.uncool",
            "threads.pool.release_watchdog",
            "threads.pool.health",
            "threads.grants.reconcile",
            "threads.grants.renew",
            "threads.acl.sweep",
            "threads.approval_timeout",
            "threads.idle_suspend",
            "threads.waiting",
            "threads.agent_catalog.refresh",
            "threads.first_input.release",
            "threads.ttl",
            "threads.tiering",
            "threads.retention_logs",
            "threads.event_partitions",
            "threads.loop_run.expire",
            "threads.github_tokens",
            "threads.cloud_servers",
            "threads.projects_merge",
            "loops.reconcile_runs",
            "loops.projects_backfill",
            "meetings.directory_merged_reconcile",
            "meetings.directory_unmerged_reconcile",
            "meetings.project_backfill",
            "meetings.shared_projects_sync",
            "meetings.recordings_sweep",
            "meetings.reconnect_google",
            "meetings.series_horizon",
            "meetings.held",
            "meetings.task_status_backfill",
            "meetings.crm_rematch",
            "meetings.crm_sweep",
            "crm.project_backfill",
            "crm.deal_price_source_backfill",
            "crm.directory_backfill",
            "crm.directory_adopt_reconcile",
            "crm.directory_merged_reconcile",
            "crm.directory_unmerged_reconcile",
            "crm.hygiene",
            "crm.reconcile",
            "crm.housekeeping",
            "crm.retention_logs",
            "crm.signals_daily",
            "crm.signals_reconcile",
            "campaigns.project_backfill",
            "campaigns.date_reminders",
            "campaigns.readouts_due",
            "campaigns.pacing",
            "campaigns.access_reminders",
            "campaigns.retention_logs",
            "campaigns.spend_import_tick",
            "campaigns.directory_merged_reconcile",
            "campaigns.directory_unmerged_reconcile",
            "outreach.sweep",
            "outreach.project_backfill",
            "inbox.unsnooze",
            "inbox.project_backfill",
            "shell.proposal_project_backfill",
            "shell.digest_sweep",
            "review.reconcile",
            "review.expire",
            "shell.retention_logs",
            "analytics.project_backfill",
            "analytics.property_project",
            "analytics.retention_logs",
            "analytics.salts",
            "analytics.peak_rates",
            "analytics.reconcile",
            "analytics.identity",
            "analytics.sessions",
            "analytics.sessions_nightly",
            "analytics.annotations_app_version",
            "analytics.annotations_campaigns",
            "analytics.impact_refresh",
            "analytics.metric_daily_today",
            "analytics.metric_daily_nightly",
            "analytics.tracking_health",
            "analytics.dedupe_rate",
            "analytics.optimize",
            "analytics.compaction",
            "analytics.pii_scan",
            "analytics.crm_sync_full",
            "analytics.directory_sync_full",
            "analytics.directory_identifiers",
            "analytics.erasure_delete",
            "analytics.erasure_purge",
            "web.goal_metrics_sync",
            "web.tracking_health",
            "web.company_visits_daily",
            "web.buying_signals",
            "web.retention_logs",
            "web.identification_handoff",
            "product.account_usage_daily",
            "product.project_backfill",
            "revenue.directory_merged_reconcile",
            "revenue.directory_unmerged_reconcile",
            "revenue.directory_identifiers",
            "revenue.retention_logs",
            "revenue.project_backfill",
            "revenue.drift_sweep",
            "revenue.catalog_refetch",
            "revenue.archive_flush",
            "revenue.dict_push",
            "revenue.map_customers",
            "revenue.build_tick",
            "revenue.unmapped_digest",
        ])
    );
    // The privacy service plans its sweep daily and checks deadlines hourly, on the privacy queue.
    for (name, cron, queue) in [
        ("privacy.sweep", "15 4 * * *", "privacy"),
        ("privacy.deadlines", "5 * * * *", "privacy"),
    ] {
        assert_eq!(t.app.jobs.kind(name).unwrap().queue, queue);
        let schedule = t
            .app
            .jobs
            .schedules()
            .into_iter()
            .find(|s| s.name == name)
            .unwrap();
        assert_eq!(schedule.kind, name);
        assert_eq!(schedule.cron, cron);
        assert_eq!(schedule.timezone, "UTC");
    }
    for (name, cron) in [
        ("review.reconcile", "* * * * *"),
        ("review.expire", "17 * * * *"),
        ("tasks.suggestions", "17 6 * * *"),
        ("tasks.due", "7 * * * *"),
        ("tasks.housekeeping", "27 3 * * *"),
        ("tasks.project_backfill", "19 3 * * *"),
        ("notes.project_backfill", "37 3 * * *"),
        ("meetings.series_horizon", "23 2 * * *"),
        ("meetings.held", "*/5 * * * *"),
        ("meetings.recordings_sweep", "*/30 * * * *"),
        ("meetings.reconnect_google", "17 3 * * *"),
        ("meetings.crm_rematch", "40 3 * * *"),
        ("meetings.crm_sweep", "17 * * * *"),
        ("meetings.task_status_backfill", "43 * * * *"),
        ("meetings.project_backfill", "37 3 * * *"),
        ("meetings.shared_projects_sync", "7 4 * * *"),
        ("crm.hygiene", "0 7 * * 1-5"),
        ("crm.reconcile", "30 2 * * *"),
        ("crm.housekeeping", "30 3 * * *"),
        ("ab.archive_due", "15 3 * * *"),
        ("ab.flag_stale_check", "30 3 * * *"),
        ("crm.signals_daily", "0 6 * * *"),
        ("crm.signals_reconcile", "30 2 * * *"),
        ("campaigns.access_reminders", "15 7 * * *"),
        ("campaigns.date_reminders", "0 7 * * *"),
        ("campaigns.readouts_due", "10 7 * * *"),
        ("campaigns.pacing", "20 7 * * *"),
        ("campaigns.spend_import_tick", "5 * * * *"),
        ("outreach.sweep", "*/5 * * * *"),
        ("crm.project_backfill", "37 3 * * *"),
        ("crm.deal_price_source_backfill", "47 3 * * *"),
        ("campaigns.project_backfill", "47 3 * * *"),
        ("outreach.project_backfill", "57 3 * * *"),
        ("projects.auto_activate", "17 * * * *"),
    ]
    .into_iter()
    .filter(|(name, _)| in_this_build(name))
    {
        assert_eq!(t.app.jobs.kind(name).unwrap().queue, "maintenance");
        let schedule = t
            .app
            .jobs
            .schedules()
            .into_iter()
            .find(|s| s.name == name)
            .unwrap();
        assert_eq!(schedule.kind, name);
        assert_eq!(schedule.cron, cron);
        assert_eq!(schedule.timezone, "UTC");
        assert_eq!(schedule.overlap, wrapt_jobs::Overlap::Skip);
        assert_eq!(schedule.misfire, wrapt_jobs::Misfire::RunOnce);
    }
    #[cfg(feature = "bundled-plugins")]
    the_jobs_of_the_plugins_run_as_planned(t);
    // The Threads pool and queue jobs run every minute (the probe every five), skipping a missed
    // fire: each run reads the current state, so catching up adds nothing.
    for (name, cron) in [
        ("threads.dispatch", "* * * * *"),
        ("threads.pool.uncool", "* * * * *"),
        ("threads.pool.release_watchdog", "* * * * *"),
        ("threads.pool.health", "*/5 * * * *"),
        ("threads.grants.reconcile", "* * * * *"),
        ("threads.grants.renew", "*/10 * * * *"),
        ("threads.acl.sweep", "* * * * *"),
        ("threads.approval_timeout", "* * * * *"),
        ("threads.idle_suspend", "* * * * *"),
        ("threads.waiting", "* * * * *"),
        ("threads.agent_catalog.refresh", "0 */6 * * *"),
        ("threads.first_input.release", "* * * * *"),
        ("threads.ttl", "0 * * * *"),
        ("threads.tiering", "30 * * * *"),
        ("threads.event_partitions", "10 3 * * *"),
        ("threads.loop_run.expire", "* * * * *"),
        ("threads.github_tokens", "* * * * *"),
        ("threads.cloud_servers", "* * * * *"),
        ("threads.projects_merge", "* * * * *"),
        ("loops.projects_backfill", "* * * * *"),
        ("boards.projects_backfill", "* * * * *"),
    ]
    .into_iter()
    .filter(|(name, _)| in_this_build(name))
    {
        let job = t.app.jobs.kind(name).unwrap();
        assert_eq!(
            (job.queue, job.max_attempts, job.critical),
            ("maintenance", 3, false)
        );
        let schedule = t
            .app
            .jobs
            .schedules()
            .into_iter()
            .find(|s| s.name == name)
            .unwrap();
        assert_eq!(
            (schedule.kind, schedule.cron, schedule.timezone),
            (name, cron, "UTC")
        );
        assert_eq!(schedule.overlap, wrapt_jobs::Overlap::Skip);
        assert_eq!(schedule.misfire, wrapt_jobs::Misfire::Skip);
    }
    // The durable report of a loop-run ending (AG6d D8) is enqueued on demand: critical, retried
    // with backoff, and has no schedule.
    let report = t.app.jobs.kind("threads.loop_run.report").unwrap();
    assert_eq!(
        (report.queue, report.max_attempts, report.critical),
        ("default", 20, true)
    );
    assert!(
        t.app
            .jobs
            .schedules()
            .iter()
            .all(|s| s.name != "threads.loop_run.report")
    );
}

/// The queues and times of the plugins' own jobs.
#[cfg(feature = "bundled-plugins")]
fn the_jobs_of_the_plugins_run_as_planned(t: &support::TestApp) {
    // Durable completion after a CRM decision: retried for a long while.
    let complete = t.app.jobs.kind("crm.complete_task").unwrap();
    assert_eq!(complete.queue, "default");
    assert_eq!(complete.max_attempts, 8);
    assert!(!complete.critical);
    // The signal notices are durable too (CC5 D7).
    for kind in ["crm.signal_deliver", "crm.signal_resolve"] {
        let job = t.app.jobs.kind(kind).unwrap();
        assert_eq!(
            (job.queue, job.max_attempts, job.critical),
            ("default", 8, false)
        );
    }
    // The back-fill reads a provider for 90 days, so it runs on the bulk queue (CC5 D12).
    let backfill = t.app.jobs.kind("crm.backfill_company").unwrap();
    assert_eq!(
        (backfill.queue, backfill.max_attempts, backfill.critical),
        ("bulk", 5, false)
    );
    // The A/B tests health refresh (DT10 D15): every six hours on the default queue, one sweep
    // over the running experiments; a sweep still running makes the next one skip.
    assert_eq!(t.app.jobs.kind("ab.refresh").unwrap().queue, "default");
    let refresh = t
        .app
        .jobs
        .schedules()
        .into_iter()
        .find(|s| s.name == "ab.refresh")
        .unwrap();
    assert_eq!(refresh.kind, "ab.refresh");
    assert_eq!(refresh.cron, "0 */6 * * *");
    assert_eq!(refresh.timezone, "UTC");
    assert_eq!(refresh.overlap, wrapt_jobs::Overlap::Skip);
    assert_eq!(refresh.misfire, wrapt_jobs::Misfire::RunOnce);
    assert_eq!(refresh.args, serde_json::json!({}));
    // The session jobs (DT3b B3, plan D16): every five minutes and nightly, on the maintenance
    // queue, one attempt, a missed or overlapping run skipped.
    for (name, cron) in [
        ("analytics.sessions", "*/5 * * * *"),
        ("analytics.sessions_nightly", "40 3 * * *"),
        // The maintenance jobs (DT3b B4): daily rate, nightly optimise, weekly compaction and
        // PII scan, all off-peak and clear of the 03:40 session rebuild.
        ("analytics.dedupe_rate", "30 2 * * *"),
        // Precomputation (DT4b B1, plan D19): today and yesterday every 15 minutes, the
        // horizon nightly.
        ("analytics.metric_daily_today", "*/15 * * * *"),
        ("analytics.metric_daily_nightly", "30 2 * * *"),
        ("analytics.optimize", "30 4 * * *"),
        ("analytics.compaction", "0 5 * * 0"),
        ("analytics.pii_scan", "0 5 * * 6"),
        // Erasure (DT3b B5): the weekly delete on Sunday before the compaction, the monthly
        // purge on the 1st.
        ("analytics.erasure_delete", "0 3 * * 0"),
        ("analytics.erasure_purge", "0 4 * * 0"),
        // Change attribution (DT6 C3, C4): hourly app versions, daily campaigns at 00:30 and the
        // readout refresh at 03:00.
        ("analytics.annotations_app_version", "12 * * * *"),
        ("analytics.annotations_campaigns", "30 0 * * *"),
        ("analytics.impact_refresh", "0 3 * * *"),
        // Tracking health (DT6b I4): key events against their baseline, every 15 minutes.
        ("analytics.tracking_health", "*/15 * * * *"),
    ] {
        let job = t.app.jobs.kind(name).unwrap();
        assert_eq!(
            (job.queue, job.max_attempts, job.critical),
            ("maintenance", 1, false)
        );
        let schedule = t
            .app
            .jobs
            .schedules()
            .into_iter()
            .find(|s| s.name == name)
            .unwrap();
        assert_eq!((schedule.cron, schedule.timezone), (cron, "UTC"));
        assert_eq!(schedule.overlap, wrapt_jobs::Overlap::Skip);
        assert_eq!(schedule.misfire, wrapt_jobs::Misfire::Skip);
    }
    // The backfill is enqueued by certification, not scheduled; it retries.
    let backfill = t.app.jobs.kind("analytics.metric_daily_backfill").unwrap();
    assert_eq!(
        (backfill.queue, backfill.max_attempts, backfill.critical),
        ("maintenance", 3, false)
    );
    // The archive reconciler (DT3a A14): every two minutes on the default queue, one attempt, a
    // missed or overlapping run skipped.
    let job = t.app.jobs.kind("analytics.reconcile").unwrap();
    assert_eq!(
        (job.queue, job.max_attempts, job.critical),
        ("default", 1, false)
    );
    let schedule = t
        .app
        .jobs
        .schedules()
        .into_iter()
        .find(|s| s.name == "analytics.reconcile")
        .unwrap();
    assert_eq!((schedule.cron, schedule.timezone), ("*/2 * * * *", "UTC"));
    // The CRM sync (CC6 D18, D19): a full run every six hours on the default queue, three
    // attempts; the consumer `analytics.crm_sync` triggers the incremental runs.
    let job = t.app.jobs.kind("analytics.crm_sync").unwrap();
    assert_eq!(
        (job.queue, job.max_attempts, job.critical),
        ("default", 3, false)
    );
    let schedule = t
        .app
        .jobs
        .schedules()
        .into_iter()
        .find(|s| s.name == "analytics.crm_sync_full")
        .unwrap();
    assert_eq!((schedule.cron, schedule.timezone), ("0 */6 * * *", "UTC"));
    assert_eq!(schedule.kind, "analytics.crm_sync");
    assert_eq!(schedule.args, serde_json::json!({"full": true}));
    assert_eq!(schedule.overlap, wrapt_jobs::Overlap::Skip);
    assert_eq!(schedule.misfire, wrapt_jobs::Misfire::Skip);
}

#[tokio::test]
async fn the_review_registry_has_no_drift_and_maintenance_jobs_run_after_startup() {
    let t = app_with(vec![]).await;
    let p = &t.app.platform;
    let cx = Ctx::system("review.composition", t.clock.clone());
    t.app.jobs.sync(&p.db, &cx, Generation(1)).await.unwrap();
    t.app.startup_checks(None).await.unwrap();

    let report = p
        .graph
        .check_consistency(&p.db, &cx, &p.registry_sources)
        .await
        .unwrap();
    let review = report.module("review").expect("the review registry source");
    assert_eq!(review.checked, 0);
    assert!(review.is_consistent(), "{report:?}");

    let mut tx = Tx::begin(&p.db, wrapt_shell::SCHEMA, &cx).await.unwrap();
    for kind in ["graph.consistency", "review.reconcile", "review.expire"] {
        t.app
            .jobs
            .enqueue(&mut tx, JobDraft::new(kind, &serde_json::json!({})))
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    let report = drain_until_idle(&t.app.jobs, &p.db, DrainOptions::new())
        .await
        .unwrap();
    assert_eq!(
        (report.completed, report.retried, report.discarded),
        (3, 0, 0),
        "{report:?}"
    );
    assert!(report.pending.is_empty(), "{report:?}");
    for kind in ["graph.consistency", "review.reconcile", "review.expire"] {
        assert_eq!(report.by_kind.get(kind), Some(&1), "{report:?}");
    }
}

#[tokio::test]
async fn late_jobs_is_bound_to_the_built_registry() {
    let t = app_with(vec![]).await;
    let late = t.app.platform.late_jobs.get().expect("bound after build");
    let kinds = |j: &wrapt_jobs::Jobs| j.kinds().iter().map(|k| k.kind).collect::<Vec<_>>();
    assert!(!kinds(&t.app.jobs).is_empty());
    assert_eq!(kinds(&late), kinds(&t.app.jobs));
}

#[tokio::test]
async fn the_idempotency_purge_runs_daily_on_the_maintenance_queue() {
    let t = app_with(vec![]).await;
    let kind = t
        .app
        .jobs
        .kinds()
        .into_iter()
        .find(|k| k.kind == "http.idempotency.purge")
        .unwrap();
    assert_eq!(kind.queue, "maintenance");
    let schedule = t
        .app
        .jobs
        .schedules()
        .into_iter()
        .find(|s| s.name == "http.idempotency.purge")
        .unwrap();
    assert_eq!(schedule.cron, "23 3 * * *");
    assert_eq!(schedule.timezone, "UTC");
    assert_eq!(schedule.kind, "http.idempotency.purge");
}

#[tokio::test]
async fn the_token_prune_is_a_daily_maintenance_job() {
    let t = app_with(vec![]).await;
    let kind = t
        .app
        .jobs
        .kinds()
        .into_iter()
        .find(|k| k.kind == "identity.tokens.prune")
        .unwrap();
    assert_eq!(kind.queue, "maintenance");
    let schedule = t
        .app
        .jobs
        .schedules()
        .into_iter()
        .find(|s| s.name == "identity.tokens.prune")
        .unwrap();
    assert_eq!(schedule.cron, "31 3 * * *");
    assert_eq!(schedule.timezone, "UTC");
    assert_eq!(schedule.kind, "identity.tokens.prune");
}

#[tokio::test]
async fn fixture_modules_register_through_adapters() {
    let t = app_with(vec![widgets(), gadgets()]).await;
    assert_eq!(
        schemas(&t),
        of_this_build(&[
            "identity",
            "projects",
            "graph",
            "events",
            "audit",
            "jobs",
            "settings",
            "api",
            "wrapt_foundation_v1",
            "wrapt_api_v1",
            "files",
            "mail",
            "search",
            "ai",
            "console",
            "integrations",
            "privacy",
            "plugins",
            "relocation",
            "directory",
            "shell",
            "notes",
            "threads",
            "tasks",
            "loops",
            "meetings",
            "crm",
            "analytics",
            "experiments",
            "web",
            "product",
            "revenue",
            "boards",
            "campaigns",
            "outreach",
            "fx_widgets",
            "fx_gadgets"
        ])
    );
    assert_eq!(
        t.app.module_ids(),
        of_this_build(&[
            "directory",
            "tasks",
            "ab",
            "notes",
            "boards",
            "threads",
            "loops",
            "meetings",
            "crm",
            "campaigns",
            "outreach",
            "shell",
            "analytics",
            "web",
            "product",
            "revenue",
            "widgets",
            "gadgets"
        ])
    );
    assert_eq!(
        t.app.module_schemas(),
        [
            #[cfg(feature = "bundled-plugins")]
            wrapt_directory::SCHEMA,
            #[cfg(feature = "bundled-plugins")]
            wrapt_tasks::SCHEMA,
            #[cfg(feature = "bundled-plugins")]
            wrapt_ab::SCHEMA,
            #[cfg(feature = "bundled-plugins")]
            wrapt_notes::SCHEMA,
            #[cfg(feature = "bundled-plugins")]
            wrapt_boards::SCHEMA,
            wrapt_threads::SCHEMA,
            wrapt_loops::SCHEMA,
            #[cfg(feature = "bundled-plugins")]
            wrapt_meetings::SCHEMA,
            #[cfg(feature = "bundled-plugins")]
            wrapt_crm::SCHEMA,
            #[cfg(feature = "bundled-plugins")]
            wrapt_campaigns::SCHEMA,
            #[cfg(feature = "bundled-plugins")]
            wrapt_outreach::SCHEMA,
            wrapt_shell::SCHEMA,
            #[cfg(feature = "bundled-plugins")]
            wrapt_analytics::SCHEMA,
            #[cfg(feature = "bundled-plugins")]
            wrapt_web::SCHEMA,
            #[cfg(feature = "bundled-plugins")]
            wrapt_product::SCHEMA,
            #[cfg(feature = "bundled-plugins")]
            wrapt_revenue::SCHEMA,
            WIDGETS,
            GADGETS,
            wrapt_files::SCHEMA,
            wrapt_ai::SCHEMA,
            wrapt_console::SCHEMA,
            wrapt_integrations::SCHEMA,
            wrapt_privacy::SCHEMA,
            wrapt_projects::SCHEMA,
            wrapt_plugins::SCHEMA,
            wrapt_relocation::SCHEMA
        ]
    );

    let registry = t.app.platform.graph.registry();
    assert_eq!(registry.prefix(&WG).unwrap().module, "widgets");
    assert!(registry.link_kind("fx_blocks").is_some());
    assert!(registry.namespace("gx").is_some());

    let catalog = t.app.platform.events.catalog();
    let widget = catalog
        .iter()
        .find(|i| i.event_type == support::WIDGET_CREATED)
        .unwrap();
    assert_eq!(widget.module, "widgets");
    assert_eq!(widget.emitter, Emitter::Module);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_tasks_skeleton_registers_its_contract_before_the_shell() {
    let t = app_with(vec![]).await;
    assert_eq!(
        t.app.module_ids(),
        of_this_build(&[
            "directory",
            "tasks",
            "ab",
            "notes",
            "boards",
            "threads",
            "loops",
            "meetings",
            "crm",
            "campaigns",
            "outreach",
            "shell",
            "analytics",
            "web",
            "product",
            "revenue"
        ])
    );
    assert!(schemas(&t).contains(&"tasks".to_owned()));
    let registry = t.app.platform.graph.registry();
    let prefix = registry.prefix(&wrapt_tasks_api::PREFIX).unwrap();
    assert_eq!(prefix.module, "tasks");
    assert_eq!(prefix.entity_type, "task");
    assert_eq!(prefix.route, "/tasks/{key}");
    assert!(prefix.autodetect);
    for (kind, label, inverse) in [
        ("blocks", "blocks", "blocked by"),
        ("duplicate_of", "duplicate of", "has duplicate"),
        ("subtask_of", "sub-task of", "has sub-task"),
    ] {
        let spec = registry.link_kind(kind).unwrap();
        assert_eq!((spec.label, spec.inverse_label), (label, inverse));
        assert_eq!(spec.allowed_from, Some(["T"].as_slice()));
        assert_eq!(spec.allowed_to, Some(["T"].as_slice()));
    }
    let catalog = t.app.platform.events.catalog();
    assert_eq!(catalog.iter().filter(|e| e.module == "tasks").count(), 26);
    assert!(
        t.app
            .platform
            .registry_sources
            .iter()
            .any(|s| s.module() == "tasks")
    );
    for name in ["tasks.enabled", "tasks.archive_after_days"] {
        assert_eq!(
            t.app
                .platform
                .settings
                .registry()
                .get(name)
                .unwrap()
                .owner(),
            "tasks"
        );
    }
}

#[tokio::test]
async fn the_loops_module_registers_its_contract_before_the_shell() {
    let t = app_with(vec![]).await;
    let registry = t.app.platform.graph.registry();
    let prefix = registry.prefix(&wrapt_loops_api::PREFIX).unwrap();
    assert_eq!(prefix.module, "loops");
    assert_eq!(prefix.entity_type, "loop");
    assert_eq!(prefix.route, "/loops/{key}");
    assert!(prefix.autodetect);
    assert_eq!(prefix.children.len(), 1);
    assert_eq!(prefix.children[0].kind, "run");
    assert_eq!(prefix.children[0].route, "/loops/{key}/runs/{number}");
    let catalog = t.app.platform.events.catalog();
    assert_eq!(catalog.iter().filter(|e| e.module == "loops").count(), 13);
    assert!(
        t.app
            .platform
            .registry_sources
            .iter()
            .any(|s| s.module() == "loops")
    );
    let gate = t
        .app
        .platform
        .settings
        .registry()
        .get("loops.enabled")
        .unwrap();
    assert_eq!(gate.owner(), "loops");
    // The schedule sync and the (placeholder) fire handler are job kinds of the module.
    assert!(t.app.jobs.kind("loops.sync_schedules").is_some());
    assert!(t.app.jobs.kind("loops.fire").is_some());
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_crm_module_registers_its_contract_before_the_shell() {
    let t = app_with(vec![]).await;
    assert!(schemas(&t).contains(&"crm".to_owned()));
    let registry = t.app.platform.graph.registry();
    // The Directory owns the person and company prefixes since release R2 (DR5b).
    for (prefix, entity, route, owner) in [
        (
            wrapt_crm_api::COMPANY,
            "company",
            "/crm/companies/{key}",
            "directory",
        ),
        (
            wrapt_crm_api::PERSON,
            "person",
            "/crm/people/{key}",
            "directory",
        ),
        (wrapt_crm_api::DEAL, "deal", "/crm/deals/{key}", "crm"),
    ] {
        let spec = registry.prefix(&prefix).unwrap();
        assert_eq!(spec.module, owner);
        assert_eq!(spec.entity_type, entity);
        assert_eq!(spec.route, route);
        assert!(!spec.autodetect);
    }
    assert!(registry.link_kind("deal_of").is_some());
    assert!(registry.link_kind("works_at").is_some());
    let catalog = t.app.platform.events.catalog();
    assert_eq!(catalog.iter().filter(|e| e.module == "crm").count(), 26);
    assert!(
        t.app
            .platform
            .registry_sources
            .iter()
            .any(|s| s.module() == "crm")
    );
    let settings = t.app.platform.settings.registry();
    let gate = settings.get("crm.enabled").unwrap();
    assert_eq!(gate.owner(), "crm");
    assert!(!gate.admin_only());
    let months = settings.get("crm.person_retention_months").unwrap();
    assert_eq!(months.owner(), "crm");
    assert!(months.admin_only());
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_ab_module_registers_its_contract_before_the_shell() {
    let t = app_with(vec![]).await;
    assert!(schemas(&t).contains(&"experiments".to_owned()));
    let registry = t.app.platform.graph.registry();
    for (prefix, entity, route) in [
        (wrapt_ab_api::EXPERIMENT, "experiment", "/ab/{key}"),
        (wrapt_ab_api::FLAG, "flag", "/ab/flags/{key}"),
    ] {
        let spec = registry.prefix(&prefix).unwrap();
        assert_eq!(spec.module, "ab");
        assert_eq!(spec.entity_type, entity);
        assert_eq!(spec.route, route);
        assert!(!spec.autodetect);
    }
    for (kind, from, to) in [
        ("proposed_in", "AB", "T"),
        ("iterates", "AB", "AB"),
        ("delivers", "FF", "AB"),
        ("follow_up", "AB", "T"),
    ] {
        let spec = registry.link_kind(kind).unwrap();
        assert_eq!(spec.allowed_from, Some([from].as_slice()), "{kind}");
        assert_eq!(spec.allowed_to, Some([to].as_slice()), "{kind}");
    }
    let proposed = registry.link_kind("proposed_in").unwrap();
    assert_eq!(
        (proposed.label, proposed.inverse_label),
        ("Proposed in", "Proposes")
    );
    let catalog = t.app.platform.events.catalog();
    let mut types: Vec<&str> = catalog
        .iter()
        .filter(|e| e.module == "ab")
        .map(|e| &*e.event_type)
        .collect();
    types.sort_unstable();
    assert_eq!(
        types,
        [
            "ab.alert.opened",
            "ab.alert.resolved",
            "ab.experiment.approved",
            "ab.experiment.archived",
            "ab.experiment.created",
            "ab.experiment.decided",
            "ab.experiment.extended",
            "ab.experiment.phase_started",
            "ab.experiment.rejected",
            "ab.experiment.replanned",
            "ab.experiment.started",
            "ab.experiment.stopped",
            "ab.experiment.submitted",
            "ab.experiment.updated",
            "ab.flag.archived",
            "ab.flag.changed",
            "ab.flag.created",
            "ab.flag.killed",
            "ab.flag.stale",
            "ab.result.refreshed",
        ]
    );
    assert!(
        t.app
            .platform
            .registry_sources
            .iter()
            .any(|s| s.module() == "ab")
    );
    // Lifecycle jobs (plan D3, D15, D16): a scheduled start, the daily archive and the results
    // refresh that stopping enqueues once.
    for (kind, queue) in [
        ("ab.start_scheduled", "default"),
        ("ab.archive_due", "maintenance"),
        ("ab.flag_stale_check", "maintenance"),
        ("ab.refresh", "default"),
    ] {
        let spec = t.app.jobs.kind(kind).unwrap();
        assert_eq!(spec.queue, queue, "{kind}");
        assert_eq!(spec.max_attempts, 3, "{kind}");
        assert!(!spec.critical, "{kind}");
    }
    // The payload publication (D11) retries longer: the object store may be down for a while.
    let publish = t.app.jobs.kind("ab.publish_payload").unwrap();
    assert_eq!(publish.queue, "default");
    assert_eq!(publish.max_attempts, 10);
    assert!(!publish.critical);
    // The follow-up tasks of a decision retry longer too: Tasks may be down.
    let follow_ups = t.app.jobs.kind("ab.decision_follow_ups").unwrap();
    assert_eq!(follow_ups.queue, "default");
    assert_eq!(follow_ups.max_attempts, 10);
    assert!(!follow_ups.critical);
    // The review request reaches the reviewers and resolves when decided.
    assert!(
        wrapt_ab::inbox_types()
            .iter()
            .any(|t| t.id == "ab.review_requested"
                && t.resolve_on == ["ab.experiment.approved", "ab.experiment.rejected"])
    );
    // A flag that looks finished asks for its removal.
    assert!(
        wrapt_ab::inbox_types()
            .iter()
            .any(|t| t.id == "ab.flag_stale" && t.resolve_on == ["ab.flag.archived"])
    );
    let settings = t.app.platform.settings.registry();
    let gate = settings.get("ab.enabled").unwrap();
    assert_eq!(gate.owner(), "ab");
    assert!(!gate.admin_only());
    for key in [
        "ab.reviewers",
        "ab.self_approval",
        "ab.flag_writers",
        "ab.environments",
        "ab.aa_policy",
        "ab.defaults",
        "ab.show_chance_to_beat",
        "ab.consent_option",
    ] {
        assert_eq!(settings.get(key).unwrap().owner(), "ab", "{key}");
    }
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_web_module_registers_its_schema_and_kill_switch() {
    let t = app_with(vec![]).await;
    assert!(t.app.module_ids().contains(&"web"));
    assert!(schemas(&t).iter().any(|s| s == "web"));
    let settings = t.app.platform.settings.registry();
    let gate = settings.get("web.enabled").unwrap();
    assert_eq!(gate.owner(), "web");
    assert!(!gate.admin_only());
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_analytics_module_registers_the_metric_prefix_events_and_settings() {
    let t = app_with(vec![]).await;
    let registry = t.app.platform.graph.registry();
    let spec = registry.prefix(&wrapt_analytics_api::METRIC).unwrap();
    assert_eq!(spec.module, "product");
    assert_eq!(spec.entity_type, "metric");
    assert_eq!(spec.route, "/product/metrics/{key}");
    let catalog = t.app.platform.events.catalog();
    let mut types: Vec<&str> = catalog
        .iter()
        .filter(|e| e.module == "analytics")
        .map(|e| &*e.event_type)
        .collect();
    types.sort_unstable();
    assert_eq!(
        types,
        [
            "analytics.metric.certified",
            "analytics.metric.created",
            "analytics.metric.deprecated",
            "analytics.metric.updated",
            "analytics.metric.versioned",
        ]
    );
    let settings = t.app.platform.settings.registry();
    let certifiers = settings.get("analytics.metric_certifiers").unwrap();
    assert_eq!(certifiers.owner(), "analytics");
    assert!(certifiers.admin_only());
    assert_eq!(certifiers.default_json(), &serde_json::json!({}));
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_product_module_registers_its_schema_settings_and_graph_namespace() {
    let t = app_with(vec![]).await;
    assert!(t.app.module_ids().contains(&"product"));
    assert!(schemas(&t).iter().any(|s| s == "product"));
    let settings = t.app.platform.settings.registry();
    let gate = settings.get("product.enabled").unwrap();
    assert_eq!(gate.owner(), "product");
    assert!(!gate.admin_only());
    assert!(settings.get("product.default_dashboard").is_some());
    // The analytics `MET` graph module and the product namespace share the module name `product`.
    let registry = t.app.platform.graph.registry();
    let (spec, module) = registry
        .namespaces()
        .find(|(n, _)| n.namespace == "dashboard")
        .unwrap();
    assert_eq!(spec.entity_type, "dashboard");
    assert_eq!(module.module, "product");
    assert_eq!(module.schema.name(), "product");
}

fn adapter(f: impl FnOnce(&mut wrapt_app::AppBuilder) + 'static) -> Adapter {
    Box::new(f)
}

async fn failure(extra: Vec<Adapter>) -> BuildError {
    let test = TestDb::new().await.unwrap();
    let cfg = config(&test, &[]);
    let result = build_with(
        cfg,
        ProcessRole::Server,
        wrapt_app::Overrides {
            db: Some(app_pool(&test).await),
            extra,
            ..Default::default()
        },
    )
    .await;
    result.expect_err("the build must fail")
}

#[tokio::test]
async fn a_second_module_with_the_same_id_names_both_registrations() {
    let error = failure(vec![
        widgets(),
        adapter(|app| {
            app.module("widgets", GADGETS);
        }),
    ])
    .await;
    let text = error.to_string();
    assert!(matches!(error, BuildError::Registration { .. }), "{text}");
    assert!(text.contains("module id `widgets`"), "{text}");
    assert!(
        text.contains("fx_gadgets") && text.contains("fx_widgets"),
        "{text}"
    );
}

#[tokio::test]
async fn a_schema_claimed_twice_names_both_modules() {
    let error = failure(vec![
        widgets(),
        adapter(|app| {
            app.module("other", WIDGETS);
        }),
    ])
    .await;
    let text = error.to_string();
    assert!(matches!(error, BuildError::Registration { .. }), "{text}");
    assert!(
        text.contains("`widgets`") && text.contains("`other`"),
        "{text}"
    );
    assert!(text.contains("fx_widgets"), "{text}");
}

struct Nothing;

impl JobHandler for Nothing {
    fn run<'a>(&'a self, _cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async { Ok(()) })
    }
}

fn kind(name: &'static str) -> JobSpec {
    JobSpec {
        kind: name,
        queue: "default",
        max_attempts: 1,
        timeout: std::time::Duration::from_secs(5),
        critical: false,
    }
}

#[tokio::test]
async fn two_search_providers_claiming_one_prefix_or_kind_name_both_modules() {
    use support::search::Claim;
    let claim = |module, kinds, prefixes| {
        adapter(move |app| {
            app.search_provider_with(move |_| {
                Arc::new(Claim {
                    module,
                    kinds,
                    prefixes,
                })
            });
        })
    };
    let error = failure(vec![
        claim("widgets", &["widget"], &["WG"]),
        claim("gadgets", &["gadget"], &["WG"]),
    ])
    .await;
    let text = error.to_string();
    assert!(matches!(error, BuildError::Registration { .. }), "{text}");
    assert!(text.contains("prefix `WG`"), "{text}");
    assert!(
        text.contains("`widgets`") && text.contains("`gadgets`"),
        "{text}"
    );

    // `threads` registers a provider too: a second `thread` kind collides with it.
    let error = failure(vec![claim("widgets", &["thread"], &["WG"])]).await;
    let text = error.to_string();
    assert!(text.contains("kind `thread`"), "{text}");
    assert!(
        text.contains("`threads`") && text.contains("`widgets`"),
        "{text}"
    );
}

#[tokio::test]
async fn a_duplicate_job_kind_names_both_registrants() {
    let error = failure(vec![
        adapter(|app| {
            app.module("widgets", WIDGETS)
                .migrations(wrapt_fixture_widgets::migrator_spec())
                .job_kind(kind("widgets.sync"), Arc::new(Nothing));
        }),
        adapter(|app| {
            app.module("gadgets", GADGETS)
                .migrations(wrapt_fixture_gadgets::migrator_spec())
                .job_kind(kind("widgets.sync"), Arc::new(Nothing));
        }),
    ])
    .await;
    let text = error.to_string();
    assert!(matches!(error, BuildError::Registration { .. }), "{text}");
    assert!(text.contains("job kind `widgets.sync`"), "{text}");
    assert!(
        text.contains("`widgets`") && text.contains("`gadgets`"),
        "{text}"
    );

    // A platform kind taken again names the platform.
    let error = failure(vec![adapter(|app| {
        app.module("widgets", WIDGETS)
            .migrations(wrapt_fixture_widgets::migrator_spec())
            .job_kind(kind("jobs.purge"), Arc::new(Nothing));
    })])
    .await;
    let text = error.to_string();
    assert!(
        text.contains("`platform`") && text.contains("`widgets`"),
        "{text}"
    );
}

#[tokio::test]
async fn a_duplicate_prefix_names_both_modules() {
    let error = failure(vec![
        widgets(),
        adapter(|app| {
            app.module("other", GADGETS)
                .migrations(wrapt_fixture_gadgets::migrator_spec())
                .registry_source(Arc::new(support::EmptySource("other")))
                .graph(ModuleGraph {
                    schema: GADGETS,
                    module: "other",
                    prefixes: &[wrapt_graph::PrefixSpec {
                        prefix: WG,
                        module: "other",
                        entity_type: "thing",
                        children: &[],
                        autodetect: false,
                        route: "/things/{key}",
                        previous_owner: None,
                    }],
                    namespaces: &[],
                    link_kinds: &[],
                });
        }),
    ])
    .await;
    let text = error.to_string();
    assert!(matches!(error, BuildError::Graph(_)), "{text}");
    assert!(text.contains("WG"), "{text}");
    assert!(
        text.contains("`widgets`") && text.contains("`other`"),
        "{text}"
    );
}

#[tokio::test]
async fn a_duplicate_migrator_is_refused_by_the_plan() {
    let error = failure(vec![
        adapter(|app| {
            app.migrations(wrapt_fixture_gadgets::migrator_spec());
        }),
        adapter(|app| {
            app.migrations(wrapt_fixture_gadgets::migrator_spec());
        }),
    ])
    .await;
    let text = error.to_string();
    assert!(matches!(error, BuildError::Plan(_)), "{text}");
    assert!(text.contains("fx_gadgets"), "{text}");
}

#[tokio::test]
async fn a_server_builds_on_a_listener_beyond_loopback() {
    // The development sign-in that refused this is gone: people sign in with a password.
    let test = TestDb::new().await.unwrap();
    let cfg = config(&test, &[("WRAPT__SERVER__LISTEN", "0.0.0.0:8080")]);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    assert_eq!(t.app.role, ProcessRole::Server);
}

async fn build_on_error(
    test: &TestDb,
    cfg: wrapt_app::config::AppConfig,
    role: ProcessRole,
) -> BuildError {
    build_with(
        cfg,
        role,
        wrapt_app::Overrides {
            db: Some(app_pool(test).await),
            ..Default::default()
        },
    )
    .await
    .expect_err("the build must fail")
}

#[tokio::test]
async fn a_worker_builds_identity_without_a_listener() {
    let test = TestDb::new().await.unwrap();
    // The same configuration the server refuses builds for a worker: it has no listener.
    let cfg = config(&test, &[("WRAPT__SERVER__LISTEN", "0.0.0.0:8080")]);
    let t = build_on(test, cfg, ProcessRole::Worker, vec![]).await;
    assert_eq!(t.app.role, ProcessRole::Worker);
}

#[tokio::test]
async fn a_server_keeps_the_password_sign_in_the_configuration_asks_for() {
    let t = app_with(vec![]).await;
    assert!(t.app.platform.identity.config().password.enabled);
    assert_eq!(t.app.platform.env_name, "development");
}

#[tokio::test]
async fn a_graph_write_through_the_built_graph_leaves_an_outbox_row() {
    let t = app_with(vec![widgets(), gadgets()]).await;
    support::create_fixture_sequences(&t.test).await;
    load_fixture_people(&t).await;
    let cx = session_cx(&t, MAYA, wrapt_core::principal::Role::Admin, 60);
    let graph = &t.app.platform.graph;
    graph.sync_registry(t.test.db(), &cx).await.unwrap();

    let mut tx = Tx::begin(t.test.db(), WIDGETS, &cx).await.unwrap();
    let mut ids = Vec::new();
    for title in ["One", "Two"] {
        let id = uuid::Uuid::now_v7();
        graph
            .register_entity(
                &mut tx,
                NewEntity {
                    id,
                    prefix: WG,
                    title: title.to_owned(),
                    chip_state: None,
                    acl: wrapt_graph::Acl::org(),
                },
            )
            .await
            .unwrap();
        ids.push(id);
    }
    let created = graph
        .link(
            &mut tx,
            Access::System,
            NewLink {
                from: ids[0],
                to: ids[1],
                kind: "fx_blocks".into(),
                source: wrapt_graph::LinkSource::User,
                anchor: None,
            },
        )
        .await
        .unwrap();
    assert!(created);
    tx.commit().await.unwrap();

    let types: Vec<String> =
        sqlx::query_scalar("SELECT type FROM events.outbox WHERE type LIKE 'graph.%' ORDER BY id")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    assert_eq!(types, ["graph.link.created"]);
}

// ---------------------------------------------------------------- registration checks (D9)

/// The widgets adapter without its registry source.
fn widgets_without_a_source() -> Adapter {
    adapter(|app| {
        app.module("widgets", WIDGETS)
            .migrations(wrapt_fixture_widgets::migrator_spec())
            .graph(support::widgets_graph())
            .events(support::widgets_events());
    })
}

#[tokio::test]
async fn a_module_with_prefixes_but_no_registry_source_fails_the_build() {
    let error = failure(vec![widgets_without_a_source()]).await;
    let text = error.to_string();
    assert!(matches!(error, BuildError::Registration { .. }), "{text}");
    assert!(text.contains("`widgets`"), "{text}");
    assert!(text.contains("RegistrySource"), "{text}");
}

#[tokio::test]
async fn a_source_of_another_module_does_not_satisfy_the_check() {
    let error = failure(vec![
        widgets_without_a_source(),
        adapter(|app| {
            app.registry_source(Arc::new(support::EmptySource("gadgets")));
        }),
    ])
    .await;
    let text = error.to_string();
    assert!(
        text.contains("module `widgets` registers prefixes"),
        "{text}"
    );
}

#[tokio::test]
async fn registry_source_with_registers_a_source_built_from_the_pool() {
    let t = app_with(vec![
        widgets_without_a_source(),
        adapter(|app| {
            app.registry_source_with(|_db| Arc::new(support::EmptySource("widgets")));
        }),
    ])
    .await;
    let modules: Vec<&str> = t
        .app
        .platform
        .registry_sources
        .iter()
        .map(|s| s.module())
        .collect();
    assert_eq!(
        modules,
        of_this_build(&[
            "directory",
            "tasks",
            "ab",
            "notes",
            "boards",
            "threads",
            "loops",
            "meetings",
            "crm",
            "campaigns",
            "outreach",
            "review",
            "product",
            "widgets"
        ])
    );
}

#[tokio::test]
async fn a_module_without_a_migrator_for_its_schema_fails_the_build() {
    let error = failure(vec![adapter(|app| {
        app.module("lonely", wrapt_db::Schema::new("lonely"));
    })])
    .await;
    let text = error.to_string();
    assert!(matches!(error, BuildError::Registration { .. }), "{text}");
    assert!(text.contains("module `lonely` has no migrator"), "{text}");
    assert!(text.contains("`lonely`"), "{text}");
}

#[tokio::test]
async fn every_problem_is_reported_in_one_run() {
    let error = failure(vec![
        widgets_without_a_source(),
        adapter(|app| {
            app.module("lonely", wrapt_db::Schema::new("lonely"));
        }),
    ])
    .await;
    let text = error.to_string();
    assert!(
        text.contains("module `widgets` registers prefixes"),
        "{text}"
    );
    assert!(text.contains("module `lonely` has no migrator"), "{text}");
}

#[tokio::test]
async fn the_files_service_is_in_the_grant_checks_but_not_in_the_bootstrap_modules() {
    let t = app_with(vec![]).await;
    // Services are not modules: the bootstrap payload lists the modules (`tasks`,
    // `notes`, `shell`) alone.
    assert_eq!(
        t.app.module_ids(),
        of_this_build(&[
            "directory",
            "tasks",
            "ab",
            "notes",
            "boards",
            "threads",
            "loops",
            "meetings",
            "crm",
            "campaigns",
            "outreach",
            "shell",
            "analytics",
            "web",
            "product",
            "revenue"
        ])
    );
    assert!(t.app.modules.iter().all(|m| m.id != "files"));
    // The grant checks (startup, events, jobs) take the files schema.
    assert!(t.app.module_schemas().contains(&wrapt_files::SCHEMA));
    // The service contributes its events, job kind and schedule.
    let catalog = t.app.platform.events.catalog();
    let types: Vec<&str> = catalog.iter().map(|i| &*i.event_type).collect();
    assert!(types.contains(&"files.file.uploaded"), "{types:?}");
    assert!(types.contains(&"files.file.removed"), "{types:?}");
    let kind = t
        .app
        .jobs
        .kinds()
        .into_iter()
        .find(|k| k.kind == "files.sweep")
        .unwrap();
    assert_eq!(kind.queue, "maintenance");
    // Files are off without a store: the platform handle holds the unavailable store.
    assert!(!t.app.platform.files.store.is_available());
    assert_eq!(t.app.platform.files.config.bucket(), "harness-dev-files");
}

#[tokio::test]
async fn a_service_and_a_module_claiming_one_schema_name_both() {
    for adapters in [
        vec![adapter(|app| {
            app.module("other", wrapt_files::SCHEMA);
        })],
        vec![adapter(|app| {
            app.service("other", WIDGETS);
            app.module("widgets", WIDGETS);
        })],
    ] {
        let error = failure(adapters).await;
        let text = error.to_string();
        assert!(matches!(error, BuildError::Registration { .. }), "{text}");
        assert!(text.contains("`other`"), "{text}");
        assert!(
            text.contains("files") || text.contains("`widgets`"),
            "{text}"
        );
        assert!(text.contains("service"), "{text}");
    }
}

#[tokio::test]
async fn a_service_id_registered_twice_names_both() {
    let error = failure(vec![adapter(|app| {
        app.service("files", WIDGETS);
    })])
    .await;
    let text = error.to_string();
    assert!(matches!(error, BuildError::Registration { .. }), "{text}");
    assert!(text.contains("`files`"), "{text}");
    assert!(
        text.contains("fx_widgets") && text.contains("files"),
        "{text}"
    );
}

#[tokio::test]
async fn two_attachment_policies_for_one_module_are_refused() {
    let error = failure(vec![adapter(|app| {
        app.attachment_policy("threads", Arc::new(wrapt_files_api::BaseRules));
    })])
    .await;
    let text = error.to_string();
    assert!(matches!(error, BuildError::Registration { .. }), "{text}");
    assert!(
        text.contains("attachment policy") && text.contains("`threads`"),
        "{text}"
    );
}

#[tokio::test]
async fn the_tasks_notes_boards_and_threads_modules_have_attachment_policies() {
    let t = app_with(vec![]).await;
    let mut modules: Vec<_> = t.app.platform.attachment_policies.built_in().collect();
    modules.sort_unstable();
    // Threads: for files attached to messages (threads-composer TC6, ADR-0014).
    assert_eq!(
        modules,
        of_this_build(&["boards", "notes", "tasks", "threads"])
    );
}

#[tokio::test]
async fn mail_registers_as_a_platform_service_with_its_queue_and_purge_schedule() {
    let t = app_with(vec![]).await;
    assert!(schemas(&t).contains(&"mail".to_owned()));
    assert!(!t.app.module_ids().contains(&"mail"));
    assert!(!t.app.module_schemas().contains(&wrapt_mail::SCHEMA));
    let queue = t
        .app
        .jobs
        .queues()
        .into_iter()
        .find(|q| q.name == "mail")
        .unwrap();
    assert_eq!(queue.max_concurrency, 4);
    assert_eq!(t.app.jobs.kind("mail.send").unwrap().queue, "mail");
    assert_eq!(t.app.jobs.kind("mail.purge").unwrap().queue, "maintenance");
    let schedule = t
        .app
        .jobs
        .schedules()
        .into_iter()
        .find(|s| s.name == "mail.purge")
        .unwrap();
    assert_eq!(schedule.kind, "mail.purge");
    assert_eq!(schedule.cron, "41 3 * * *");
    assert_eq!(schedule.timezone, "UTC");
}

async fn app_with_mail_transport(test: &TestDb, transport: Arc<dyn wrapt_mail::Transport>) -> App {
    build_with(
        config(test, &[]),
        ProcessRole::Worker,
        Overrides {
            db: Some(app_pool(test).await),
            mail_transport: Some(transport),
            ..Overrides::default()
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn mail_is_bound_to_jobs_before_the_app_is_returned() {
    let test = TestDb::new().await.unwrap();
    let transport = Arc::new(ScriptedTransport::new(vec![]));
    let app = app_with_mail_transport(&test, transport.clone()).await;
    let cx = Ctx::system("mail.test", app.platform.clock.clone());
    app.jobs.sync(test.db(), &cx, Generation(1)).await.unwrap();
    let message = EmailMessage::from_template(
        Mailbox::new(&fresh_recipient(), None).unwrap(),
        &wrapt_mail::templates::TestEmail {
            requested_by: "composition test".to_owned(),
            app_origin: app.platform.http.app_origin.clone(),
        },
        format!("mail.test:{}", uuid::Uuid::now_v7()),
    )
    .unwrap();
    let receipt = app
        .platform
        .mail
        .sender()
        .enqueue(&cx, message)
        .await
        .unwrap();
    assert_eq!(receipt.status, EmailStatus::Pending);
    let jobs = jobs_of_kind(&app.jobs, test.db(), "mail.send")
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].args, serde_json::json!({"message_id": receipt.id}));
    assert_eq!(jobs[0].queue, "mail");
    assert_eq!(
        transport.calls(),
        0,
        "enqueue leaves delivery to the worker"
    );
}

#[tokio::test]
async fn dropping_the_app_releases_the_mail_transport_without_a_reference_cycle() {
    let test = TestDb::new().await.unwrap();
    let transport = Arc::new(ScriptedTransport::new(vec![]));
    let app = app_with_mail_transport(&test, transport.clone()).await;
    assert!(
        Arc::strong_count(&transport) > 1,
        "the mail core owns the override"
    );
    drop(app);
    assert_eq!(Arc::strong_count(&transport), 1);
}

#[tokio::test]
async fn startup_checks_include_the_mail_roles_jobs_grants() {
    let t = app_with(vec![]).await;
    let cx = Ctx::system("mail.test", t.clock.clone());
    t.app
        .jobs
        .sync(t.test.db(), &cx, Generation(1))
        .await
        .unwrap();
    t.app.startup_checks(None).await.unwrap();

    sqlx::raw_sql("REVOKE INSERT ON jobs.job FROM harness_mail")
        .execute(t.test.admin())
        .await
        .unwrap();
    let error = t.app.startup_checks(None).await.unwrap_err();
    let [StartupProblem::JobsGrants(grants)] = &error.problems[..] else {
        panic!("expected the mail jobs grant check, got {error}");
    };
    assert!(
        grants
            .problems
            .iter()
            .any(|p| p.to_string() == "role harness_mail lacks INSERT on jobs.job"),
        "{grants}"
    );
}

#[tokio::test]
async fn invalid_mail_settings_fail_the_build_without_echoing_the_value() {
    let test = TestDb::new().await.unwrap();
    let mut cfg = config(&test, &[]);
    let invalid = "fictional-invalid-sender-value";
    cfg.mail.from = Some(invalid.to_owned());
    let error = build_on_error(&test, cfg, ProcessRole::Worker).await;
    assert!(matches!(error, BuildError::Mail(_)), "{error}");
    assert!(error.to_string().contains("from"));
    assert!(!format!("{error} {error:?}").contains(invalid));
}

// ---------------------------------------------------------------- server extensions (WK2a E1)

mod extensions {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use axum::Router;
    use axum::body::Body;
    use axum::http::Request;
    use axum::routing::get;
    use wrapt_app::supervise::Task;
    use wrapt_app::{ProcessRole, ServerExtension};

    use super::*;
    use crate::support::realtime::{app_with_extra, free_addr, serving};

    #[derive(Default)]
    struct Flags {
        started: AtomicBool,
        stopped: AtomicBool,
    }

    fn extension(flags: Arc<Flags>) -> Adapter {
        adapter(move |app| {
            app.server_extension_with("test.extension", move |_platform| {
                let flags = Arc::clone(&flags);
                ServerExtension {
                    router: Router::new().route("/api/v1/ext/ping", get(|| async { "pong" })),
                    tasks: vec![Task::new("test.extension", move |token| async move {
                        flags.started.store(true, Ordering::SeqCst);
                        token.cancelled().await;
                        flags.stopped.store(true, Ordering::SeqCst);
                        Ok::<(), std::convert::Infallible>(())
                    })],
                }
            });
        })
    }

    #[tokio::test]
    async fn an_extension_route_answers_through_the_full_server_router() {
        let flags = Arc::new(Flags::default());
        let t = app_with(vec![extension(flags.clone())]).await;
        let (http, tasks) = support::http_app_with_extensions(&t);
        let response = support::send(
            &http,
            Request::get("/api/v1/ext/ping")
                .body(Body::empty())
                .unwrap(),
            Some("203.0.113.9"),
        )
        .await;
        assert_eq!(response.status(), 200);
        // The standard stack ran around it.
        assert!(response.headers().contains_key("x-request-id"));
        assert_eq!(
            response.headers().get("x-content-type-options").unwrap(),
            "nosniff"
        );
        assert_eq!(support::body_text(response).await, "pong");
        // Building the router does not start the task; supervising it does, and the token stops it.
        assert!(!flags.started.load(Ordering::SeqCst));
        let token = tokio_util::sync::CancellationToken::new();
        let running = tokio::spawn(wrapt_app::supervise::supervise(
            token.clone(),
            Duration::from_secs(5),
            tasks,
        ));
        for _ in 0..100 {
            if flags.started.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(flags.started.load(Ordering::SeqCst));
        token.cancel();
        running.await.unwrap().unwrap();
        assert!(flags.stopped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn the_extension_task_runs_with_the_server_and_stops_with_its_shutdown() {
        let flags = Arc::new(Flags::default());
        let listen = free_addr();
        let t = app_with_extra(
            &[("WRAPT__SERVER__LISTEN", &listen.to_string())],
            vec![extension(flags.clone())],
        )
        .await;
        serving(
            &t,
            listen,
            false,
            Duration::from_millis(200),
            |_token| async {
                let answer = support::raw(listen, "GET", "/api/v1/ext/ping", &[], "").await;
                assert_eq!(answer.status, 200);
                assert_eq!(answer.body, "pong");
                assert!(
                    flags.started.load(Ordering::SeqCst),
                    "the task is supervised"
                );
                assert!(!flags.stopped.load(Ordering::SeqCst));
            },
        )
        .await;
        assert!(
            flags.stopped.load(Ordering::SeqCst),
            "the shutdown token stopped the task"
        );
    }

    #[tokio::test]
    async fn a_worker_process_ignores_extensions() {
        let flags = Arc::new(Flags::default());
        let test = TestDb::new().await.unwrap();
        let cfg = config(&test, &[]);
        let t = build_on(
            test,
            cfg,
            ProcessRole::Worker,
            vec![extension(flags.clone())],
        )
        .await;
        assert!(t.app.server_extensions().is_empty());
        let tasks =
            wrapt_app::worker::tasks(&t.app, &wrapt_app::worker::WorkerOptions::default()).unwrap();
        drop(tasks);
        assert!(!flags.started.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_second_extension_with_the_same_name_is_a_build_error() {
        let flags = Arc::new(Flags::default());
        let error = failure(vec![extension(flags.clone()), extension(flags)]).await;
        assert!(error.to_string().contains("test.extension"), "{error}");
    }
}

#[tokio::test]
async fn run_refs_of_a_loop_belong_to_the_loop_runs_collection() {
    use wrapt_core::actor::Actor;
    use wrapt_core::id::{CorrelationId, UserId};
    use wrapt_core::refs::Ref;
    use wrapt_events::{AclSnapshot, Event, EventId, Subject};
    use wrapt_realtime::FeedItem;

    let t = app_with(vec![]).await;
    let realtime = wrapt_app::realtime::ServerRealtime::new(&t.app).unwrap();
    let registry = realtime.handle().hub().registry();
    let run: Ref = "L-3/run-42".parse().unwrap();
    let the_loop: Ref = "L-3".parse().unwrap();
    assert_eq!(registry.collection_of(&run).as_deref(), Some("loop_runs"));
    assert_eq!(registry.collection_of(&the_loop).as_deref(), Some("loops"));

    // A `loops.run.*` event reduces to a feed item on the run collection.
    let event = Event {
        id: EventId::new(),
        event_type: "loops.run.finished".to_owned(),
        schema_version: 1,
        occurred_at: "2026-10-23T10:00:00Z".parse().unwrap(),
        actor: Actor::User {
            user_id: UserId::new(),
        },
        subject: Subject {
            reference: run,
            id: uuid::Uuid::now_v7(),
            version: None,
        },
        payload: serde_json::Value::Null,
        facets: None,
        causation_id: None,
        correlation_id: CorrelationId::new(),
        client_key: None,
        traceparent: None,
        acl: AclSnapshot::org(),
        feed_seq: 1,
        known: true,
    };
    let item = FeedItem::from_event(&event, &registry);
    assert_eq!(item.collection.as_deref(), Some("loop_runs"));
}
