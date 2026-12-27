//! The CRM currency guard (ADR-0112 "Currency", PJ6 T5): a project's currency cannot change
//! silently while its pipelines hold priced deals.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::{Ctx, time::Clock};
use wrapt_db::{Db, Tx};
use wrapt_projects_api::{CurrencyGuard, GuardReason};

/// Blocks a currency change while a deal in a pipeline of the project has a price snapshot
/// (`crm.deal_price`) or a value (monthly or one-time), merged, closed and deleted deals included.
pub struct CrmCurrencyGuard {
    db: Db,
    clock: Arc<dyn Clock>,
}

impl CrmCurrencyGuard {
    /// The guard over the module's database handle.
    #[must_use]
    pub fn new(db: Db, clock: Arc<dyn Clock>) -> Self {
        Self { db, clock }
    }
}

/// The pipeline's project.
const IN_PROJECT: &str = "p.project_id = $1";

#[async_trait]
impl CurrencyGuard for CrmCurrencyGuard {
    fn module(&self) -> &str {
        wrapt_crm_api::MODULE
    }

    async fn blocks_change(&self, project: Uuid) -> Result<Option<GuardReason>, String> {
        let cx = Ctx::system("crm.currency_guard", Arc::clone(&self.clock));
        let mut tx = Tx::begin(&self.db, crate::SCHEMA, &cx)
            .await
            .map_err(|e| e.to_string())?;
        let sql = format!(
            "SELECT \
               (SELECT count(DISTINCT dp.deal_id) FROM crm.deal_price dp \
                 JOIN crm.deal d ON d.id = dp.deal_id \
                 JOIN crm.pipeline p ON p.id = d.pipeline_id WHERE {IN_PROJECT}), \
               (SELECT count(*) FROM crm.deal d JOIN crm.pipeline p ON p.id = d.pipeline_id \
                 WHERE (d.value_cents IS NOT NULL OR d.value_one_time_cents IS NOT NULL) \
                 AND {IN_PROJECT})"
        );
        let (priced, valued): (i64, i64) = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(project)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        tx.rollback().await.map_err(|e| e.to_string())?;
        if priced + valued == 0 {
            return Ok(None);
        }
        Ok(Some(GuardReason {
            module: wrapt_crm_api::MODULE.to_owned(),
            detail: format!("{priced} priced deals, {valued} deals with a value"),
        }))
    }
}
