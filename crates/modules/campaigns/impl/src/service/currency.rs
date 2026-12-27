//! The company currency (CM7a, ADR-0107 as amended; ADR-0112, PJ6 B1 and B3): the project's
//! currency from the registry, the admin's list of rows still in another currency, the change
//! (forwarded to the registry, so its guards apply) and the narrow correction of closed
//! campaigns. No amount is ever converted.

use uuid::Uuid;
use wrapt_campaigns_api::{
    CampaignChangeCurrency, CampaignCurrency, CampaignOtherCurrencyBudget,
    CampaignOtherCurrencyRows, CampaignOtherCurrencySpend, CampaignPatch, CampaignsError, Money,
};
use wrapt_core::Ctx;

use super::{Failure, Service, invalid, is_admin, unavailable};
use crate::repo::{self, CampaignRow};
use crate::settings::is_currency_code;

/// At most this many rows of each kind are listed to an administrator.
const LIST_LIMIT: i64 = 200;

impl Service {
    /// Whether a closed campaign may take `patch`: an administrator correcting a budget that is
    /// not in the company currency, and nothing else (plan CM7a, D1).
    pub(crate) async fn budget_alignment(
        &self,
        cx: &Ctx,
        row: &CampaignRow,
        patch: &CampaignPatch,
    ) -> Result<bool, CampaignsError> {
        let only_budget = *patch
            == CampaignPatch {
                budget_planned: patch.budget_planned.clone(),
                ..CampaignPatch::default()
            };
        if !(is_admin(cx) && only_budget && patch.budget_planned.is_some()) {
            return Ok(false);
        }
        let company = self.company_currency(row.guard().project).await?;
        Ok(row.budget_currency.as_deref().is_some_and(|c| c != company))
    }

    pub(crate) async fn currency_in(
        &self,
        cx: &Ctx,
        preview: Option<String>,
    ) -> Result<CampaignCurrency, Failure> {
        self.enabled(cx)?;
        if let Some(p) = &preview
            && !is_currency_code(p)
        {
            return Err(invalid(
                "/currency",
                "The currency is three capital letters, such as USD.",
            )
            .into());
        }
        let project = self.project(cx, false).await?;
        let currency = self.company_currency(Some(project)).await?;
        let other_currency_rows = if is_admin(cx) {
            Some(
                self.other_rows(cx, project, preview.as_deref().unwrap_or(&currency))
                    .await?,
            )
        } else {
            None
        };
        Ok(CampaignCurrency {
            currency,
            other_currency_rows,
        })
    }

    async fn other_rows(
        &self,
        cx: &Ctx,
        project: Uuid,
        currency: &str,
    ) -> Result<CampaignOtherCurrencyRows, Failure> {
        let mut tx = self.begin_read(cx).await?;
        let budgets =
            repo::foreign_budgets(&mut tx, cx.principal(), project, currency, LIST_LIMIT + 1)
                .await?;
        let spend =
            repo::foreign_spend(&mut tx, cx.principal(), project, currency, LIST_LIMIT + 1).await?;
        tx.rollback().await.map_err(Failure::from)?;
        let limit = usize::try_from(LIST_LIMIT).unwrap_or(usize::MAX);
        let truncated = budgets.len() > limit || spend.len() > limit;
        let campaigns = budgets
            .iter()
            .take(limit)
            .filter_map(|c| {
                Some(CampaignOtherCurrencyBudget {
                    key: c.key(),
                    name: c.name.clone(),
                    budget: Money {
                        amount_minor: c.budget_planned_minor?,
                        currency: c.budget_currency.clone()?,
                    },
                })
            })
            .collect();
        let spend = spend
            .into_iter()
            .take(limit)
            .map(|s| CampaignOtherCurrencySpend {
                campaign_key: format!("{}-{}", wrapt_campaigns_api::PREFIX, s.number),
                spend_id: s.id,
                date: s.spent_on,
                amount: Money {
                    amount_minor: s.amount_minor,
                    currency: s.currency,
                },
            })
            .collect();
        Ok(CampaignOtherCurrencyRows {
            campaigns,
            spend,
            truncated,
        })
    }

    /// The deprecated company-currency change (PJ6 B3): forwards to the registry's change for
    /// the caller's project, so the currency guards apply there. Kept one release.
    pub(crate) async fn change_currency_in(
        &self,
        cx: &Ctx,
        input: CampaignChangeCurrency,
    ) -> Result<CampaignCurrency, Failure> {
        self.enabled(cx)?;
        if !is_admin(cx) {
            return Err(CampaignsError::NotAdmin.into());
        }
        if !is_currency_code(&input.currency) {
            return Err(invalid(
                "/currency",
                "The currency is three capital letters, such as USD.",
            )
            .into());
        }
        let project = self.project(cx, true).await?;
        let change = self
            .deps
            .currency_change
            .as_deref()
            .ok_or_else(|| unavailable("projects"))?;
        change
            .change(cx, project, &input.currency)
            .await
            .map_err(|e| match e {
                // The registry names the module holding amounts; the old code stays for old
                // clients.
                wrapt_projects_api::ProjectsError::CurrencyHasAmounts { .. } => {
                    CampaignsError::CurrencyRowsDiffer
                }
                wrapt_projects_api::ProjectsError::Forbidden => CampaignsError::NotAdmin,
                other => super::project::from_projects(other),
            })?;
        self.currency_in(cx, None).await
    }
}
