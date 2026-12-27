//! The project a proposal lands in (ADR-0112, Projects FU2).
//!
//! * an update takes its target's project (a null reads as the first project);
//! * a creation takes the project its kind declares (`ApplyHandler::destination_project`, for a
//!   payload or parent that fixes it), else the one named (`ProposalDraft.project`), else the
//!   grant's bound project, else the caller's own: [`wrapt_projects_api::resolve_project`];
//! * a draft that names another project than the target's, the declaration or the grant is
//!   refused (`422 project.mismatch`).
//!
//! While isolation is off (`ProjectSet::Unscoped`) and no project is named nothing is looked up:
//! the first project is the answer, so nothing changes for anyone.

use crate::{ShellDeps, inbox::internal};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ProjectsError, resolve_project};
use wrapt_shell_api::ShellError;

/// Maps a registry failure to the shell's.
pub(crate) fn from_projects(error: ProjectsError) -> ShellError {
    match error {
        ProjectsError::NotFound => ShellError::NotFound,
        ProjectsError::Required => ShellError::ProjectRequired,
        ProjectsError::ModuleDisabled => ShellError::ProjectModuleDisabled,
        ProjectsError::Archived => ShellError::ProjectArchived,
        ProjectsError::Invalid(errors) => ShellError::Invalid(
            errors
                .first()
                .map_or_else(|| "invalid project".to_owned(), |e| e.message.clone()),
        ),
        other => {
            tracing::error!(error=%other,"project lookup failed");
            ShellError::Unavailable("projects".into())
        }
    }
}

pub(crate) fn mismatch() -> ShellError {
    ShellError::Invalid("project.mismatch: the named project is not the proposal's project".into())
}

/// What decides the project of one proposal.
pub(crate) struct Inputs<'a> {
    pub module: &'a str,
    /// `ProposalDraft.project`.
    pub named: Option<&'a str>,
    /// The target's project, with a null read as the first project (`None`: a creation).
    pub target: Option<Uuid>,
    /// The kind's declared destination (a creation).
    pub declared: Option<Uuid>,
}

fn clean(text: Option<&str>) -> Option<&str> {
    text.map(str::trim).filter(|t| !t.is_empty())
}

/// The project the proposal is stored in.
pub(crate) async fn resolve(
    deps: &ShellDeps,
    cx: &Ctx,
    input: &Inputs<'_>,
) -> Result<Uuid, ShellError> {
    let principal = cx.principal();
    let named = clean(input.named);
    let bound = principal.agent.as_ref().and_then(|a| a.project);
    // A name is looked up first: an unknown or unreachable project is a 404 whatever else holds.
    let named_id = match named {
        Some(name) => Some(
            resolve_project(
                &*deps.projects,
                principal,
                Some(name),
                input.module,
                input.target.is_none() && input.declared.is_none(),
            )
            .await
            .map_err(from_projects)?
            .project
            .id
            .as_uuid(),
        ),
        None => None,
    };
    let chosen = if let Some(target) = input.target {
        target
    } else if let Some(declared) = input.declared {
        declared
    } else if let Some(id) = named_id {
        id
    } else if let Some(bound) = bound {
        resolve_project(
            &*deps.projects,
            principal,
            Some(&bound.to_string()),
            input.module,
            true,
        )
        .await
        .map_err(from_projects)?
        .project
        .id
        .as_uuid()
    } else if !principal.projects.is_scoped() || principal.is_system() {
        DEFAULT_PROJECT_ID
    } else {
        resolve_project(&*deps.projects, principal, None, input.module, true)
            .await
            .map_err(from_projects)?
            .project
            .id
            .as_uuid()
    };
    if named_id.is_some_and(|n| n != chosen) || bound.is_some_and(|b| b != chosen) {
        return Err(mismatch());
    }
    Ok(chosen)
}

/// The project events and Inbox items of a proposal carry: the target's current project when it
/// has a target (a moved target takes its proposals' events with it), else the stored column.
pub(crate) async fn current(
    deps: &ShellDeps,
    tx: &mut wrapt_db::Tx,
    row: &super::repo::Row,
) -> Result<Option<Uuid>, ShellError> {
    if let Some(target) = row.target_id {
        let projects = deps
            .graph
            .projects_of(tx, &[target])
            .await
            .map_err(internal)?;
        if let Some(Some(project)) = projects.get(&target) {
            return Ok(Some(*project));
        }
    }
    Ok(row.project_id)
}
