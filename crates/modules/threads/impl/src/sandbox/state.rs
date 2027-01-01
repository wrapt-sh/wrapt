//! `POST /sandbox/{id}/state` and `POST /sandbox/{id}/steps` (plan D2, D4): what the sandbox
//! side reports moves the thread's status.

use wrapt_core::Ctx;
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_threads_api::internal::{
    CAPABILITY_HARNESS_V1, CAPABILITY_MODEL_CONTROLS_V1, CAPABILITY_OPENCODE_V1,
    CAPABILITY_PLAN_MODE_V1, CAPABILITY_RELAY_OPENCODE_V1, CAPABILITY_RELAY_PLAN_MODE_V1,
    CAPABILITY_SKILLS_V1, CAPABILITY_START_FROM_V1, InternalErrorCode, ReportErrorClass, StateAck,
    StateReport, StepAck, StepReport, Transition, UnsupportedFeature, step_keys,
};
use wrapt_threads_api::{
    FailureClass, SandboxDesiredState, SandboxState, StepState, ThreadFailedV1, ThreadId,
    ThreadStatus, ThreadsError,
};

use super::{InternalError, dedupe_id, fence, locate, number_of, system};
use crate::lifecycle::Input;
use crate::repo::ThreadRow;
use crate::service::transition::Extra;
use crate::service::{Failure, Service, unavailable};
use crate::{SCHEMA, ThreadsDeps};

/// What a report means for the thread.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Meaning {
    /// Progress or an observation: the thread does not change.
    Progress,
    /// The machine was detached.
    Suspended,
    /// The machine is gone.
    Terminated,
    /// A fatal failure.
    Fatal(FailureClass, String),
    /// The provider has no capacity.
    Capacity,
}

fn meaning(r: &StateReport) -> Meaning {
    if let Some(error) = &r.error {
        return match error.class {
            ReportErrorClass::Capacity => Meaning::Capacity,
            ReportErrorClass::Provider => Meaning::Progress,
            // A retryable failure is the control plane's to retry; only its last word counts.
            _ if error.retryable => Meaning::Progress,
            class => class.failure_class().map_or(Meaning::Progress, |c| {
                Meaning::Fatal(c, error.detail.chars().take(500).collect())
            }),
        };
    }
    match r.state {
        SandboxState::SuspendedHot | SandboxState::SuspendedCold => Meaning::Suspended,
        SandboxState::Terminated => Meaning::Terminated,
        SandboxState::Failed => Meaning::Fatal(
            FailureClass::Other,
            "the sandbox reported a failure".to_owned(),
        ),
        _ => Meaning::Progress,
    }
}

/// What a committed report asks the caller to do afterwards.
struct After {
    ack: StateAck,
    /// The machine no longer holds a credential: let a waiting handover finish.
    scrubbed: Option<String>,
    /// System notes to publish once the transaction has committed.
    appended: Vec<crate::chat::Appended>,
}

fn failure_text(class: FailureClass) -> &'static str {
    match class {
        FailureClass::Boot => "The sandbox could not start.",
        FailureClass::RepoAccess => "A repository could not be cloned.",
        FailureClass::DriverFailed => "The agent could not start.",
        FailureClass::Timeout => "Starting the sandbox took too long.",
        FailureClass::Other => "The sandbox failed.",
    }
}

/// `POST /sandbox/{id}/state`: records a transition the control plane performed and moves the
/// thread (plan D2):
///
/// | Report | Thread |
/// |---|---|
/// | `claiming`, `attaching`, `booting`, `ready`, `suspending`, `resuming` | unchanged (the `start_agent` step makes it `idle`) |
/// | `suspended_hot`, `suspended_cold` | `suspended`; the machine is detached, so the seat is released |
/// | `terminated` | `failed` (class `other`) while it was active; the seat is released |
/// | error `boot`, `repo_access`, `driver_failed`, `timeout`, not retryable (or state `failed`) | `failed`, `threads.thread.failed` |
/// | error `capacity` | back to `queued`, the seat and the grant go back, the desired state becomes `suspended` |
/// | error `provider`, or any retryable error | unchanged |
///
/// Idempotent per `(generation, transition, attempt, state)`; stale generation is
/// `409 stale_generation` and nothing changes. A report that contradicts the thread's status (a
/// late `ready` for a thread that was stopped) is recorded on the sandbox and does not move the
/// thread.
///
/// # Errors
/// `StaleGeneration`, `NotFound`, `Unavailable`.
pub async fn report_state(
    deps: &ThreadsDeps,
    sandbox: &str,
    report: &StateReport,
) -> Result<StateAck, InternalError> {
    number_of(sandbox)?;
    let service = Service::new(deps.clone());
    let cx = system(deps);
    let after = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let service = service.clone();
        let cx = cx.clone();
        let sandbox = sandbox.to_owned();
        let report = report.clone();
        Box::pin(async move { apply_state(&service, tx, &cx, &sandbox, &report).await })
    })
    .await
    .map_err(ThreadsError::from)?;
    crate::chat::publish(deps, &after.appended).await;
    // A thread that woke up needs its grant before it starts; the reconcile job repeats this.
    if let Err(error) = crate::grants::settle(deps).await {
        tracing::warn!(%error, "settling agent grants failed");
    }
    if let Some(key) = after.scrubbed {
        // The old credentials are gone from the machine: a waiting handover finishes now.
        crate::handover::complete_scrubbing(deps, &key).await?;
    }
    Ok(after.ack)
}

/// For a sandbox on a `host` runner reporting `ready`: the runner's name and the OS user, or the
/// refusal when the report names no user. `None` for every other runner.
async fn host_runner_user(
    tx: &mut Tx,
    thread: uuid::Uuid,
    user: Option<&str>,
) -> Result<Option<(String, String)>, Failure> {
    let row: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT s.runner, p.kind FROM threads.sandbox s
         LEFT JOIN threads.runner_profile p ON p.name = s.runner WHERE s.thread_id = $1",
    )
    .bind(thread)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((runner, Some(kind))) = row else {
        return Ok(None);
    };
    if kind != "host" {
        return Ok(None);
    }
    match user.map(str::trim).filter(|u| !u.is_empty()) {
        Some(user) => Ok(Some((runner, user.chars().take(64).collect()))),
        None => Err(crate::service::invalid(
            "/runner_user",
            "A host runner reports the OS user it started the thread as; nothing converges without it.",
        )
        .into()),
    }
}

async fn apply_state(
    service: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    sandbox: &str,
    r: &StateReport,
) -> Result<After, Failure> {
    let (mut row, sb) = locate(tx, sandbox, true).await?;
    crate::runner::lease::check_epoch(tx, sandbox, r.epoch).await?;
    let ack = |desired: &str, generation: i64, duplicate: bool| -> Result<StateAck, Failure> {
        Ok(StateAck {
            generation: u64::try_from(generation).map_err(unavailable)?,
            desired: SandboxDesiredState::parse(desired).ok_or_else(|| unavailable("desired"))?,
            duplicate,
        })
    };
    let key = format!(
        "{sandbox}|{}|{}|{}|{}",
        r.generation,
        r.transition.as_str(),
        r.attempt,
        r.state.as_str()
    );
    // A repeat of a recorded report is answered as such even if its effect already moved the
    // generation on (a retry after a lost response).
    let seen: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM threads.processed_event
         WHERE consumer = 'sandbox.state' AND event_id = $1)",
    )
    .bind(dedupe_id(&key))
    .fetch_one(&mut **tx)
    .await?;
    if seen {
        return Ok(After {
            ack: ack(&sb.desired, sb.generation, true)?,
            scrubbed: None,
            appended: Vec::new(),
        });
    }
    fence(&sb, r.generation)?;
    // OS4d prohibition 7: a host runner never reaches `ready` without naming the OS user it
    // started the thread as, so a start with no audit row cannot converge. Refused before
    // anything is recorded; the control plane reports again with the user.
    let host_user = if r.state == SandboxState::Ready && r.error.is_none() {
        host_runner_user(tx, row.id, r.runner_user.as_deref()).await?
    } else {
        None
    };
    sqlx::query(
        "INSERT INTO threads.processed_event (consumer, event_id) VALUES ('sandbox.state', $1)
         ON CONFLICT DO NOTHING",
    )
    .bind(dedupe_id(&key))
    .execute(&mut **tx)
    .await?;

    // When the resume was requested (the desired state changed), for the "Resumed in n s" card.
    let requested_at: Option<wrapt_core::Timestamp> =
        sqlx::query_scalar("SELECT desired_changed_at FROM threads.sandbox WHERE thread_id = $1")
            .bind(row.id)
            .fetch_optional(&mut **tx)
            .await?;

    // The sandbox's own record. A terminate that succeeded ends the machine in every state, also
    // while the thread resumes: the next command must claim a new one.
    let no_machine = matches!(
        r.state,
        SandboxState::SuspendedHot | SandboxState::SuspendedCold | SandboxState::Terminated
    ) || (r.transition == Transition::Terminate && r.error.is_none());
    let detached = no_machine || r.state == SandboxState::Failed;
    let address = r
        .machine
        .as_ref()
        .and_then(|m| m.address)
        .map(|a| a.to_string());
    let machine = r
        .machine
        .as_ref()
        .map(serde_json::to_value)
        .transpose()
        .map_err(unavailable)?;
    sqlx::query(
        "UPDATE threads.sandbox SET
            running_seconds = running_seconds + CASE
                WHEN $2 <> 'ready' AND running_since IS NOT NULL
                THEN GREATEST(0, floor(extract(epoch FROM ($11::timestamptz - running_since))))::bigint
                ELSE 0 END,
            running_since = CASE WHEN $2 = 'ready' THEN COALESCE(running_since, $11) ELSE NULL END,
            state = $2,
            machine = CASE WHEN $3 THEN NULL WHEN $4::jsonb IS NOT NULL THEN $4::jsonb ELSE machine END,
            address = CASE WHEN $5 THEN NULL WHEN $6::text IS NOT NULL THEN $6::text::inet ELSE address END,
            workspace_ref = CASE WHEN $12 THEN NULL ELSE COALESCE($7, workspace_ref) END,
            snapshot_ref = CASE WHEN $13 THEN NULL ELSE COALESCE($8, snapshot_ref) END,
            dirty = COALESCE($9, dirty),
            last_transition = $10, last_report_at = $11, updated_at = $11,
            state_generation = $14
         WHERE thread_id = $1",
    )
    .bind(row.id)
    .bind(r.state.as_str())
    .bind(no_machine)
    .bind(&machine)
    .bind(detached)
    .bind(&address)
    .bind(&r.workspace_ref)
    .bind(&r.snapshot_ref)
    .bind(r.dirty)
    .bind(format!("{}#{}", r.transition.as_str(), r.attempt))
    .bind(cx.now())
    .bind(r.transition == Transition::DeleteWorkspace && r.error.is_none())
    .bind(r.transition == Transition::DeleteSnapshot && r.error.is_none())
    .bind(sb.generation)
    .execute(&mut **tx)
    .await?;

    // The thread.
    let before = row.status;
    let mut confirm = matches!(
        r.state,
        SandboxState::SuspendedHot | SandboxState::SuspendedCold | SandboxState::Terminated
    ) || (matches!(r.transition, Transition::Detach | Transition::Terminate)
        && r.error.is_none());
    // A machine that cannot receive the thread's library skills fails the start before the agent
    // launches (ADR-0094 decision 8).
    let gap = if r.state == SandboxState::Ready && r.error.is_none() {
        match opencode_gap(tx, &row).await? {
            Some(gap) => Some(Gap::agent(gap)),
            None => match skills_gap(tx, row.id).await? {
                Some(gap) => Some(Gap::agent(gap)),
                None => match harness_gap(tx, row.id).await? {
                    Some(gap) => Some(Gap::agent(gap)),
                    None => match start_from_gap(tx, row.id).await? {
                        Some(gap) => Some(gap),
                        None => match model_controls_gap(tx, row.id).await? {
                            Some(gap) => Some(Gap::agent(gap)),
                            None => match plan_mode_gap(tx, row.id).await? {
                                Some(gap) => Some(Gap::agent(gap)),
                                None => attachments_gap(tx, row.id).await?,
                            },
                        },
                    },
                },
            },
        }
    } else {
        None
    };
    if let Some(Gap { step, detail, .. }) = &gap {
        sqlx::query(
            "INSERT INTO threads.provision_step (thread_id, generation, key, state, started_at, finished_at, detail)
             VALUES ($1, $2, $3, 'failed', $4, $4, $5)
             ON CONFLICT (thread_id, generation, key) DO UPDATE SET
                state = EXCLUDED.state, finished_at = EXCLUDED.finished_at, detail = EXCLUDED.detail",
        )
        .bind(row.id)
        .bind(sb.generation)
        .bind(step)
        .bind(cx.now())
        .bind(detail)
        .execute(&mut **tx)
        .await?;
    }
    let verdict = match gap {
        Some(gap) => Meaning::Fatal(gap.class, gap.detail),
        None => meaning(r),
    };
    match verdict {
        Meaning::Progress => {}
        Meaning::Suspended => {
            // Only an unrequested suspend (desired still `running`) sets the desired state.
            let keep = desired_now(tx, row.id).await?.as_deref()
                != Some(SandboxDesiredState::Running.as_str());
            feed_report(
                service,
                tx,
                cx,
                &mut row,
                Input::SandboxSuspended,
                "suspended",
                keep,
            )
            .await?;
            if !keep {
                service.set_wakes(tx, row.id, true).await?;
            }
        }
        Meaning::Terminated => {
            let keep = matches!(
                desired_now(tx, row.id).await?.as_deref(),
                Some(d) if d == SandboxDesiredState::Finished.as_str()
                    || d == SandboxDesiredState::Purged.as_str()
            );
            feed_report(
                service,
                tx,
                cx,
                &mut row,
                Input::SandboxTerminated,
                "terminated",
                keep,
            )
            .await?;
        }
        Meaning::Fatal(class, detail) => {
            confirm = false;
            feed(
                service,
                tx,
                cx,
                &mut row,
                Input::Fatal(class),
                "failed",
                Some(detail),
            )
            .await?;
        }
        Meaning::Capacity => {
            confirm = false;
            if feed(
                service,
                tx,
                cx,
                &mut row,
                Input::CapacityExhausted,
                "capacity",
                None,
            )
            .await?
                && row.status == ThreadStatus::Queued
            {
                // Nothing is to be started for a thread that waits in the queue.
                service
                    .set_desired(tx, &row, SandboxDesiredState::Suspended, cx.now(), false)
                    .await?;
            }
        }
    }
    // A runner without snapshots answered `cold` with the typed reason: it stays suspended hot,
    // the desired state goes back to `suspended` and the tiering sweep skips the sandbox for good
    // (ADR-0117 section 1).
    if r.unsupported == Some(UnsupportedFeature::Snapshots)
        && r.state == SandboxState::SuspendedHot
        && r.error.is_none()
        && desired_now(tx, row.id).await?.as_deref() == Some(SandboxDesiredState::Cold.as_str())
    {
        sqlx::query("UPDATE threads.sandbox SET snapshots_unsupported = true WHERE thread_id = $1")
            .bind(row.id)
            .execute(&mut **tx)
            .await?;
        service
            .set_desired(tx, &row, SandboxDesiredState::Suspended, cx.now(), false)
            .await?;
    }
    let mut appended = Vec::new();
    if r.state == SandboxState::Ready && r.error.is_none() {
        // The first `ready` of a generation: the machine is up (once per generation, whatever
        // the transition or attempt of the report).
        let fresh: Option<i32> = sqlx::query_scalar(
            "INSERT INTO threads.processed_event (consumer, event_id, processed_at)
             VALUES ('threads.provisioned', $1, $2) ON CONFLICT DO NOTHING RETURNING 1",
        )
        .bind(dedupe_id(&format!(
            "provisioned:{}:{}",
            row.id, sb.generation
        )))
        .bind(cx.now())
        .fetch_optional(&mut **tx)
        .await?;
        if fresh.is_some() {
            if let Some((runner, user)) = &host_user {
                // Once per start: the dedupe row above is per generation, so a repeated report
                // (another transition or attempt) writes no second audit row.
                audit::record(
                    tx,
                    AuditDraft::new(
                        AuditCategory::Security,
                        "threads.runner_thread_started",
                        AuditOutcome::Success,
                    )
                    .details(serde_json::json!({
                        "runner": runner,
                        "thread": row.key(),
                        "sandbox": sandbox,
                        "os_user": user,
                        "generation": sb.generation,
                    })),
                )
                .await?;
            }
            let machine = r.machine.as_ref();
            service
                .emit(
                    tx,
                    &row,
                    "threads.thread.provisioned",
                    &wrapt_threads_api::ThreadProvisionedV1 {
                        generation: u64::try_from(sb.generation).map_err(unavailable)?,
                        machine_id: machine.map(|m| m.id.clone()).unwrap_or_default(),
                        image: machine.and_then(|m| m.image.clone()),
                        zone: machine.and_then(|m| m.zone.clone()),
                        started_at: machine.and_then(|m| m.started_at),
                    },
                )
                .await?;
        }
    }
    if before == ThreadStatus::Resuming && r.state == SandboxState::Ready && r.error.is_none() {
        let seconds = requested_at.map_or(0, |at| {
            ((cx.now().as_microsecond() - at.as_microsecond()).max(0) + 500_000) / 1_000_000
        });
        let image = r.machine.as_ref().and_then(|m| m.image.clone());
        let mut data = serde_json::json!({
            "code": "resumed",
            "text": format!("Resumed in {seconds} s"),
            "seconds": seconds,
        });
        if let (Some(image), Some(map)) = (image, data.as_object_mut()) {
            map.insert("image".to_owned(), serde_json::json!(image));
        }
        appended.push(
            crate::chat::append(
                tx,
                row.id,
                row.number,
                sb.generation,
                crate::chat::NewChatEvent {
                    parent: None,
                    event_id: uuid::Uuid::now_v7(),
                    at: cx.now(),
                    turn: None,
                    origin: wrapt_threads_api::EventOrigin::System,
                    kind: "system".to_owned(),
                    data,
                },
            )
            .await?,
        );
    }
    if row.status == ThreadStatus::Failed && before != ThreadStatus::Failed {
        let class = row.failure_class.unwrap_or(FailureClass::Other);
        service
            .emit(
                tx,
                &row,
                "threads.thread.failed",
                &ThreadFailedV1 {
                    failure_class: class,
                    detail: row.failure_detail.clone(),
                    title: crate::sweeps::notice_title(&row),
                },
            )
            .await?;
        appended.push(
            crate::chat::append_system(
                tx,
                row.id,
                row.number,
                sb.generation,
                cx.now(),
                "thread.failed",
                failure_text(class),
            )
            .await?,
        );
    }
    let scrubbed = if confirm {
        service
            .deps
            .leases
            .confirm_released(tx, ThreadId::from_uuid(row.id))
            .await?;
        // The machine is detached: its slot (and seat) are free for the queue.
        crate::pool::jobs::nudge_dispatch(&service.deps, tx).await?;
        // Nobody asked for this stop, or only the idle rule did, and a message waits: resume.
        service.wake_for_messages(tx, cx, &mut row).await?;
        Some(row.key())
    } else {
        None
    };
    let (desired, generation): (String, i64) = sqlx::query_as(
        "SELECT desired_state, generation FROM threads.sandbox WHERE thread_id = $1",
    )
    .bind(row.id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(After {
        ack: ack(&desired, generation, false)?,
        scrubbed,
        appended,
    })
}

/// A start the machine cannot do: the step it fails, the failure class and the sentence.
struct Gap {
    step: &'static str,
    class: FailureClass,
    detail: String,
}

impl Gap {
    /// A gap in what the agent needs (skills, harness): the `start_agent` step, `driver_failed`.
    fn agent(detail: String) -> Self {
        Self {
            step: step_keys::START_AGENT,
            class: FailureClass::DriverFailed,
            detail,
        }
    }
}

/// The step failure of a thread with library skills on a machine whose guest did not announce
/// `skills_v1` (an image built before ADR-0094), else `None`. Reads the stored machine record,
/// which the report just updated.
async fn skills_gap(tx: &mut Tx, thread: uuid::Uuid) -> Result<Option<String>, Failure> {
    let has_skills: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM threads.thread_skill WHERE thread_id = $1)",
    )
    .bind(thread)
    .fetch_one(&mut **tx)
    .await?;
    if !has_skills {
        return Ok(None);
    }
    let announced: bool = sqlx::query_scalar(
        "SELECT COALESCE(machine -> 'capabilities' ? $2, false) FROM threads.sandbox
         WHERE thread_id = $1",
    )
    .bind(thread)
    .bind(CAPABILITY_SKILLS_V1)
    .fetch_one(&mut **tx)
    .await?;
    Ok((!announced).then(|| SKILLS_UNSUPPORTED.to_owned()))
}

/// The step failure of a thread bound with plugin harness content on a machine whose guest did
/// not announce `harness_v1` (an image built before PL6), else `None` (amendment A4). The thread's
/// pins are the content: they are written by the first binding, which is always built before the
/// machine runs. A thread with no pins is unchanged.
async fn harness_gap(tx: &mut Tx, thread: uuid::Uuid) -> Result<Option<String>, Failure> {
    let has_harness: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM threads.thread_harness WHERE thread_id = $1)",
    )
    .bind(thread)
    .fetch_one(&mut **tx)
    .await?;
    if !has_harness {
        return Ok(None);
    }
    let announced: bool = sqlx::query_scalar(
        "SELECT COALESCE(machine -> 'capabilities' ? $2, false) FROM threads.sandbox
         WHERE thread_id = $1",
    )
    .bind(thread)
    .bind(CAPABILITY_HARNESS_V1)
    .fetch_one(&mut **tx)
    .await?;
    Ok((!announced).then(|| HARNESS_UNSUPPORTED.to_owned()))
}

/// The failure of a thread with a start branch (`thread_repo.start_from`) on a machine whose guest
/// did not announce `start_from_v1` (an image built before TC3), else `None`. It fails the
/// `fetch_repos` step with `driver_failed`, as the other capability gaps do: the image cannot make
/// the person's branch (E6), and no grant of access would help (not `repo_access`).
async fn start_from_gap(tx: &mut Tx, thread: uuid::Uuid) -> Result<Option<Gap>, Failure> {
    let has_start: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM threads.thread_repo
                        WHERE thread_id = $1 AND start_from IS NOT NULL)",
    )
    .bind(thread)
    .fetch_one(&mut **tx)
    .await?;
    if !has_start {
        return Ok(None);
    }
    let announced: bool = sqlx::query_scalar(
        "SELECT COALESCE(machine -> 'capabilities' ? $2, false) FROM threads.sandbox
         WHERE thread_id = $1",
    )
    .bind(thread)
    .bind(CAPABILITY_START_FROM_V1)
    .fetch_one(&mut **tx)
    .await?;
    Ok((!announced).then(|| Gap {
        step: step_keys::FETCH_REPOS,
        class: FailureClass::DriverFailed,
        detail: START_FROM_GAP.to_owned(),
    }))
}

/// The step failure of an OpenCode thread on a machine whose guest lacks `opencode_v1` or whose
/// control plane lacks `relay_opencode_v1` (ADR-0118 OS5c-1), else `None`. It fails
/// the start before the agent asks for its seat, so an older control plane never receives an
/// API-key seat it cannot decode.
async fn opencode_gap(tx: &mut Tx, row: &ThreadRow) -> Result<Option<String>, Failure> {
    if row.agent != wrapt_threads_api::ThreadAgent::Opencode {
        return Ok(None);
    }
    let announced: bool = sqlx::query_scalar(
        "SELECT COALESCE(machine -> 'capabilities' ? $2 AND machine -> 'capabilities' ? $3, false)
         FROM threads.sandbox WHERE thread_id = $1",
    )
    .bind(row.id)
    .bind(CAPABILITY_OPENCODE_V1)
    .bind(CAPABILITY_RELAY_OPENCODE_V1)
    .fetch_one(&mut **tx)
    .await?;
    Ok((!announced).then(|| OPENCODE_GAP.to_owned()))
}

/// The failure shown when the runner cannot carry OpenCode threads.
pub(crate) const OPENCODE_GAP: &str = "this runner's software is too old for OpenCode threads; update the runner (it needs the opencode_v1 and relay_opencode_v1 capabilities)";

/// The step failure of a thread with `auto` autonomy, an effort or fast mode on a machine whose
/// guest did not announce `model_controls_v1` (an image built before TC4), else `None`.
async fn model_controls_gap(tx: &mut Tx, thread: uuid::Uuid) -> Result<Option<String>, Failure> {
    let needs: bool = sqlx::query_scalar(
        "SELECT autonomy = 'auto' OR effort IS NOT NULL OR fast FROM threads.thread WHERE id = $1",
    )
    .bind(thread)
    .fetch_one(&mut **tx)
    .await?;
    if !needs {
        return Ok(None);
    }
    let announced: bool = sqlx::query_scalar(
        "SELECT COALESCE(machine -> 'capabilities' ? $2, false) FROM threads.sandbox
         WHERE thread_id = $1",
    )
    .bind(thread)
    .bind(CAPABILITY_MODEL_CONTROLS_V1)
    .fetch_one(&mut **tx)
    .await?;
    Ok((!announced).then(|| MODEL_CONTROLS_UNSUPPORTED.to_owned()))
}

/// The step failure of a thread with a plan `send` (*Plan first*, TC5) on a machine that lacks
/// `plan_mode_v1` or whose control plane lacks `relay_plan_mode_v1`, else `None`. The send is
/// acknowledged as skipped by the command poll, so a skipped one counts too.
async fn plan_mode_gap(tx: &mut Tx, thread: uuid::Uuid) -> Result<Option<String>, Failure> {
    let needs: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM threads.driver_command c
            JOIN threads.sandbox s ON s.thread_id = c.thread_id AND s.generation = c.generation
            WHERE c.thread_id = $1 AND c.kind = 'send' AND c.payload ->> 'plan' = 'true'
              AND (c.acked_at IS NULL OR c.outcome = 'skipped'))",
    )
    .bind(thread)
    .fetch_one(&mut **tx)
    .await?;
    if !needs {
        return Ok(None);
    }
    let announced: bool = sqlx::query_scalar(
        "SELECT COALESCE(machine -> 'capabilities' ? $2 AND machine -> 'capabilities' ? $3, false)
         FROM threads.sandbox WHERE thread_id = $1",
    )
    .bind(thread)
    .bind(CAPABILITY_PLAN_MODE_V1)
    .bind(CAPABILITY_RELAY_PLAN_MODE_V1)
    .fetch_one(&mut **tx)
    .await?;
    Ok((!announced).then(|| PLAN_MODE_UNSUPPORTED.to_owned()))
}

/// The failure shown when the image cannot plan first.
pub(crate) const PLAN_MODE_UNSUPPORTED: &str = "this machine image cannot plan first; rebuild the thread image (it needs the plan_mode_v1 capability)";

/// The failure shown when the image cannot run the thread's model settings.
pub(crate) const MODEL_CONTROLS_UNSUPPORTED: &str = "this machine image cannot run the thread's model settings (effort, fast mode or Approve for me); rebuild the thread image (it needs the model_controls_v1 capability)";

/// The failure of a thread whose pending first input names files on a machine whose guest did
/// not announce `attachments_v1` (an image built before TC6), else `None`. It fails the
/// `start_agent` step with `driver_failed`, so the agent is never started without the files the
/// person attached (E6). Follow-up messages are refused when they are posted instead.
async fn attachments_gap(tx: &mut Tx, thread: uuid::Uuid) -> Result<Option<Gap>, Failure> {
    let Some(seq) = crate::service::pending_first_input(tx, thread).await? else {
        return Ok(None);
    };
    let names_files: bool = sqlx::query_scalar(
        "SELECT COALESCE(jsonb_array_length(payload -> 'attachments') > 0, false)
         FROM threads.event WHERE thread_id = $1 AND seq = $2",
    )
    .bind(thread)
    .bind(seq)
    .fetch_optional(&mut **tx)
    .await?
    .unwrap_or(false);
    if !names_files || !crate::attachments::machine_lacks_attachments(tx, thread).await? {
        return Ok(None);
    }
    Ok(Some(Gap::agent(ATTACHMENTS_GAP.to_owned())))
}

/// The failure shown when the image cannot receive a message's files.
pub(crate) const ATTACHMENTS_GAP: &str = "this machine image cannot receive attached files; rebuild the thread image (it needs the attachments_v1 capability)";

/// The failure shown when the image cannot start a branch from another branch.
pub(crate) const START_FROM_GAP: &str = "this machine image cannot start from a branch; rebuild the thread image (it needs the start_from_v1 capability)";

/// The failure shown when the image cannot receive plugin harness content.
pub(crate) const HARNESS_UNSUPPORTED: &str = "this machine image cannot receive plugin harness content; rebuild the thread image (it needs the harness_v1 capability)";

/// The failure shown when the image cannot receive library skills.
pub(crate) const SKILLS_UNSUPPORTED: &str =
    "this machine image cannot receive library skills; rebuild the thread image";

/// Feeds an input to the status machine. A contradiction (the report is late for the thread's
/// status) is not an error for the sandbox side: it is ignored. Returns whether it applied.
/// The sandbox's current desired state.
async fn desired_now(tx: &mut Tx, thread_id: uuid::Uuid) -> Result<Option<String>, Failure> {
    let desired: Option<String> =
        sqlx::query_scalar("SELECT desired_state FROM threads.sandbox WHERE thread_id = $1")
            .bind(thread_id)
            .fetch_optional(&mut **tx)
            .await?;
    Ok(desired)
}

/// Like [`feed`] for a report that confirms a state; `keep_desired` leaves the desired state alone.
async fn feed_report(
    service: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    row: &mut ThreadRow,
    input: Input,
    reason: &'static str,
    keep_desired: bool,
) -> Result<bool, Failure> {
    let extra = Extra {
        reason,
        keep_desired,
        ..Extra::default()
    };
    match service.transition(tx, cx, row, input, &extra).await {
        Ok(_) => Ok(true),
        Err(Failure::Error(ThreadsError::Conflict(_))) => Ok(false),
        Err(e) => Err(e),
    }
}

pub(super) async fn feed(
    service: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    row: &mut ThreadRow,
    input: Input,
    reason: &'static str,
    detail: Option<String>,
) -> Result<bool, Failure> {
    let extra = Extra {
        reason,
        failure_detail: detail,
        ..Extra::default()
    };
    match service.transition(tx, cx, row, input, &extra).await {
        Ok(_) => Ok(true),
        Err(Failure::Error(ThreadsError::Conflict(_))) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Settles a thread whose binding can never be built (pinned plugin content purged, or too large
/// to deliver) as failed with `detail`, so its start command stops being pending and the
/// listing moves on. Emits `threads.thread.failed` like any other failure.
pub(super) async fn settle_unstartable(
    deps: &ThreadsDeps,
    tx: &mut Tx,
    thread: uuid::Uuid,
    detail: &str,
) -> Result<(), Failure> {
    let service = Service::new(deps.clone());
    let cx = system(deps);
    let mut row = crate::repo::read_system(tx, crate::repo::Which::Id(thread), true).await?;
    let before = row.status;
    let detail: String = detail.chars().take(500).collect();
    feed(
        &service,
        tx,
        &cx,
        &mut row,
        Input::Fatal(FailureClass::DriverFailed),
        "failed",
        Some(detail),
    )
    .await?;
    if row.status == ThreadStatus::Failed && before != ThreadStatus::Failed {
        service
            .emit(
                tx,
                &row,
                "threads.thread.failed",
                &ThreadFailedV1 {
                    failure_class: FailureClass::DriverFailed,
                    detail: row.failure_detail.clone(),
                    title: crate::sweeps::notice_title(&row),
                },
            )
            .await?;
    }
    Ok(())
}

/// Whether a key has the form `<plugin>.<id>` (both parts non-empty); whether such a step exists is
/// checked against the thread's pins.
fn plugin_shaped(key: &str) -> bool {
    key.split_once('.')
        .is_some_and(|(plugin, id)| !plugin.is_empty() && !id.is_empty() && !id.contains('.'))
}

/// Refuses a report that names a `<plugin>.<id>` step the thread's pinned harnesses do not declare
/// (amendment A5): an undeclared key, an unpinned plugin, or pinned content that is gone, so an
/// unreadable declaration is never trusted. Nothing is recorded for a refused report.
async fn check_harness_steps(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    cx: &Ctx,
    thread: uuid::Uuid,
    report: &StepReport,
) -> Result<(), Failure> {
    let wanted: Vec<&str> = report
        .steps
        .iter()
        .map(|s| s.key.as_str())
        .filter(|k| !step_keys::ALL.contains(k))
        .collect();
    if wanted.is_empty() {
        return Ok(());
    }
    let mut declared = Vec::new();
    for (plugin, version, sha) in super::pins_of(tx, thread).await? {
        if wanted
            .iter()
            .any(|k| k.split_once('.').is_some_and(|(p, _)| p == plugin))
            && let Some(b) = deps.harness.pinned(cx, &plugin, &version).await?
            && b.sha256 == sha
        {
            declared.push(crate::harness::binding_of(&b));
        }
    }
    for key in wanted {
        if !crate::harness::declares_step(&declared, key) {
            return Err(crate::service::invalid(
                "/steps",
                "a step key that no pinned harness of the thread declares",
            )
            .into());
        }
    }
    Ok(())
}

/// `POST /sandbox/{id}/steps`: step progress of one generation. Replaces the listed steps'
/// rows (last write wins per key). `start_agent` done makes a provisioning or resuming thread
/// `idle`; `run_repo_setup` failed appends a `setup.failed` warning to the chat and does not fail
/// the thread (THR-FR-12).
///
/// # Errors
/// `StaleGeneration`, `NotFound`, `InvalidRequest` (unknown key, `reserve_capacity`, an
/// oversized detail).
pub async fn report_steps(
    deps: &ThreadsDeps,
    sandbox: &str,
    report: &StepReport,
) -> Result<StepAck, InternalError> {
    number_of(sandbox)?;
    for (i, step) in report.steps.iter().enumerate() {
        // A core key, or `<plugin>.<id>` whose plugin and step the thread's pins declare (checked
        // in the transaction, once the sandbox and its generation are known).
        let known = (step_keys::ALL.contains(&step.key.as_str())
            && step.key != step_keys::RESERVE_CAPACITY)
            || plugin_shaped(&step.key);
        let detail_ok = step
            .detail
            .as_ref()
            .is_none_or(|d| d.chars().count() <= 1000);
        if !known || !detail_ok {
            return Err(InternalError::new(
                InternalErrorCode::InvalidRequest,
                format!("steps/{i}: an unknown step key, or a detail over 1000 characters"),
            ));
        }
    }
    let service = Service::new(deps.clone());
    let cx = system(deps);
    let (ack, appended) = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let service = service.clone();
        let cx = cx.clone();
        let deps = deps.clone();
        let sandbox = sandbox.to_owned();
        let report = report.clone();
        Box::pin(async move {
            let (mut row, sb) = locate(tx, &sandbox, true).await?;
            crate::runner::lease::check_epoch(tx, &sandbox, report.epoch).await?;
            fence(&sb, report.generation)?;
            check_harness_steps(tx, &deps, &cx, row.id, &report).await?;
            let mut appended = Vec::new();
            let mut warn = false;
            let mut started = false;
            let mut from_states = serde_json::Map::new();
            let mut to_states = serde_json::Map::new();
            for step in &report.steps {
                let prior: Option<String> = sqlx::query_scalar(
                    "SELECT state FROM threads.provision_step
                     WHERE thread_id = $1 AND generation = $2 AND key = $3",
                )
                .bind(row.id)
                .bind(sb.generation)
                .bind(&step.key)
                .fetch_optional(&mut **tx)
                .await?;
                sqlx::query(
                    "INSERT INTO threads.provision_step (thread_id, generation, key, state, started_at, finished_at, detail)
                     VALUES ($1, $2, $3, $4, $5, $6, $7)
                     ON CONFLICT (thread_id, generation, key) DO UPDATE SET
                        state = EXCLUDED.state, started_at = EXCLUDED.started_at,
                        finished_at = EXCLUDED.finished_at, detail = EXCLUDED.detail",
                )
                .bind(row.id)
                .bind(sb.generation)
                .bind(&step.key)
                .bind(step.state.as_str())
                .bind(step.started_at)
                .bind(step.finished_at)
                .bind(&step.detail)
                .execute(&mut **tx)
                .await?;
                if prior.as_deref() != Some(step.state.as_str()) {
                    from_states.insert(step.key.clone(), serde_json::json!(prior));
                    to_states.insert(step.key.clone(), serde_json::json!(step.state.as_str()));
                }
                let was_failed = prior.as_deref() == Some(StepState::Failed.as_str());
                if step.key == step_keys::RUN_REPO_SETUP
                    && step.state == StepState::Failed
                    && !was_failed
                {
                    warn = true;
                }
                if step.key == step_keys::START_AGENT && step.state == StepState::Done {
                    started = true;
                }
            }
            // THR-FR-10: a step changed state, so `entity:TH-n` subscribers refetch the detail.
            if !to_states.is_empty() {
                crate::repo::save(tx, &cx, &mut row).await?;
                let mut changes = std::collections::BTreeMap::new();
                changes.insert(
                    "steps".to_owned(),
                    wrapt_threads_api::FieldChange {
                        from: serde_json::Value::Object(from_states),
                        to: serde_json::Value::Object(to_states),
                    },
                );
                service.emit_updated(tx, &row, changes).await?;
            }
            if started {
                feed(&service, tx, &cx, &mut row, Input::DriverStarted, "started", None).await?;
            }
            if warn
                && feed(&service, tx, &cx, &mut row, Input::SetupFailed, "setup", None).await?
            {
                appended.push(
                    crate::chat::append_system(
                        tx,
                        row.id,
                        row.number,
                        sb.generation,
                        cx.now(),
                        "setup.failed",
                        "Repository setup failed; the agent starts without it.",
                    )
                    .await?,
                );
            }
            Ok::<_, Failure>((
                StepAck {
                    recorded: report.steps.len() as u64,
                },
                appended,
            ))
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    crate::chat::publish(deps, &appended).await;
    Ok(ack)
}
