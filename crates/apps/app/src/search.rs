//! Search as a platform service (ADR-0011, plan D14): its migrator, the backfill job and its
//! schedules, and the `GET /api/v1/search` route. The providers themselves come from the module
//! adapters (`AppBuilder::search_provider_with`), and the indexer consumer is added by the
//! wiring, which is the only place that sees both the providers and the consumers.

use wrapt_search::SearchDeps;

use crate::AppBuilder;

/// Registers what search owns.
pub(crate) fn register(app: &mut AppBuilder) {
    app.migrations(wrapt_search::migrator_spec());
    app.job_kind_with(|p| wrapt_search::backfill_job(p.search_providers.clone()));
    app.job_kind_with(|p| wrapt_search::project_sync_job(p.graph.clone()));
    app.schedule(wrapt_search::backfill_missing_schedule())
        .schedule(wrapt_search::backfill_nightly_schedule())
        .schedule(wrapt_search::project_sync_schedule());
    // Phase 2 of an erasure: re-index what the sources redacted (plan D7).
    app.privacy_with(|p| {
        let indexer = p.search_providers.indexer(&p.db);
        wrapt_search::privacy_entry(std::sync::Arc::new(wrapt_search::SearchPrivacy::new(
            indexer,
            p.search_providers.clone(),
        )))
    });
    app.routes_with(|p| {
        let gate = p.plugin_gate.clone();
        wrapt_search::routes_with(
            wrapt_search::Search::new(SearchDeps {
                db: p.db.clone(),
                graph: p.graph.clone(),
                projects: Some(std::sync::Arc::new(p.projects.clone())),
            })
            // The documents of a plugin that is not enabled are left out (ADR-0115 A5).
            .with_hidden_modules(std::sync::Arc::new(move || gate.disabled_modules())),
        )
    });
}

/// The projects directory for the MCP `search.query` tool, which the gateway registry needs
/// before the projects registry is built; the wiring binds the registry once it exists. Until
/// then (and in a build without it) a request that names a project is `unavailable`.
#[derive(Default)]
pub(crate) struct LateProjects(std::sync::OnceLock<wrapt_projects::Projects>);

impl LateProjects {
    pub(crate) fn get(&self) -> Option<&wrapt_projects::Projects> {
        self.0.get()
    }

    pub(crate) fn bind(&self, projects: wrapt_projects::Projects) {
        let _ = self.0.set(projects);
    }
}

#[async_trait::async_trait]
impl wrapt_projects_api::ProjectDirectory for LateProjects {
    async fn find(
        &self,
        key: &str,
    ) -> Result<Option<wrapt_projects_api::ResolvedProject>, wrapt_projects_api::ProjectsError>
    {
        match self.0.get() {
            Some(projects) => projects.find(key).await,
            None => Err(wrapt_projects_api::ProjectsError::Unavailable),
        }
    }

    async fn find_many(
        &self,
        ids: &[uuid::Uuid],
    ) -> Result<Vec<wrapt_projects_api::ResolvedProject>, wrapt_projects_api::ProjectsError> {
        match self.0.get() {
            Some(projects) => projects.find_many(ids).await,
            None => Err(wrapt_projects_api::ProjectsError::Unavailable),
        }
    }
}
