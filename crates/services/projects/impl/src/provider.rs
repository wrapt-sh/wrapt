//! The registry as identity's projects provider (ADR-0112 "Authorization", plan T4).

use std::collections::HashMap;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::ModuleOff;
use wrapt_db::Tx;
use wrapt_identity::{IdentityError, ProjectMemberRole, ProjectsProvider, ProjectsView};
use wrapt_projects_api::{ProjectRole, ProjectsError};

use crate::error::sqlx_err;
use crate::membership::{MembershipError, ProjectsMembership};
use crate::repo;
use crate::service::Projects;

fn role_of(r: ProjectMemberRole) -> ProjectRole {
    match r {
        ProjectMemberRole::Admin => ProjectRole::Admin,
        ProjectMemberRole::Member => ProjectRole::Member,
    }
}

impl Projects {
    /// The projects where none of `modules` is switched off. `None` while projects are not
    /// isolated: then a module is on or off for everybody.
    ///
    /// # Errors
    /// The database cannot be read.
    pub async fn where_on(&self, modules: &[&str]) -> Result<Option<Vec<Uuid>>, ProjectsError> {
        if !self.isolation_on() {
            return Ok(None);
        }
        let cx = wrapt_core::Ctx::system("projects.provider", self.clock());
        let mut tx = self.begin(&cx).await?;
        let all = repo::list_projects(&mut tx).await.map_err(sqlx_err)?;
        let off = repo::all_off(&mut tx).await.map_err(sqlx_err)?;
        tx.rollback().await.map_err(|e| crate::error::db(&e))?;
        let off = self.without_foundations(off);
        let is_on = |id: &Uuid| {
            let mut here = off.iter().filter(|(_, project)| project == id);
            here.all(|(module, _)| !modules.contains(&module.as_str()))
        };
        Ok(Some(all.into_iter().map(|p| p.id).filter(is_on).collect()))
    }
}

impl ProjectsProvider for Projects {
    fn projects_for_many<'a>(
        &'a self,
        users: &'a [UserId],
    ) -> BoxFuture<'a, Result<HashMap<UserId, ProjectsView>, IdentityError>> {
        Box::pin(async move {
            // Isolation off: the principal stays Unscoped and the rest of the view is ignored.
            if !self.isolation_on() {
                return Ok(users
                    .iter()
                    .map(|u| (*u, ProjectsView::default()))
                    .collect());
            }
            let ids: Vec<Uuid> = users.iter().map(UserId::as_uuid).collect();
            let cx = wrapt_core::Ctx::system("projects.provider", self.clock());
            let mut tx = self.begin(&cx).await.map_err(|_| {
                IdentityError::ServiceUnavailable("the projects registry is unavailable")
            })?;
            let pairs = repo::memberships_many(&mut tx, &ids).await?;
            let off = self.without_foundations(repo::all_off(&mut tx).await?);
            tx.rollback().await?;
            // The off pairs of every project: a workspace admin reaches all of them.
            let off: Vec<ModuleOff> = off
                .into_iter()
                .map(|(module, project)| ModuleOff { module, project })
                .collect();
            let mut out: HashMap<UserId, ProjectsView> = users
                .iter()
                .map(|u| {
                    (
                        *u,
                        ProjectsView {
                            isolation_on: true,
                            member_projects: Vec::new(),
                            off: off.clone(),
                        },
                    )
                })
                .collect();
            for (user, project) in pairs {
                if let Some(v) = out.get_mut(&UserId::from_uuid(user)) {
                    v.member_projects.push(project);
                }
            }
            Ok(out)
        })
    }

    fn resolve_slug<'a>(
        &'a self,
        slug: &'a str,
    ) -> BoxFuture<'a, Result<Option<Uuid>, IdentityError>> {
        Box::pin(async move {
            let cx = wrapt_core::Ctx::system("projects.provider", self.clock());
            let mut tx = self.begin(&cx).await.map_err(|_| {
                IdentityError::ServiceUnavailable("the projects registry is unavailable")
            })?;
            let mut found = repo::project_by_slug(&mut tx, slug).await?;
            if found.is_none() {
                found = repo::project_by_old_slug(&mut tx, slug).await?;
            }
            tx.rollback().await?;
            Ok(found.map(|p| p.id))
        })
    }

    fn on_user_created<'a>(
        &'a self,
        tx: &'a mut Tx,
        user: UserId,
        requested: &'a [(Uuid, ProjectMemberRole)],
    ) -> BoxFuture<'a, Result<(), IdentityError>> {
        Box::pin(async move {
            let requested: Vec<(Uuid, ProjectRole)> =
                requested.iter().map(|(p, r)| (*p, role_of(*r))).collect();
            let plan = ProjectsMembership::plan_for_new_user(self.isolation_on(), &requested);
            ProjectsMembership::add_in_tx(tx, user, &plan)
                .await
                .map_err(|e| match e {
                    MembershipError::UnknownProject => {
                        IdentityError::Invalid("the invite names a project that does not exist")
                    }
                    MembershipError::Db(e) => IdentityError::from(e),
                })
        })
    }
}
