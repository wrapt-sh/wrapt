//! Automatic containment (plan D12, ADR-0057 control 14).
//!
//! Two signals stop a thread on their own: an agent token presented from another sandbox and a
//! hit of the agent write limit (both raised as agent alarms by identity and the MCP gateway).
//! Egress denials are not a signal: the VM is a regular
//! dev machine with internet access and Threads records no denials. Each enqueues the
//! durable job `threads.contain` (unique per thread and trigger while it is pending), whose body
//! is idempotent for five minutes, so duplicates contain once.
//!
//! Containing is the kill switch applied by the Wrapt: the thread is stopped (sandbox
//! desired `suspended`, agent grant revoked at once, seat released), a Security audit row and
//! the event `threads.thread.contained` are written (administrators get an Inbox item from it)
//! and the owner sees a note in the thread.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use wrapt_core::alarm::{AgentAlarm, AgentAlarmKind};
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_jobs::{JobCtx, JobDraft, JobError, JobHandler, JobSpec};
use wrapt_threads_api::{ContainTrigger, ThreadContainedV1, ThreadSuspendedV1, ThreadsError};

use crate::chat::{self, Appended};
use crate::lifecycle::Input;
use crate::repo::{self, Which};
use crate::service::transition::Extra;
use crate::service::{Failure, Service, emit_for, unavailable};
use crate::{LateThreads, SCHEMA, ThreadsDeps};

/// The job kind.
pub const KIND: &str = "threads.contain";
/// Containing the same thread for the same trigger twice inside this window contains once.
const WINDOW_SECS: i64 = 300;

/// The arguments of `threads.contain`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainArgs {
    /// The thread.
    pub thread: Uuid,
    /// The rule that fired.
    pub trigger: ContainTrigger,
    /// A short factual line, free of hosts, URLs and content.
    pub detail: String,
}

/// The standard detail line of a trigger.
#[must_use]
pub fn detail_for(trigger: ContainTrigger) -> String {
    match trigger {
        ContainTrigger::TokenReplay => {
            "The agent token was presented from another sandbox".to_owned()
        }
        ContainTrigger::WriteRateLimit => "The agent reached its daily write limit".to_owned(),
    }
}

/// Enqueues `threads.contain` in `tx`. Returns `false` when this process has no jobs handle
/// (the caller then runs [`run`] itself after its commit).
///
/// # Errors
/// A jobs or database failure.
pub(crate) async fn enqueue(
    deps: &ThreadsDeps,
    tx: &mut Tx,
    args: &ContainArgs,
) -> Result<bool, Failure> {
    let Some(jobs) = deps.jobs.get() else {
        return Ok(false);
    };
    let draft = JobDraft::new(KIND, args)
        .unique_key(&format!("{KIND}:{}:{}", args.thread, args.trigger.as_str()))
        .priority(0);
    jobs.enqueue(tx, draft).await.map_err(unavailable_failure)?;
    Ok(true)
}

fn unavailable_failure(error: wrapt_jobs::JobsError) -> Failure {
    match error {
        wrapt_jobs::JobsError::Db(e) => Failure::Db(e),
        other => Failure::Error(unavailable(other)),
    }
}

/// Contains the thread now. Returns the chat note to publish when it did, `None` when the same
/// trigger already contained it inside the window or the thread is gone.
///
/// # Errors
/// `Unavailable`.
pub async fn run(deps: &ThreadsDeps, args: &ContainArgs) -> Result<bool, ThreadsError> {
    let cx = Ctx::system("threads.contain", deps.clock.clone());
    let service = Service::new(deps.clone());
    let appended = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (service, cx, args) = (service.clone(), cx.clone(), args.clone());
        Box::pin(async move { contain_in(&service, tx, &cx, &args).await })
    })
    .await
    .map_err(ThreadsError::from)?;
    // Revoking and releasing may have opened work for the grants settle; nothing to do here.
    match appended {
        Some(note) => {
            chat::publish(deps, std::slice::from_ref(&note)).await;
            Ok(true)
        }
        None => Ok(false),
    }
}

async fn contain_in(
    service: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    args: &ContainArgs,
) -> Result<Option<Appended>, Failure> {
    let mut row = match repo::read_system(tx, Which::Id(args.thread), true).await {
        Ok(row) => row,
        Err(ThreadsError::NotFound) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let now: Timestamp = cx.now();
    let window_start =
        Timestamp::from_jiff(now.as_jiff() - jiff::SignedDuration::from_secs(WINDOW_SECS));
    let key = crate::sandbox::dedupe_id(&format!(
        "contain:{}:{}",
        args.thread,
        args.trigger.as_str()
    ));
    let fresh: Option<i32> = sqlx::query_scalar(
        "INSERT INTO threads.processed_event (consumer, event_id, processed_at)
         VALUES ('threads.contain', $1, $2)
         ON CONFLICT (consumer, event_id) DO UPDATE SET processed_at = $2
         WHERE threads.processed_event.processed_at <= $3
         RETURNING 1",
    )
    .bind(key)
    .bind(now)
    .bind(window_start)
    .fetch_optional(&mut **tx)
    .await?;
    if fresh.is_none() {
        return Ok(None);
    }
    let extra = Extra {
        reason: "contained",
        ..Extra::default()
    };
    let applied = service
        .transition(tx, cx, &mut row, Input::StopRequested, &extra)
        .await?;
    if applied.changed {
        emit_for(
            &service.deps.events,
            tx,
            &row,
            "threads.thread.suspended",
            &ThreadSuspendedV1 {
                by: None,
                reason: "contained".into(),
                admins: Vec::new(),
                title: None,
            },
        )
        .await?;
    }
    audit::record(
        tx,
        AuditDraft::new(
            AuditCategory::Security,
            "threads.contained",
            AuditOutcome::Success,
        )
        .subject(row.key().parse().map_err(unavailable)?, row.id)
        .details(json!({"trigger": args.trigger.as_str(), "detail": args.detail})),
    )
    .await?;
    // Administrators are named in the event: the Inbox describer is pure. A restricted-class
    // thread's title stays out of it (the line is neutral).
    let admins = crate::sweeps::admin_ids(&service.deps).await?;
    emit_for(
        &service.deps.events,
        tx,
        &row,
        "threads.thread.contained",
        &ThreadContainedV1 {
            trigger: args.trigger,
            detail: args.detail.clone(),
            owner_id: row.owner_id,
            title: crate::sweeps::notice_title(&row).unwrap_or_default(),
            admins,
        },
    )
    .await?;
    let generation: i64 =
        sqlx::query_scalar("SELECT generation FROM threads.sandbox WHERE thread_id = $1")
            .bind(row.id)
            .fetch_optional(&mut **tx)
            .await?
            .unwrap_or(0);
    let note = chat::append_system(
        tx,
        row.id,
        row.number,
        generation,
        now,
        "containment",
        &format!("Stopped automatically: {}.", args.detail),
    )
    .await?;
    Ok(Some(note))
}

struct Handler {
    deps: ThreadsDeps,
}

impl JobHandler for Handler {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: ContainArgs = job.args()?;
            // Containment is a safety action: it runs whatever the module switch says.
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run(&self.deps, &args) => result
                    .map(|_| ())
                    .map_err(|_| JobError::retryable("the threads store is unavailable")),
            }
        })
    }
}

/// The `threads.contain` job kind.
#[must_use]
pub fn contain_job(deps: ThreadsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: KIND,
            queue: "default",
            max_attempts: 5,
            timeout: Duration::from_secs(60),
            critical: true,
        },
        Arc::new(Handler { deps }),
    )
}

/// The in-process hook identity and the MCP gateway call when an agent credential misbehaves.
/// It returns at once: a spawned task maps the grant to its thread and enqueues the durable job.
pub(crate) struct ContainAlarm {
    pub(crate) late: LateThreads,
}

impl AgentAlarm for ContainAlarm {
    fn raise(&self, _cx: &Ctx, kind: AgentAlarmKind) {
        let Some(deps) = self.late.get().cloned() else {
            tracing::warn!("an agent alarm was raised before threads were wired");
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            tracing::error!("an agent alarm was raised outside a runtime");
            return;
        };
        handle.spawn(async move {
            for attempt in 1..=3u64 {
                match from_alarm(&deps, &kind).await {
                    Ok(()) => return,
                    Err(error) => {
                        tracing::error!(%error, attempt, "the agent alarm could not be recorded");
                        tokio::time::sleep(Duration::from_millis(200 * attempt)).await;
                    }
                }
            }
        });
    }
}

async fn from_alarm(deps: &ThreadsDeps, kind: &AgentAlarmKind) -> Result<(), ThreadsError> {
    let trigger = match kind {
        AgentAlarmKind::TokenSandboxMismatch { .. } => ContainTrigger::TokenReplay,
        AgentAlarmKind::WriteRateLimited { .. } => ContainTrigger::WriteRateLimit,
        _ => return Ok(()),
    };
    let sys = Ctx::system("threads.contain", deps.clock.clone());
    let grant = match deps
        .identity
        .agent_grants()
        .get(&sys, kind.grant_id())
        .await
    {
        Ok(grant) => grant,
        Err(wrapt_identity::IdentityError::NotFound) => return Ok(()),
        Err(_) => return Err(ThreadsError::Unavailable),
    };
    let subject = grant.subject.to_string();
    if crate::grants::parse_subject(&subject).is_none() {
        return Ok(());
    }
    let (deps2, sys2) = (deps.clone(), sys.clone());
    let queued = retry_tx(&deps.db, SCHEMA, &sys, &RetryPolicy::default(), |tx| {
        let deps = deps2.clone();
        let subject = subject.clone();
        Box::pin(async move {
            // A thread's grant (`TH-n`) and a loop run's (`L-n/run-m`) both name a thread.
            let Some((id, _)) = crate::grants::thread_for_subject(tx, &subject).await? else {
                return Ok::<_, Failure>(None);
            };
            let row = match repo::read_system(tx, Which::Id(id), false).await {
                Ok(row) => row,
                Err(ThreadsError::NotFound) => return Ok::<_, Failure>(None),
                Err(e) => return Err(e.into()),
            };
            let args = ContainArgs {
                thread: row.id,
                trigger,
                detail: detail_for(trigger),
            };
            let queued = enqueue(&deps, tx, &args).await?;
            Ok(Some((args, queued)))
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    let _ = sys2;
    if let Some((args, false)) = queued {
        run(deps, &args).await?;
    }
    Ok(())
}
