//! The A/B tests service: the kill switch, the keyed read, the registry writes and the list.
//! Methods authorize their caller, call other modules (Tasks, the metric catalog, the property
//! directory) before their own transaction starts, and write rows, the graph entity, its
//! `proposed_in` link and the event in one transaction.

mod decide;
mod health;
mod import;
mod lifecycle;
mod list;
mod planning;
pub(crate) mod read;
mod results;
mod snapshots;
mod write;

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_ab_api::{
    AbError, AbService, AcknowledgeAlert, Alert, AlertId, ArchiveExperiment, Checklist,
    CreateExperiment, DecideExperiment, DecideResult, Experiment, ExperimentHealth,
    ExperimentResults, ExperimentSummary, ExtendExperiment, ImportReport, IterateExperiment,
    ListExperiments, MODULE, ManualResults, PlanResult, PlanSample, PropertyAa, QaCheck,
    RejectExperiment, ReplanExperiment, ResultSnapshot, SetPropertyAa, StopExperiment,
    UpdateExperiment,
};
use wrapt_authz::{Action, AuthzError, Resource, Visibility, require};
use wrapt_core::page::Page;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_core::{Ctx, FieldError, Principal, Version};
use wrapt_db::Tx;

use crate::settings::{ENABLED, REVIEWERS};
use crate::{AbDeps, SCHEMA};

pub(crate) use decide::FollowUpArgs;
pub(crate) use write::new_salt;

pub(crate) fn unavailable(e: impl std::fmt::Display) -> AbError {
    tracing::error!(error = %e, "ab store failure");
    AbError::Unavailable
}

pub(crate) fn invalid(pointer: &str, message: &str) -> AbError {
    AbError::Invalid(vec![FieldError::new(pointer, "invalid_value", message)])
}

pub(crate) fn denied(e: AuthzError) -> AbError {
    match e {
        AuthzError::NotFound => AbError::NotFound,
        AuthzError::Forbidden(_) | AuthzError::StepUpRequired => AbError::Forbidden,
        AuthzError::InvalidIdentifier => unavailable(e),
    }
}

/// Whether the caller is an agent (or acts through one).
pub(crate) fn is_agent(cx: &Ctx) -> bool {
    cx.principal().kind == PrincipalKind::Agent
        || cx.principal().plugin_id.is_some()
        || cx.principal().agent.is_some()
        || cx.actor().kind() == wrapt_core::actor::ActorKind::Agent
}

#[derive(Clone)]
pub(crate) struct Service {
    pub(crate) deps: AbDeps,
}

impl Service {
    pub(crate) fn new(deps: AbDeps) -> Self {
        Self { deps }
    }

    /// The kill switch, checked first by every method.
    pub(crate) fn enabled(&self, cx: &Ctx) -> Result<(), AbError> {
        if self.deps.settings.is_on(&ENABLED, cx.principal()) {
            Ok(())
        } else {
            Err(AbError::Disabled)
        }
    }

    /// The Tasks service, or [`AbError::TasksUnavailable`] (503, reason `tasks_unavailable`)
    /// while Tasks is not enabled (ADR-0115, PL7): a test starts from a task, so nothing is
    /// written without it.
    pub(crate) fn tasks(
        &self,
    ) -> Result<std::sync::Arc<dyn wrapt_tasks_api::TasksService>, AbError> {
        self.deps.tasks.get().ok_or_else(|| {
            tracing::info!("an A/B request was refused: the tasks module is not enabled");
            AbError::TasksUnavailable
        })
    }

    pub(crate) async fn begin(&self, cx: &Ctx) -> Result<Tx, AbError> {
        Tx::begin(&self.deps.db, SCHEMA, cx)
            .await
            .map_err(unavailable)
    }

    /// [`Self::begin`] for a write: reads the purge fence `FOR SHARE` and refuses (`Disabled`)
    /// while a plugin purge has set it (PL7).
    pub(crate) async fn begin_write(&self, cx: &Ctx) -> Result<Tx, AbError> {
        let mut tx = self.begin(cx).await?;
        crate::fence::ensure_open(&mut tx).await?;
        Ok(tx)
    }

    /// Module-level access for operations without a row: a guest is refused, a PAT needs the
    /// scope for the action.
    pub(crate) fn module_access(&self, cx: &Ctx, action: Action) -> Result<(), AbError> {
        self.enabled(cx)?;
        require(
            cx.principal(),
            action,
            &Resource {
                id: Uuid::nil(),
                module: MODULE,
                visibility: Visibility::Org,
                acl_principals: &[],
                data_class: None,
            },
        )
        .map_err(|e| {
            if e == AuthzError::NotFound {
                AbError::Forbidden
            } else {
                denied(e)
            }
        })
    }

    /// Whether `p` reviews experiments: a named reviewer, or any admin while the list is empty
    /// (plan D4); admins always do.
    pub(crate) fn is_reviewer(&self, p: &Principal) -> bool {
        if p.role == Role::Admin {
            return true;
        }
        self.deps
            .settings
            .get(&REVIEWERS)
            .0
            .contains(&p.user_id.as_uuid())
    }
}

#[async_trait]
impl AbService for Service {
    async fn create(&self, cx: &Ctx, input: CreateExperiment) -> Result<Experiment, AbError> {
        self.create_experiment(cx, input, None).await
    }

    async fn get(&self, cx: &Ctx, key: &str) -> Result<Experiment, AbError> {
        self.get_experiment(cx, key).await
    }

    async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: UpdateExperiment,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError> {
        self.update_experiment(cx, key, patch, expected).await
    }

    async fn list(
        &self,
        cx: &Ctx,
        request: ListExperiments,
    ) -> Result<Page<ExperimentSummary>, AbError> {
        self.list_experiments(cx, request).await
    }

    async fn summary_for_task(
        &self,
        cx: &Ctx,
        task_key: &str,
    ) -> Result<Vec<ExperimentSummary>, AbError> {
        self.summaries_for_task(cx, task_key).await
    }

    async fn checklist(&self, cx: &Ctx, key: &str) -> Result<Checklist, AbError> {
        self.checklist_of(cx, key).await
    }

    async fn submit(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError> {
        self.submit_experiment(cx, key, expected).await
    }

    async fn approve(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError> {
        self.approve_experiment(cx, key, expected).await
    }

    async fn reject(
        &self,
        cx: &Ctx,
        key: &str,
        input: RejectExperiment,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError> {
        self.reject_experiment(cx, key, input, expected).await
    }

    async fn start(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError> {
        self.start_experiment(cx, key, expected).await
    }

    async fn stop(
        &self,
        cx: &Ctx,
        key: &str,
        input: StopExperiment,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError> {
        self.stop_experiment(cx, key, input, expected).await
    }

    async fn extend(
        &self,
        cx: &Ctx,
        key: &str,
        input: ExtendExperiment,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError> {
        self.extend_experiment(cx, key, input, expected).await
    }

    async fn replan(
        &self,
        cx: &Ctx,
        key: &str,
        input: ReplanExperiment,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError> {
        self.replan_experiment(cx, key, input, expected).await
    }

    async fn archive(
        &self,
        cx: &Ctx,
        key: &str,
        input: ArchiveExperiment,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError> {
        self.archive_experiment(cx, key, input, expected).await
    }

    async fn qa(
        &self,
        cx: &Ctx,
        key: &str,
        input: QaCheck,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError> {
        self.qa_experiment(cx, key, input, expected).await
    }

    async fn property_aa(&self, cx: &Ctx, property: &str) -> Result<PropertyAa, AbError> {
        self.get_property_aa(cx, property).await
    }

    async fn set_property_aa(
        &self,
        cx: &Ctx,
        property: &str,
        input: SetPropertyAa,
    ) -> Result<PropertyAa, AbError> {
        self.put_property_aa(cx, property, input).await
    }
    async fn plan(
        &self,
        cx: &Ctx,
        input: PlanSample,
        expected: Option<Version>,
    ) -> Result<PlanResult, AbError> {
        Box::pin(self.plan_sample(cx, input, expected)).await
    }

    async fn manual_results(
        &self,
        cx: &Ctx,
        key: &str,
        input: ManualResults,
    ) -> Result<ResultSnapshot, AbError> {
        self.put_manual_results(cx, key, input).await
    }

    async fn import(&self, cx: &Ctx, csv: &str, commit: bool) -> Result<ImportReport, AbError> {
        self.import_csv(cx, csv, commit).await
    }

    async fn decide(
        &self,
        cx: &Ctx,
        key: &str,
        input: DecideExperiment,
        expected: Option<Version>,
    ) -> Result<DecideResult, AbError> {
        self.decide_experiment(cx, key, input, expected).await
    }

    async fn iterate(
        &self,
        cx: &Ctx,
        key: &str,
        input: IterateExperiment,
    ) -> Result<Experiment, AbError> {
        self.iterate_experiment(cx, key, input).await
    }

    async fn acknowledge_alert(
        &self,
        cx: &Ctx,
        key: &str,
        alert: AlertId,
        input: AcknowledgeAlert,
    ) -> Result<Alert, AbError> {
        self.ack_alert(cx, key, alert, input).await
    }

    async fn results(&self, cx: &Ctx, key: &str) -> Result<ExperimentResults, AbError> {
        self.read_results(cx, key).await
    }

    async fn decision_snapshot(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Option<ResultSnapshot>, AbError> {
        self.read_decision_snapshot(cx, key).await
    }

    async fn refresh(&self, cx: &Ctx, key: &str) -> Result<ExperimentHealth, AbError> {
        self.refresh_now(cx, key).await
    }
}

pub(crate) fn service(deps: AbDeps) -> Arc<dyn AbService> {
    Arc::new(Service::new(deps))
}
