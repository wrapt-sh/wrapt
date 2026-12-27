//! Admission (AG7 D4): turning a fire, a manual request or a test request into a run record, and
//! deciding in the same transaction whether it starts, waits or is skipped. The caller holds the
//! loop's row lock; no other lock is needed.

use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_graph::{Acl, NewChild};
use wrapt_loops_api::{
    ConcurrencyDecl, ConcurrencyMode, LoopsError, RUN_CHILD, RunMode, RunStatus, TriggerKind,
};

use super::body::{RunData, body_id};
use super::events::emit_run;
use super::finish::{Ending, end_run};
use super::store::{self, NewRunRow, RunRow};
use crate::LoopsDeps;
use crate::events::RUN_QUEUED;
use crate::repo::{LoopRow, VersionRow};
use crate::service::{policy_of, unavailable};

/// The most runs of a loop that wait for a slot.
pub(crate) const MAX_QUEUED: i64 = 50;
/// The skip reasons recorded on the run.
pub(crate) const SKIP_IF_RUNNING: &str = "skip_if_running";
pub(crate) const QUEUE_FULL: &str = "queue_full";
/// The loop's project is archived: a new run is refused, started runs continue (ADR-0112).
pub(crate) const PROJECT_ARCHIVED: &str = "project_archived";
/// Loops is switched off in the loop's project, or its owner no longer reaches the project.
pub(crate) const PROJECT_UNAVAILABLE: &str = "project_unavailable";

/// What to admit.
pub(crate) struct NewAdmission {
    pub(crate) mode: RunMode,
    pub(crate) trigger_kind: TriggerKind,
    pub(crate) trigger_key: String,
    pub(crate) requested_by: Option<Uuid>,
    /// The content-free context of an event run.
    pub(crate) trigger_context: Option<serde_json::Value>,
}

/// Slots and whether a run that finds none waits.
fn slots(version: &VersionRow) -> (i64, bool) {
    let decl: Option<ConcurrencyDecl> = serde_json::from_value(version.concurrency.clone()).ok();
    match decl {
        Some(d) => match d.mode {
            ConcurrencyMode::SkipIfRunning => (1, false),
            ConcurrencyMode::Queue => (1, true),
            ConcurrencyMode::Parallel => (i64::from(d.parallel.unwrap_or(2).clamp(2, 5)), true),
        },
        None => (1, false),
    }
}

/// Why a new run of `loop_row` is refused by its project: `(skip reason, manual refusal)`.
/// Asked of the registry as the system (ADR-0112 "Archiving", "Disabled modules"): the project's
/// status from the directory and, for Loops being on, the owner's own view of the project.
/// A project the registry does not know, or an owner who is no longer active, leaves the
/// decision to the other gates (the reconciler and `prepare` end such a run).
async fn project_refusal(
    deps: &LoopsDeps,
    loop_row: &LoopRow,
) -> Result<Option<(&'static str, LoopsError)>, LoopsError> {
    let project = loop_row
        .project_id
        .unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID)
        .to_string();
    let Some(found) = deps.directory.find(&project).await.map_err(unavailable)? else {
        return Ok(None);
    };
    if found.project.status == wrapt_projects_api::ProjectStatus::Archived {
        return Ok(Some((PROJECT_ARCHIVED, LoopsError::ProjectArchived)));
    }
    let owner = wrapt_core::id::UserId::from_uuid(loop_row.owner_id);
    let Some(principal) = deps
        .identity
        .principal_for(owner, wrapt_core::principal::PrincipalKind::Session)
        .await
        .map_err(unavailable)?
    else {
        return Ok(None);
    };
    match wrapt_projects_api::resolve_project(
        deps.directory.as_ref(),
        &principal,
        Some(&project),
        wrapt_loops_api::MODULE,
        false,
    )
    .await
    {
        Ok(_) => Ok(None),
        Err(wrapt_projects_api::ProjectsError::ModuleDisabled) => Ok(Some((
            PROJECT_UNAVAILABLE,
            LoopsError::ProjectModuleDisabled,
        ))),
        Err(wrapt_projects_api::ProjectsError::NotFound) => Ok(Some((
            PROJECT_UNAVAILABLE,
            LoopsError::Conflict("the owner no longer reaches the loop's project".to_owned()),
        ))),
        Err(other) => Err(crate::scope::from_projects_error(other)),
    }
}

enum Decision {
    Start,
    Wait,
    Skip(&'static str),
}

/// Admits a run of `version` on the locked `loop_row`: inserts the run (a second request with the
/// same trigger key returns the first), registers it in the graph, decides concurrency and
/// either starts its workflow, leaves it queued or records it skipped. Emits `queued` or
/// `skipped`.
pub(crate) async fn admit(
    deps: &LoopsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    loop_row: &LoopRow,
    version: &VersionRow,
    new: NewAdmission,
) -> Result<RunRow, LoopsError> {
    if let Some(existing) = store::run_by_trigger_key(tx, loop_row.id, &new.trigger_key)
        .await
        .map_err(unavailable)?
    {
        return Ok(existing);
    }
    // The loop's project (ADR-0112): a new run in an archived project, or where Loops is off, is
    // refused; a run that already started is never touched. A person who asks is told; a fire or
    // an event leaves a skipped run behind with the reason.
    let refusal = project_refusal(deps, loop_row).await?;
    if let Some((_, error)) = &refusal
        && new.trigger_kind == TriggerKind::Manual
    {
        return Err(error.clone());
    }
    let decision = if let Some((reason, _)) = refusal {
        Decision::Skip(reason)
    } else if new.mode == RunMode::Test {
        // A test run never waits for, or takes the place of, a normal run.
        Decision::Start
    } else {
        let (active, waiting) = store::counts(tx, loop_row.id).await.map_err(unavailable)?;
        let (slots, queueing) = slots(version);
        if active < slots && waiting == 0 {
            Decision::Start
        } else if !queueing {
            Decision::Skip(SKIP_IF_RUNNING)
        } else if waiting >= MAX_QUEUED {
            Decision::Skip(QUEUE_FULL)
        } else {
            Decision::Wait
        }
    };

    let (visibility, data_class) = policy_of(loop_row)?;
    let id = Uuid::now_v7();
    let (_, child) = deps
        .graph
        .register_child(
            tx,
            NewChild {
                id,
                parent: loop_row.id,
                kind: RUN_CHILD.to_owned(),
                title: format!(
                    "Run of {}",
                    loop_row.name.chars().take(400).collect::<String>()
                ),
                chip_state: Some(RunStatus::Queued.as_str().to_owned()),
                acl: Acl {
                    visibility: match visibility {
                        Visibility::Org => Visibility::Org,
                        Visibility::Restricted => Visibility::Restricted,
                    },
                    principals: loop_row.acl_principals.clone(),
                    data_class,
                },
            },
        )
        .await
        .map_err(unavailable)?;
    let number = i64::try_from(child.number()).map_err(unavailable)?;
    let inserted = store::insert_run(
        tx,
        &NewRunRow {
            id,
            loop_id: loop_row.id,
            loop_version_id: version.id,
            number,
            trigger_kind: new.trigger_kind,
            trigger_key: &new.trigger_key,
            mode: new.mode,
            requested_by: new.requested_by,
            queued_at: cx.now(),
            trigger_context: new.trigger_context.as_ref(),
            project_id: loop_row.project_id,
        },
    )
    .await
    .map_err(unavailable)?;
    if !inserted {
        // The row lock makes this unreachable; a lost race returns the winner.
        return store::run_by_trigger_key(tx, loop_row.id, &new.trigger_key)
            .await
            .map_err(unavailable)?
            .ok_or_else(|| unavailable("the run vanished"));
    }

    match decision {
        Decision::Start => {
            let run = load(tx, id).await?;
            emit_run(deps, tx, loop_row, &run, RUN_QUEUED).await?;
            match start_workflow(deps, tx, loop_row, &run, version).await {
                Ok(()) => {}
                Err(reason) => {
                    // No executor in this process: the run ends, it does not hang.
                    end_run(
                        deps,
                        tx,
                        cx,
                        id,
                        Ending::failed(wrapt_loops_api::ErrorClass::InvalidDefinition, reason),
                    )
                    .await?;
                }
            }
        }
        Decision::Wait => {
            let run = load(tx, id).await?;
            emit_run(deps, tx, loop_row, &run, RUN_QUEUED).await?;
        }
        Decision::Skip(reason) => {
            end_run(deps, tx, cx, id, Ending::skipped(reason)).await?;
        }
    }
    load(tx, id).await
}

async fn load(tx: &mut Tx, id: Uuid) -> Result<RunRow, LoopsError> {
    store::run_by_id(tx, id, false)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| unavailable("the run vanished"))
}

/// Starts the workflow of the body that runs `version` and records it on the run. The error is a
/// content-free reason when the version has no body registered in this process.
pub(crate) async fn start_workflow(
    deps: &LoopsDeps,
    tx: &mut Tx,
    loop_row: &LoopRow,
    run: &RunRow,
    version: &VersionRow,
) -> Result<(), String> {
    let id = body_id(&version.class, version.template.as_deref());
    let Some(driver) = deps.bodies.get(&id) else {
        return Err(format!("no executor is registered for `{id}`"));
    };
    let Some(jobs) = deps.jobs.get() else {
        return Err("the jobs handle is not bound".to_owned());
    };
    let data = RunData {
        run_id: run.id,
        retries: 0,
        scratch: serde_json::Value::Null,
    };
    let workflow = driver
        .start(&jobs, tx, &run.reference(&loop_row.key()), &data)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "starting a run's workflow failed");
            "the run could not be started".to_owned()
        })?;
    super::store::set_workflow(tx, run.id, workflow.as_uuid())
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "recording a run's workflow failed");
            "the run could not be started".to_owned()
        })
}

/// Starts the oldest waiting runs while the loop has free slots. Called by every path that ends
/// a run, in the same transaction.
pub(crate) async fn promote_queued(
    deps: &LoopsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    loop_row: &LoopRow,
) -> Result<(), LoopsError> {
    let Some(current) = loop_row.current_version_id else {
        return Ok(());
    };
    let current = crate::repo::version_by_id(tx, current).await?;
    let (slots, _) = slots(&current);
    loop {
        let (active, waiting) = store::counts(tx, loop_row.id).await.map_err(unavailable)?;
        if active >= slots || waiting == 0 {
            return Ok(());
        }
        let Some(next) = store::oldest_waiting(tx, loop_row.id)
            .await
            .map_err(unavailable)?
        else {
            return Ok(());
        };
        let version = crate::repo::version_by_id(tx, next.loop_version_id).await?;
        if let Err(reason) = start_workflow(deps, tx, loop_row, &next, &version).await {
            end_run(
                deps,
                tx,
                cx,
                next.id,
                Ending::failed(wrapt_loops_api::ErrorClass::InvalidDefinition, reason),
            )
            .await?;
        }
    }
}
