//! The rollout gate's report of Campaigns (ADR-0112 "Rollout gate", PJ6 T2): adopted when every root
//! carries its `project_id` column and no row or graph entity of the module has a null project.

use std::sync::Arc;

use async_trait::async_trait;
use sqlx::query_scalar;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_db::{Db, Tx};
use wrapt_graph::Graph;
use wrapt_projects_api::ModuleAdoption;

use crate::SCHEMA;
use crate::backfill::{CampaignsProjectBackfill, ROOTS};

/// Reports `campaigns` to `:activateIsolation`. Cheap to clone.
#[derive(Clone)]
pub struct CampaignsAdoption {
    db: Db,
    backfill: CampaignsProjectBackfill,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for CampaignsAdoption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CampaignsAdoption").finish_non_exhaustive()
    }
}

impl CampaignsAdoption {
    /// A report over `db` and `graph`.
    #[must_use]
    pub fn new(db: Db, graph: Graph, clock: Arc<dyn Clock>) -> Self {
        Self {
            backfill: CampaignsProjectBackfill::new(db.clone(), graph),
            db,
            clock,
        }
    }

    fn cx(&self) -> Ctx {
        Ctx::system("campaigns.adoption", self.clock.clone())
    }
}

#[async_trait]
impl ModuleAdoption for CampaignsAdoption {
    fn module(&self) -> &str {
        crate::MODULE
    }

    async fn project_adopted(&self) -> Result<bool, String> {
        let cx = self.cx();
        // fence-ok: a read.
        let mut tx = Tx::begin(&self.db, SCHEMA, &cx)
            .await
            .map_err(|e| e.to_string())?;
        let roots: Vec<String> = ROOTS.iter().map(|t| (*t).to_owned()).collect();
        let columns: i64 = query_scalar(
            "SELECT count(*) FROM information_schema.columns WHERE table_schema = $1 \
             AND column_name = 'project_id' AND table_name = ANY($2)",
        )
        .bind(SCHEMA.name())
        .bind(&roots)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        let _ = tx.rollback().await;
        if usize::try_from(columns).ok() != Some(ROOTS.len()) {
            return Ok(false);
        }
        Ok(self.count_unscoped().await? == 0)
    }

    async fn count_unscoped(&self) -> Result<i64, String> {
        let cx = self.cx();
        Ok(self.backfill.count_rows(&cx).await? + self.backfill.count_entities(&cx).await?)
    }
}
