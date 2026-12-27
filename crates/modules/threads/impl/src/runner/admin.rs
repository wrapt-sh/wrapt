//! The service functions the admin API (OS4b G4) and the tests call: create, change the config
//! of, enable and disable a profile, and set a project's default. Each runs in its own
//! transaction as the platform; authorization, step-up and audit are the HTTP layer's.

use uuid::Uuid;
use wrapt_db::{RetryPolicy, retry_tx};
use wrapt_threads_api::internal::RunnerProfileView;
use wrapt_threads_api::{AllowedFor, ThreadsError};

use super::local;
use super::repo::{self, Draft, ProfileRow};
use super::schema::{cross_thread_of, known_kind, valid_name};
use crate::sandbox::system;
use crate::service::Failure;
use crate::{SCHEMA, ThreadsDeps};

fn view(p: &ProfileRow) -> RunnerProfileView {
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
        epoch: None,
        version: p.version,
    }
}

/// What an admin supplies for a new profile. The `cross_thread` value is derived, never given.
#[derive(Debug, Clone)]
pub struct NewProfile {
    /// The name.
    pub name: String,
    /// `docker` or `k8s`.
    pub kind: String,
    /// Non-secret configuration.
    pub config: serde_json::Value,
    /// Controller-local reference names.
    pub secret_refs: serde_json::Value,
    /// The declared capabilities, when the admin knows them (an announce refreshes them).
    pub capabilities: serde_json::Value,
    /// The identity the config points at, when known.
    pub backend_identity: Option<String>,
    /// Who may name it at thread creation.
    pub allowed_for: AllowedFor,
    /// Create it enabled (checked against the shared-profile invariant).
    pub enabled: bool,
    /// Who created it.
    pub by: Option<Uuid>,
}

/// Creates an explicit profile, replacing an implicit one of the same name only when the
/// backend identity is equal (or nothing references it).
///
/// # Errors
/// `Invalid` for a bad name or kind, `Conflict` for an existing explicit profile or a shared
/// profile enabled without acknowledgement, `RunnerIdentityChanged`.
pub async fn create_profile(
    deps: &ThreadsDeps,
    new: &NewProfile,
) -> Result<RunnerProfileView, ThreadsError> {
    if !valid_name(&new.name) || !known_kind(&new.kind) {
        return Err(crate::service::invalid(
            "/name",
            "A profile name is lowercase letters, digits and dashes; the kind is docker, k8s or host.",
        ));
    }
    if new.kind == "host" && !local::host_allowed(deps, &new.name) {
        return Err(ThreadsError::HostRunnerDisabled);
    }
    let members = repo::human_members(deps).await?;
    let cross = cross_thread_of(&new.kind, &new.capabilities);
    let draft = Draft {
        name: new.name.clone(),
        kind: new.kind.clone(),
        config: new.config.clone(),
        secret_refs: new.secret_refs.clone(),
        capabilities: new.capabilities.clone(),
        backend_identity: new.backend_identity.clone(),
        allowed_for: new.allowed_for.clone(),
        cross_thread: cross.to_owned(),
        // A shared profile is never created enabled on a multi-person instance: enabling is the
        // step that records the acknowledgement.
        enabled: new.enabled && (cross != "shared" || members <= 1),
        by: new.by,
        server_token: None,
    };
    let cx = system(deps);
    let row = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (draft, cx) = (draft.clone(), cx.clone());
        Box::pin(async move { repo::create_explicit(tx, &draft, cx.now()).await })
    })
    .await?;
    Ok(view(&row))
}

/// Replaces a profile's non-secret config; identity-determining keys cannot move while a sandbox
/// references the profile.
///
/// # Errors
/// `NotFound`, `RunnerIdentityChanged`.
pub async fn patch_profile_config(
    deps: &ThreadsDeps,
    name: &str,
    config: &serde_json::Value,
    by: Option<Uuid>,
) -> Result<RunnerProfileView, ThreadsError> {
    let cx = system(deps);
    let (name, config) = (name.to_owned(), config.clone());
    let row = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (name, config, cx) = (name.clone(), config.clone(), cx.clone());
        Box::pin(async move { repo::patch_config(tx, &name, &config, cx.now(), by).await })
    })
    .await?;
    Ok(view(&row))
}

/// Enables or disables a profile. Enabling a `shared` profile on an instance with more than one
/// person needs `acknowledge_by` (the person acknowledging) unless it was acknowledged before.
/// Disabling stops new starts only; sandboxes already pinned keep being served.
///
/// # Errors
/// `NotFound`, `Conflict` when the acknowledgement is missing.
pub async fn set_profile_enabled(
    deps: &ThreadsDeps,
    name: &str,
    enabled: bool,
    acknowledge_by: Option<Uuid>,
) -> Result<RunnerProfileView, ThreadsError> {
    let members = repo::human_members(deps).await?;
    let host_deps = deps.clone();
    let cx = system(deps);
    let name = name.to_owned();
    let row = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (name, cx, host_deps) = (name.clone(), cx.clone(), host_deps.clone());
        Box::pin(async move {
            if enabled
                && repo::get(tx, &name, false)
                    .await?
                    .is_some_and(|r| r.kind == "host" && !local::host_allowed(&host_deps, &r.name))
            {
                return Err(ThreadsError::HostRunnerDisabled.into());
            }
            repo::set_enabled(tx, &name, enabled, acknowledge_by, members, cx.now()).await
        })
    })
    .await?;
    Ok(view(&row))
}

/// Every profile, by name.
///
/// # Errors
/// `Unavailable`.
pub async fn list_profiles(deps: &ThreadsDeps) -> Result<Vec<RunnerProfileView>, ThreadsError> {
    let cx = system(deps);
    let rows = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move { repo::list(tx).await })
    })
    .await?;
    Ok(rows.iter().map(view).collect())
}

/// Sets (`Some`) or clears (`None`) a project's default runner. The profile must exist.
///
/// # Errors
/// `Invalid` for an unknown profile.
pub async fn set_project_default(
    deps: &ThreadsDeps,
    project: Uuid,
    name: Option<&str>,
    by: Option<Uuid>,
) -> Result<(), ThreadsError> {
    let cx = system(deps);
    let name = name.map(str::to_owned);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (name, cx) = (name.clone(), cx.clone());
        Box::pin(async move {
            if let Some(n) = &name
                && repo::get(tx, n, false).await?.is_none()
            {
                return Err(crate::service::invalid("/name", "Unknown runner profile.").into());
            }
            repo::set_project_default(tx, project, name.as_deref(), cx.now(), by).await?;
            Ok::<_, Failure>(())
        })
    })
    .await?;
    Ok(())
}
