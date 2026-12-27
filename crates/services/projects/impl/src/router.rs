//! The registry as the integrations' [`ResourceRouter`]: the reverse lookup of resource bindings.

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_projects_api::{ProjectId, ProjectsError, ResourceRouter};

use crate::error::sqlx_err;
use crate::repo;
use crate::service::Projects;

#[async_trait]
impl ResourceRouter for Projects {
    async fn projects_for(
        &self,
        kind: &str,
        external_id: &str,
    ) -> Result<Vec<ProjectId>, ProjectsError> {
        // Nothing is routed until isolation is on: an event stays unstamped, as before.
        if !self.isolation_on() {
            return Ok(Vec::new());
        }
        let cx = Ctx::system("projects.router", self.clock());
        let mut tx = self.begin(&cx).await?;
        let ids = repo::projects_bound(&mut tx, kind, external_id)
            .await
            .map_err(sqlx_err)?;
        tx.rollback().await.map_err(|e| crate::error::db(&e))?;
        Ok(ids.into_iter().map(ProjectId::from_uuid).collect())
    }
}
