//! The headline of a campaign (C18 and `GET /campaigns/{key}:headline`): the goal with its
//! target and measured value, spend per currency, the lead list's size and the cost per lead.
//! Analytics failures degrade it to links-only leads and no current value, never to an error.

use wrapt_campaigns_api::{CampaignStatus, Headline, HeadlineGoal, Money};
use wrapt_core::Ctx;

use super::{Failure, Service, unavailable};

/// Cost per lead: whenever the company-currency spend exists and at least one lead is linked
/// (the spend is at most one figure).
pub(crate) fn cost_per_lead(spend: &[Money], leads: i64) -> Option<Money> {
    match spend {
        [only] if leads > 0 => Some(Money {
            amount_minor: (only.amount_minor + leads / 2) / leads,
            currency: only.currency.clone(),
        }),
        _ => None,
    }
}

impl Service {
    pub(crate) async fn headline_in(&self, cx: &Ctx, key: &str) -> Result<Headline, Failure> {
        let inp = self.load_inputs(cx, key).await?;
        // The analytics reads degrade: with none of them the figures are links-only.
        let part = self.goal_part(cx, &inp).await;
        let status = CampaignStatus::parse(&inp.row.status).ok_or_else(|| unavailable("status"))?;
        let leads = part.totals.leads;
        let data_through = part.eval.as_ref().and_then(|e| e.data_through);
        let current = part.progress.as_ref().and_then(|p| p.current);
        Ok(Headline {
            key: inp.row.key(),
            status,
            goal: inp.goal.map(|g| HeadlineGoal {
                metric_key: g.metric_key,
                target: g.target,
                current,
                due_date: g.due_date,
            }),
            cost_per_lead: cost_per_lead(&inp.spend, leads),
            spend: inp.spend.into_iter().next(),
            leads,
            data_through,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(a: i64, c: &str) -> Money {
        Money {
            amount_minor: a,
            currency: c.into(),
        }
    }

    #[test]
    fn cost_per_lead_needs_spend_and_leads() {
        assert_eq!(cost_per_lead(&[], 3), None);
        assert_eq!(cost_per_lead(&[m(1000, "USD")], 0), None);
        assert_eq!(
            cost_per_lead(&[m(1000, "USD"), m(5, "EUR")], 2),
            None,
            "two currencies"
        );
        assert_eq!(cost_per_lead(&[m(1000, "USD")], 4), Some(m(250, "USD")));
        assert_eq!(cost_per_lead(&[m(1001, "USD")], 2), Some(m(501, "USD")));
    }
}
