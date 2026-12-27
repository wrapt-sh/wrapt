//! Projects as Threads sees them after ADR-0112.
//!
//! A project is the platform's (the registry owns it; its repos are `github_repo` bindings and
//! its skills the skillset of [`super::skillsets`]). What is left here is
//!
//! * the start dialog's list of the caller's projects ([`live_options`]);
//! * `GET /threads/repos[?project=]`, the allow-list discovery administrators bind from.
//!
//! The `/threads/projects` aliases were removed in PJ8e and the legacy Threads project reads and
//! the old project service in PJ8f.

use std::collections::BTreeSet;

use wrapt_core::{Ctx, principal::Role};
use wrapt_db::Tx;
use wrapt_integrations_api::{RepoListOutcome, RepoListQuery};
use wrapt_threads_api::{
    ProjectId, ProjectOption, ProjectRepo, RepoCandidate, RepoOption, RepoPage, RepoSource,
    ThreadsError,
};

use super::scope::from_projects_error;
use super::skillset;
use super::{Service, denied, is_agent, unavailable};

/// The most repos a loop version's legacy machine spec names.
pub(crate) const MAX_REPOS: usize = 10;

/// The largest page of `GET /threads/repos/available`.
pub(crate) const MAX_PAGE: u16 = 200;
/// The default page.
pub(crate) const DEFAULT_PAGE: u16 = 50;

impl Service {
    fn project_admin(&self, cx: &Ctx) -> Result<(), ThreadsError> {
        self.enabled(cx)?;
        if is_agent(cx) {
            return Err(ThreadsError::Forbidden);
        }
        wrapt_authz::require_admin(cx.principal()).map_err(denied)
    }

    /// The bound repos of a project as the old shape lists them, without the allow-list check.
    async fn project_repos_unchecked(
        &self,
        project: wrapt_projects_api::ProjectId,
    ) -> Result<Vec<ProjectRepo>, ThreadsError> {
        let cx = Ctx::system("threads.project_repos", self.deps.clock.clone());
        let bindings = self
            .deps
            .bindings
            .list(&cx, project, Some("github_repo"))
            .await
            .map_err(unavailable)?;
        Ok(bindings
            .into_iter()
            .map(|b| ProjectRepo {
                repo: b.external_id,
                base_branch: b
                    .config
                    .get("base_branch")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("main")
                    .to_owned(),
            })
            .collect())
    }

    /// `GET /threads/repos[?project=]`: the repos administrators may bind (the allow-list, config
    /// order). With `project`, the ones that project already binds are marked with their base
    /// branch (ADR-0112 "GET /threads/repos stays (with ?project=)").
    pub(crate) async fn repos_for(
        &self,
        cx: &Ctx,
        project: Option<&str>,
    ) -> Result<Vec<RepoOption>, ThreadsError> {
        let bound = self.discovery_bound(cx, project).await?;
        Ok(self
            .deps
            .repos
            .iter()
            .map(|repo| {
                let hit = bound.iter().find(|b| &b.repo == repo);
                RepoOption {
                    repo: repo.clone(),
                    bound: hit.is_some(),
                    base_branch: hit.map(|b| b.base_branch.clone()),
                }
            })
            .collect())
    }

    /// Who may discover repositories, and what `project` already binds: a workspace admin
    /// discovers with or without a project; a project admin (THR-FR-154) names the project they
    /// administer. Agents never.
    async fn discovery_bound(
        &self,
        cx: &Ctx,
        project: Option<&str>,
    ) -> Result<Vec<ProjectRepo>, ThreadsError> {
        let key = project.map(str::trim).filter(|p| !p.is_empty());
        if let Err(denied_for_all) = self.project_admin(cx) {
            let Some(key) = key else {
                return Err(denied_for_all);
            };
            self.enabled(cx)?;
            // An admin who reached this branch was refused by `require_admin`: a token scope
            // denied it, and the workspace role must not let it in through a project.
            if is_agent(cx) || matches!(cx.principal().role, Role::Guest | Role::Admin) {
                return Err(denied_for_all);
            }
            let found = self.project_for(cx.principal(), Some(key), false).await?;
            if !self.administers(cx, &found).await? {
                return Err(denied_for_all);
            }
            self.project_repos_unchecked(found.project.id).await
        } else if let Some(key) = key {
            let found = self.project_for(cx.principal(), Some(key), false).await?;
            self.project_repos_unchecked(found.project.id).await
        } else {
            Ok(Vec::new())
        }
    }

    /// `GET /threads/repos/available` (OV4h): a page of the repositories an administrator may
    /// bind, from the GitHub connection when there is one (plus the allow-list entries it
    /// lacks, so nothing that works today vanishes), else from the allow-list. Names sort and
    /// match case-insensitively; `after` is the lower-cased name the page starts after.
    ///
    /// # Errors
    /// As [`repos_for`](Self::repos_for); `Unavailable` when the GitHub read fails.
    pub(crate) async fn repos_available(
        &self,
        cx: &Ctx,
        project: Option<&str>,
        q: Option<&str>,
        after: Option<&str>,
        limit: u16,
    ) -> Result<RepoPage, ThreadsError> {
        let bound = self.discovery_bound(cx, project).await?;
        let limit = usize::from(limit.clamp(1, MAX_PAGE));
        let needle = q
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_lowercase);
        let github = Ctx::system("threads.repos_available", self.deps.clock.clone());
        let listed = self
            .deps
            .github
            .installation_repositories(
                &github,
                &RepoListQuery {
                    q: needle.clone(),
                    after: after.map(str::to_owned),
                    limit: u16::try_from(limit).unwrap_or(MAX_PAGE),
                    refresh: after.is_none() && needle.is_none(),
                },
            )
            .await
            .map_err(unavailable)?;
        let (source, mut items, installation_next) = match listed {
            RepoListOutcome::NotConfigured => (RepoSource::AllowList, Vec::new(), None),
            RepoListOutcome::Listed { items, next, .. } => (
                RepoSource::Github,
                items
                    .into_iter()
                    .map(|r| RepoCandidate {
                        repo: r.full_name,
                        private: Some(r.private),
                        default_branch: Some(r.default_branch),
                        connection_id: Some(r.connection_id.as_uuid()),
                        bound: false,
                        base_branch: None,
                    })
                    .collect::<Vec<_>>(),
                next,
            ),
        };
        // The allow-list entries the installation does not cover, inside the page's range.
        let allow: Vec<String> = self.deps.repos.clone();
        let covered = if source == RepoSource::Github {
            self.deps
                .github
                .covers(&github, &allow)
                .await
                .map_err(unavailable)?
        } else {
            BTreeSet::new()
        };
        let upper = installation_next.as_deref();
        for repo in &allow {
            let lower = repo.to_lowercase();
            let in_range = after.is_none_or(|a| lower.as_str() > a)
                && upper.is_none_or(|u| lower.as_str() <= u)
                && needle.as_ref().is_none_or(|n| lower.contains(n.as_str()));
            let seen =
                covered.contains(repo) || items.iter().any(|i| i.repo.eq_ignore_ascii_case(repo));
            if in_range && !seen {
                items.push(RepoCandidate {
                    repo: repo.clone(),
                    private: None,
                    default_branch: None,
                    connection_id: None,
                    bound: false,
                    base_branch: None,
                });
            }
        }
        items.sort_by_key(|i| i.repo.to_lowercase());
        let more = installation_next.is_some() || items.len() > limit;
        items.truncate(limit);
        let next_cursor_after = more
            .then(|| items.last().map(|i| i.repo.to_lowercase()))
            .flatten();
        for item in &mut items {
            if let Some(hit) = bound
                .iter()
                .find(|b| b.repo.eq_ignore_ascii_case(&item.repo))
            {
                item.bound = true;
                item.base_branch = Some(hit.base_branch.clone());
            }
        }
        Ok(RepoPage {
            source,
            items,
            // The handler wraps this in the opaque cursor.
            next_cursor: next_cursor_after,
        })
    }

    /// Which of `repos` a thread may use: on the allow-list (`[threads] repos`, exact), or
    /// covered by a GitHub installation (OV4h). Used only for the repositories a project binds: an admin or project admin added each of those. Loop machine specs and manual PR links stay on the allow-list. One `covers` call for all of them, and none when
    /// the allow-list already holds every one. Without a GitHub connection `covers` is empty, so
    /// this is the allow-list as it was.
    pub(crate) async fn repos_allowed(
        &self,
        repos: &[&str],
    ) -> Result<BTreeSet<String>, ThreadsError> {
        let mut allowed = BTreeSet::new();
        let mut asked = Vec::new();
        for repo in repos {
            if self.deps.repos.iter().any(|r| r == repo) {
                allowed.insert((*repo).to_owned());
            } else {
                asked.push((*repo).to_owned());
            }
        }
        if !asked.is_empty() {
            let cx = Ctx::system("threads.repo_allowed", self.deps.clock.clone());
            allowed.extend(
                self.deps
                    .github
                    .covers(&cx, &asked)
                    .await
                    .map_err(unavailable)?,
            );
        }
        Ok(allowed)
    }
}

/// The start dialog's projects: the caller's live platform projects where Threads is on, each
/// with the repos a thread in it checks out and its skillset.
pub(crate) async fn live_options(
    service: &Service,
    cx: &Ctx,
    tx: &mut Tx,
    runners: &crate::runner::choice::Snapshot,
    viewer: crate::runner::choice::Viewer,
) -> Result<Vec<ProjectOption>, ThreadsError> {
    let defaults = crate::runner::choice::project_defaults(tx).await?;
    let views = service
        .deps
        .projects
        .list(cx, false)
        .await
        .map_err(from_projects_error)?;
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for view in views {
        let p = view.project;
        if p.archived_at.is_some()
            || view
                .modules_off
                .iter()
                .any(|m| m == wrapt_threads_api::MODULE)
            || !seen.insert(p.id.as_uuid())
        {
            continue;
        }
        let id = p.id.as_uuid();
        let skills = skillset::project_pinned(tx, id).await?;
        let setting = skillset::setting(tx, id).await?;
        out.push(ProjectOption {
            id: ProjectId::from_uuid(id),
            slug: p.slug.clone(),
            name: p.name.clone(),
            description: p.description.clone(),
            repos: service.project_repos_unchecked(p.id).await?,
            skills: skills.into_iter().map(|s| s.name).collect(),
            include_builtins: setting.include_builtins,
            default_runner: defaults.get(&id).and_then(|n| runners.reference(n, viewer)),
        });
    }
    Ok(out)
}
