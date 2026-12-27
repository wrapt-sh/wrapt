//! A/B tests registration items (ADR-0002, ADR-0070 to ADR-0072). The composition root owns the
//! adapter; repository and service code stay private to this crate.
//!
//! Group 1 (DT10a): schema `experiments`, graph prefixes `AB` and `FF`, events, settings and the
//! registry source. Later groups add the registry, lifecycle, flags, payloads and results.
#![warn(missing_docs)]

mod apply;
mod checklist;
mod consumers;
mod events;
mod exposures;
mod fence;
mod fields;
mod flags;
mod health;
mod http;
mod inbox;
mod jobs;
mod late;
mod lifecycle;
mod mcp;
mod payload_store;
mod ports;
mod privacy;
mod project;
mod project_backfill;
mod purge_plugin;
pub mod retention_logs;
mod search;
mod service;
mod settings;
mod source;

pub use apply::{CHANGE_KIND, apply_handlers};
pub use consumers::{
    MEETINGS_CONSUMER, METRICS_CONSUMER, TASKS_CONSUMER, meetings_consumer, metrics_consumer,
    tasks_consumer,
};
pub use inbox::{
    DECISION_DUE, EXPOSURE_GAP, FLAG_STALE, GUARDRAIL_ALERT, REVIEW_REQUESTED, SRM_ALERT,
    condition_checks, inbox_describers, inbox_types,
};
pub use jobs::{
    ARCHIVE_DUE, DECISION_FOLLOW_UPS, FLAG_STALE_CHECK, PUBLISH_PAYLOAD, REFRESH, START_SCHEDULED,
    archive_due_job, archive_due_schedule, decision_follow_ups_job, flag_stale_job,
    flag_stale_schedule, publish_payload_job, refresh_job, refresh_schedule, start_scheduled_job,
};
pub use late::{Late, LateAb};
pub use mcp::mcp_tools;

pub use exposures::exposed_units;
pub use fence::enable_after_purge;
pub use payload_store::{
    IMMUTABLE_CACHE_CONTROL, LATEST_CACHE_CONTROL, MemoryPayloadStore, PayloadStore, StoredPayload,
};
pub use ports::{
    ArmSums, Baseline, Capping, DEFAULT_CAPPING, DailyUnits, ExposureCounts, ExposureReader,
    ExposureSpec, MetricInfo, MetricSource, PropertyDirectory, PropertyInfo, QueryParam,
    QueryValue, UnitValuesSql, UnitWindow,
};
pub use privacy::{
    AbPrivacy, ExpandedKeys, ExposureRow, ExposureSubjects, RULE_PAYLOAD, RULE_SNAPSHOT,
    SubjectExpander, SubjectKeys, UnitSelector, privacy_entry,
};
pub use project_backfill::{
    BATCH as PROJECT_BACKFILL_BATCH, LateAbAdoption, PROJECT_BACKFILL_KIND, ProjectBackfillReport,
    adoption, project_backfill_job, project_backfill_schedule, run_project_backfill,
};
#[doc(hidden)]
pub use purge_plugin::DELETE_ORDER;
pub use purge_plugin::{AbExternalPurge, AbPluginPurge};
pub use search::search_provider;
pub use settings::{
    AA_POLICY, AaPolicy, CONSENT_OPTION, DEFAULTS, Defaults, ENABLED, ENVIRONMENTS, Environments,
    FLAG_WRITERS, FlagWriters, REVIEWERS, Reviewers, SELF_APPROVAL, SHOW_CHANCE_TO_BEAT,
    SelfApproval, settings,
};
pub use wrapt_ab_stats::{ArmStats, CovStats, RatioCovStats, RatioStats};

use std::sync::Arc;

use wrapt_ab_api::{
    AlertOpenedV1, AlertResolvedV1, EXPERIMENT, ExperimentApprovedV1, ExperimentArchivedV1,
    ExperimentCreatedV1, ExperimentDecidedV1, ExperimentExtendedV1, ExperimentPhaseStartedV1,
    ExperimentRejectedV1, ExperimentReplannedV1, ExperimentStartedV1, ExperimentStoppedV1,
    ExperimentSubmittedV1, ExperimentUpdatedV1, FLAG, FlagArchivedV1, FlagChangedV1, FlagCreatedV1,
    FlagKilledV1, FlagStaleV1, MODULE, ResultRefreshedV1,
};
use wrapt_core::time::Clock;
use wrapt_db::{Db, Schema, migrate::MigratorSpec};
use wrapt_events::{Emitter, EventSpec, Events, ModuleEvents};
use wrapt_graph::{Graph, LinkKindSpec, ModuleGraph, PrefixSpec, RegistrySource};
use wrapt_settings::Settings;

/// The schema owned by this crate.
pub const SCHEMA: Schema = Schema::new("experiments");
/// Embedded forward-only migrations, including derived grants.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Registers the migrator with `wrapt-db`.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

/// The experiment and flag prefixes and the A/B-owned link kinds. `discussed_in` and `attached`
/// are platform kinds. Both prefixes are `autodetect: false` (ADR-0008): `FF-1` and `AB-1` are
/// short tokens that occur in prose.
#[must_use]
pub fn module_graph() -> ModuleGraph {
    ModuleGraph {
        schema: SCHEMA,
        module: MODULE,
        prefixes: &[
            PrefixSpec {
                prefix: EXPERIMENT,
                module: MODULE,
                entity_type: "experiment",
                children: &[],
                autodetect: false,
                route: "/ab/{key}",
                previous_owner: None,
            },
            PrefixSpec {
                prefix: FLAG,
                module: MODULE,
                entity_type: "flag",
                children: &[],
                autodetect: false,
                route: "/ab/flags/{key}",
                previous_owner: None,
            },
        ],
        namespaces: &[],
        link_kinds: &[
            LinkKindSpec {
                kind: "proposed_in",
                label: "Proposed in",
                inverse_label: "Proposes",
                symmetric: false,
                allowed_from: Some(&["AB"]),
                allowed_to: Some(&["T"]),
            },
            LinkKindSpec {
                kind: "iterates",
                label: "Iterates",
                inverse_label: "Iterated by",
                symmetric: false,
                allowed_from: Some(&["AB"]),
                allowed_to: Some(&["AB"]),
            },
            LinkKindSpec {
                kind: "delivers",
                label: "Delivers",
                inverse_label: "Delivered by",
                symmetric: false,
                allowed_from: Some(&["FF"]),
                allowed_to: Some(&["AB"]),
            },
            LinkKindSpec {
                kind: "follow_up",
                label: "Follow-up",
                inverse_label: "Follow-up of",
                symmetric: false,
                allowed_from: Some(&["AB"]),
                allowed_to: Some(&["T"]),
            },
        ],
    }
}

/// Every D24 event, version 1. Activity: one entry per experiment or flag write; alert and
/// result events are consumer signals. `ab.exposure.company_seen` is specified as a payload type
/// only (`ExposureCompanySeenV1`) and is not registered.
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: MODULE,
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new("ab.experiment.created")
                .version::<ExperimentCreatedV1>(1)
                .activity(),
            EventSpec::new("ab.experiment.updated")
                .version::<ExperimentUpdatedV1>(1)
                .activity(),
            EventSpec::new("ab.experiment.submitted")
                .version::<ExperimentSubmittedV1>(1)
                .activity(),
            EventSpec::new("ab.experiment.approved")
                .version::<ExperimentApprovedV1>(1)
                .activity(),
            EventSpec::new("ab.experiment.rejected")
                .version::<ExperimentRejectedV1>(1)
                .activity(),
            EventSpec::new("ab.experiment.started")
                .version::<ExperimentStartedV1>(1)
                .activity(),
            EventSpec::new("ab.experiment.extended")
                .version::<ExperimentExtendedV1>(1)
                .activity(),
            EventSpec::new("ab.experiment.replanned")
                .version::<ExperimentReplannedV1>(1)
                .activity(),
            EventSpec::new("ab.experiment.phase_started")
                .version::<ExperimentPhaseStartedV1>(1)
                .activity(),
            EventSpec::new("ab.experiment.stopped")
                .version::<ExperimentStoppedV1>(1)
                .activity(),
            EventSpec::new("ab.experiment.decided")
                .version::<ExperimentDecidedV1>(1)
                .activity(),
            EventSpec::new("ab.experiment.archived")
                .version::<ExperimentArchivedV1>(1)
                .activity(),
            EventSpec::new("ab.result.refreshed").version::<ResultRefreshedV1>(1),
            EventSpec::new("ab.alert.opened")
                .version::<AlertOpenedV1>(1)
                .activity(),
            EventSpec::new("ab.alert.resolved")
                .version::<AlertResolvedV1>(1)
                .activity(),
            EventSpec::new("ab.flag.created")
                .version::<FlagCreatedV1>(1)
                .activity(),
            EventSpec::new("ab.flag.changed")
                .version::<FlagChangedV1>(1)
                .activity(),
            EventSpec::new("ab.flag.killed")
                .version::<FlagKilledV1>(1)
                .activity(),
            EventSpec::new("ab.flag.archived")
                .version::<FlagArchivedV1>(1)
                .activity(),
            EventSpec::new("ab.flag.stale").version::<FlagStaleV1>(1),
        ],
        describer: Some(Arc::new(events::AbDescriber)),
    }
}

/// Platform handles needed by the A/B tests module; contains no composition-root dependency.
#[derive(Clone)]
pub struct AbDeps {
    /// Application pool.
    pub db: Db,
    /// Graph handle, including its outbox sink.
    pub graph: Graph,
    /// Events emitted inside module transactions.
    pub events: Events,
    /// Runtime values and kill switch.
    pub settings: Settings,
    /// The clock all operations and jobs use.
    pub clock: Arc<dyn Clock>,
    /// Users, for owner names and owner checks.
    pub identity: wrapt_identity::Identity,
    /// Tasks (C2): the origin of every experiment.
    pub tasks: wrapt_plugins_api::Optional<dyn wrapt_tasks_api::TasksService>,
    /// The metric catalog (C3, plan D13).
    pub metrics: Arc<dyn MetricSource>,
    /// The analytics properties.
    pub properties: Arc<dyn PropertyDirectory>,
    /// Exposure counts for the health checks (plan D14, D15); group 7 reads ClickHouse.
    pub exposures: Arc<dyn ExposureReader>,
    /// The jobs registry, bound after composition; scheduled starts and the final refresh at
    /// stop are enqueued through it in the transition's transaction.
    pub jobs: wrapt_jobs::LateJobs,
    /// Where compiled flag payloads are published (plan D11).
    pub payloads: Arc<dyn PayloadStore>,
    /// The project registry's directory (ADR-0112): creates resolve their project and responses
    /// name it. `None` stores every row with no project (the previous behaviour).
    pub projects: Option<Arc<dyn wrapt_projects_api::ProjectDirectory>>,
}

impl std::fmt::Debug for AbDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AbDeps").finish_non_exhaustive()
    }
}

/// The module's authoritative registry rows for the graph consistency job.
#[must_use]
pub fn registry_source(db: Db) -> Arc<dyn RegistrySource> {
    Arc::new(source::AbSource::new(db))
}

/// The registry routes, mounted at `/api/v1`.
#[must_use]
pub fn routes(deps: AbDeps) -> wrapt_http::ApiRouter {
    http::routes(service::Service::new(deps))
}

/// The authorized A/B tests service over the module's platform handles.
#[must_use]
pub fn service(deps: AbDeps) -> Arc<dyn wrapt_ab_api::AbService> {
    service::service(deps)
}

/// Flags, targeting, layers and SDK clients over the module's platform handles.
#[must_use]
pub fn flags_service(deps: AbDeps) -> Arc<dyn wrapt_ab_api::FlagsService> {
    Arc::new(service::Service::new(deps))
}

/// The public flag payload routes `GET /flags/v1/{client_key}.json` and
/// `GET /flags/v1/{client_key}/{version}.json` (plan D11): unauthenticated, read from the
/// `payload` table, for the SDKs that cannot read the object store. The composition root merges
/// them into the server's router (a server extension), outside `/api/v1`.
pub fn public_routes(deps: AbDeps) -> axum::Router {
    http::public::routes(service::Service::new(deps))
}

/// Hooks for the integration tests of later steps; not part of the module's contract.
#[doc(hidden)]
pub mod testing {
    use super::AbDeps;
    use uuid::Uuid;
    use wrapt_ab_api::AbError;
    use wrapt_core::Ctx;

    /// Runs the `ab.publish_payload` work for `client_key` once, as the job does (the fence is
    /// held through the object-store upload).
    ///
    /// # Errors
    /// `Disabled` while a plugin purge holds the fence, `Unavailable`.
    pub async fn publish_payload(deps: &AbDeps, client_key: &str) -> Result<(), AbError> {
        let service = crate::service::Service::new(deps.clone());
        let cx = Ctx::system("ab.testing", deps.clock.clone());
        service
            .run_publish_payload(&cx, client_key, false)
            .await
            .map(|_| ())
    }

    pub use crate::flags::publish::PublishTiming;

    /// [`publish_payload`] with the claim timing of a test; `Ok(true)` when the run answered
    /// busy (another publisher of the client is live) and did nothing.
    ///
    /// # Errors
    /// `Disabled` while a plugin purge holds the fence, `Unavailable`.
    pub async fn publish_payload_with(
        deps: &AbDeps,
        client_key: &str,
        timing: PublishTiming,
    ) -> Result<bool, AbError> {
        let service = crate::service::Service::new(deps.clone());
        let cx = Ctx::system("ab.testing", deps.clock.clone());
        service
            .run_publish_payload_with(&cx, client_key, false, timing)
            .await
            .map(|p| p == crate::flags::publish::Publication::Busy)
    }

    /// Makes the next apply or revert of the `ab.change` proposal fail after its change was
    /// made and before its result is recorded in the ledger (a crash between the two). One shot.
    pub fn fail_apply_after_change(proposal: Uuid) {
        crate::apply::arm_failpoint(proposal);
    }

    /// Switches the force rule a stopped experiment left on its flag to `variant_key`'s value
    /// (what `:decide` with outcome `ship` does).
    ///
    /// # Errors
    /// `NotFound` for an unknown arm or an experiment without a rule, `Unavailable`.
    pub async fn force_experiment_value(
        deps: &AbDeps,
        experiment_id: Uuid,
        variant_key: &str,
    ) -> Result<(), AbError> {
        let service = crate::service::Service::new(deps.clone());
        let cx = Ctx::system("ab.testing", deps.clock.clone());
        let mut tx = service.begin(&cx).await?;
        service
            .force_experiment_value(&mut tx, experiment_id, variant_key)
            .await?;
        tx.commit().await.map_err(crate::service::unavailable)
    }

    /// Changes a flag's default in a transaction, recompiles the payloads inside it and rolls
    /// the transaction back. Returns how many payload rows the transaction saw before the
    /// rollback (what a commit would have kept).
    ///
    /// # Errors
    /// `Unavailable`.
    pub async fn flag_change_rolled_back(deps: &AbDeps, flag_key: &str) -> Result<i64, AbError> {
        let service = crate::service::Service::new(deps.clone());
        let cx = Ctx::system("ab.testing", deps.clock.clone());
        let mut tx = service.begin(&cx).await?;
        sqlx::query(
            "UPDATE experiments.flag SET default_value = to_jsonb(NOT (default_value)::boolean)
             WHERE key = $1",
        )
        .bind(flag_key)
        .execute(&mut *tx)
        .await
        .map_err(crate::service::unavailable)?;
        service.payload_changed(&mut tx, None).await?;
        let seen = sqlx::query_scalar("SELECT count(*) FROM experiments.payload")
            .fetch_one(&mut *tx)
            .await
            .map_err(crate::service::unavailable)?;
        tx.rollback().await.map_err(crate::service::unavailable)?;
        Ok(seen)
    }
}
