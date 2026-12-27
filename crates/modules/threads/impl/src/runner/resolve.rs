//! Which profile a thread's sandbox is pinned to (ADR-0117 section 5).
//!
//! Order: the profile the thread asked for at creation, then the project's default, then the
//! instance default. The instance default is the setting `threads.default_runner`: a name, or
//! the empty string for an explicit "none", which wins. When the setting was never written and
//! an enabled profile named `default` exists, that profile is the instance default, so an
//! upgraded installation keeps starting threads without an initialization write.
//! Nothing resolvable and open (enabled, not draining, not retired) is
//! [`ThreadsError::RunnerUnconfigured`].

use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_threads_api::ThreadsError;

use super::repo;
use super::schema::DEFAULT_PROFILE;
use crate::ThreadsDeps;
use crate::service::Failure;
use crate::settings::DEFAULT_RUNNER;

/// The instance default: `Some(name)` for a chosen one, `None` for none.
pub(crate) async fn instance_default(
    tx: &mut Tx,
    deps: &ThreadsDeps,
) -> Result<Option<String>, Failure> {
    match deps.settings.get(&DEFAULT_RUNNER) {
        Some(name) if name.is_empty() => Ok(None),
        Some(name) => Ok(Some(name)),
        None => Ok(repo::get(tx, DEFAULT_PROFILE, false)
            .await?
            .filter(|p| p.enabled)
            .map(|p| p.name)),
    }
}

/// The project's default runner, when one is set.
pub(crate) async fn project_default(tx: &mut Tx, project: Uuid) -> Result<Option<String>, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT default_runner FROM threads.project_setting WHERE platform_project_id = $1",
    )
    .bind(project)
    .fetch_optional(&mut **tx)
    .await?
    .flatten())
}

/// The name a new sandbox would be given, in resolution order (the thread's own choice, the
/// project's default, the instance default), without asking whether the profile takes new
/// threads (OV4e). Admission uses it so a thread whose runner stopped taking new threads waits
/// with a reason instead of failing.
///
/// # Errors
/// `RunnerUnconfigured` when nothing is chosen.
pub(crate) async fn choose(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    requested: Option<&str>,
    project: Option<Uuid>,
) -> Result<String, Failure> {
    let chosen = match requested.filter(|r| !r.is_empty()) {
        Some(name) => Some(name.to_owned()),
        None => match match project {
            Some(p) => project_default(tx, p).await?,
            None => None,
        } {
            Some(name) => Some(name),
            None => instance_default(tx, deps).await?,
        },
    };
    chosen.ok_or_else(|| ThreadsError::RunnerUnconfigured.into())
}

/// The profile for a new sandbox: [`choose`], and the chosen profile must exist and be
/// [open](repo::ProfileRow::open): enabled, not draining, not retired.
///
/// # Errors
/// `RunnerUnconfigured`.
pub(crate) async fn resolve(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    requested: Option<&str>,
    project: Option<Uuid>,
) -> Result<String, Failure> {
    let name = choose(tx, deps, requested, project).await?;
    match repo::get(tx, &name, false).await? {
        Some(p) if p.open() => Ok(p.name),
        _ => Err(ThreadsError::RunnerUnconfigured.into()),
    }
}
