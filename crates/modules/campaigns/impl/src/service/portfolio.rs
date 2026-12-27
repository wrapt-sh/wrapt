//! The portfolio summary (CM7a, plan section 2.3): spend, budget, leads, pipeline, won deals and
//! goal attainment of the campaigns in a range, per campaign, per type and in total. Leads are
//! the canonical membership of the campaign measurement (analytics members united with the
//! stored active links, retractions applied), and persons are counted once across campaigns.

use std::collections::{BTreeMap, BTreeSet};

use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_campaigns_api::{
    CampaignPortfolio, CampaignPortfolioFigures, CampaignPortfolioGroup, CampaignPortfolioRow,
    CampaignRangeQuery, CampaignStatus, CampaignType, Direction, GoalState, Money,
};
use wrapt_core::Ctx;

use super::calendar::{Dated, check_range};
use super::headline::cost_per_lead;
use super::measurement::Inputs;
use super::{Failure, Service, unavailable};
use crate::measure;
use crate::repo;

/// At most this many campaigns are summarised.
const MAX_CAMPAIGNS: usize = 200;
const CAVEAT: &str =
    "Influenced numbers are not additive across campaigns: a person can be influenced by several.";

/// How far a goal is met: up with a positive target gives `current / target` capped at 1.5, down
/// gives 1 once the value is at or under the target and `target / current` otherwise. A target
/// that is zero or less has no attainment going up; the result is always finite.
pub(crate) fn attainment(direction: Direction, target: f64, current: f64) -> Option<f64> {
    if !target.is_finite() || !current.is_finite() {
        return None;
    }
    match direction {
        Direction::Up => (target > 0.0).then(|| (current / target).clamp(0.0, 1.5)),
        Direction::Down => Some(if current <= target {
            1.0
        } else if target <= 0.0 || current <= 0.0 {
            0.0
        } else {
            target / current
        }),
    }
}

/// What the figures of a set of campaigns are summed from.
#[derive(Default)]
struct Acc {
    campaigns: u32,
    live: u32,
    spend: Option<i64>,
    budget: Option<i64>,
    persons: BTreeSet<String>,
    pipeline: Option<i64>,
    won: i64,
    attainment: Vec<f64>,
    /// The currencies of the campaigns summed in (ADR-0112: each project has its own).
    currencies: BTreeSet<String>,
}

fn add(sum: &mut Option<i64>, n: Option<i64>) {
    if let Some(n) = n {
        *sum = Some(sum.unwrap_or(0).saturating_add(n));
    }
}

impl Acc {
    /// The currency of the sum: the one all its campaigns share, `fallback` for none, and `None`
    /// when they differ (an amount is never added across currencies).
    fn currency(&self, fallback: &str) -> Option<String> {
        match self.currencies.len() {
            0 => Some(fallback.to_owned()),
            1 => self.currencies.iter().next().cloned(),
            _ => None,
        }
    }

    fn figures(&self, fallback: &str) -> CampaignPortfolioFigures {
        let currency = self.currency(fallback);
        let money = |n: Option<i64>| {
            let currency = currency.clone()?;
            n.map(|amount_minor| Money {
                amount_minor,
                currency,
            })
        };
        let leads = i64::try_from(self.persons.len()).unwrap_or(i64::MAX);
        let spend = money(self.spend);
        CampaignPortfolioFigures {
            campaigns: self.campaigns,
            live: self.live,
            cost_per_lead: spend
                .as_ref()
                .and_then(|s| cost_per_lead(std::slice::from_ref(s), leads)),
            spend,
            budget_planned: money(self.budget),
            leads: u32::try_from(leads).unwrap_or(u32::MAX),
            pipeline: money(self.pipeline),
            won: u32::try_from(self.won.max(0)).unwrap_or(u32::MAX),
            goal_attainment: (!self.attainment.is_empty())
                .then(|| self.attainment.iter().sum::<f64>() / self.attainment.len() as f64),
        }
    }

    fn take(&mut self, one: &Acc) {
        self.campaigns += one.campaigns;
        self.live += one.live;
        add(&mut self.spend, one.spend);
        add(&mut self.budget, one.budget);
        self.persons.extend(one.persons.iter().cloned());
        add(&mut self.pipeline, one.pipeline);
        self.won += one.won;
        self.attainment.extend(&one.attainment);
        self.currencies.extend(one.currencies.iter().cloned());
    }
}

/// The persons of the campaign's lead list: the analytics members the model returned, less those
/// whose automatic touch was retracted, united with the people of active stored links.
fn members(inp: &Inputs, touched: Option<&[crate::ports::TouchedPerson]>) -> BTreeSet<String> {
    let suppressed = measure::suppressed_people(&inp.leads);
    let mut out: BTreeSet<String> = touched
        .unwrap_or_default()
        .iter()
        .filter_map(|p| p.person_key.clone())
        .filter(|k| !suppressed.contains(k))
        .collect();
    out.extend(
        inp.leads
            .iter()
            .filter(|l| l.retracted_at.is_none())
            .map(|l| l.person_key.clone()),
    );
    out
}

impl Service {
    /// One campaign's figures.
    async fn one_portfolio_row(
        &self,
        cx: &Ctx,
        d: &Dated,
        company: &str,
        spend: Option<i64>,
    ) -> Result<Acc, Failure> {
        let inp = self.load_inputs(cx, &d.row.key()).await?;
        let part = self.goal_part(cx, &inp).await;
        let touched = part.eval.as_ref().and_then(|e| e.touched.as_deref());
        let persons = members(&inp, touched);
        let companies = self.funnel_companies(cx, &inp, &part).await;
        let from = inp.row.launched_at.unwrap_or_else(|| cx.now());
        let deals = self.deps.funnel.deals(cx, &companies, from).await.ok();
        let pipeline = deals.as_ref().and_then(|f| {
            let own: Vec<&Money> = f
                .pipeline
                .iter()
                .filter(|m| m.currency == company)
                .collect();
            if own.is_empty() && !f.pipeline.is_empty() {
                None
            } else {
                Some(own.iter().map(|m| m.amount_minor).sum())
            }
        });
        let attained = part
            .progress
            .as_ref()
            .filter(|p| p.state == GoalState::Measured)
            .and_then(|p| attainment(p.direction, p.target, p.current?));
        Ok(Acc {
            campaigns: 1,
            live: u32::from(d.row.status == CampaignStatus::Live.as_str()),
            spend,
            budget: (d.row.budget_currency.as_deref() == Some(company))
                .then_some(d.row.budget_planned_minor)
                .flatten(),
            persons,
            pipeline,
            won: deals.map_or(0, |f| f.won),
            attainment: attained.into_iter().collect(),
            currencies: BTreeSet::from([company.to_owned()]),
        })
    }

    pub(crate) async fn portfolio_in(
        &self,
        cx: &Ctx,
        q: CampaignRangeQuery,
    ) -> Result<CampaignPortfolio, Failure> {
        self.module_access(cx, Action::Read)?;
        let (from, to) = check_range(&q, false)?;
        let mut selected = self.select_range(cx, &q, from, to).await?;
        if selected.items.len() > MAX_CAMPAIGNS {
            return Err(wrapt_campaigns_api::CampaignsError::Invalid(vec![
                wrapt_core::FieldError::new(
                    "/range",
                    "invalid_input",
                    "More than 200 campaigns: narrow the range or add a filter.",
                ),
            ])
            .into());
        }
        selected
            .items
            .sort_by_key(|d| (d.start.is_none(), d.start, d.row.number));
        // Each campaign's figures are in its own project's currency.
        let mut currencies: BTreeMap<Uuid, String> = BTreeMap::new();
        for d in &selected.items {
            let project = repo::project_of(d.row.project_id);
            if let std::collections::btree_map::Entry::Vacant(e) = currencies.entry(project) {
                e.insert(self.company_currency(Some(project)).await?);
            }
        }
        // The totals are in the one currency of the campaigns, none when they differ; an empty
        // range has the Default project's.
        let company = match currencies.values().next() {
            Some(c) => c.clone(),
            None => self.company_currency(None).await?,
        };
        let mut tx = self.begin_read(cx).await?;
        let mut spend: std::collections::HashMap<Uuid, i64> = std::collections::HashMap::new();
        for (project, company) in &currencies {
            let ids: Vec<Uuid> = selected
                .items
                .iter()
                .filter(|d| repo::project_of(d.row.project_id) == *project)
                .map(|d| d.row.id)
                .collect();
            spend.extend(repo::spend_in_range(&mut tx, &ids, company, from, to).await?);
        }
        tx.rollback().await.map_err(Failure::from)?;
        let owners: Vec<Uuid> = selected.items.iter().map(|d| d.row.owner_id).collect();
        let people = self.user_refs(owners).await?;

        let mut total = Acc::default();
        let mut groups: BTreeMap<usize, (CampaignType, Acc)> = BTreeMap::new();
        let mut rows = Vec::with_capacity(selected.items.len());
        for d in &selected.items {
            let kind = CampaignType::parse(&d.row.kind).ok_or_else(|| unavailable("type"))?;
            let status =
                CampaignStatus::parse(&d.row.status).ok_or_else(|| unavailable("status"))?;
            let own = &currencies[&repo::project_of(d.row.project_id)];
            let one = self
                .one_portfolio_row(cx, d, own, spend.get(&d.row.id).copied())
                .await?;
            total.take(&one);
            let order = CampaignType::ALL
                .iter()
                .position(|t| *t == kind)
                .unwrap_or(0);
            groups
                .entry(order)
                .or_insert_with(|| (kind, Acc::default()))
                .1
                .take(&one);
            rows.push(CampaignPortfolioRow {
                key: d.row.key(),
                name: d.row.name.clone(),
                kind,
                status,
                owner: people
                    .get(&d.row.owner_id)
                    .cloned()
                    .ok_or_else(|| unavailable("user"))?,
                verdict: d
                    .row
                    .verdict
                    .as_ref()
                    .and_then(|v| v.get("decision"))
                    .and_then(|v| v.as_str())
                    .map(str::to_owned),
                figures: one.figures(&company),
            });
        }
        Ok(CampaignPortfolio {
            from,
            to,
            totals: total.figures(&company),
            by_type: groups
                .into_values()
                .map(|(kind, acc)| CampaignPortfolioGroup {
                    kind,
                    figures: acc.figures(&company),
                })
                .collect(),
            rows,
            caveat: CAVEAT.to_owned(),
            currency: total.currency(&company),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attainment_follows_the_direction_and_is_always_finite() {
        let up = |t, c| attainment(Direction::Up, t, c);
        assert_eq!(up(100.0, 50.0), Some(0.5));
        assert_eq!(up(10.0, 20.0), Some(1.5), "capped");
        assert_eq!(up(0.0, 5.0), None, "a zero target is not defined going up");
        assert_eq!(up(-3.0, 5.0), None);
        assert_eq!(up(10.0, 0.0), Some(0.0));
        let down = |t, c| attainment(Direction::Down, t, c);
        assert_eq!(down(10.0, 20.0), Some(0.5), "not 1.5");
        assert_eq!(down(10.0, 10.0), Some(1.0));
        assert_eq!(down(10.0, 5.0), Some(1.0));
        assert_eq!(down(0.0, 5.0), Some(0.0), "zero target, positive value");
        assert_eq!(down(0.0, 0.0), Some(1.0));
        assert_eq!(down(-1.0, 0.0), Some(0.0), "never infinite");
        assert_eq!(down(-1.0, 4.0), Some(0.0));
        assert_eq!(attainment(Direction::Up, 10.0, f64::NAN), None);
    }
}
