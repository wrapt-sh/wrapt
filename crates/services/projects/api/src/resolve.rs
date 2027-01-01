//! The `project` parameter convention (ADR-0112 "Creating and listing", ADR-0004 amendment).
//!
//! A list, a create or a project-local name takes `?project=<slug or id>` (a body carries
//! `project`). [`resolve_project`] turns it, with the caller's principal, into the project the
//! request works in:
//!
//! * the parameter wins; a blank one counts as absent;
//! * absent: the caller's only project (a `prj:` token or an agent bound to a thread or loop has
//!   exactly one); while isolation is off (`ProjectSet::Unscoped`) that is the Default project, so
//!   nothing changes for anyone; otherwise `422 project.required`;
//! * unknown or not reachable by the caller: the same `404` (a project is never confirmed to
//!   someone who cannot see it);
//! * the module is off in the project: `404 project.module_disabled`;
//! * a write to an archived project: `409 project.archived`;
//! * `project=all` is for lists ([`resolve_project_or_all`]), never for a write.
//!
//! Module packages call these from their handlers with their own module id; the directory is the
//! registry's [`ProjectDirectory`], handed to them in their deps. The `ProjectParam` extractor in
//! `wrapt-http` reads the query parameter.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use wrapt_core::FieldError;
use wrapt_core::principal::{Principal, ProjectSet};

use crate::DEFAULT_PROJECT_ID;
use crate::dto::{ProjectStatus, ResolvedProject};
use crate::error::ProjectsError;

/// The value of `project` that asks for every project the caller can see.
pub const ALL: &str = "all";

/// Looks a project up by slug or id, following old slugs, without authorizing: the resolver
/// applies the caller's rules. Implemented by the registry.
#[wrapt_core::contract(remote = "projects")]
#[async_trait]
pub trait ProjectDirectory: Send + Sync {
    /// The project named by `key` (a slug, an old slug or a UUID), `None` when there is none.
    ///
    /// # Errors
    /// `Unavailable` or `Internal` when the registry cannot answer.
    async fn find(&self, key: &str) -> Result<Option<ResolvedProject>, ProjectsError>;

    /// The projects with these ids, in one lookup (ids that name no project are absent, and the
    /// order is unspecified). The default asks [`find`](Self::find) once per id; the registry
    /// overrides it with a single query so a batch of rows costs one lookup, not one per row.
    ///
    /// # Errors
    /// `Unavailable` or `Internal` when the registry cannot answer.
    async fn find_many(&self, ids: &[uuid::Uuid]) -> Result<Vec<ResolvedProject>, ProjectsError> {
        let mut found = Vec::with_capacity(ids.len());
        for id in ids {
            found.extend(self.find(&id.to_string()).await?);
        }
        Ok(found)
    }

    /// The projects `user` belongs to, for a background job that has no request to name one (a
    /// Granola import, a calendar sync). The default answers "isolation off, no memberships",
    /// which callers read as the Default project; the registry overrides it.
    ///
    /// # Errors
    /// `Unavailable` or `Internal` when the registry cannot answer.
    async fn memberships(&self, _user: uuid::Uuid) -> Result<UserProjects, ProjectsError> {
        Ok(UserProjects::default())
    }

    /// Whether `user` is an admin (not just a member) of `project`, for a module rule that lets a
    /// project admin act on a record shared into their project (PJ4S: unsharing a meeting). The
    /// default answers `false`; the registry overrides it.
    ///
    /// # Errors
    /// `Unavailable` or `Internal` when the registry cannot answer.
    async fn is_project_admin(
        &self,
        _user: uuid::Uuid,
        _project: uuid::Uuid,
    ) -> Result<bool, ProjectsError> {
        Ok(false)
    }
}

/// The projects one person belongs to (see [`ProjectDirectory::memberships`]).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UserProjects {
    /// Whether `projects.isolation` is on. While it is off nobody is scoped and every background
    /// insert goes to the Default project.
    pub isolation_on: bool,
    /// The ids of the active (not archived) projects the person is a member of, earliest
    /// membership first.
    pub projects: Vec<uuid::Uuid>,
}

/// What a list call resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectChoice {
    /// One project.
    One(Box<ResolvedProject>),
    /// `project=all`: every project the caller can see (rows carry their project).
    All,
}

fn clean(param: Option<&str>) -> Option<&str> {
    param.map(str::trim).filter(|p| !p.is_empty())
}

fn all_not_allowed(message: &str) -> ProjectsError {
    ProjectsError::Invalid(vec![FieldError::new(
        "/project",
        "project.all_not_allowed",
        message,
    )])
}

/// Resolves the project of a request that works in exactly one: a create, a write, a read of a
/// project-local name.
///
/// `module` is the caller's module id (the manifest id); `write` is true for a request that
/// changes data.
///
/// # Errors
/// `Required` (no project and no default), `NotFound` (unknown or not reachable),
/// `ModuleDisabled`, `Archived` (a write), `Invalid` (`project=all`), or the directory's own
/// failure.
pub async fn resolve_project(
    directory: &dyn ProjectDirectory,
    principal: &Principal,
    param: Option<&str>,
    module: &str,
    write: bool,
) -> Result<ResolvedProject, ProjectsError> {
    if clean(param) == Some(ALL) {
        return Err(all_not_allowed(
            "this request works in one project; name its slug or id",
        ));
    }
    one(directory, principal, clean(param), module, write).await
}

/// As [`resolve_project`] for a list: `project=all` is accepted for a read.
///
/// # Errors
/// As [`resolve_project`]; `project=all` on a write is `Invalid`.
pub async fn resolve_project_or_all(
    directory: &dyn ProjectDirectory,
    principal: &Principal,
    param: Option<&str>,
    module: &str,
    write: bool,
) -> Result<ProjectChoice, ProjectsError> {
    if clean(param) == Some(ALL) {
        if write {
            return Err(all_not_allowed("a write works in one project"));
        }
        return Ok(ProjectChoice::All);
    }
    one(directory, principal, clean(param), module, write)
        .await
        .map(|r| ProjectChoice::One(Box::new(r)))
}

async fn one(
    directory: &dyn ProjectDirectory,
    principal: &Principal,
    param: Option<&str>,
    module: &str,
    write: bool,
) -> Result<ResolvedProject, ProjectsError> {
    let key = match param {
        Some(key) => key.to_owned(),
        None => match &principal.projects {
            ProjectSet::Unscoped => DEFAULT_PROJECT_ID.to_string(),
            ProjectSet::List(ids) if ids.len() == 1 => ids[0].to_string(),
            ProjectSet::List(_) | ProjectSet::All => return Err(ProjectsError::Required),
        },
    };
    let resolved = directory.find(&key).await?.ok_or(ProjectsError::NotFound)?;
    let id = resolved.project.id.as_uuid();
    if !principal.projects.contains(id) {
        return Err(ProjectsError::NotFound);
    }
    if principal
        .modules_off
        .iter()
        .any(|off| off.project == id && off.module == module)
    {
        return Err(ProjectsError::ModuleDisabled);
    }
    if write && resolved.project.status == ProjectStatus::Archived {
        return Err(ProjectsError::Archived);
    }
    Ok(resolved)
}
