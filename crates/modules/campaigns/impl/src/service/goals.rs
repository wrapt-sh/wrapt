//! The primary goal: every set appends a version; the latest is current.

use std::collections::BTreeMap;

use serde_json::json;
use wrapt_authz::Action;
use wrapt_campaigns_api::{
    CampaignStatus, CampaignsError, Direction, FieldChange, Goal, GoalChangedV1, GoalModel,
    GoalSetV1, SetGoal, WriteOutcome,
};
use wrapt_core::{Ctx, Version};
use wrapt_db::Tx;

use super::write::{agent_direct, check_version, goal_defaults};
use super::{Failure, Service, in_tx, invalid, is_agent, next_version, require_row, unavailable};
use crate::agent;
use crate::events::{diff, facets};
use crate::repo::{self, GoalRow};

const MAX_REASON: usize = 2000;

/// The goal's reason, trimmed; empty is none, over 2000 characters is refused.
pub(crate) fn clean_reason(goal: &SetGoal) -> Result<Option<String>, CampaignsError> {
    let reason = goal
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(str::to_owned);
    if reason
        .as_deref()
        .is_some_and(|r| r.chars().count() > MAX_REASON)
    {
        return Err(invalid("/reason", "The reason is at most 2000 characters."));
    }
    Ok(reason)
}

impl Service {
    /// The goal's lookback: the given days, else the setting `campaigns.lookback_days`.
    pub(crate) fn lookback_of(&self, given: Option<i32>) -> i32 {
        given.unwrap_or_else(|| {
            i32::try_from(self.deps.settings.get(&crate::LOOKBACK_DAYS)).unwrap_or(90)
        })
    }

    /// A goal needs a person-level conversion metric: every model, the observational one too, is
    /// measured through attribution (ADR-0105 as built).
    pub(crate) async fn check_measurable(
        &self,
        cx: &Ctx,
        metric: &crate::ports::MetricInfo,
    ) -> Result<(), CampaignsError> {
        match self
            .deps
            .shape
            .measurable(cx, &metric.key, Some(metric.version))
            .await
            .map_err(unavailable)?
        {
            Ok(()) => Ok(()),
            Err(reason) => {
                tracing::debug!(%reason, "goal metric is not measurable for a campaign");
                Err(CampaignsError::UnmeasuredMetric)
            }
        }
    }

    pub(crate) async fn set_goal_in(
        &self,
        cx: &Ctx,
        key: &str,
        goal: SetGoal,
        expected: Option<Version>,
    ) -> Result<WriteOutcome<Goal>, Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let (model, direction, window) = goal_defaults(&goal)?;
        let reason = clean_reason(&goal)?;
        let metric = self
            .deps
            .metrics
            .metric(cx, &goal.metric_key)
            .await
            .map_err(unavailable)?
            .ok_or(CampaignsError::UnknownMetric)?;
        self.check_measurable(cx, &metric).await?;
        if is_agent(cx) {
            if expected.is_none() {
                return Err(CampaignsError::PreconditionRequired.into());
            }
            // A goal is a commitment: a proposal whatever the grant says.
            if agent::GOAL == agent::Class::Proposal {
                let proposal = self
                    .propose_commitment(cx, key, None, Some(&goal), expected)
                    .await?;
                return Ok(WriteOutcome::Proposed(proposal));
            }
            agent_direct(cx)?;
        }
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        let name = metric.name.clone();
        let row = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, goal, reason, metric) = (
                s.clone(),
                caller.clone(),
                key.clone(),
                goal.clone(),
                reason.clone(),
                metric.clone(),
            );
            Box::pin(async move {
                s.set_goal_tx(
                    tx,
                    &cx,
                    &key,
                    &goal,
                    reason,
                    &metric,
                    (model, direction, window),
                    expected,
                )
                .await
            })
        })
        .await?
        .0;
        let people = self.user_refs([row.set_by]).await?;
        let set_by = people
            .get(&row.set_by)
            .cloned()
            .ok_or_else(|| unavailable("user"))?;
        Ok(WriteOutcome::Applied(self.goal_view(&row, name, set_by)?))
    }

    /// Appends a goal version inside the caller's transaction: checks the caller may change the
    /// campaign, the version it expects and the reason a launched campaign needs, pins the metric
    /// version where amendment A7 says, and emits the event. Shared by the REST path and the
    /// `campaigns.commitment` proposal handler. A goal change is a change of the campaign: it
    /// advances the campaign version in the same transaction, so an older `If-Match` or an older
    /// proposal no longer matches. Returns the new goal and the campaign's new version.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn set_goal_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        goal: &SetGoal,
        reason: Option<String>,
        metric: &crate::ports::MetricInfo,
        (model, direction, window): (GoalModel, Direction, i32),
        expected: Option<Version>,
    ) -> Result<(GoalRow, Version), Failure> {
        let (row, _team) = self.writable(tx, cx, key).await?;
        check_version(expected, row.version)?;
        let status = CampaignStatus::parse(&row.status).ok_or_else(|| unavailable("status"))?;
        let before_launch = matches!(status, CampaignStatus::Draft | CampaignStatus::Planned);
        if !before_launch && reason.is_none() {
            return Err(CampaignsError::GoalReasonRequired.into());
        }
        let prev = repo::current_goal(tx, row.id).await?;
        let version = prev.as_ref().map_or(1, |p| p.version + 1);
        // A7: pinned to the catalog's version when accepted while live or paused;
        // a goal set earlier is pinned at launch.
        let pinned = matches!(status, CampaignStatus::Live | CampaignStatus::Paused)
            .then_some(metric.version);
        let new = GoalRow {
            version,
            metric_key: goal.metric_key.clone(),
            metric_version: pinned,
            model: model.as_str().to_owned(),
            target: goal.target,
            direction: direction.as_str().to_owned(),
            due_date: goal.due_date,
            window_days: window,
            lookback_days: self.lookback_of(goal.lookback_days),
            curve: goal
                .curve
                .as_ref()
                .and_then(|c| serde_json::to_value(c).ok()),
            secondary: json!(goal.secondary.clone().unwrap_or_default()),
            guardrails: json!(goal.guardrails.clone().unwrap_or_default()),
            set_by: cx.actor().user_id().as_uuid(),
            reason,
            set_at: cx.now(),
        };
        repo::insert_goal(tx, row.id, &new).await?;
        let mut row = row;
        row.version = next_version(row.version)?;
        row.updated_at = cx.now();
        row.updated_by = cx.actor().user_id().as_uuid();
        row.updated_via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        repo::save_campaign(tx, &row).await?;
        let f = facets(&row.status, &row.kind);
        match &prev {
            None => {
                self.emit(
                    tx,
                    "campaigns.goal.set",
                    &row,
                    &GoalSetV1 {
                        version,
                        metric_key: new.metric_key.clone(),
                        model,
                        target: new.target,
                        due_date: new.due_date.to_string(),
                    },
                    f,
                )
                .await?;
            }
            Some(p) => {
                let mut changes: BTreeMap<String, FieldChange> = BTreeMap::new();
                diff(&mut changes, "metric_key", &p.metric_key, &new.metric_key)?;
                diff(&mut changes, "model", &p.model, &new.model)?;
                diff(&mut changes, "target", &p.target, &new.target)?;
                diff(&mut changes, "direction", &p.direction, &new.direction)?;
                diff(&mut changes, "due_date", &p.due_date, &new.due_date)?;
                diff(
                    &mut changes,
                    "window_days",
                    &p.window_days,
                    &new.window_days,
                )?;
                diff(&mut changes, "secondary", &p.secondary, &new.secondary)?;
                diff(&mut changes, "guardrails", &p.guardrails, &new.guardrails)?;
                self.emit(
                    tx,
                    "campaigns.goal.changed",
                    &row,
                    &GoalChangedV1 { version, changes },
                    f,
                )
                .await?;
            }
        }
        Ok((new, row.version))
    }

    pub(crate) async fn goals_in(&self, cx: &Ctx, key: &str) -> Result<Vec<Goal>, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let mut tx = self.begin_read(cx).await?;
        let row = repo::read_campaign(&mut tx, cx.principal(), which, false).await?;
        require_row(cx, Action::Read, &row.guard())?;
        let rows = repo::goals(&mut tx, row.id).await?;
        tx.rollback().await.map_err(Failure::from)?;
        let ids: Vec<uuid::Uuid> = rows.iter().map(|g| g.set_by).collect();
        let people = self.user_refs(ids).await?;
        let mut names: BTreeMap<String, String> = BTreeMap::new();
        for g in &rows {
            if !names.contains_key(&g.metric_key) {
                let name = match self.deps.metrics.metric(cx, &g.metric_key).await {
                    Ok(found) => found.map_or_else(|| g.metric_key.clone(), |m| m.name),
                    Err(_) => g.metric_key.clone(),
                };
                names.insert(g.metric_key.clone(), name);
            }
        }
        rows.iter()
            .map(|g| {
                let by = people
                    .get(&g.set_by)
                    .cloned()
                    .ok_or_else(|| unavailable("user"))?;
                Ok(self.goal_view(g, names[&g.metric_key].clone(), by)?)
            })
            .collect()
    }
}
