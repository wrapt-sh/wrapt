//! The registry as the resolver's [`ProjectDirectory`]: a lookup with no authorization, which
//! `wrapt_projects_api::resolve_project` pairs with the caller's principal.

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_projects_api::{
    ProjectDirectory, ProjectRole, ProjectStatus, ProjectsError, ResolvedProject, UserProjects,
};

use crate::error::sqlx_err;
use crate::repo;
use crate::service::Projects;

#[async_trait]
impl ProjectDirectory for Projects {
    async fn find(&self, key: &str) -> Result<Option<ResolvedProject>, ProjectsError> {
        let cx = Ctx::system("projects.directory", self.clock());
        let mut tx = self.lookup_begin(&cx).await?;
        let mut renamed_from = None;
        let row = if let Ok(id) = key.parse::<Uuid>() {
            repo::project_by_id(&mut tx, id, false)
                .await
                .map_err(sqlx_err)?
        } else {
            match repo::project_by_slug(&mut tx, key)
                .await
                .map_err(sqlx_err)?
            {
                Some(row) => Some(row),
                None => {
                    let old = repo::project_by_old_slug(&mut tx, key)
                        .await
                        .map_err(sqlx_err)?;
                    if old.is_some() {
                        renamed_from = Some(key.to_owned());
                    }
                    old
                }
            }
        };
        tx.rollback().await.map_err(|e| crate::error::db(&e))?;
        Ok(row.map(|row| ResolvedProject {
            project: row.dto(),
            renamed_from,
        }))
    }

    async fn find_many(&self, ids: &[Uuid]) -> Result<Vec<ResolvedProject>, ProjectsError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let cx = Ctx::system("projects.directory", self.clock());
        let mut tx = self.lookup_begin(&cx).await?;
        let rows = repo::projects_by_ids(&mut tx, ids)
            .await
            .map_err(sqlx_err)?;
        tx.rollback().await.map_err(|e| crate::error::db(&e))?;
        Ok(rows
            .into_iter()
            .map(|row| ResolvedProject {
                project: row.dto(),
                renamed_from: None,
            })
            .collect())
    }

    async fn is_project_admin(&self, user: Uuid, project: Uuid) -> Result<bool, ProjectsError> {
        if !self.isolation_on() {
            return Ok(false);
        }
        let cx = Ctx::system("projects.directory", self.clock());
        let mut tx = self.lookup_begin(&cx).await?;
        let members = repo::memberships_of(&mut tx, user)
            .await
            .map_err(sqlx_err)?;
        tx.rollback().await.map_err(|e| crate::error::db(&e))?;
        Ok(members
            .iter()
            .any(|m| m.project_id == project && m.role() == ProjectRole::Admin))
    }

    async fn memberships(&self, user: Uuid) -> Result<UserProjects, ProjectsError> {
        if !self.isolation_on() {
            return Ok(UserProjects::default());
        }
        let cx = Ctx::system("projects.directory", self.clock());
        let mut tx = self.lookup_begin(&cx).await?;
        let members = repo::memberships_of(&mut tx, user)
            .await
            .map_err(sqlx_err)?;
        let ids: Vec<Uuid> = members.iter().map(|m| m.project_id).collect();
        let rows = repo::projects_by_ids(&mut tx, &ids)
            .await
            .map_err(sqlx_err)?;
        tx.rollback().await.map_err(|e| crate::error::db(&e))?;
        let active: std::collections::HashSet<Uuid> = rows
            .into_iter()
            .filter(|row| row.dto().status == ProjectStatus::Active)
            .map(|row| row.id)
            .collect();
        Ok(UserProjects {
            isolation_on: true,
            projects: ids.into_iter().filter(|id| active.contains(id)).collect(),
        })
    }
}
