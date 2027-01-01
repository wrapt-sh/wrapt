//! The internal sandbox API (plan AG6a D4, G6): what the sandbox side (the control plane and
//! threadd, AG6c; the console gateway, AG4) calls on the core. The wire types are in
//! `wrapt_threads_api::internal`; this module is the server side.
//!
//! Every function takes the sandbox id (`th-12`) from the route and answers with an
//! [`InternalError`] whose `code` is the stable code of the HTTP answer. The functions are the
//! contract; [`router`] only maps them to routes (guarded: a listed control-plane service
//! account only).
//!
//! # Fencing
//!
//! * `generation`: state, steps, repo-config, driver-command polls and acknowledgements, seat,
//!   write-back, limit and session-archive upload calls name the sandbox generation they act
//!   for. Any other value is `409 stale_generation` and nothing changes. (Event batches are
//!   stored but change no derived state; that is the ingest group's.)
//! * `lease_fence`: seat, write-back and limit calls also name the lease fence; a fence that is
//!   not the live lease's is `410 lease_moved`, so a late report of an old holder never touches
//!   the replacement lease or bucket.
//!
//! # Idempotency
//!
//! A state report is recorded once per `(sandbox, generation, transition, attempt, state)`; a
//! repeat answers `duplicate = true`. Step, repo-config and limit reports replace their data and
//! are safe to repeat. Driver-command acknowledgements are idempotent per command. The HTTP
//! layer additionally applies ADR-0004's replay rule to repeated `Idempotency-Key`s: a `2xx`
//! body without declared resources becomes `409 conflict` with `completed_status`.
//!
//! # The release barrier
//!
//! A seat lease that is `releasing` becomes `released` when the holder's machine confirms the
//! credential is gone: an acknowledgement (`ok` or `skipped`) of `scrub_credentials`, `stop` or
//! `restart_driver`, or a state report that the machine was detached or terminated
//! (`suspended_hot`, `suspended_cold`, `terminated`, or a `detach`/`terminate` transition
//! without error). A handover waiting for a scrub finishes on the same confirmation.

mod archive;
mod binding;
mod commands;
mod credentials;
mod driver;
mod events;
mod files;
mod pairing_routes;
mod redact;
mod routes;
mod seat;
mod skills;
mod state;
mod tunnel;

use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_threads_api::ThreadsError;
use wrapt_threads_api::internal::{InternalErrorCode, InternalProblem};

use crate::ThreadsDeps;
use crate::repo::{self, ThreadRow, Which};
use crate::service::{Failure, unavailable};

pub use crate::runner::secrets::deliver as runner_secret;
pub use archive::{
    MAX_ARCHIVE_BYTES, MAX_ARCHIVE_PART_CHARS, purge_session_archives, session_archive,
    store_session_archive,
};
pub use binding::{binding, repo_config};
pub(crate) use binding::{build_binding_with, pins_of};
pub(crate) use commands::note_waiting;
pub use commands::{commands, commands_as, commands_for, sandbox_command};
pub use credentials::credentials;
pub(crate) use driver::body_of;
pub use driver::{ack_driver_command, driver_commands};
pub(crate) use events::open_approval;
pub use events::{MAX_BATCH, ingest};
pub use files::file_router;
pub use pairing_routes::{LINK_PATH, pairing_router};
pub use routes::{
    ControlPlane, authorize_paired_runner, router, router_as, router_as_service_account,
};
pub(crate) use routes::{LinkAdmission, link_mismatch_due};
pub use seat::{limits, seat, write_back};
pub use skills::{harness_skill, skill};
pub use state::{report_state, report_steps};
pub use tunnel::tunnel_identity;

/// An error of the internal API: a stable code (and with it the HTTP status) and a detail that
/// never quotes content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", .code.as_str())]
pub struct InternalError {
    /// The stable code.
    pub code: InternalErrorCode,
    /// What was wrong.
    pub detail: Option<String>,
    /// The runner profile the error is about (`runner_not_bound`).
    pub profile: Option<String>,
}

impl InternalError {
    /// An error with a detail.
    #[must_use]
    pub fn new(code: InternalErrorCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: Some(detail.into()),
            profile: None,
        }
    }

    /// The RFC 9457 body.
    #[must_use]
    pub fn problem(&self) -> InternalProblem {
        let problem = InternalProblem::new(self.code, self.detail.clone());
        match &self.profile {
            Some(profile) => problem.with_profile(profile.clone()),
            None => problem,
        }
    }
}

impl From<ThreadsError> for InternalError {
    fn from(e: ThreadsError) -> Self {
        let (code, detail) = match &e {
            ThreadsError::NotFound => (InternalErrorCode::NotFound, "no such sandbox or command"),
            ThreadsError::StaleGeneration => (
                InternalErrorCode::StaleGeneration,
                "the call names an old sandbox generation; read the commands again",
            ),
            ThreadsError::RunnerOwned => (
                InternalErrorCode::RunnerOwned,
                "another live control plane owns this runner profile",
            ),
            ThreadsError::StaleEpoch => (
                InternalErrorCode::StaleEpoch,
                "the call names an old runner epoch; poll again",
            ),
            ThreadsError::RunnerIdentityChanged => (
                InternalErrorCode::RunnerIdentityChanged,
                "the backend identity differs from the one recorded for this profile",
            ),
            ThreadsError::RunnerRetired => (
                InternalErrorCode::RunnerRetired,
                "this runner was unpaired; stop serving it",
            ),
            ThreadsError::LeaseMoved => (
                InternalErrorCode::LeaseMoved,
                "the lease fence is not the live lease's",
            ),
            ThreadsError::ScrubPending => (
                InternalErrorCode::ScrubPending,
                "a previous holder's credential scrub is unconfirmed; retry shortly",
            ),
            ThreadsError::Invalid(fields) => {
                let detail = fields
                    .first()
                    .map_or("the request breaks a rule", |f| f.message.as_str());
                return Self::new(InternalErrorCode::InvalidRequest, detail);
            }
            ThreadsError::HarnessContentGone => (
                InternalErrorCode::HarnessContentGone,
                "the plugin content this thread was started with was removed; start a new thread",
            ),
            ThreadsError::HarnessContentTooLarge(plugins) => {
                return Self::new(
                    InternalErrorCode::InvalidRequest,
                    format!(
                        "the plugin content for this thread is too large to deliver ({plugins}); \
                         disable or slim down a plugin's agent config, settings or MCP servers"
                    ),
                );
            }
            ThreadsError::Forbidden => (
                InternalErrorCode::Forbidden,
                "this control-plane account is not bound to this runner profile",
            ),
            ThreadsError::RunnerNotBound(profile) => {
                let mut error = Self::new(
                    InternalErrorCode::RunnerNotBound,
                    "this control-plane account is not bound to this runner profile; stop serving it",
                );
                error.profile = Some(profile.clone());
                return error;
            }
            ThreadsError::PairedHostRefused => (
                InternalErrorCode::PairedHostRefused,
                "a paired machine cannot run threads on its host; use Docker or Lima",
            ),
            ThreadsError::PairedKindRefused => (
                InternalErrorCode::PairedKindRefused,
                "a paired machine can serve only Docker or Lima runners",
            ),
            ThreadsError::Disabled => (InternalErrorCode::Unavailable, "the module is turned off"),
            ThreadsError::SeatStoreUnconfigured => (
                InternalErrorCode::Unavailable,
                "the seat store is not configured",
            ),
            _ => (
                InternalErrorCode::Unavailable,
                "the threads store is unavailable",
            ),
        };
        Self::new(code, detail)
    }
}

impl From<Failure> for InternalError {
    fn from(e: Failure) -> Self {
        ThreadsError::from(e).into()
    }
}

/// The context the sandbox API acts under: the platform's, since the route already checked who
/// the caller is.
pub(crate) fn system(deps: &ThreadsDeps) -> Ctx {
    Ctx::system("threads.sandbox", deps.clock.clone())
}

/// The thread number of a sandbox id `th-<digits>`.
pub(crate) fn number_of(sandbox: &str) -> Result<i64, InternalError> {
    sandbox
        .strip_prefix("th-")
        .filter(|n| !n.is_empty() && n.len() <= 18 && n.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| InternalError::from(ThreadsError::NotFound))
}

/// A thread key from a sandbox id.
pub(crate) fn key_of(sandbox: &str) -> Result<String, InternalError> {
    Ok(format!("TH-{}", number_of(sandbox)?))
}

/// The part of the sandbox row the API needs for fencing.
#[derive(Debug, Clone)]
pub(crate) struct SandboxRow {
    pub(crate) generation: i64,
    pub(crate) desired: String,
    /// The machine that runs now is to stop: nobody wants it any more, or the thread was resumed
    /// before it had stopped (`set_desired` notes that as `suspending`).
    pub(crate) stopping: bool,
}

/// Reads and locks the thread of a sandbox and its sandbox row. A missing sandbox is
/// `NotFound`.
pub(crate) async fn locate(
    tx: &mut wrapt_db::Tx,
    sandbox: &str,
    lock: bool,
) -> Result<(ThreadRow, SandboxRow), Failure> {
    let number = number_of(sandbox).map_err(|_| ThreadsError::NotFound)?;
    let row = repo::read_system(tx, Which::Number(number), lock).await?;
    let q = format!(
        "SELECT generation, desired_state,
                desired_state <> 'running' OR state = 'suspending' AS stopping
         FROM threads.sandbox WHERE thread_id = $1{}",
        if lock { " FOR UPDATE" } else { "" }
    );
    let sb = sqlx::query(sqlx::AssertSqlSafe(q))
        .bind(row.id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(ThreadsError::NotFound)?;
    let sb = SandboxRow {
        generation: sb.try_get("generation").map_err(unavailable)?,
        desired: sb.try_get("desired_state").map_err(unavailable)?,
        stopping: sb.try_get("stopping").map_err(unavailable)?,
    };
    Ok((row, sb))
}

/// `409 stale_generation` unless the call names the sandbox's generation.
pub(crate) fn fence(sb: &SandboxRow, generation: u64) -> Result<(), ThreadsError> {
    if i64::try_from(generation).ok() == Some(sb.generation) {
        Ok(())
    } else {
        Err(ThreadsError::StaleGeneration)
    }
}

/// Reads a sandbox's current generation (no lock), for the fence of calls whose work is done by
/// the pool functions.
pub(crate) async fn check_generation(
    deps: &ThreadsDeps,
    sandbox: &str,
    generation: u64,
) -> Result<(), InternalError> {
    use wrapt_db::{RetryPolicy, retry_tx};
    let cx = system(deps);
    let sandbox = sandbox.to_owned();
    retry_tx(
        &deps.db,
        crate::SCHEMA,
        &cx,
        &RetryPolicy::default(),
        |tx| {
            let sandbox = sandbox.clone();
            Box::pin(async move {
                let (_, sb) = locate(tx, &sandbox, false).await?;
                Ok::<_, Failure>(fence(&sb, generation))
            })
        },
    )
    .await
    .map_err(ThreadsError::from)?
    .map_err(InternalError::from)
}

/// A deterministic uuid for a dedupe key, stored in `threads.processed_event`.
pub(crate) fn dedupe_id(key: &str) -> Uuid {
    let digest = ring::digest::digest(&ring::digest::SHA256, key.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest.as_ref()[..16]);
    Uuid::from_bytes(bytes)
}
