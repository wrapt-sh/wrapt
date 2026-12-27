//! `web.define_goal`'s service side (DT5b B9, plan D1): an agent creates or updates a
//! goal by slug. Goals have no graph entity, so `ProposalService::gate` cannot hold one; ADR-0090
//! "Comments under policy" gives the rule used instead: the write policy of the agent for
//! `web:write` (ADR-0009) decides. `direct` applies as an ordinary agent write (activity and
//! audit record it, `created_via`/`updated_via` carry the agent); `review` and `direct_above`
//! are refused with `review_required` because no proposal kind exists for goals; `record_only`
//! writes nothing; `deny` is `forbidden`. Before the policy, a goal with a metric that an
//! experiment uses is always a person's change.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_analytics_api::AnalyticsError;
use wrapt_authz::{Action, WriteDecision, agent_write_policy};
use wrapt_core::principal::PolicyMode;
use wrapt_core::{Ctx, Version};
use wrapt_db::Tx;
use wrapt_web_api::{CreateGoal, Goal, UpdateGoal, WebError};

use crate::goals::load_one;
use crate::service::{Service, invalid, unavailable};
use crate::tool_request::{GoalRequest, Seen, Written};
use crate::validate;

/// How a `define_goal` call ended.
#[derive(Debug, Clone)]
pub enum DefineGoalOutcome {
    /// Created or changed.
    Applied(Goal),
    /// The goal already had exactly this content.
    Unchanged(Goal),
    /// `record_only`: nothing was written.
    Recorded,
    /// The idempotency key was seen before with the same arguments: the first call's result
    /// (`status`, and `property` and `goal` unless it was `recorded`), nothing was written.
    Replayed(Value),
}

/// Why a `define_goal` call did not write.
#[derive(Debug, Clone)]
pub enum DefineGoalError {
    /// A person must make this change: a metric of the goal is used by an experiment, or the
    /// policy is `review` or `direct_above` (goals have no proposal kind).
    ReviewRequired {
        /// True when an experiment usage caused it, false when the policy did.
        experiment: bool,
    },
    /// The policy is `deny`.
    Denied,
    /// The idempotency key was used for a different request.
    KeyReused,
    /// Any other failure.
    Web(WebError),
}

impl From<WebError> for DefineGoalError {
    fn from(error: WebError) -> Self {
        Self::Web(error)
    }
}

/// The tool result of a goal: `status`, the property and the goal as an agent sees it.
///
/// # Errors
/// A goal that does not serialize (not expected).
pub(crate) fn goal_result(status: &str, property: &str, goal: &Goal) -> Result<Value, WebError> {
    Ok(json!({"status": status, "property": property, "goal": goal_json(goal)?}))
}

/// A goal as `web.define_goal` and `web.describe` show it.
pub(crate) fn goal_json(goal: &Goal) -> Result<Value, WebError> {
    Ok(json!({
        "slug": goal.slug, "name": goal.name, "description": goal.description,
        "kind": goal.kind, "definition": serde_json::to_value(&goal.definition).map_err(unavailable)?,
        "match": serde_json::to_value(&goal.matches).map_err(unavailable)?,
        "version": goal.version,
    }))
}

fn same(goal: &Goal, body: &CreateGoal) -> bool {
    goal.name == body.name
        && goal.description == body.description
        && goal.kind == body.kind
        && goal.definition == body.definition
}

/// The key prefix of an A/B experiment (`AB-3`).
const EXPERIMENT_PREFIX: &str = "AB-";

impl Service {
    /// Creates or updates (by slug) a goal as the calling agent or user.
    ///
    /// # Errors
    /// See [`DefineGoalError`]; validation failures and a missing property are `Web`.
    pub async fn define_goal(
        &self,
        cx: &Ctx,
        property: &str,
        body: CreateGoal,
    ) -> Result<DefineGoalOutcome, DefineGoalError> {
        self.define_goal_with(cx, property, body, None).await
    }

    /// [`Self::define_goal`] for a tool call with an idempotency key: an identical
    /// request replays the first result, the same key with other arguments is
    /// [`DefineGoalError::KeyReused`], and the result is recorded in the transaction of the
    /// write (applied no-ops record in a transaction of their own).
    ///
    /// # Errors
    /// See [`DefineGoalError`].
    pub async fn define_goal_requested(
        &self,
        cx: &Ctx,
        property: &str,
        body: CreateGoal,
        request: &GoalRequest,
    ) -> Result<DefineGoalOutcome, DefineGoalError> {
        self.define_goal_with(cx, property, body, Some(request))
            .await
    }

    async fn define_goal_with(
        &self,
        cx: &Ctx,
        property: &str,
        body: CreateGoal,
        request: Option<&GoalRequest>,
    ) -> Result<DefineGoalOutcome, DefineGoalError> {
        self.gate_as(cx, Action::Write, true)?;
        validate::create_goal(&body).map_err(invalid)?;
        let prop = self.property_w(cx, property).await?;
        if let Some(request) = request {
            // Before anything reads the goal: a replay must not depend on what changed since.
            let mut tx = self.begin(cx).await?;
            match request.load(&mut tx).await? {
                Seen::Nothing => {}
                Seen::Same(value) => return Ok(DefineGoalOutcome::Replayed(value)),
                Seen::Reused => return Err(DefineGoalError::KeyReused),
            }
        }
        let existing = {
            let mut tx = self.begin(cx).await?;
            match load_one(&mut tx, prop.id, &body.slug).await {
                Ok(found) => Some(found),
                Err(WebError::NotFound) => None,
                Err(e) => return Err(e.into()),
            }
        };
        if let Some((id, goal)) = &existing {
            if goal.archived_at.is_some() {
                return Err(WebError::Conflict("archived".to_owned()).into());
            }
            if same(goal, &body) {
                let value = goal_result("unchanged", property, goal)?;
                return self
                    .record_no_op(cx, request, &value)
                    .await
                    .map(|replayed| {
                        replayed.map_or_else(
                            || DefineGoalOutcome::Unchanged(goal.clone()),
                            DefineGoalOutcome::Replayed,
                        )
                    });
            }
            if self.metric_in_use(cx, *id).await? {
                return Err(DefineGoalError::ReviewRequired { experiment: true });
            }
        }
        match agent_write_policy(
            cx.principal(),
            "web:write"
                .parse()
                .map_err(|e| DefineGoalError::Web(unavailable(e)))?,
        ) {
            WriteDecision::Apply => {}
            WriteDecision::Deny => return Err(DefineGoalError::Denied),
            WriteDecision::Gate(PolicyMode::RecordOnly) => {
                let value = json!({"status": "recorded"});
                return self
                    .record_no_op(cx, request, &value)
                    .await
                    .map(|replayed| {
                        replayed.map_or(DefineGoalOutcome::Recorded, DefineGoalOutcome::Replayed)
                    });
            }
            WriteDecision::Gate(_) => {
                return Err(DefineGoalError::ReviewRequired { experiment: false });
            }
        }
        if existing.is_some() {
            return self.apply_update(cx, property, body, request).await;
        }
        match self
            .create_goal_ledgered(cx, property, body.clone(), request)
            .await
        {
            Ok(Written::Done(goal)) => Ok(DefineGoalOutcome::Applied(goal)),
            Ok(Written::Replayed(value)) => Ok(DefineGoalOutcome::Replayed(value)),
            Ok(Written::Reused) => Err(DefineGoalError::KeyReused),
            // A concurrent identical call won the slug: the same goal is the answer.
            Err(WebError::Conflict(_)) => {
                let mut tx = self.begin(cx).await?;
                let (_, goal) = load_one(&mut tx, prop.id, &body.slug).await?;
                drop(tx);
                if same(&goal, &body) {
                    let value = goal_result("unchanged", property, &goal)?;
                    self.record_no_op(cx, request, &value)
                        .await
                        .map(|replayed| {
                            replayed.map_or_else(
                                || DefineGoalOutcome::Unchanged(goal.clone()),
                                DefineGoalOutcome::Replayed,
                            )
                        })
                } else {
                    Err(WebError::Conflict("slug_in_use".to_owned()).into())
                }
            }
            Err(e) => Err(e.into()),
        }
    }

    async fn apply_update(
        &self,
        cx: &Ctx,
        property: &str,
        body: CreateGoal,
        request: Option<&GoalRequest>,
    ) -> Result<DefineGoalOutcome, DefineGoalError> {
        let patch = UpdateGoal {
            slug: None,
            name: Some(body.name),
            description: Some(body.description),
            kind: Some(body.kind),
            definition: Some(body.definition),
        };
        let expected: Option<Version> = None;
        match self
            .update_goal_ledgered(cx, property, &body.slug, patch, expected, request)
            .await?
        {
            Written::Done(goal) => Ok(DefineGoalOutcome::Applied(goal)),
            Written::Replayed(value) => Ok(DefineGoalOutcome::Replayed(value)),
            Written::Reused => Err(DefineGoalError::KeyReused),
        }
    }

    /// Records the result of an applied no-op (an unchanged or `record_only` call) in its own
    /// transaction; `Some(value)` when an identical request recorded one first.
    async fn record_no_op(
        &self,
        cx: &Ctx,
        request: Option<&GoalRequest>,
        value: &Value,
    ) -> Result<Option<Value>, DefineGoalError> {
        let Some(request) = request else {
            return Ok(None);
        };
        let mut tx = self.begin_write(cx).await?;
        match request.load(&mut tx).await? {
            Seen::Nothing => {}
            Seen::Same(stored) => return Ok(Some(stored)),
            Seen::Reused => return Err(DefineGoalError::KeyReused),
        }
        request.record(&mut tx, cx, value).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(None)
    }

    /// Whether any metric of the goal is used by an experiment (an `AB-` entity). Any experiment
    /// counts: a usage does not say whether the experiment is running. A thread, note, dashboard
    /// or other link is no experiment usage. Read as the module's system principal so a usage the
    /// agent cannot see still counts.
    async fn metric_in_use(&self, cx: &Ctx, goal: Uuid) -> Result<bool, WebError> {
        let system = Ctx::system("web.define_goal", cx.clock().clone());
        let mut tx = Tx::begin(&self.deps.db, crate::SCHEMA, &system)
            .await
            .map_err(unavailable)?;
        let keys = sqlx::query("SELECT metric_key FROM web.goal_metric WHERE goal_id = $1")
            .bind(goal)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
        drop(tx);
        for row in keys {
            let key: String = row.try_get("metric_key").map_err(unavailable)?;
            match self.deps.catalog_reads.metric_usages(&system, &key).await {
                // A truncated list may hide an experiment: refuse, the safe side.
                Ok(usages)
                    if usages.truncated
                        || usages
                            .items
                            .iter()
                            .any(|u| u.key.starts_with(EXPERIMENT_PREFIX)) =>
                {
                    return Ok(true);
                }
                Ok(_) | Err(AnalyticsError::NotFound) => {}
                Err(e) => return Err(unavailable(e)),
            }
        }
        Ok(false)
    }
}
