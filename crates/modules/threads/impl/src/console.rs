//! Threads' side of the console seam (AG4 `ConsoleAccess`, ADR-0053): who may open the console,
//! SSH or a preview of a thread, in which role, and what the thread's sandbox is doing now.
//!
//! * A missing, malformed or invisible thread is `None` (the caller answers 404, never 403). The
//!   visibility is the reader's own: the thread is read through the person's principal, so a
//!   private thread, a restricted data class and a guest's limits apply exactly as in the API.
//! * The role is the person's membership; a reader who is not a member only watches (`Viewer`).
//! * `frozen` is the owner's freeze (`threads.user_freeze`). A fleet-wide freeze suspends the
//!   threads, which the sandbox state already says.
//! * A store failure is an error, never an answer: it must not become an authorization.

use async_trait::async_trait;
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::{Action, require};
use wrapt_console_api::access::{
    AclVisibility, ConsoleAccess, ConsoleAccessError, SandboxRef, SandboxRunState, SandboxState,
    ThreadAcl, ThreadConsole, ThreadRole,
};
use wrapt_core::principal::PrincipalKind;
use wrapt_core::{Ctx, Timestamp, id::UserId};
use wrapt_db::Tx;
use wrapt_threads_api::internal::MachineInfo;
use wrapt_threads_api::{MemberRole, ThreadsError};

use crate::repo::{self, ThreadRow, Which};
use crate::sandbox::number_of;
use crate::{LateThreads, SCHEMA, ThreadsDeps};

/// The console access provider over `deps`.
#[must_use]
pub fn console_access(deps: ThreadsDeps) -> std::sync::Arc<dyn ConsoleAccess> {
    std::sync::Arc::new(Access {
        source: Source::Deps(Box::new(deps)),
    })
}

impl LateThreads {
    /// The console access provider (`AppBuilder::console_access`), registered before the
    /// platform exists; it answers `Unavailable` until [`set`](Self::set) has run.
    #[must_use]
    pub fn console_access(&self) -> std::sync::Arc<dyn ConsoleAccess> {
        std::sync::Arc::new(Access {
            source: Source::Late(self.clone()),
        })
    }
}

enum Source {
    Deps(Box<ThreadsDeps>),
    Late(LateThreads),
}

struct Access {
    source: Source,
}

impl Access {
    fn deps(&self) -> Result<&ThreadsDeps, ConsoleAccessError> {
        match &self.source {
            Source::Deps(deps) => Ok(deps),
            Source::Late(late) => late
                .get()
                .ok_or_else(|| ConsoleAccessError::Unavailable("threads is not ready".to_owned())),
        }
    }
}

fn failed(error: &ThreadsError) -> ConsoleAccessError {
    tracing::error!("the console access lookup failed");
    match error {
        ThreadsError::Unavailable | ThreadsError::Disabled => {
            ConsoleAccessError::Unavailable("the threads store is unavailable".to_owned())
        }
        _ => ConsoleAccessError::Internal("the threads lookup failed".to_owned()),
    }
}

fn db_failed<T>(_: T) -> ConsoleAccessError {
    tracing::error!("the console access lookup failed");
    ConsoleAccessError::Unavailable("the threads store is unavailable".to_owned())
}

/// The state of the sandbox as the gateway needs it. A thread that is suspending or going away
/// closes its streams at once, though the control plane has not reported the machine down yet.
fn run_state(state: &str, desired: &str) -> SandboxRunState {
    match state {
        "ready" if desired != "running" => SandboxRunState::Suspending,
        "ready" => SandboxRunState::Ready,
        "suspending" => SandboxRunState::Suspending,
        "suspended_hot" | "suspended_cold" => SandboxRunState::Suspended,
        "terminated" | "failed" => SandboxRunState::Gone,
        // pending, claiming, attaching, booting, resuming
        _ => SandboxRunState::Starting,
    }
}

fn machine_id(machine: Option<Value>) -> Option<String> {
    serde_json::from_value::<MachineInfo>(machine?)
        .ok()
        .map(|m| m.id)
        .filter(|id| !id.is_empty())
}

fn thread_acl(row: &ThreadRow) -> Result<ThreadAcl, ThreadsError> {
    let acl = row.acl()?;
    let snapshot = acl.to_snapshot();
    Ok(ThreadAcl {
        visibility: match acl.visibility {
            wrapt_authz::Visibility::Org => AclVisibility::Org,
            wrapt_authz::Visibility::Restricted => AclVisibility::Restricted,
        },
        principals: acl.principals,
        data_class: acl.data_class.map(|c| c.to_string()),
        data_classes: snapshot.data_classes,
    })
}

/// The thread's sandbox.
struct SandboxRow {
    id: String,
    state: SandboxRunState,
    machine: Option<Value>,
    /// Its runner's name and kind.
    runner: String,
    kind: Option<String>,
    /// Since when the machine runs.
    running_since: Option<Timestamp>,
}

async fn sandbox_row(tx: &mut Tx, thread: Uuid) -> Result<Option<SandboxRow>, ConsoleAccessError> {
    let Some(row) = sqlx::query(
        "SELECT s.id, s.state, s.desired_state, s.machine, s.runner, p.kind, s.running_since \
         FROM threads.sandbox s LEFT JOIN threads.runner_profile p ON p.name = s.runner \
         WHERE s.thread_id = $1",
    )
    .bind(thread)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db_failed)?
    else {
        return Ok(None);
    };
    Ok(Some(SandboxRow {
        id: row.try_get("id").map_err(db_failed)?,
        state: run_state(
            row.try_get("state").map_err(db_failed)?,
            row.try_get("desired_state").map_err(db_failed)?,
        ),
        machine: row.try_get("machine").map_err(db_failed)?,
        runner: row.try_get("runner").map_err(db_failed)?,
        kind: row.try_get("kind").map_err(db_failed)?,
        running_since: row.try_get("running_since").map_err(db_failed)?,
    }))
}

#[async_trait]
impl ConsoleAccess for Access {
    async fn access(
        &self,
        cx: &Ctx,
        thread_key: &str,
        user: UserId,
    ) -> Result<Option<ThreadConsole>, ConsoleAccessError> {
        let deps = self.deps()?;
        let Some(Which::Number(number)) = repo::parse_key(thread_key) else {
            return Ok(None);
        };
        // The reader's own reach: inactive people have none.
        let Some(principal) = deps
            .identity
            .principal_for(user, PrincipalKind::Session)
            .await
            .map_err(db_failed)?
        else {
            return Ok(None);
        };
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(db_failed)?;
        let row = match repo::read(&mut tx, &principal, Which::Number(number), false).await {
            Ok(row) => row,
            Err(ThreadsError::NotFound) => return Ok(None),
            Err(error) => return Err(failed(&error)),
        };
        let acl = row.acl().map_err(|e| failed(&e))?;
        if require(&principal, Action::Read, &acl.resource(row.id)).is_err() {
            return Ok(None);
        }
        // The caller's own credential too (plan D5): a token narrowed below the thread's classes
        // gets a console ticket for nothing, although the person behind it holds them. A
        // background recheck by another account (the gateway) carries no such credential.
        if cx.principal().user_id == user && !crate::acl::can_read(cx.principal(), &row) {
            return Ok(None);
        }
        let role: Option<String> = sqlx::query_scalar(
            "SELECT role FROM threads.thread_member WHERE thread_id = $1 AND user_id = $2",
        )
        .bind(row.id)
        .bind(user.as_uuid())
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_failed)?;
        let role = match role.as_deref().and_then(MemberRole::parse) {
            Some(MemberRole::Owner) => ThreadRole::Owner,
            Some(MemberRole::Collaborator) => ThreadRole::Collaborator,
            Some(MemberRole::Viewer) | None => ThreadRole::Viewer,
        };
        let frozen: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM threads.user_freeze WHERE user_id = $1)",
        )
        .bind(row.owner_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db_failed)?;
        let found = sandbox_row(&mut tx, row.id).await?;
        let _ = tx.rollback().await;
        // A sandbox on this computer's managed runner: its console is behind the gateway the
        // supervisor runs beside it, and it has no SSH (ADR-0117, LC1).
        let local = found.as_ref().is_some_and(|s| {
            crate::runner::local::is_managed_local(deps, &s.runner, s.kind.as_deref().unwrap_or(""))
        });
        let running_since = found
            .as_ref()
            .and_then(|s| s.running_since)
            .map(Timestamp::as_jiff);
        let sandbox = found.map(|s| SandboxRef {
            sandbox_id: s.id,
            machine_id: machine_id(s.machine).unwrap_or_default(),
            state: s.state,
        });
        Ok(Some(ThreadConsole {
            thread_id: row.id,
            thread_key: row.key(),
            role,
            sandbox,
            frozen,
            local,
            running_since,
        }))
    }

    async fn sandbox(
        &self,
        cx: &Ctx,
        sandbox_id: &str,
    ) -> Result<Option<SandboxState>, ConsoleAccessError> {
        let deps = self.deps()?;
        let Ok(number) = number_of(sandbox_id) else {
            return Ok(None);
        };
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(db_failed)?;
        let row = match repo::read_system(&mut tx, Which::Number(number), false).await {
            Ok(row) => row,
            Err(ThreadsError::NotFound) => return Ok(None),
            Err(error) => return Err(failed(&error)),
        };
        let Some(found) = sandbox_row(&mut tx, row.id).await? else {
            return Ok(None);
        };
        let acl = thread_acl(&row).map_err(|e| failed(&e))?;
        let _ = tx.rollback().await;
        Ok(Some(SandboxState {
            sandbox_id: found.id,
            thread_id: row.id,
            thread_key: row.key(),
            machine_id: machine_id(found.machine),
            state: found.state,
            acl,
        }))
    }

    fn accepts_gateway(&self, account: Uuid) -> bool {
        self.deps()
            .is_ok_and(|deps| crate::runner::local::accepts_console_account(deps, account))
    }
}
