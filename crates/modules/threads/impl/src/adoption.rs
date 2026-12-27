//! Threads' report to the rollout gate (ADR-0112 "Rollout gate"; `:activateIsolation` reads it).
//!
//! * [`project_adopted`](ModuleAdoption::project_adopted) is true when the migrate job has done its
//!   work: the live agent grants of threads and loop runs are bound to their project (the grants
//!   pass writes its marker after the backfills of the same run). The legacy project merge went in
//!   PJ8f and no longer takes part;
//! * [`count_unscoped`](ModuleAdoption::count_unscoped) counts the threads with no platform project
//!   and the module's graph rows with no project; zero once the backfills have run.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_projects_api::ModuleAdoption;

use crate::service::migrate_projects;
use crate::{LateThreads, ThreadsDeps};

struct Adoption {
    late: LateThreads,
}

impl Adoption {
    fn deps(&self) -> Result<&ThreadsDeps, String> {
        self.late
            .get()
            .ok_or_else(|| "threads is not wired yet".to_owned())
    }
}

/// The report over `deps`.
#[must_use]
pub fn module_adoption(deps: ThreadsDeps) -> Arc<dyn ModuleAdoption> {
    let late = LateThreads::new();
    late.set(deps);
    Arc::new(Adoption { late })
}

impl LateThreads {
    /// The report for `AppBuilder::project_adoption`, registered before the platform exists; it
    /// answers "not ready" until [`set`](Self::set) has run.
    #[must_use]
    pub fn adoption(&self) -> Arc<dyn ModuleAdoption> {
        Arc::new(Adoption { late: self.clone() })
    }
}

#[async_trait]
impl ModuleAdoption for Adoption {
    fn module(&self) -> &str {
        wrapt_threads_api::MODULE
    }

    async fn project_adopted(&self) -> Result<bool, String> {
        let deps = self.deps()?;
        crate::grants::grants_bound(deps)
            .await
            .map_err(|e| e.to_string())
    }

    async fn count_unscoped(&self) -> Result<i64, String> {
        let deps = self.deps()?;
        migrate_projects::count_unscoped(deps)
            .await
            .map_err(|e| e.to_string())
    }
}
