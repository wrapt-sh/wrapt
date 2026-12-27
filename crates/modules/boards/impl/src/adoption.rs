//! Boards' report to the rollout gate (ADR-0112 "Rollout gate"; `:activateIsolation` reads it).
//!
//! * [`project_adopted`](ModuleAdoption::project_adopted) is true when the backfills have
//!   finished: no board, folder or board graph entity is left without a project;
//! * [`count_unscoped`](ModuleAdoption::count_unscoped) counts those rows; zero once the backfills
//!   have run.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use wrapt_projects_api::ModuleAdoption;

use crate::{BoardsDeps, migrate_projects};

/// The report over deps that are bound after the platform exists.
#[derive(Clone, Default)]
pub struct LateAdoption(Arc<OnceLock<BoardsDeps>>);

impl LateAdoption {
    /// An unbound handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the deps; the first binding wins.
    pub fn bind(&self, deps: BoardsDeps) {
        let _ = self.0.set(deps);
    }

    /// The report for `AppBuilder::project_adoption`, registered before the platform exists; it
    /// answers "not ready" until [`bind`](Self::bind) has run.
    #[must_use]
    pub fn report(&self) -> Arc<dyn ModuleAdoption> {
        Arc::new(Adoption { late: self.clone() })
    }
}

struct Adoption {
    late: LateAdoption,
}

impl Adoption {
    fn deps(&self) -> Result<&BoardsDeps, String> {
        self.late
            .0
            .get()
            .ok_or_else(|| "boards is not wired yet".to_owned())
    }
}

/// The report over `deps`.
#[must_use]
pub fn module_adoption(deps: BoardsDeps) -> Arc<dyn ModuleAdoption> {
    let late = LateAdoption::new();
    late.bind(deps);
    late.report()
}

#[async_trait]
impl ModuleAdoption for Adoption {
    fn module(&self) -> &str {
        wrapt_boards_api::MODULE
    }

    async fn project_adopted(&self) -> Result<bool, String> {
        Ok(self.count_unscoped().await? == 0)
    }

    async fn count_unscoped(&self) -> Result<i64, String> {
        migrate_projects::count_unscoped(self.deps()?)
            .await
            .map_err(|e| e.to_string())
    }
}
