//! Builds the read DTOs from stored rows. A person is always a [`UserRef`] with a name.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_campaigns_api::{
    Campaign, CampaignId, CampaignLink, CampaignStatus, CampaignType, CampaignsError, Decision,
    Direction, Goal, GoalModel, Money, StopInfo, StopReason, UserRef, Verdict, VerdictCorrection,
    VerdictOverride, VerdictWaiver, Visibility,
};
use wrapt_core::{Ctx, Timestamp, id::UserId};
use wrapt_db::Tx;

use super::{Failure, Service, role_of, unavailable};
use crate::repo::{self, CampaignRow, GoalRow};

/// A verdict as stored in `campaign.verdict`: people by id, resolved to names on read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct StoredVerdict {
    pub(crate) met: bool,
    pub(crate) decision: Decision,
    #[serde(default)]
    pub(crate) cost_per_result: Option<Money>,
    pub(crate) learn: String,
    #[serde(default)]
    pub(crate) computed: Option<wrapt_campaigns_api::VerdictComputed>,
    #[serde(default, rename = "override")]
    pub(crate) override_: Option<VerdictOverride>,
    #[serde(default)]
    pub(crate) waiver: Option<VerdictWaiver>,
    #[serde(default)]
    pub(crate) corrections: Vec<StoredCorrection>,
    pub(crate) by: Uuid,
    pub(crate) at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct StoredCorrection {
    pub(crate) at: Timestamp,
    pub(crate) by: Uuid,
    pub(crate) reason: String,
    pub(crate) was: String,
}

fn decode<T>(what: &'static str, v: Option<T>) -> Result<T, CampaignsError> {
    v.ok_or_else(|| unavailable(what))
}

impl Service {
    /// Names for a set of user ids; an unknown user is shown as a placeholder, never a bare id.
    pub(crate) async fn user_refs(
        &self,
        ids: impl IntoIterator<Item = Uuid>,
    ) -> Result<HashMap<Uuid, UserRef>, CampaignsError> {
        let mut out = HashMap::new();
        for id in ids {
            if out.contains_key(&id) {
                continue;
            }
            let user = self
                .deps
                .identity
                .user(UserId::from_uuid(id))
                .await
                .map_err(unavailable)?;
            let r = user.map_or_else(
                || UserRef {
                    id: UserId::from_uuid(id),
                    name: "Unknown user".to_owned(),
                    handle: "@unknown".to_owned(),
                },
                |u| UserRef {
                    id: u.id,
                    name: u.display_name,
                    handle: u.handle,
                },
            );
            out.insert(id, r);
        }
        Ok(out)
    }

    /// [`user_refs`](Self::user_refs) for a whole page: one directory call names every distinct
    /// person. A person the directory does not return (not visible to the caller) is looked up
    /// singly, as `user_refs` does, so the answer is the same; that costs one lookup per distinct
    /// such person, never one per campaign.
    pub(crate) async fn user_refs_for(
        &self,
        cx: &Ctx,
        ids: impl IntoIterator<Item = Uuid>,
    ) -> Result<HashMap<Uuid, UserRef>, CampaignsError> {
        let mut seen = std::collections::HashSet::new();
        let wanted: Vec<UserId> = ids
            .into_iter()
            .filter(|id| seen.insert(*id))
            .map(UserId::from_uuid)
            .collect();
        let found = self
            .deps
            .identity
            .display_names(cx, &wanted)
            .await
            .map_err(unavailable)?;
        let mut out = HashMap::with_capacity(wanted.len());
        let mut missing = Vec::new();
        for id in &wanted {
            match found.get(id) {
                Some(u) => {
                    out.insert(
                        id.as_uuid(),
                        UserRef {
                            id: *id,
                            name: u.display_name.clone(),
                            handle: u.handle.clone(),
                        },
                    );
                }
                None => missing.push(id.as_uuid()),
            }
        }
        if !missing.is_empty() {
            out.extend(self.user_refs(missing).await?);
        }
        Ok(out)
    }

    pub(crate) fn goal_view(
        &self,
        g: &GoalRow,
        metric_name: String,
        set_by: UserRef,
    ) -> Result<Goal, CampaignsError> {
        Ok(Goal {
            version: g.version,
            metric_key: g.metric_key.clone(),
            metric_name,
            metric_version: g.metric_version,
            model: decode("goal model", GoalModel::parse(&g.model))?,
            target: g.target,
            direction: decode("goal direction", Direction::parse(&g.direction))?,
            due_date: g.due_date,
            window_days: g.window_days,
            lookback_days: g.lookback_days,
            curve: g.curve.clone().and_then(|c| serde_json::from_value(c).ok()),
            secondary: g.secondary.as_array().cloned().unwrap_or_default(),
            guardrails: g.guardrails.as_array().cloned().unwrap_or_default(),
            set_by,
            reason: g.reason.clone(),
            set_at: g.set_at,
        })
    }

    /// The full DTO of a row the caller may read.
    pub(crate) async fn campaign_view(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &CampaignRow,
    ) -> Result<Campaign, Failure> {
        let mut views = self
            .campaign_views(tx, cx, std::slice::from_ref(row))
            .await?;
        views.pop().ok_or_else(|| unavailable("campaign").into())
    }

    /// The full DTOs of rows the caller may read, in the order of `rows`. The statements and
    /// cross-service calls do not depend on the number of rows: teams, goals and spend are read
    /// in one statement each, people with one directory call, and the project currency and the
    /// metric name once per distinct project and key.
    pub(crate) async fn campaign_views(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        rows: &[CampaignRow],
    ) -> Result<Vec<Campaign>, Failure> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let campaign_ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
        let teams = repo::teams(tx, &campaign_ids).await?;
        let goals = repo::current_goals(tx, &campaign_ids).await?;
        let spends = repo::spend_totals_many(tx, &campaign_ids).await?;
        let mut currencies: HashMap<Option<Uuid>, String> = HashMap::new();
        let mut metric_names: HashMap<String, String> = HashMap::new();
        let mut stored_all: Vec<Option<StoredVerdict>> = Vec::with_capacity(rows.len());
        let mut ids: Vec<Uuid> = Vec::new();
        for row in rows {
            let stored: Option<StoredVerdict> = row
                .verdict
                .clone()
                .map(serde_json::from_value)
                .transpose()
                .map_err(unavailable)?;
            ids.push(row.owner_id);
            if let Some(team) = teams.get(&row.id) {
                ids.extend(team);
            }
            ids.extend(row.stop_by);
            ids.extend(goals.get(&row.id).map(|g| g.set_by));
            if let Some(v) = &stored {
                ids.push(v.by);
                ids.extend(v.corrections.iter().map(|c| c.by));
            }
            stored_all.push(stored);
        }
        let people = self.user_refs_for(cx, ids).await?;
        let person = |id: &Uuid| -> Result<UserRef, CampaignsError> {
            people.get(id).cloned().ok_or_else(|| unavailable("user"))
        };
        let mut out = Vec::with_capacity(rows.len());
        for (row, stored) in rows.iter().zip(stored_all) {
            let team = teams.get(&row.id).cloned().unwrap_or_default();
            let goal_row = goals.get(&row.id).cloned();
            let spend = spends.get(&row.id).cloned().unwrap_or_default();
            let project = row.guard().project;
            let company = match currencies.get(&project) {
                Some(c) => c.clone(),
                None => {
                    let c = self.company_currency(project).await?;
                    currencies.insert(project, c.clone());
                    c
                }
            };
            let goal = match &goal_row {
                Some(g) => {
                    // The name is display text: a caller who may not read the catalog (an agent
                    // without the analytics scope) still reads the campaign, with the metric key.
                    let name = match metric_names.get(&g.metric_key) {
                        Some(n) => n.clone(),
                        None => {
                            let n = match self.deps.metrics.metric(cx, &g.metric_key).await {
                                Ok(found) => found.map_or_else(|| g.metric_key.clone(), |m| m.name),
                                Err(_) => g.metric_key.clone(),
                            };
                            metric_names.insert(g.metric_key.clone(), n.clone());
                            n
                        }
                    };
                    Some(self.goal_view(g, name, person(&g.set_by)?)?)
                }
                None => None,
            };
            let verdict = stored
                .map(|v| -> Result<Verdict, CampaignsError> {
                    Ok(Verdict {
                        met: v.met,
                        decision: v.decision,
                        cost_per_result: v.cost_per_result,
                        learn: v.learn,
                        computed: v.computed,
                        override_: v.override_,
                        waiver: v.waiver,
                        corrections: v
                            .corrections
                            .iter()
                            .map(|c| {
                                Ok(VerdictCorrection {
                                    at: c.at,
                                    by: person(&c.by)?,
                                    reason: c.reason.clone(),
                                    was: c.was.clone(),
                                })
                            })
                            .collect::<Result<_, CampaignsError>>()?,
                        by: person(&v.by)?,
                        at: v.at,
                    })
                })
                .transpose()?;
            let status = decode("status", CampaignStatus::parse(&row.status))?;
            let stop = match (&row.stop_reason, row.stopped_at, row.stop_by) {
                (Some(reason), Some(at), Some(by)) => Some(StopInfo {
                    reason: decode("stop reason", StopReason::parse(reason))?,
                    note: row.stop_note.clone(),
                    by: person(&by)?,
                    at,
                }),
                _ => None,
            };
            let role = role_of(cx, row, &team);
            let allowed = crate::lifecycle::allowed(status, role)
                .into_iter()
                .map(|a| a.as_str().to_owned())
                .collect();
            let links: Vec<CampaignLink> =
                serde_json::from_value(row.links.clone()).map_err(unavailable)?;
            out.push(Campaign {
                key: row.key(),
                id: CampaignId::from_uuid(row.id),
                version: row.version,
                slug: row.slug.clone(),
                name: row.name.clone(),
                campaign_type: decode("type", CampaignType::parse(&row.kind))?,
                status,
                owner: person(&row.owner_id)?,
                team: team
                    .iter()
                    .map(person)
                    .collect::<Result<Vec<_>, CampaignsError>>()?,
                visibility: decode("visibility", Visibility::parse(&row.visibility))?,
                start: row.start_date,
                end: row.end_date,
                budget_planned: match (row.budget_planned_minor, &row.budget_currency) {
                    (Some(amount_minor), Some(currency)) => Some(Money {
                        amount_minor,
                        currency: currency.clone(),
                    }),
                    _ => None,
                },
                spend_total: super::spend::company_spend(spend, &company),
                audience: row.audience.clone(),
                channels: row.channels.clone(),
                description: row.description.clone(),
                links,
                template_id: row.template_id,
                launched_at: row.launched_at,
                stopped_at: row.stopped_at,
                stop,
                paused_note: row.paused_note.clone(),
                closed_at: row.closed_at,
                verdict,
                goal,
                not_trackable_reason: row.not_trackable_reason.clone(),
                allowed_actions: allowed,
                created_at: row.created_at,
                updated_at: row.updated_at,
            });
        }
        Ok(out)
    }
}
