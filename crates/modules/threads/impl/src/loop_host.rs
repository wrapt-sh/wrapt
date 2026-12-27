//! Threads' implementation of Loops' sandbox host port (AG6d plan D1, D9, D10, D11, D15):
//! `wrapt_loops_api::LoopRunHost` over loop-run threads.
//!
//! * [`start`](LoopRunHost::start) maps the request onto [`create_loop_run`] and is idempotent by
//!   run reference. Its refusals follow D2 and D11: a request that can never work is `Rejected`, a
//!   deployment or person that cannot run it is `Unavailable`, a store failure is `Timeout` (a
//!   retry is safe).
//! * [`stop`](LoopRunHost::stop) and [`stop_run`](LoopRunHost::stop_run) end the thread without
//!   reporting it (Loops caused the ending): a queued thread leaves the queue, an active one is
//!   suspended with the reason `loop_run_ended`, which releases its lease and grant and keeps its
//!   workspace. A thread that is gone or ended succeeds; a thread that is not a loop run is never
//!   touched.
//! * [`usage`](LoopRunHost::usage) is the thread's machine seconds; [`available`] is true when
//!   Threads are wired and switched on.
//!
//! The host only answers the system: any other caller is `Rejected`. Cleanup calls made before
//! Threads are wired are `Timeout`, so Loops retries them.
//!
//! [`available`]: LoopRunHost::available

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::actor::ActorKind;
use wrapt_core::principal::Principal;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_loops_api::{HostError, HostRun, LoopAgent, LoopRunHost, LoopRunRequest};
use wrapt_threads_api::{ThreadAgent, ThreadKind, ThreadStatus};

use crate::chat::Appended;
use crate::loop_expire::end_one;
use crate::repo::{self, Which};
use crate::service::{Failure, LoopRunError, LoopRunSpec, Service, create_loop_run};
use crate::{ENABLED, LateThreads, SCHEMA, ThreadsDeps};

/// The statuses of a thread that still holds, or waits for, capacity.
const LIVE: &[ThreadStatus] = &[
    ThreadStatus::Queued,
    ThreadStatus::Provisioning,
    ThreadStatus::Resuming,
    ThreadStatus::Idle,
    ThreadStatus::Running,
];

/// The line the owner sees in the transcript when Loops ended the run.
const ENDED_NOTE: &str = "The run ended; the machine was stopped.";

/// The Loops host over `deps`.
#[must_use]
pub fn loop_run_host(deps: ThreadsDeps) -> Arc<dyn LoopRunHost> {
    Arc::new(Host {
        source: Source::Deps(Box::new(deps)),
    })
}

impl LateThreads {
    /// The Loops host (`AppBuilder`/Loops registration), registered before the platform exists; it
    /// answers `Unavailable` to `start` and is not [`available`](LoopRunHost::available) until
    /// [`set`](Self::set) has run.
    #[must_use]
    pub fn loop_run_host(&self) -> Arc<dyn LoopRunHost> {
        Arc::new(Host {
            source: Source::Late(self.clone()),
        })
    }
}

enum Source {
    Deps(Box<ThreadsDeps>),
    Late(LateThreads),
}

struct Host {
    source: Source,
}

impl Host {
    fn deps(&self) -> Option<&ThreadsDeps> {
        match &self.source {
            Source::Deps(deps) => Some(deps),
            Source::Late(late) => late.get(),
        }
    }
}

fn is_system(cx: &Ctx) -> bool {
    cx.actor().kind() == ActorKind::System
}

/// D2 and D11: how a creation refusal reaches Loops.
pub(crate) fn map_error(error: &LoopRunError) -> HostError {
    match error {
        LoopRunError::Rejected(_) => HostError::Rejected,
        LoopRunError::Unavailable(_) => HostError::Unavailable,
        LoopRunError::Transient => HostError::Timeout,
    }
}

fn spec_of(request: LoopRunRequest) -> LoopRunSpec {
    LoopRunSpec {
        run_ref: request.run_ref,
        loop_key: request.loop_key,
        version: request.version,
        mode: request.mode.as_str().to_owned(),
        trigger_kind: request.trigger_kind.as_str().to_owned(),
        trigger_key: request.trigger_key,
        owner: request.owner,
        project: request.project,
        agent: match request.agent {
            LoopAgent::Claude => ThreadAgent::Claude,
            LoopAgent::Codex => ThreadAgent::Codex,
        },
        model: request.model,
        machine: request.machine,
        skills: request.skills,
        scopes: request.scopes,
        toolsets: request.toolsets,
        data_classes: request.data_classes,
        integrations: request.integrations,
        tools: request.allowed_tools,
        policies: request.policies,
        instructions: request.instructions,
        inputs: request.inputs,
        last_successful_run_at: request.last_successful_run_at,
        deadline_at: request.deadline_at,
    }
}

/// What looking up a thread to stop found.
enum Stopped {
    /// Ended now, or already over, or unknown.
    Done(Option<Appended>),
    /// A thread that is not a loop run: the host never touches it.
    NotALoopRun,
}

/// Which thread a stop addresses.
#[derive(Clone)]
enum Target {
    Thread(Which),
    Run(String),
}

async fn stop_in(
    service: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    target: &Target,
) -> Result<Stopped, Failure> {
    let which = match target {
        Target::Thread(which) => *which,
        Target::Run(run_ref) => {
            let id: Option<Uuid> =
                sqlx::query_scalar("SELECT id FROM threads.thread WHERE loop_run_ref = $1")
                    .bind(run_ref)
                    .fetch_optional(&mut **tx)
                    .await?;
            match id {
                Some(id) => Which::Id(id),
                None => return Ok(Stopped::Done(None)),
            }
        }
    };
    let mut row = match repo::read_system(tx, which, true).await {
        Ok(row) => row,
        Err(wrapt_threads_api::ThreadsError::NotFound) => return Ok(Stopped::Done(None)),
        Err(e) => return Err(e.into()),
    };
    if row.kind != ThreadKind::LoopRun {
        return Ok(Stopped::NotALoopRun);
    }
    if !LIVE.contains(&row.status) {
        return Ok(Stopped::Done(None));
    }
    Ok(Stopped::Done(
        end_one(service, tx, cx, &mut row, ENDED_NOTE).await?,
    ))
}

async fn stop_target(deps: &ThreadsDeps, cx: &Ctx, target: Target) -> Result<(), HostError> {
    let service = Service::new(deps.clone());
    let stopped = retry_tx(&deps.db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
        let (service, cx, target) = (service.clone(), cx.clone(), target.clone());
        Box::pin(async move { stop_in(&service, tx, &cx, &target).await })
    })
    .await
    .map_err(|_| {
        tracing::warn!("stopping a loop-run thread failed");
        HostError::Timeout
    })?;
    match stopped {
        Stopped::NotALoopRun => Err(HostError::Rejected),
        Stopped::Done(note) => {
            // The suspend revoked the run's grant; settle what that opened.
            let _ = crate::grants::settle(deps).await;
            if let Some(note) = note {
                crate::chat::publish(deps, std::slice::from_ref(&note)).await;
            }
            Ok(())
        }
    }
}

async fn seconds_of(
    deps: &ThreadsDeps,
    cx: &Ctx,
    which: Which,
    now: Timestamp,
) -> Result<Option<Value>, HostError> {
    let found: Result<Option<i64>, HostError> =
        retry_tx(&deps.db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            Box::pin(async move {
                let row = match repo::read_system(tx, which, false).await {
                    Ok(row) => row,
                    Err(wrapt_threads_api::ThreadsError::NotFound) => {
                        return Ok::<_, Failure>(Ok(None));
                    }
                    Err(e) => return Err(e.into()),
                };
                if row.kind != ThreadKind::LoopRun {
                    return Ok(Err(HostError::Rejected));
                }
                Ok(Ok(Some(
                    crate::loop_report::machine_seconds(tx, row.id, now).await?,
                )))
            })
        })
        .await
        .map_err(|_| HostError::Timeout)?;
    Ok(found?.map(|seconds| json!({"sandbox_seconds": seconds})))
}

#[async_trait]
impl LoopRunHost for Host {
    async fn start(&self, cx: &Ctx, request: LoopRunRequest) -> Result<HostRun, HostError> {
        let deps = self.deps().ok_or(HostError::Unavailable)?;
        create_loop_run(deps, cx, spec_of(request))
            .await
            .map(|created| HostRun {
                thread_ref: created.thread,
            })
            .map_err(|e| map_error(&e))
    }

    async fn stop(&self, cx: &Ctx, thread_ref: &str) -> Result<(), HostError> {
        if !is_system(cx) {
            return Err(HostError::Rejected);
        }
        let deps = self.deps().ok_or(HostError::Timeout)?;
        // A reference that is no thread key names nothing: nothing to stop.
        let Some(which) = repo::parse_key(thread_ref) else {
            return Ok(());
        };
        stop_target(deps, cx, Target::Thread(which)).await
    }

    async fn stop_run(&self, cx: &Ctx, run_ref: &str) -> Result<(), HostError> {
        if !is_system(cx) {
            return Err(HostError::Rejected);
        }
        let deps = self.deps().ok_or(HostError::Timeout)?;
        stop_target(deps, cx, Target::Run(run_ref.to_owned())).await
    }

    async fn usage(&self, cx: &Ctx, thread_ref: &str) -> Result<Option<Value>, HostError> {
        if !is_system(cx) {
            return Err(HostError::Rejected);
        }
        let deps = self.deps().ok_or(HostError::Timeout)?;
        let Some(which) = repo::parse_key(thread_ref) else {
            return Ok(None);
        };
        seconds_of(deps, cx, which, cx.now()).await
    }

    async fn usage_for_run(&self, cx: &Ctx, run_ref: &str) -> Result<Option<Value>, HostError> {
        if !is_system(cx) {
            return Err(HostError::Rejected);
        }
        let deps = self.deps().ok_or(HostError::Timeout)?;
        let run_ref = run_ref.to_owned();
        let id: Option<Uuid> = retry_tx(&deps.db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            let run_ref = run_ref.clone();
            Box::pin(async move {
                Ok::<_, Failure>(
                    sqlx::query_scalar("SELECT id FROM threads.thread WHERE loop_run_ref = $1")
                        .bind(run_ref)
                        .fetch_optional(&mut **tx)
                        .await?,
                )
            })
        })
        .await
        .map_err(|_| HostError::Timeout)?;
        match id {
            Some(id) => seconds_of(deps, cx, Which::Id(id), cx.now()).await,
            None => Ok(None),
        }
    }

    fn available(&self) -> bool {
        self.deps()
            .is_some_and(|deps| deps.settings.is_on(&ENABLED, &Principal::system()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creation_refusals_map_to_host_errors() {
        assert_eq!(
            map_error(&LoopRunError::Rejected("no".into())),
            HostError::Rejected
        );
        assert_eq!(
            map_error(&LoopRunError::Unavailable("off".into())),
            HostError::Unavailable
        );
        let transient = map_error(&LoopRunError::Transient);
        assert_eq!(transient, HostError::Timeout);
        assert!(transient.transient());
    }
}
