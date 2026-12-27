//! Meetings' report to the rollout gate (ADR-0112 "Rollout gate", PJ4 plan decision 12).

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_projects_api::ModuleAdoption;

use crate::SCHEMA;
use crate::deps::{LateMeetings, MeetingsDeps};

/// Whether the action items' tasks are created in the meeting's project (plan decision 12). It is
/// true since FU1: `TaskTarget` fills `CreateTask.project` on every path.
pub const TASKS_PROJECT_WIRED: bool = true;

/// Meetings as a [`ModuleAdoption`]: ready when the columns exist, the Tasks seam is wired and no
/// meeting or series is left without a project.
pub struct MeetingsAdoption {
    late: LateMeetings,
}

impl MeetingsAdoption {
    /// The report over the dependencies the composition root fills into `late` (the gate is
    /// registered before the platform handles exist).
    #[must_use]
    pub const fn new(late: LateMeetings) -> Self {
        Self { late }
    }

    fn deps(&self) -> Result<&MeetingsDeps, String> {
        self.late
            .get()
            .ok_or_else(|| "Meetings is not started yet".to_owned())
    }

    fn cx(deps: &MeetingsDeps) -> Ctx {
        Ctx::system("meetings.adoption", deps.clock.clone())
    }
}

#[async_trait]
impl ModuleAdoption for MeetingsAdoption {
    fn module(&self) -> &str {
        wrapt_meetings_api::MODULE
    }

    async fn project_adopted(&self) -> Result<bool, String> {
        if !TASKS_PROJECT_WIRED {
            return Ok(false);
        }
        let deps = self.deps()?;
        let mut tx = Tx::begin(&deps.db, SCHEMA, &Self::cx(deps))
            .await
            .map_err(|e| e.to_string())?;
        let columns: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM information_schema.columns WHERE table_schema = 'meetings' \
             AND column_name = 'project_id' AND table_name IN ('meeting', 'series')",
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        tx.rollback().await.map_err(|e| e.to_string())?;
        Ok(columns == 2)
    }

    async fn count_unscoped(&self) -> Result<i64, String> {
        let deps = self.deps()?;
        let mut tx = Tx::begin(&deps.db, SCHEMA, &Self::cx(deps))
            .await
            .map_err(|e| e.to_string())?;
        let n: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM meetings.meeting WHERE project_id IS NULL) \
                  + (SELECT count(*) FROM meetings.series WHERE project_id IS NULL)",
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        // A meeting whose shared-projects mirror disagrees with its table (PJ4S) is unfinished
        // work too: `meetings.shared_projects_sync` repairs it.
        let drifted = crate::share::drifted(&mut tx)
            .await
            .map_err(|e| e.to_string())?;
        let n = n + drifted;
        tx.rollback().await.map_err(|e| e.to_string())?;
        Ok(n)
    }
}
