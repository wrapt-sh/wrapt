//! The managed local runner's one identity move (OV3, plan D6, ADR-0125 section 9 M2).
//!
//! The managed runner's host provider used to be identified by `host:<hostname>`; the desktop
//! installs identify it by the key of its `host_key` file, `host-key:SHA256:<fingerprint>`, so a
//! renamed laptop is still the same runner. The announce cannot carry the move: it precedes the
//! lease and a refused announce is final. So the controller claims the lease under its old
//! identity first and then calls `POST /sandbox/runners/{name}:rebind`, which this module serves.
//!
//! The core accepts it only when all of these hold, checked in one transaction with the profile
//! and the lease row locked:
//!
//! * the profile is the one `threads.local_runner` owns and the setting is on;
//! * the caller is the service account that setting records (never a paired runner's account) and
//!   is bound to the profile;
//! * the lease is held by the named incarnation, fenced, and not expired;
//! * the recorded kind is `host`, the recorded identity equals `from` and starts with `host:`,
//!   and `to` starts with `host-key:`.
//!
//! It writes the new identity and nothing else (the name, the run root, the sandboxes, their
//! resource references and pins stay) and records the security audit action
//! [`ACTION`]. Every other case is `runner_identity_changed` and writes nothing.

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::{RetryPolicy, retry_tx};
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_threads_api::ThreadsError;
use wrapt_threads_api::internal::{RunnerProfileView, RunnerRebind};

use super::local::{self, MANAGED_PROFILE};
use super::{binding, lease, repo};
use crate::sandbox::{InternalError, system};
use crate::service::Failure;
use crate::{SCHEMA, ThreadsDeps};

/// The security audit action of a rebind.
pub const ACTION: &str = "threads.runner.identity_rebound";

const OLD_PREFIX: &str = "host:";
const KEY_PREFIX: &str = "host-key:";

/// `POST /sandbox/runners/{name}:rebind` for the control-plane account `account_name` (id
/// `account_id`); `paired` is true for a paired runner's account, which never rebinds.
///
/// # Errors
/// `RunnerIdentityChanged` for every refusal (nothing is written), `Unavailable`.
pub async fn rebind(
    deps: &ThreadsDeps,
    name: &str,
    body: &RunnerRebind,
    account_name: &str,
    account_id: Uuid,
    paired: bool,
) -> Result<RunnerProfileView, InternalError> {
    let refused = || InternalError::from(ThreadsError::RunnerIdentityChanged);
    if paired
        || name != MANAGED_PROFILE
        || !local::accepts_account(deps, account_id)
        || !body.from.starts_with(OLD_PREFIX)
        || !body.to.starts_with(KEY_PREFIX)
        || body.incarnation.trim().is_empty()
    {
        return Err(refused());
    }
    let cx = system(deps);
    let (name, body, account) = (name.to_owned(), body.clone(), account_name.to_owned());
    let out = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (name, body, account, now) = (name.clone(), body.clone(), account.clone(), cx.now());
        Box::pin(async move {
            // Serialize with the claim and the unpair of this name, then lock the profile row
            // and the lease row, in the order announce and the poll take them.
            binding::lock_name(tx, &name).await?;
            let Some(mut row) = repo::get(tx, &name, true).await? else {
                return Err(ThreadsError::RunnerIdentityChanged.into());
            };
            if row.retired_at.is_some()
                || row.kind != "host"
                || row.backend_identity.as_deref() != Some(body.from.as_str())
                || binding::require_bound(tx, &account, &name).await.is_err()
                || !holds_lease(tx, &name, &body.incarnation, now).await?
            {
                return Err(Failure::from(ThreadsError::RunnerIdentityChanged));
            }
            sqlx::query(
                "UPDATE threads.runner_profile SET backend_identity = $2, updated_at = $3
                 WHERE name = $1",
            )
            .bind(&name)
            .bind(&body.to)
            .bind(now)
            .execute(&mut **tx)
            .await?;
            audit::record(
                tx,
                AuditDraft::new(AuditCategory::Security, ACTION, AuditOutcome::Success)
                    .subject(
                        super::api::subject_ref(&name)?,
                        super::api::subject_id(&name),
                    )
                    .details(json!({"profile": name, "from": body.from, "to": body.to})),
            )
            .await?;
            row.backend_identity = Some(body.to.clone());
            let epoch = lease::epoch_of(tx, &name).await?;
            Ok::<_, Failure>(super::announce::view(&row, epoch))
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    Ok(out)
}

/// Whether `incarnation` holds the profile's lease and it has not expired; the row is locked.
async fn holds_lease(
    tx: &mut wrapt_db::Tx,
    profile: &str,
    incarnation: &str,
    now: Timestamp,
) -> Result<bool, Failure> {
    let row = sqlx::query(
        "SELECT owner_id, fenced, expires_at FROM threads.runner_lease
         WHERE profile = $1 FOR UPDATE",
    )
    .bind(profile)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else { return Ok(false) };
    let owner: String = row.try_get("owner_id")?;
    let fenced: bool = row.try_get("fenced")?;
    let until: Timestamp = row.try_get("expires_at")?;
    Ok(fenced && owner == incarnation && now.as_jiff() < until.as_jiff())
}
