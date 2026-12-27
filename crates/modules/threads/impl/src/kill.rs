//! The kill switch (plan D13, THR-FR-63, THR-FR-143, ADR-0057 control 13).
//!
//! * One thread: `POST /threads/{key}:stop` (in `service/commands.rs`).
//! * One person: [`ThreadsAdminService::freeze_user`] stops their live threads and refuses new
//!   starts (`403 agents_frozen`) until [`unfreeze_user`](ThreadsAdminService::unfreeze_user).
//! * Everyone: identity's `agents:freeze`; the consumer of `identity.agents.frozen` suspends
//!   every live thread (the grants are refused by identity already).
//! * `identity.user.deactivated` suspends that owner's threads; `identity.grant.changed` for an
//!   agent grant revoked by anyone but Threads suspends the grant's thread.
//!
//! Every effect is a [`StopRequested`](crate::lifecycle::Input::StopRequested) transition, which
//! revokes the grant and releases the seat in the same transaction.

use std::sync::Arc;

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::Ctx;
use wrapt_core::id::GrantId;
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_events::{
    AuditCategory, AuditDraft, AuditOutcome, ConsumerSpec, Event, EventFilter, EventHandler,
    HandlerCtx, HandlerError, audit, dedupe,
};
use wrapt_threads_api::{
    FreezeUser, HostThreadOpen, ThreadFinishedV1, ThreadSuspendedV1, ThreadsAdminService,
    ThreadsError, UnfreezeUser, UserFreezeView,
};

use crate::lifecycle::Input;
use crate::repo::{self, Which};
use crate::service::transition::Extra;
use crate::service::{Failure, Service, denied, emit_for, invalid, is_agent, unavailable};
use crate::{LateThreads, SCHEMA, ThreadsDeps};

/// Consumer of `identity.agents.frozen`.
pub const AGENTS_FROZEN_CONSUMER: &str = "threads.agents_frozen";
/// Consumer of `identity.user.deactivated`.
pub const USER_DEACTIVATED_CONSUMER: &str = "threads.user_deactivated";
/// Consumer of `identity.grant.changed`.
pub const GRANT_CHANGED_CONSUMER: &str = "threads.grant_changed";

/// Statuses with something to stop.
const LIVE: &[&str] = &["queued", "provisioning", "resuming", "idle", "running"];

pub(crate) enum Scope {
    All,
    Owner(Uuid),
    One(Uuid),
    /// The threads whose sandbox runs on this runner profile.
    Runner(String),
}

/// Stops the live threads in `scope`; returns how many changed.
pub(crate) async fn stop_scope(
    service: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    scope: &Scope,
    reason: &'static str,
) -> Result<u32, Failure> {
    let ids: Vec<Uuid> = match scope {
        Scope::All => {
            sqlx::query_scalar("SELECT id FROM threads.thread WHERE status = ANY($1) AND deleted_at IS NULL ORDER BY number")
                .bind(LIVE)
                .fetch_all(&mut **tx)
                .await?
        }
        Scope::Owner(owner) => {
            sqlx::query_scalar("SELECT id FROM threads.thread WHERE owner_id = $1 AND status = ANY($2) AND deleted_at IS NULL ORDER BY number")
                .bind(owner)
                .bind(LIVE)
                .fetch_all(&mut **tx)
                .await?
        }
        Scope::Runner(runner) => {
            sqlx::query_scalar("SELECT t.id FROM threads.thread t JOIN threads.sandbox s ON s.thread_id = t.id WHERE s.runner = $1 AND t.status = ANY($2) AND t.deleted_at IS NULL ORDER BY t.number")
                .bind(runner)
                .bind(LIVE)
                .fetch_all(&mut **tx)
                .await?
        }
        Scope::One(id) => {
            sqlx::query_scalar("SELECT id FROM threads.thread WHERE id = $1 AND status = ANY($2) AND deleted_at IS NULL")
                .bind(id)
                .bind(LIVE)
                .fetch_all(&mut **tx)
                .await?
        }
    };
    let mut stopped = 0;
    for id in ids {
        let mut row = repo::read_system(tx, Which::Id(id), true).await?;
        if !LIVE.contains(&row.status.as_str()) {
            continue;
        }
        let extra = Extra {
            reason,
            ..Extra::default()
        };
        let applied = service
            .transition(tx, cx, &mut row, Input::StopRequested, &extra)
            .await?;
        if applied.changed {
            stopped += 1;
            emit_for(
                &service.deps.events,
                tx,
                &row,
                "threads.thread.suspended",
                &ThreadSuspendedV1 {
                    by: None,
                    reason: reason.to_owned(),
                    admins: Vec::new(),
                    title: None,
                },
            )
            .await?;
        }
    }
    Ok(stopped)
}

impl Service {
    fn kill_admin(&self, cx: &Ctx) -> Result<(), ThreadsError> {
        self.enabled(cx)?;
        if is_agent(cx) {
            return Err(ThreadsError::Forbidden);
        }
        require_admin(cx.principal()).map_err(denied)?;
        require_step_up(cx.principal(), cx.now()).map_err(denied)
    }
}

impl Service {
    /// The move's freeze of the threads (OV4f D2 step 4): every live thread is suspended with
    /// reason `moving`; one audit row records the count.
    pub(crate) async fn stop_all_for_move_impl(&self, cx: &Ctx) -> Result<u32, ThreadsError> {
        // Admin only, no step-up: the freeze runs for a long time after the admin's request (a
        // system context passes); the route that starts it checked the step-up (plan D2, D14).
        self.enabled(cx)?;
        if is_agent(cx) {
            return Err(ThreadsError::Forbidden);
        }
        require_admin(cx.principal()).map_err(denied)?;
        let svc = self.clone();
        self.run(cx, move |tx| {
            let (svc, cx) = (svc.clone(), cx.clone());
            Box::pin(async move {
                let stopped = stop_scope(&svc, tx, &cx, &Scope::All, "moving").await?;
                audit::record(
                    tx,
                    AuditDraft::new(
                        AuditCategory::Security,
                        "threads.stopped_for_move",
                        AuditOutcome::Success,
                    )
                    .details(json!({"stopped": stopped})),
                )
                .await?;
                Ok::<_, Failure>(stopped)
            })
        })
        .await
    }
}

impl Service {
    pub(crate) fn move_admin(&self, cx: &Ctx) -> Result<(), ThreadsError> {
        self.enabled(cx)?;
        if is_agent(cx) {
            return Err(ThreadsError::Forbidden);
        }
        require_admin(cx.principal()).map_err(denied)
    }

    /// The sandboxes a polling runner still has to settle (OV4g5 D6, the freeze's barrier).
    ///
    /// The freeze marks every thread suspended at once, but the runner tears the sandboxes down
    /// later and reports through internal admission. Waiting for those reports keeps a sandbox
    /// from being bundled as `suspending`, which no worker would finish on the new Wrapt. Only a
    /// profile whose lease is live counts (a control plane is polling it); a runner that stopped
    /// polling is not waited for. `ready` counts while the desired state is not `running`.
    pub(crate) async fn sandboxes_settling_for_move_impl(
        &self,
        cx: &Ctx,
    ) -> Result<u32, ThreadsError> {
        self.move_admin(cx)?;
        let now = self.deps.clock.now();
        let mut tx = self.begin(cx).await?;
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM threads.sandbox s
             JOIN threads.runner_lease l ON l.profile = s.runner AND l.expires_at > $1
             WHERE s.state IN ('claiming', 'attaching', 'booting', 'suspending', 'resuming')
                OR (s.state = 'ready' AND s.desired_state <> 'running')",
        )
        .bind(now)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(u32::try_from(count).unwrap_or(u32::MAX))
    }

    /// A restored copy before it serves (OV4f D6 step 9): the managed local runner is switched
    /// off and every `host`-kind profile is disabled. Threads left suspended stay so.
    pub(crate) async fn after_move_restore_impl(&self, cx: &Ctx) -> Result<u32, ThreadsError> {
        // No `enabled` check: a copy whose Threads module is switched off still must not keep a
        // runner profile that points at the old computer, or enabling the module later would.
        if is_agent(cx) {
            return Err(ThreadsError::Forbidden);
        }
        require_admin(cx.principal()).map_err(denied)?;
        if self
            .deps
            .settings
            .get(&crate::runner::local::LOCAL_RUNNER)
            .enabled
        {
            let token =
                wrapt_settings::GuardedWrite::for_key(crate::runner::local::LOCAL_RUNNER.name())
                    .ok_or_else(|| unavailable("the local runner setting is not registered"))?;
            self.deps
                .settings
                .write_guarded(cx, token, json!({"enabled": false, "stopping": false}))
                .await
                .map_err(unavailable)?;
        }
        // Paired runners follow the direction this copy runs in (OV4g).
        let target = self.deps.pairing.settings().code_direction();
        let now = self.deps.clock.now();
        self.run(cx, move |tx| {
            Box::pin(async move {
                crate::runner::link::realign::realign(tx, target, now).await?;
                let disabled = sqlx::query(
                    "UPDATE threads.runner_profile SET enabled = false, version = version + 1, \
                     updated_at = now() WHERE kind = 'host' AND enabled",
                )
                .execute(&mut **tx)
                .await
                .map_err(Failure::from)?
                .rows_affected();
                audit::record(
                    tx,
                    AuditDraft::new(
                        AuditCategory::Security,
                        "threads.host_runners_disabled_after_move",
                        AuditOutcome::Success,
                    )
                    .details(json!({"profiles": disabled})),
                )
                .await?;
                Ok::<_, Failure>(u32::try_from(disabled).unwrap_or(u32::MAX))
            })
        })
        .await
    }

    /// The open threads on a `host`-kind runner profile (OV4f D13): a thread counts when its
    /// sandbox runs on, or it asked for, a profile of that kind and it is not over.
    pub(crate) async fn host_threads_open_impl(
        &self,
        cx: &Ctx,
    ) -> Result<Vec<HostThreadOpen>, ThreadsError> {
        self.move_admin(cx)?;
        let mut tx = self.begin(cx).await?;
        let rows: Vec<(i64, String, Uuid, String, String)> = sqlx::query_as(
            "SELECT t.number, t.title, t.owner_id, t.status,
                    COALESCE(p.name, '') AS runner
             FROM threads.thread t
             LEFT JOIN threads.sandbox s ON s.thread_id = t.id
             JOIN threads.runner_profile p
               ON p.kind = 'host' AND (p.name = t.requested_runner OR p.name = s.runner)
             WHERE t.deleted_at IS NULL AND t.status NOT IN ('done', 'failed')
             ORDER BY t.number",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let mut out: Vec<HostThreadOpen> = Vec::with_capacity(rows.len());
        for (number, title, owner, status, runner) in rows {
            let key = format!("TH-{number}");
            if out.iter().any(|t| t.key == key) {
                continue;
            }
            let owner_id = wrapt_core::id::UserId::from_uuid(owner);
            let owner_name = self
                .deps
                .identity
                .user(owner_id)
                .await
                .map_err(unavailable)?
                .map_or_else(|| "Unknown person".to_owned(), |u| u.display_name);
            out.push(HostThreadOpen {
                key,
                title,
                owner_id,
                owner_name,
                status: status.parse().map_err(unavailable)?,
                runner,
            });
        }
        Ok(out)
    }

    /// Ends the threads `keys` for a move: the finish transition, forced past a dirty workspace.
    pub(crate) async fn end_threads_for_move_impl(
        &self,
        cx: &Ctx,
        keys: &[String],
    ) -> Result<u32, ThreadsError> {
        self.move_admin(cx)?;
        let mut numbers = Vec::with_capacity(keys.len());
        for key in keys {
            match repo::parse_key(key) {
                Some(Which::Number(n)) => numbers.push(n),
                _ => return Err(invalid("/keys", "Not a thread key.")),
            }
        }
        let svc = self.clone();
        self.run(cx, move |tx| {
            let (svc, cx, numbers) = (svc.clone(), cx.clone(), numbers.clone());
            Box::pin(async move {
                let mut ended = 0;
                for number in numbers {
                    let mut row = repo::read_system(tx, Which::Number(number), true).await?;
                    if row.status.is_terminal() {
                        continue;
                    }
                    let extra = Extra {
                        reason: "finished",
                        result: Some("Ended for the move to another server.".to_owned()),
                        ..Extra::default()
                    };
                    let applied = svc
                        .transition(tx, &cx, &mut row, Input::FinishRequested, &extra)
                        .await?;
                    if applied.changed {
                        ended += 1;
                        svc.emit(
                            tx,
                            &row,
                            "threads.thread.finished",
                            &ThreadFinishedV1 {
                                by: None,
                                has_result: true,
                                forced: true,
                            },
                        )
                        .await?;
                    }
                }
                Ok::<_, Failure>(ended)
            })
        })
        .await
    }
}

#[async_trait]
impl ThreadsAdminService for Service {
    async fn freeze_user(
        &self,
        cx: &Ctx,
        input: FreezeUser,
    ) -> Result<UserFreezeView, ThreadsError> {
        self.kill_admin(cx)?;
        let reason = input
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty());
        if reason.is_some_and(|r| r.chars().count() > 1000) {
            return Err(invalid("/reason", "Use at most 1,000 characters."));
        }
        self.deps
            .identity
            .user(input.user_id)
            .await
            .map_err(unavailable)?
            .filter(|u| !u.is_system)
            .ok_or_else(|| invalid("/user_id", "That person does not exist."))?;
        let (svc, reason, target) = (self.clone(), reason.map(str::to_owned), input.user_id);
        let stopped = self
            .run(cx, move |tx| {
                let (svc, cx, reason) = (svc.clone(), cx.clone(), reason.clone());
                Box::pin(async move {
                    lock_user_freeze(tx, target.as_uuid()).await?;
                    sqlx::query(
                        "INSERT INTO threads.user_freeze (user_id, frozen_by, frozen_at, reason)
                         VALUES ($1, $2, $3, $4)
                         ON CONFLICT (user_id) DO UPDATE SET reason = EXCLUDED.reason",
                    )
                    .bind(target.as_uuid())
                    .bind(cx.principal().user_id.as_uuid())
                    .bind(cx.now())
                    .bind(&reason)
                    .execute(&mut **tx)
                    .await?;
                    let stopped =
                        stop_scope(&svc, tx, &cx, &Scope::Owner(target.as_uuid()), "frozen")
                            .await?;
                    audit::record(
                        tx,
                        AuditDraft::new(
                            AuditCategory::Security,
                            "threads.user_frozen",
                            AuditOutcome::Success,
                        )
                        .details(json!({"user": target.as_uuid().to_string(), "stopped": stopped})),
                    )
                    .await?;
                    Ok::<_, Failure>(stopped)
                })
            })
            .await?;
        Ok(UserFreezeView {
            user_id: input.user_id,
            frozen: true,
            stopped,
        })
    }

    async fn unfreeze_user(
        &self,
        cx: &Ctx,
        input: UnfreezeUser,
    ) -> Result<UserFreezeView, ThreadsError> {
        self.kill_admin(cx)?;
        let target = input.user_id;
        self.run(cx, move |tx| {
            Box::pin(async move {
                sqlx::query("DELETE FROM threads.user_freeze WHERE user_id = $1")
                    .bind(target.as_uuid())
                    .execute(&mut **tx)
                    .await?;
                audit::record(
                    tx,
                    AuditDraft::new(
                        AuditCategory::Security,
                        "threads.user_unfrozen",
                        AuditOutcome::Success,
                    )
                    .details(json!({"user": target.as_uuid().to_string()})),
                )
                .await?;
                Ok::<_, Failure>(())
            })
        })
        .await?;
        Ok(UserFreezeView {
            user_id: target,
            frozen: false,
            stopped: 0,
        })
    }
}

/// The admin service over `deps`.
#[must_use]
pub fn admin_service(deps: ThreadsDeps) -> Arc<dyn ThreadsAdminService> {
    Arc::new(Service::new(deps))
}

/// Serialises the freeze of a person with whatever hands them a seat or a grant (a handover):
/// both take this transaction-scoped lock first, so a freeze either commits before the check
/// (and refuses it) or waits until the handover has committed (and then stops the thread, which
/// by then belongs to the person).
pub(crate) async fn lock_user_freeze(tx: &mut Tx, user: Uuid) -> Result<(), Failure> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('threads.user_freeze:' || $1::text, 0))",
    )
    .bind(user)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Whether the person's agents are frozen.
pub(crate) async fn is_frozen(tx: &mut Tx, owner: Uuid) -> Result<bool, Failure> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM threads.user_freeze WHERE user_id = $1)")
            .bind(owner)
            .fetch_one(&mut **tx)
            .await?,
    )
}

/// Refuses a start, resume or retry for a frozen person.
pub(crate) async fn ensure_not_frozen(tx: &mut Tx, owner: Uuid) -> Result<(), Failure> {
    if is_frozen(tx, owner).await? {
        return Err(ThreadsError::AgentsFrozen.into());
    }
    Ok(())
}

#[derive(Deserialize)]
struct UserPayload {
    user_id: Uuid,
}

#[derive(Deserialize)]
struct GrantPayload {
    kind: String,
    change: String,
    grant_id: Uuid,
}

fn handler_error(error: &ThreadsError) -> HandlerError {
    match error {
        ThreadsError::Unavailable => HandlerError::retryable("the threads store is unavailable"),
        _ => HandlerError::permanent("the identity event could not be applied"),
    }
}

/// Applies one identity event for `consumer`, once per event id. Public so that tests can feed
/// fixture events; the registered consumers call it.
///
/// # Errors
/// A retryable error when the store or identity is unavailable.
pub async fn handle(deps: &ThreadsDeps, consumer: &str, event: &Event) -> Result<(), HandlerError> {
    if !event.known {
        return Err(HandlerError::unsupported(
            "the identity event version is unknown",
        ));
    }
    let cx = Ctx::system("threads.kill", deps.clock.clone());
    // What to stop is decided before the transaction: the grant lookup is identity's.
    let scope = match consumer {
        AGENTS_FROZEN_CONSUMER => Some((Scope::All, "frozen")),
        USER_DEACTIVATED_CONSUMER => {
            let p: UserPayload = serde_json::from_value(event.payload.clone())
                .map_err(|_| HandlerError::permanent("the event payload is invalid"))?;
            Some((Scope::Owner(p.user_id), "owner_deactivated"))
        }
        GRANT_CHANGED_CONSUMER => foreign_revocation(deps, &cx, event).await?,
        _ => return Err(HandlerError::unsupported("unknown consumer")),
    };
    let service = Service::new(deps.clone());
    let name = consumer.to_owned();
    let id = event.id;
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (service, cx, name) = (service.clone(), cx.clone(), name.clone());
        let scope = scope.as_ref().map(|(s, r)| (clone_scope(s), *r));
        Box::pin(async move {
            if !dedupe(tx, &name, id)
                .await
                .map_err(|e| Failure::Error(unavailable(e)))?
            {
                return Ok::<_, Failure>(());
            }
            if let Some((scope, reason)) = scope {
                stop_scope(&service, tx, &cx, &scope, reason).await?;
            }
            Ok(())
        })
    })
    .await
    .map_err(|e| handler_error(&ThreadsError::from(e)))
}

fn clone_scope(scope: &Scope) -> Scope {
    match scope {
        Scope::All => Scope::All,
        Scope::Owner(o) => Scope::Owner(*o),
        Scope::One(o) => Scope::One(*o),
        Scope::Runner(r) => Scope::Runner(r.clone()),
    }
}

/// For `identity.grant.changed`: the thread to stop when an agent grant of a thread was revoked
/// by someone other than Threads and is still the thread's current grant.
async fn foreign_revocation(
    deps: &ThreadsDeps,
    cx: &Ctx,
    event: &Event,
) -> Result<Option<(Scope, &'static str)>, HandlerError> {
    let Ok(p) = serde_json::from_value::<GrantPayload>(event.payload.clone()) else {
        return Err(HandlerError::permanent("the event payload is invalid"));
    };
    if p.kind != "agent" || p.change != "revoked" {
        return Ok(None);
    }
    let grants = deps.identity.agent_grants();
    let grant = match grants.get(cx, GrantId::from_uuid(p.grant_id)).await {
        Ok(g) => g,
        Err(wrapt_identity::IdentityError::NotFound) => return Ok(None),
        Err(_) => return Err(HandlerError::retryable("identity is unavailable")),
    };
    let ours = grant
        .revoked_reason
        .as_deref()
        .is_some_and(|r| r.starts_with("thread_") || r == "handover");
    let subject = grant.subject.to_string();
    let (false, Some(sandbox), true) = (
        ours,
        grant.sandbox_id.as_deref(),
        crate::grants::parse_subject(&subject).is_some(),
    ) else {
        return Ok(None);
    };
    // Only the sandbox's current grant counts; an old one revoked late changes nothing.
    match grants.latest_for_sandbox(cx, sandbox).await {
        Ok(latest) if latest.id == grant.id => {}
        Ok(_) | Err(wrapt_identity::IdentityError::NotFound) => return Ok(None),
        Err(_) => return Err(HandlerError::retryable("identity is unavailable")),
    }
    let (db, cx2) = (deps.db.clone(), cx.clone());
    // A thread's grant (`TH-n`) and a loop run's (`L-n/run-m`) both name a thread.
    let id: Option<Uuid> = retry_tx(&db, SCHEMA, &cx2, &RetryPolicy::default(), |tx| {
        let subject = subject.clone();
        Box::pin(async move {
            Ok::<_, Failure>(
                crate::grants::thread_for_subject(tx, &subject)
                    .await?
                    .map(|(id, _)| id),
            )
        })
    })
    .await
    .map_err(|e| handler_error(&ThreadsError::from(e)))?;
    Ok(id.map(|id| (Scope::One(id), "grant_revoked")))
}

struct Consumer {
    late: LateThreads,
    name: &'static str,
}

impl EventHandler for Consumer {
    fn handle<'a>(
        &'a self,
        _cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            let deps = self
                .late
                .get()
                .ok_or_else(|| HandlerError::retryable("threads are not wired yet"))?;
            handle(deps, self.name, event).await
        })
    }
}

/// The three identity consumers. They run whatever `threads.enabled` says: a kill switch must
/// not lose events while the module is off.
#[must_use]
pub fn consumers(late: &LateThreads) -> Vec<ConsumerSpec> {
    [
        (AGENTS_FROZEN_CONSUMER, "identity.agents.frozen"),
        (USER_DEACTIVATED_CONSUMER, "identity.user.deactivated"),
        (GRANT_CHANGED_CONSUMER, "identity.grant.changed"),
    ]
    .into_iter()
    .map(|(name, event)| {
        ConsumerSpec::new(
            name,
            EventFilter::Types(vec![event]),
            Arc::new(Consumer {
                late: late.clone(),
                name,
            }),
        )
        .on_failure(wrapt_events::OnFailure::Block)
    })
    .collect()
}
