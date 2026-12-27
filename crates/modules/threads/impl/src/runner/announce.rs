//! A control plane announces the provider behind a profile (ADR-0117 section 5).
//!
//! * No row: the core inserts the implicit profile, enabled when [`ProfileRow::enable_allowed`]
//!   holds. A shared profile on an instance with several people is created enabled only when
//!   sandboxes already reference it (grandfathered, flagged `acknowledgement_missing`);
//!   otherwise it is created disabled.
//! * A row without a recorded identity (an installation upgraded with sandboxes, or an explicit
//!   profile created before any announce) records it.
//! * A recorded identity that differs from the announced one is refused with
//!   `runner_identity_changed`, except on an unreferenced implicit profile, which is rewritten.

use wrapt_core::Ctx;
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_threads_api::ThreadsError;
use wrapt_threads_api::internal::{RunnerAnnounce, RunnerProfileView};

use super::lease;
use super::repo::{self, ProfileRow};
use super::schema::{cross_thread_of, known_kind, valid_name};
use crate::sandbox::{InternalError, system};
use crate::service::Failure;
use crate::{SCHEMA, ThreadsDeps};

pub(super) fn view(p: &ProfileRow, epoch: Option<u64>) -> RunnerProfileView {
    RunnerProfileView {
        name: p.name.clone(),
        kind: p.kind.clone(),
        config: p.config.clone(),
        secret_refs: p.secret_refs.clone(),
        capabilities: p.capabilities.clone(),
        backend_identity: p.backend_identity.clone(),
        enabled: p.enabled,
        implicit: p.implicit,
        cross_thread: p.cross_thread.clone(),
        acknowledgement_missing: p.acknowledgement_missing,
        epoch,
        version: p.version,
    }
}

/// `POST /sandbox/runners/{name}:announce`.
///
/// # Errors
/// `InvalidRequest` for a bad name or an unknown kind, `RunnerIdentityChanged`, `Unavailable`.
pub async fn announce(
    deps: &ThreadsDeps,
    name: &str,
    body: &RunnerAnnounce,
) -> Result<RunnerProfileView, InternalError> {
    announce_checked(deps, name, body, None).await
}

/// [`announce`] for the control-plane service account `account`: the account must be bound to
/// the profile, or claim it (a profile with no live lease, see [`super::binding`]). An announce
/// never claims another controller's live profile.
///
/// # Errors
/// As [`announce`], and `Forbidden`.
pub async fn announce_as(
    deps: &ThreadsDeps,
    name: &str,
    body: &RunnerAnnounce,
    account: &str,
) -> Result<RunnerProfileView, InternalError> {
    announce_checked(deps, name, body, Some((account, true))).await
}

/// [`announce_as`] with the claim decision: `may_claim` is false for a **paired** runner's
/// account (OV4b, plan D6), which never claims an unbound profile and may announce only kind
/// `docker` or `k8s` (`paired_host_refused` for `host`, `paired_kind_refused` for any other), checked
/// before the host switch.
///
/// # Errors
/// As [`announce_as`], `RunnerNotBound`, `PairedHostRefused`, `PairedKindRefused`.
pub async fn announce_for(
    deps: &ThreadsDeps,
    name: &str,
    body: &RunnerAnnounce,
    account: &str,
    may_claim: bool,
) -> Result<RunnerProfileView, InternalError> {
    announce_checked(deps, name, body, Some((account, may_claim))).await
}

async fn announce_checked(
    deps: &ThreadsDeps,
    name: &str,
    body: &RunnerAnnounce,
    account: Option<(&str, bool)>,
) -> Result<RunnerProfileView, InternalError> {
    if account.is_some_and(|(_, may_claim)| !may_claim) {
        match body.kind.as_str() {
            // `k8s` is a cluster agent's (OV4d D6); the profile's own kind decides below: a
            // profile that is not `k8s` meets `runner_identity_changed`.
            "docker" | "k8s" => {}
            "host" => return Err(ThreadsError::PairedHostRefused.into()),
            _ => return Err(ThreadsError::PairedKindRefused.into()),
        }
    }
    if !valid_name(name) || !known_kind(&body.kind) || body.backend_identity.trim().is_empty() {
        return Err(InternalError::new(
            wrapt_threads_api::internal::InternalErrorCode::InvalidRequest,
            "a profile name, a kind this release serves (docker, k8s, host) and a backend identity are required",
        ));
    }
    if body.kind == "host" && !super::local::host_allowed(deps, name) {
        // The server's configuration file is the only switch (OS4d, prohibition 1); the control
        // plane reads it too and refuses every claim, so a refused announce changes nothing.
        return Err(InternalError::new(
            wrapt_threads_api::internal::InternalErrorCode::InvalidRequest,
            "host_runner_disabled: the host runner is not enabled in the server configuration file",
        ));
    }
    let members = repo::human_members(deps).await?;
    let cx = system(deps);
    let (name, body, account) = (
        name.to_owned(),
        body.clone(),
        account.map(|(a, m)| (a.to_owned(), m)),
    );
    let out = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (name, body, cx, account) = (name.clone(), body.clone(), cx.clone(), account.clone());
        Box::pin(async move {
            if let Some((account, may_claim)) = &account {
                super::binding::authorize_claiming(tx, account, &name, None, *may_claim, cx.now())
                    .await?;
            }
            apply(tx, &cx, &name, &body, members).await
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    Ok(out)
}

async fn apply(
    tx: &mut Tx,
    cx: &Ctx,
    name: &str,
    body: &RunnerAnnounce,
    members: u64,
) -> Result<RunnerProfileView, Failure> {
    let now = cx.now();
    let cross = cross_thread_of(&body.kind, &body.capabilities);
    let referenced = repo::referenced(tx, name).await?;
    let found = repo::get(tx, name, true).await?;
    match found {
        None => {
            let mut draft = ProfileRow {
                name: name.to_owned(),
                kind: body.kind.clone(),
                config: serde_json::json!({}),
                secret_refs: serde_json::json!({}),
                capabilities: body.capabilities.clone(),
                backend_identity: Some(body.backend_identity.clone()),
                enabled: true,
                implicit: true,
                allowed_for: wrapt_threads_api::AllowedFor::default(),
                cross_thread: cross.to_owned(),
                acknowledgement_missing: false,
                acknowledged_at: None,
                acknowledged_by: None,
                version: 1,
                updated_at: now,
                updated_by: None,
                draining_since: None,
                retired_at: None,
                retired_accounts: Vec::new(),
                accounts_signed_out_at: None,
            };
            if !draft.enable_allowed(members) {
                if referenced {
                    draft.acknowledgement_missing = true;
                } else {
                    draft.enabled = false;
                }
            }
            sqlx::query(
                "INSERT INTO threads.runner_profile
                    (name, kind, capabilities, backend_identity, enabled, implicit, cross_thread,
                     acknowledgement_missing, created_at, updated_at)
                 VALUES ($1, $2, $3, $4, $5, true, $6, $7, $8, $8)",
            )
            .bind(name)
            .bind(&draft.kind)
            .bind(&draft.capabilities)
            .bind(&draft.backend_identity)
            .bind(draft.enabled)
            .bind(&draft.cross_thread)
            .bind(draft.acknowledgement_missing)
            .bind(now)
            .execute(&mut **tx)
            .await?;
            let epoch = lease::epoch_of(tx, name).await?;
            Ok(view(&draft, epoch))
        }
        Some(row) if row.retired_at.is_some() => Err(ThreadsError::RunnerRetired.into()),
        Some(mut row) => {
            let known = row.kind != "unannounced";
            if known && row.kind != body.kind {
                return Err(ThreadsError::RunnerIdentityChanged.into());
            }
            if row
                .backend_identity
                .as_ref()
                .is_some_and(|old| *old != body.backend_identity)
                && (!row.implicit || referenced)
            {
                return Err(ThreadsError::RunnerIdentityChanged.into());
            }
            row.kind.clone_from(&body.kind);
            row.capabilities.clone_from(&body.capabilities);
            row.cross_thread = cross.to_owned();
            row.backend_identity = Some(body.backend_identity.clone());
            if row.implicit && !row.enable_allowed(members) && row.enabled {
                if referenced {
                    row.acknowledgement_missing = true;
                } else {
                    row.enabled = false;
                }
            }
            sqlx::query(
                "UPDATE threads.runner_profile SET kind = $2, capabilities = $3, cross_thread = $4,
                    backend_identity = $5, enabled = $6, acknowledgement_missing = $7,
                    updated_at = $8 WHERE name = $1",
            )
            .bind(name)
            .bind(&row.kind)
            .bind(&row.capabilities)
            .bind(&row.cross_thread)
            .bind(&row.backend_identity)
            .bind(row.enabled)
            .bind(row.acknowledgement_missing)
            .bind(now)
            .execute(&mut **tx)
            .await?;
            let epoch = lease::epoch_of(tx, name).await?;
            Ok(view(&row, epoch))
        }
    }
}

/// `GET /sandbox/runners/{name}`: the profile and its current lease epoch.
///
/// # Errors
/// `NotFound`, `RunnerRetired`, `Unavailable`.
pub async fn profile_view(
    deps: &ThreadsDeps,
    name: &str,
) -> Result<RunnerProfileView, InternalError> {
    let cx = system(deps);
    let name = name.to_owned();
    let out = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let name = name.clone();
        Box::pin(async move {
            let row = repo::get(tx, &name, false)
                .await?
                .ok_or(ThreadsError::NotFound)?;
            if row.retired_at.is_some() {
                return Err(ThreadsError::RunnerRetired.into());
            }
            let epoch = lease::epoch_of(tx, &name).await?;
            Ok::<_, Failure>(view(&row, epoch))
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    Ok(out)
}
