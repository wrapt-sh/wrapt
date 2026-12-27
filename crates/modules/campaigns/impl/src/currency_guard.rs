//! The Campaigns currency guard (ADR-0112 "Currency", PJ6 T5): a project's currency cannot
//! change silently while its campaigns hold amounts.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::{Ctx, time::Clock};
use wrapt_db::{Db, Tx};
use wrapt_projects_api::{CurrencyGuard, GuardReason};

/// Blocks a currency change while the project's campaigns, closed and soft-deleted ones included,
/// hold budgets, spend entries, partner fees or value given.
pub struct CampaignsCurrencyGuard {
    db: Db,
    clock: Arc<dyn Clock>,
}

impl CampaignsCurrencyGuard {
    /// The guard over the module's database handle.
    #[must_use]
    pub fn new(db: Db, clock: Arc<dyn Clock>) -> Self {
        Self { db, clock }
    }
}

/// `campaign.project_id` is the project.
const IN_PROJECT: &str = "c.project_id = $1";

#[async_trait]
impl CurrencyGuard for CampaignsCurrencyGuard {
    fn module(&self) -> &str {
        wrapt_campaigns_api::MODULE
    }

    async fn blocks_change(&self, project: Uuid) -> Result<Option<GuardReason>, String> {
        let cx = Ctx::system("campaigns.currency_guard", Arc::clone(&self.clock));
        // fence-ok: a read; the guard keeps blocking while a failed purge leaves rows behind.
        let mut tx = Tx::begin(&self.db, crate::SCHEMA, &cx)
            .await
            .map_err(|e| e.to_string())?;
        let sql = format!(
            "SELECT \
               (SELECT count(*) FROM campaigns.campaign c \
                 WHERE c.budget_planned_minor IS NOT NULL AND {IN_PROJECT}), \
               (SELECT count(*) FROM campaigns.spend_entry s \
                 JOIN campaigns.campaign c ON c.id = s.campaign_id WHERE {IN_PROJECT}), \
               (SELECT count(*) FROM campaigns.partner p \
                 JOIN campaigns.campaign c ON c.id = p.campaign_id \
                 WHERE (p.fee_minor IS NOT NULL OR p.value_given_minor IS NOT NULL) AND {IN_PROJECT})"
        );
        let counts: (i64, i64, i64) = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(project)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        tx.rollback().await.map_err(|e| e.to_string())?;
        let (budgets, spend, partners) = counts;
        if budgets + spend + partners == 0 {
            return Ok(None);
        }
        Ok(Some(GuardReason {
            module: wrapt_campaigns_api::MODULE.to_owned(),
            detail: format!(
                "{budgets} planned budgets, {spend} spend entries, {partners} partners with a fee or value given"
            ),
        }))
    }
}
