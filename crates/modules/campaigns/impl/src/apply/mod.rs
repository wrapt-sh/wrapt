//! Campaigns' proposal handlers (plan amendment A1, module author guide
//! section 5): `campaigns.commitment` (goal, target, budget and the other commitment fields of a
//! campaign) and `campaigns.transition` (every lifecycle action). Each applies through the
//! module's own service functions in one transaction that also holds the ledger row
//! (`campaigns.apply_ledger`), authorizes with the calling context on every call, answers `Stale`
//! and `Conflict` on versions, and redacts in `validate` and `render_diff`. Every `validate`
//! returns `policy_floor = Review`, so neither a direct grant nor a direct `submit` through C8 can
//! apply a commitment without a person.
//!
//! Revert: a commitment is undone only while the campaign (and its goal) is at the version the
//! proposal produced; a goal that had no predecessor cannot be undone (`Unsupported`, goal history
//! is append-only). A lifecycle transition is never reverted here (`Unsupported`): reverting a
//! launch or a close would have to undo events, tasks, annotations and windows that other parties
//! have already acted on; the admin `:reopen` action is the supported way back from a stop.

mod access;
mod launch;
pub(crate) mod ledger;
mod plan;
mod spend;

pub use access::ACCESS_GRANT_KIND;
pub(crate) use access::access_payload;
pub use launch::LAUNCH_KIND;
pub(crate) use launch::launch_payload;
pub use plan::PLAN_KIND;
pub(crate) use plan::plan_payload;
pub use spend::SPEND_KIND;
pub(crate) use spend::spend_payload;

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_campaigns_api::{
    CampaignPatch, CampaignStatus, CampaignsError, CloseCampaign, CorrectVerdict,
    LifecycleAction as A, LifecycleCommand, PauseCampaign, ReopenCampaign, SetGoal, StopCampaign,
};
use wrapt_core::principal::DataClass;
use wrapt_core::{Ctx, ErrorCode, HasErrorCode, Version};
use wrapt_db::Tx;
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, ApplyHandler, Attempt, DiffDoc, DiffRow, DiffValueType,
    Operation, PolicyFloor, ProposalClass, ProposalId, ProposalView, RevertCall, Reverted,
    SettleError, Settled, Validated,
};

use crate::LateCampaigns;
use crate::lifecycle::{self, Step};
use crate::repo::{self, CampaignRow, GoalRow, Which};
use crate::service::{
    Failure, Service, check_version, clean_reason, goal_defaults, in_tx, require_row, role_of,
};

/// Changes to a campaign's goal, budget, dates, owner, team, type, visibility, slug or
/// not-trackable reason.
pub const COMMITMENT_KIND: &str = "campaigns.commitment";
/// A lifecycle action: plan, launch, pause, resume, stop, complete, measure, close, reopen or
/// the correction of a verdict.
pub const TRANSITION_KIND: &str = "campaigns.transition";

/// The Campaigns proposal kinds over one late dependency cell.
#[must_use]
pub fn apply_handlers(late: &LateCampaigns) -> Vec<Arc<dyn ApplyHandler>> {
    [
        Kind::Commitment,
        Kind::Transition,
        Kind::Spend,
        Kind::Launch,
        Kind::Plan,
        Kind::AccessGrant,
    ]
    .into_iter()
    .map(|kind| {
        Arc::new(Handler {
            late: late.clone(),
            kind,
        }) as Arc<dyn ApplyHandler>
    })
    .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Commitment,
    Transition,
    Spend,
    Launch,
    Plan,
    AccessGrant,
}

struct Handler {
    late: LateCampaigns,
    kind: Kind,
}

// ------------------------------------------------------------------------------ payloads

/// The payload of a `campaigns.commitment` proposal.
pub(crate) fn commitment_payload(
    patch: Option<&CampaignPatch>,
    goal: Option<&SetGoal>,
    base: Version,
) -> Result<Value, serde_json::Error> {
    Ok(json!({
        "patch": match patch { Some(p) => serde_json::to_value(p)?, None => json!({}) },
        "goal": match goal { Some(g) => serde_json::to_value(g)?, None => Value::Null },
        "base_version": base,
    }))
}

/// The payload of a `campaigns.transition` proposal.
pub(crate) fn transition_payload(
    command: &LifecycleCommand,
    base: Version,
) -> Result<Value, serde_json::Error> {
    let input = match command {
        LifecycleCommand::Pause(i) => serde_json::to_value(i)?,
        LifecycleCommand::Stop(i) => serde_json::to_value(i)?,
        LifecycleCommand::Close(i) => serde_json::to_value(i)?,
        LifecycleCommand::Reopen(i) => serde_json::to_value(i)?,
        LifecycleCommand::CorrectVerdict(i) => serde_json::to_value(i)?,
        LifecycleCommand::Plan
        | LifecycleCommand::Launch
        | LifecycleCommand::Resume
        | LifecycleCommand::Complete
        | LifecycleCommand::Measure => Value::Null,
    };
    Ok(json!({
        "action": command.action().as_str(),
        "input": input,
        "base_version": base,
    }))
}

fn command_of(view: &ProposalView) -> Result<LifecycleCommand, ApplyError> {
    let action = view
        .payload
        .get("action")
        .and_then(Value::as_str)
        .and_then(A::parse)
        .ok_or_else(|| invalid("the lifecycle action is missing or unknown"))?;
    let input = view.payload.get("input").cloned().unwrap_or(Value::Null);
    Ok(match action {
        A::Plan => LifecycleCommand::Plan,
        A::Launch => LifecycleCommand::Launch,
        A::Resume => LifecycleCommand::Resume,
        A::Complete => LifecycleCommand::Complete,
        A::Measure => LifecycleCommand::Measure,
        A::Pause => LifecycleCommand::Pause(if input.is_null() {
            PauseCampaign::default()
        } else {
            from_json(input)?
        }),
        A::Stop => LifecycleCommand::Stop(from_json::<StopCampaign>(input)?),
        A::Close => LifecycleCommand::Close(from_json::<CloseCampaign>(input)?),
        A::Reopen => LifecycleCommand::Reopen(from_json::<ReopenCampaign>(input)?),
        A::CorrectVerdict => LifecycleCommand::CorrectVerdict(from_json::<CorrectVerdict>(input)?),
    })
}

fn from_json<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, ApplyError> {
    serde_json::from_value(value).map_err(|_| invalid("the proposal payload is invalid"))
}

/// The patch and the goal a commitment proposes, with the reviewer's edits on top. An edit names a
/// proposed field (`goal` merges its members); anything else is refused.
fn effective_commitment(
    view: &ProposalView,
    edits: Option<&Value>,
) -> Result<(CampaignPatch, Option<SetGoal>), ApplyError> {
    let mut patch = view
        .payload
        .get("patch")
        .cloned()
        .filter(|p| !p.is_null())
        .unwrap_or_else(|| json!({}));
    let mut goal = view.payload.get("goal").cloned().filter(|g| !g.is_null());
    if let Some(edits) = edits.or(view.edits.as_ref()) {
        let edits = edits
            .as_object()
            .ok_or_else(|| invalid("reviewer edits must be a field patch"))?;
        for (field, value) in edits {
            if field == "goal" {
                let (Some(Value::Object(g)), Value::Object(e)) = (goal.as_mut(), value) else {
                    return Err(refused(
                        ErrorCode::Forbidden,
                        "reviewer edits must name proposed fields",
                    ));
                };
                g.extend(e.clone());
            } else if let Some(slot) = patch.get_mut(field) {
                *slot = value.clone();
            } else {
                return Err(refused(
                    ErrorCode::Forbidden,
                    "reviewer edits must name proposed fields",
                ));
            }
        }
    }
    let patch: CampaignPatch = from_json(patch)?;
    let goal: Option<SetGoal> = goal.map(from_json).transpose()?;
    if patch.is_empty() && goal.is_none() {
        return Err(invalid("at least one field must change"));
    }
    Ok((patch, goal))
}

/// The fields a commitment changes, in the names of the diff and of `Validated::fields`.
fn changed_fields(patch: &CampaignPatch, goal: Option<&SetGoal>) -> Vec<String> {
    let mut fields: Vec<String> = serde_json::to_value(patch)
        .ok()
        .and_then(|v| v.as_object().map(|o| o.keys().cloned().collect()))
        .unwrap_or_default();
    if goal.is_some() {
        fields.push("goal".to_owned());
    }
    fields
}

/// A campaign's value of one patch field, in the shape `CampaignPatch` carries it.
fn field_value(row: &CampaignRow, team: &[Uuid], field: &str) -> Value {
    let date = |d: &Option<wrapt_core::Date>| serde_json::to_value(d).unwrap_or(Value::Null);
    match field {
        "name" => json!(row.name),
        "type" => json!(row.kind),
        "owner" => json!(row.owner_id),
        "team" => json!(team),
        "start" => date(&row.start_date),
        "end" => date(&row.end_date),
        "budget_planned" => match (row.budget_planned_minor, &row.budget_currency) {
            (Some(amount_minor), Some(currency)) => {
                json!({"amount_minor": amount_minor, "currency": currency})
            }
            _ => Value::Null,
        },
        "audience" => json!(row.audience),
        "channels" => json!(row.channels),
        "description" => row.description.clone().unwrap_or(Value::Null),
        "links" => row.links.clone(),
        "visibility" => json!(row.visibility),
        "slug" => json!(row.slug),
        "not_trackable_reason" => json!(row.not_trackable_reason),
        _ => Value::Null,
    }
}

/// A goal in the shape of `SetGoal`, so it can be proposed again as its own inverse.
fn goal_json(g: &GoalRow) -> Value {
    json!({
        "metric_key": g.metric_key,
        "model": g.model,
        "target": g.target,
        "direction": g.direction,
        "due_date": g.due_date,
        "window_days": g.window_days,
        "secondary": g.secondary,
        "guardrails": g.guardrails,
    })
}

fn value_type(field: &str) -> DiffValueType {
    match field {
        "owner" | "team" => DiffValueType::People,
        "start" | "end" => DiffValueType::Date,
        "budget_planned" => DiffValueType::Money,
        "channels" | "links" => DiffValueType::List,
        "type" | "visibility" | "status" => DiffValueType::Enum,
        _ => DiffValueType::Text,
    }
}

fn label(field: &str) -> String {
    field.replace(['_', '.'], " ")
}

// -------------------------------------------------------------------------------- errors

fn refused(code: ErrorCode, message: &str) -> ApplyError {
    ApplyError::Refused {
        code,
        message: message.into(),
    }
}

fn invalid(message: &str) -> ApplyError {
    refused(ErrorCode::ValidationFailed, message)
}

fn unknown() -> ApplyError {
    ApplyError::Unknown("the Campaigns operation could not be confirmed".into())
}

fn from_error(error: CampaignsError, reverting: bool) -> ApplyError {
    match error {
        // A dependency failed before anything was written; the reconciler may try again.
        CampaignsError::Unavailable => unknown(),
        CampaignsError::VersionConflict { current } => {
            let current = json!({"version": current});
            if reverting {
                ApplyError::Conflict { current }
            } else {
                ApplyError::Stale { current }
            }
        }
        other => refused(other.error_code(), &other.to_string()),
    }
}

/// Only errors raised inside the transaction, before COMMIT, are certain; a database failure may
/// be a failed COMMIT and is `Unknown`.
fn from_failure(failure: Failure, reverting: bool) -> ApplyError {
    match failure {
        Failure::Error(error) => from_error(error, reverting),
        Failure::Db(_) | Failure::Restart => unknown(),
    }
}

fn attempt(n: Attempt) -> i64 {
    i64::try_from(n.0).unwrap_or(i64::MAX)
}

// ---------------------------------------------------------------------- reading the proposal

fn target(view: &ProposalView) -> Result<(String, Which), ApplyError> {
    let t = view
        .target
        .as_ref()
        .ok_or_else(|| invalid("a campaign target is required"))?;
    let key = t.reference.to_string();
    let which = repo::parse_key(&key).ok_or_else(|| invalid("the target is not a campaign"))?;
    Ok((key, which))
}

fn base_version(view: &ProposalView) -> Result<Version, ApplyError> {
    view.base_version
        .ok_or_else(|| refused(ErrorCode::PreconditionRequired, "base_version is required"))
}

fn classes(row: &CampaignRow) -> Vec<DataClass> {
    row.data_class
        .as_deref()
        .and_then(|c| c.parse().ok())
        .into_iter()
        .collect()
}

// ------------------------------------------------------------------------- the handler

/// One ledgered change: it runs in the transaction that holds the ledger row.
type Change<T> = Arc<
    dyn for<'t> Fn(&'t Service, &'t mut Tx, &'t Ctx) -> BoxFuture<'t, Result<T, Failure>>
        + Send
        + Sync,
>;

type Work = Change<Applied>;

fn work<F>(f: F) -> Work
where
    F: for<'t> Fn(&'t Service, &'t mut Tx, &'t Ctx) -> BoxFuture<'t, Result<Applied, Failure>>
        + Send
        + Sync
        + 'static,
{
    Arc::new(f)
}

/// The same for a revert, whose result is `Reverted`.
type RevertWork = Change<Reverted>;

enum Run<T> {
    Replayed(Value),
    Fenced,
    Fresh(T),
}

impl Handler {
    /// The result already recorded for `(proposal, op)`, before anything is validated: owners,
    /// team members and metrics may have changed since, and a replay returns what was done (C8).
    async fn replay<T: serde::de::DeserializeOwned>(
        &self,
        s: &Service,
        cx: &Ctx,
        proposal: ProposalId,
        op: &'static str,
    ) -> Result<Option<T>, ApplyError> {
        let reverting = op == "revert";
        let mut tx = s.begin(cx).await.map_err(|f| from_failure(f, reverting))?;
        let found = ledger::recorded(&mut tx, proposal.as_uuid(), op).await;
        let _ = tx.rollback().await;
        match found.map_err(|e| from_failure(Failure::from(e), reverting))? {
            Some(value) => serde_json::from_value(value)
                .map(Some)
                .map_err(|_| unknown()),
            None => Ok(None),
        }
    }

    fn service(&self) -> Result<Service, ApplyError> {
        self.late
            .deps()
            .cloned()
            .map(Service::new)
            .ok_or_else(unknown)
    }

    /// Runs `change` under the ledger row of `(proposal, op)`: a recorded result is returned
    /// before anything else, a fenced generation is refused, and the result is recorded in the
    /// transaction that writes the change. The flag says whether this call made the change.
    async fn ledgered<T>(
        &self,
        s: &Service,
        cx: &Ctx,
        proposal: ProposalId,
        op: &'static str,
        generation: Attempt,
        change: Change<T>,
    ) -> Result<(T, bool), ApplyError>
    where
        T: serde::Serialize + serde::de::DeserializeOwned + Send + 'static,
    {
        let reverting = op == "revert";
        let id = proposal.as_uuid();
        let through = attempt(generation);
        let ran = in_tx(&s.deps.db, cx, {
            let (s, caller, change) = (s.clone(), cx.clone(), change.clone());
            move |tx| {
                let (s, cx, change) = (s.clone(), caller.clone(), change.clone());
                Box::pin(async move {
                    let (fence, result) = ledger::lock(tx, id, op).await?;
                    if let Some(result) = result {
                        return Ok(Run::Replayed(result));
                    }
                    if through <= fence {
                        return Ok(Run::Fenced);
                    }
                    let done = change(&s, tx, &cx).await?;
                    let value = serde_json::to_value(&done).map_err(|_| Failure::Restart)?;
                    ledger::record(tx, id, op, &value).await?;
                    Ok(Run::Fresh(done))
                })
            }
        })
        .await
        .map_err(|f| from_failure(f, reverting))?;
        match ran {
            Run::Fresh(done) => Ok((done, true)),
            Run::Replayed(value) => serde_json::from_value(value)
                .map(|v| (v, false))
                .map_err(|_| unknown()),
            Run::Fenced => Err(ApplyError::Fenced),
        }
    }
}

#[async_trait]
impl ApplyHandler for Handler {
    fn kind(&self) -> &'static str {
        match self.kind {
            Kind::Commitment => COMMITMENT_KIND,
            Kind::Transition => TRANSITION_KIND,
            Kind::Spend => SPEND_KIND,
            Kind::Launch => LAUNCH_KIND,
            Kind::Plan => PLAN_KIND,
            Kind::AccessGrant => ACCESS_GRANT_KIND,
        }
    }

    fn class(&self) -> ProposalClass {
        if self.kind == Kind::Plan {
            ProposalClass::EntityCreate
        } else {
            ProposalClass::EntityPatch
        }
    }

    /// A plan's project is the one it names, resolved and authorized as a direct create; a plan
    /// that names none leaves the choice to the shell (ADR-0112, Projects FU2).
    async fn destination_project(
        &self,
        cx: &Ctx,
        view: &ProposalView,
    ) -> Result<Option<uuid::Uuid>, ApplyError> {
        if self.kind != Kind::Plan {
            return Ok(None);
        }
        let Some(named) = plan::plan_of(view)?
            .project
            .filter(|p| !p.trim().is_empty())
        else {
            return Ok(None);
        };
        let s = self.service()?;
        s.in_project(Some(named))
            .project(cx, true)
            .await
            .map(Some)
            .map_err(|e| from_error(e, false))
    }

    async fn validate(
        &self,
        cx: &Ctx,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        let s = self.service()?;
        s.enabled(cx).map_err(|e| from_error(e, false))?;
        match self.kind {
            Kind::Commitment => self.validate_commitment(&s, cx, view, edits).await,
            Kind::Transition => self.validate_transition(&s, cx, view, edits).await,
            Kind::Spend => self.validate_spend(&s, cx, view, edits).await,
            Kind::Launch => self.validate_launch(&s, cx, view, edits).await,
            Kind::Plan => self.validate_plan(&s, cx, view, edits).await,
            Kind::AccessGrant => self.validate_access(&s, cx, view, edits).await,
        }
    }

    async fn apply(&self, cx: &Ctx, call: &ApplyCall<'_>) -> Result<Applied, ApplyError> {
        let s = self.service()?;
        s.enabled(cx).map_err(|e| from_error(e, false))?;
        if let Some(done) = self.replay(&s, cx, call.view.id, "apply").await? {
            return Ok(done);
        }
        match self.kind {
            Kind::Commitment => self.apply_commitment(&s, cx, call).await,
            Kind::Transition => self.apply_transition(&s, cx, call).await,
            Kind::Spend => self.apply_spend(&s, cx, call).await,
            Kind::Launch => self.apply_launch(&s, cx, call).await,
            Kind::Plan => self.apply_plan(&s, cx, call).await,
            Kind::AccessGrant => self.apply_access(&s, cx, call).await,
        }
    }

    async fn revert(&self, cx: &Ctx, call: &RevertCall<'_>) -> Result<Reverted, ApplyError> {
        let s = self.service()?;
        s.enabled(cx).map_err(|e| from_error(e, true))?;
        if let Some(done) = self.replay(&s, cx, call.view.id, "revert").await? {
            return Ok(done);
        }
        match self.kind {
            Kind::Commitment => self.revert_commitment(&s, cx, call).await,
            // See the module comment: a lifecycle transition is not undone here. A spend entry is
            // corrected or deleted by a person; a creation is not undone (see `plan`).
            Kind::Transition | Kind::Spend | Kind::Launch | Kind::Plan | Kind::AccessGrant => {
                Err(ApplyError::Unsupported)
            }
        }
    }

    async fn settle(
        &self,
        id: ProposalId,
        op: Operation,
        through: Attempt,
    ) -> Result<Settled, SettleError> {
        let err = || SettleError("Campaigns settlement unavailable".into());
        let s = self.service().map_err(|_| err())?;
        let cx = Ctx::system("campaigns.apply", s.deps.clock.clone());
        let mut tx = crate::fence::begin(&s.deps.db, &cx)
            .await
            .map_err(|_| err())?;
        let name = match op {
            Operation::Apply => "apply",
            Operation::Revert => "revert",
        };
        let (_, value) = ledger::lock(&mut tx, id.as_uuid(), name)
            .await
            .map_err(|_| err())?;
        if let Some(value) = value {
            return match op {
                Operation::Apply => serde_json::from_value(value).map(Settled::Applied),
                Operation::Revert => serde_json::from_value(value).map(Settled::Reverted),
            }
            .map_err(|_| err());
        }
        ledger::fence(&mut tx, id.as_uuid(), name, attempt(through))
            .await
            .map_err(|_| err())?;
        tx.commit().await.map_err(|_| err())?;
        Ok(Settled::NotApplied)
    }

    async fn render_diff(&self, cx: &Ctx, view: &ProposalView) -> Result<DiffDoc, ApplyError> {
        let s = self.service()?;
        s.enabled(cx).map_err(|e| from_error(e, false))?;
        match self.kind {
            Kind::Commitment => self.diff_commitment(&s, cx, view).await,
            Kind::Transition => self.diff_transition(&s, cx, view).await,
            Kind::Spend => self.diff_spend(&s, cx, view).await,
            Kind::Launch => self.diff_launch(&s, cx, view).await,
            Kind::Plan => self.diff_plan(view).await,
            Kind::AccessGrant => self.diff_access(&s, cx, view).await,
        }
    }
}

/// Free text for a preview: addresses are masked and the length is bounded, so a diff never
/// carries more of a person's text than a reviewer needs.
pub(super) fn redact(text: &str) -> String {
    let masked: Vec<String> = text
        .split_whitespace()
        .map(|w| {
            let at = w.find('@');
            if at.is_some_and(|i| i > 0 && w[i..].contains('.')) {
                "[email]".to_owned()
            } else {
                w.to_owned()
            }
        })
        .collect();
    let joined = masked.join(" ");
    if joined.chars().count() > 500 {
        let cut: String = joined.chars().take(500).collect();
        format!("{cut}…")
    } else {
        joined
    }
}

/// Reads the target as `cx` (not readable is a refusal) with its team, for validation and diffs.
async fn read_target(
    s: &Service,
    cx: &Ctx,
    which: Which,
) -> Result<(CampaignRow, Vec<Uuid>, Option<GoalRow>), ApplyError> {
    let mut tx = s.begin(cx).await.map_err(|f| from_failure(f, false))?;
    let read = async {
        let row = repo::read_campaign(&mut tx, cx.principal(), which, false).await?;
        let team = repo::team(&mut tx, row.id).await?;
        let goal = repo::current_goal(&mut tx, row.id).await?;
        Ok::<_, Failure>((row, team, goal))
    }
    .await;
    let _ = tx.rollback().await;
    read.map_err(|f| from_failure(f, false))
}

// ------------------------------------------------------------------- campaigns.commitment

struct GoalPrep {
    reason: Option<String>,
    metric: crate::ports::MetricInfo,
    parts: (
        wrapt_campaigns_api::GoalModel,
        wrapt_campaigns_api::Direction,
        i32,
    ),
}

async fn prepare_goal(s: &Service, cx: &Ctx, goal: &SetGoal) -> Result<GoalPrep, ApplyError> {
    let parts = goal_defaults(goal).map_err(|e| from_error(e, false))?;
    let reason = clean_reason(goal).map_err(|e| from_error(e, false))?;
    let metric = s
        .deps
        .metrics
        .metric(cx, &goal.metric_key)
        .await
        .map_err(|_| unknown())?
        .ok_or_else(|| from_error(CampaignsError::UnknownMetric, false))?;
    s.check_measurable(cx, &metric)
        .await
        .map_err(|e| from_error(e, false))?;
    Ok(GoalPrep {
        reason,
        metric,
        parts,
    })
}

impl Handler {
    async fn validate_commitment(
        &self,
        s: &Service,
        cx: &Ctx,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        let (_, which) = target(view)?;
        let (patch, goal) = effective_commitment(view, edits)?;
        s.prep_patch(&patch)
            .await
            .map_err(|e| from_error(e, false))?;
        if let Some(g) = &goal {
            prepare_goal(s, cx, g).await?;
        }
        let (row, team, current_goal) = read_target(s, cx, which).await?;
        require_row(cx, Action::Write, &row.guard()).map_err(|e| from_error(e, false))?;
        if !role_of(cx, &row, &team).edits() {
            return Err(from_error(CampaignsError::Forbidden, false));
        }
        crate::service::require_open(&row).map_err(|e| from_error(e, false))?;
        let fields = changed_fields(&patch, goal.as_ref());
        let mut current = Map::new();
        for f in &fields {
            let v = if f == "goal" {
                current_goal.as_ref().map_or(Value::Null, goal_json)
            } else {
                field_value(&row, &team, f)
            };
            current.insert(f.clone(), v);
        }
        Ok(Validated {
            version: Some(row.version),
            fields,
            field_classes: classes(&row),
            current,
            // Decision (e): a commitment is never applied without a person.
            policy_floor: Some(PolicyFloor::Review),
            acl: None,
        })
    }

    async fn apply_commitment(
        &self,
        s: &Service,
        cx: &Ctx,
        call: &ApplyCall<'_>,
    ) -> Result<Applied, ApplyError> {
        let view = call.view.clone();
        let (key, which) = target(&view)?;
        let base = base_version(&view)?;
        let (patch, goal) = effective_commitment(&view, call.edits)?;
        let prepared = s
            .prep_patch(&patch)
            .await
            .map_err(|e| from_error(e, false))?;
        let goal_prep = match &goal {
            Some(g) => Some(Arc::new(prepare_goal(s, cx, g).await?)),
            None => None,
        };
        let fields = changed_fields(&patch, None);
        let goal = Arc::new(goal);
        let change = work(move |s, tx, cx| {
            let (key, goal, goal_prep, prepared, patch, fields) = (
                key.clone(),
                goal.clone(),
                goal_prep.clone(),
                prepared.clone(),
                patch.clone(),
                fields.clone(),
            );
            Box::pin(async move {
                let row = repo::read_campaign(tx, cx.principal(), which, true).await?;
                let team = repo::team(tx, row.id).await?;
                check_version(Some(base), row.version)?;
                let before: Map<String, Value> = fields
                    .iter()
                    .map(|f| (f.clone(), field_value(&row, &team, f)))
                    .collect();
                let mut goal_inverse = Value::Null;
                let mut version = row.version;
                if let (Some(g), Some(prep)) = (goal.as_ref(), goal_prep.as_ref()) {
                    let previous = repo::current_goal(tx, row.id).await?;
                    let (new, bumped) = s
                        .set_goal_tx(
                            tx,
                            cx,
                            &key,
                            g,
                            prep.reason.clone(),
                            &prep.metric,
                            prep.parts,
                            Some(base),
                        )
                        .await?;
                    goal_inverse = json!({
                        "before": previous.as_ref().map(goal_json),
                        "applied_version": new.version,
                    });
                    version = bumped;
                }
                if !patch.is_empty() {
                    version = s
                        .update_tx(tx, cx, which, prepared, Some(version))
                        .await?
                        .version;
                }
                Ok(Applied {
                    version: Some(version),
                    created_ref: None,
                    created_id: None,
                    at: cx.now(),
                    inverse: json!({"patch": before, "goal": goal_inverse}),
                })
            })
        });
        let (applied, _) = self
            .ledgered(s, cx, view.id, "apply", call.attempt, change)
            .await?;
        Ok(applied)
    }

    async fn revert_commitment(
        &self,
        s: &Service,
        cx: &Ctx,
        call: &RevertCall<'_>,
    ) -> Result<Reverted, ApplyError> {
        let view = call.view.clone();
        let (key, which) = target(&view)?;
        let applied_version = call
            .applied
            .version
            .ok_or_else(|| invalid("the recorded change has no version"))?;
        let inverse_patch: CampaignPatch = from_json(
            call.applied
                .inverse
                .get("patch")
                .cloned()
                .unwrap_or(json!({})),
        )?;
        let goal_part = call
            .applied
            .inverse
            .get("goal")
            .filter(|g| !g.is_null())
            .cloned();
        // Goal history is append-only: a goal that had no predecessor cannot be taken back.
        let restore: Option<(SetGoal, i32)> = match goal_part {
            None => None,
            Some(part) => {
                let applied_goal = part
                    .get("applied_version")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok())
                    .ok_or_else(|| invalid("invalid inverse"))?;
                let mut before = part
                    .get("before")
                    .filter(|b| !b.is_null())
                    .cloned()
                    .ok_or(ApplyError::Unsupported)?;
                before["reason"] = json!(format!("Reverted proposal {}", view.key));
                Some((from_json(before)?, applied_goal))
            }
        };
        let prepared = s
            .prep_patch(&inverse_patch)
            .await
            .map_err(|e| from_error(e, true))?;
        let goal_prep = match &restore {
            Some((g, _)) => Some(Arc::new(prepare_goal(s, cx, g).await?)),
            None => None,
        };
        let restore = Arc::new(restore);
        let revert: RevertWork = Arc::new(move |s, tx, cx| {
            let (key, restore, goal_prep, prepared, inverse_patch) = (
                key.clone(),
                restore.clone(),
                goal_prep.clone(),
                prepared.clone(),
                inverse_patch.clone(),
            );
            Box::pin(async move {
                let row = repo::read_campaign(tx, cx.principal(), which, true).await?;
                if !inverse_patch.is_empty() && row.version != applied_version {
                    return Err(CampaignsError::VersionConflict {
                        current: row.version,
                    }
                    .into());
                }
                let mut version = row.version;
                if let (Some((goal, applied_goal)), Some(prep)) =
                    (restore.as_ref(), goal_prep.as_ref())
                {
                    let current = repo::current_goal(tx, row.id).await?;
                    if current.map(|g| g.version) != Some(*applied_goal) {
                        return Err(CampaignsError::VersionConflict {
                            current: row.version,
                        }
                        .into());
                    }
                    version = s
                        .set_goal_tx(
                            tx,
                            cx,
                            &key,
                            goal,
                            prep.reason.clone(),
                            &prep.metric,
                            prep.parts,
                            None,
                        )
                        .await?
                        .1;
                }
                if !inverse_patch.is_empty() {
                    version = s
                        .update_tx(tx, cx, which, prepared, Some(version))
                        .await?
                        .version;
                }
                Ok(Reverted {
                    version: Some(version),
                    at: cx.now(),
                })
            })
        });
        let (reverted, _) = self
            .ledgered(s, cx, view.id, "revert", call.attempt, revert)
            .await?;
        Ok(reverted)
    }

    async fn diff_commitment(
        &self,
        s: &Service,
        cx: &Ctx,
        view: &ProposalView,
    ) -> Result<DiffDoc, ApplyError> {
        let (_, which) = target(view)?;
        let (patch, goal) = effective_commitment(view, view.edits.as_ref())?;
        let mut original = view.clone();
        original.edits = None;
        let (proposed_patch, proposed_goal) = effective_commitment(&original, None)?;
        let (row, team, current_goal) = read_target(s, cx, which).await?;
        let after_of = |p: &CampaignPatch, g: Option<&SetGoal>, field: &str| -> Value {
            if field == "goal" {
                g.and_then(|g| serde_json::to_value(g).ok())
                    .unwrap_or(Value::Null)
            } else {
                serde_json::to_value(p)
                    .ok()
                    .and_then(|v| v.get(field).cloned())
                    .unwrap_or(Value::Null)
            }
        };
        let edited_keys: Vec<String> = view
            .edits
            .as_ref()
            .and_then(Value::as_object)
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default();
        let rows = changed_fields(&patch, goal.as_ref())
            .into_iter()
            .map(|field| {
                let recorded = view.applied.as_ref().map(|a| {
                    if field == "goal" {
                        a.inverse
                            .get("goal")
                            .and_then(|g| g.get("before"))
                            .cloned()
                            .unwrap_or(Value::Null)
                    } else {
                        a.inverse
                            .get("patch")
                            .and_then(|p| p.get(&field))
                            .cloned()
                            .unwrap_or(Value::Null)
                    }
                });
                let before = recorded
                    .or_else(|| view.validated.as_ref().and_then(|v| v.get(&field)).cloned())
                    .unwrap_or_else(|| {
                        if field == "goal" {
                            current_goal.as_ref().map_or(Value::Null, goal_json)
                        } else {
                            field_value(&row, &team, &field)
                        }
                    });
                let edited = edited_keys.contains(&field);
                DiffRow {
                    label: label(&field),
                    value_type: value_type(&field),
                    before,
                    after: after_of(&patch, goal.as_ref(), &field),
                    source: None,
                    confidence: view.payload.get("confidence").and_then(Value::as_f64),
                    edited: Some(edited),
                    proposed: edited
                        .then(|| after_of(&proposed_patch, proposed_goal.as_ref(), &field)),
                    field,
                }
            })
            .collect();
        Ok(DiffDoc::EntityPatch { rows })
    }
}

// ------------------------------------------------------------------- campaigns.transition

impl Handler {
    async fn validate_transition(
        &self,
        s: &Service,
        cx: &Ctx,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        if edits.or(view.edits.as_ref()).is_some() {
            return Err(refused(
                ErrorCode::Forbidden,
                "a lifecycle action has nothing to edit",
            ));
        }
        let (_, which) = target(view)?;
        let command = command_of(view)?;
        s.prep_command(&command).map_err(|e| from_error(e, false))?;
        let action = command.action();
        let (row, team, _) = read_target(s, cx, which).await?;
        require_row(cx, Action::Write, &row.guard()).map_err(|e| from_error(e, false))?;
        // The proposer must be able to change the campaign; the role an action asks for beyond
        // that (reopen, measure, correct_verdict) is enforced on the approver in `apply`.
        if !role_of(cx, &row, &team).edits() {
            return Err(from_error(CampaignsError::Forbidden, false));
        }
        let from = CampaignStatus::parse(&row.status).ok_or_else(unknown)?;
        if lifecycle::closed_refuses(from, Some(action)) {
            return Err(from_error(CampaignsError::Closed, false));
        }
        lifecycle::step(from, action)
            .ok_or_else(|| from_error(CampaignsError::InvalidTransition { from, action }, false))?;
        let (field, value) = if action == A::CorrectVerdict {
            (
                "verdict",
                row.verdict
                    .as_ref()
                    .and_then(|v| v.get("learn").cloned())
                    .unwrap_or(Value::Null),
            )
        } else {
            ("status", json!(row.status))
        };
        let mut current = Map::new();
        current.insert(field.to_owned(), value);
        Ok(Validated {
            version: Some(row.version),
            fields: vec![field.to_owned()],
            field_classes: classes(&row),
            current,
            policy_floor: Some(PolicyFloor::Review),
            acl: None,
        })
    }

    async fn apply_transition(
        &self,
        s: &Service,
        cx: &Ctx,
        call: &ApplyCall<'_>,
    ) -> Result<Applied, ApplyError> {
        let view = call.view.clone();
        let (key, which) = target(&view)?;
        let base = base_version(&view)?;
        if call.edits.or(view.edits.as_ref()).is_some() {
            return Err(refused(
                ErrorCode::Forbidden,
                "a lifecycle action has nothing to edit",
            ));
        }
        let command = command_of(&view)?;
        s.prep_command(&command).map_err(|e| from_error(e, false))?;
        let action = command.action();
        // A close computes its verdict before the transaction (ports never run inside one).
        let computed = s.precompute_close(cx, &key, &command).await;
        let change = work(move |s, tx, cx| {
            let (command, computed) = (command.clone(), computed.clone());
            Box::pin(async move {
                let before = repo::read_campaign(tx, cx.principal(), which, true).await?;
                let (campaign, launched) = s
                    .act_tx(tx, cx, which, command, Some(base), computed)
                    .await?;
                Ok(Applied {
                    version: Some(campaign.version),
                    created_ref: None,
                    created_id: None,
                    at: cx.now(),
                    inverse: json!({
                        "action": action.as_str(),
                        "from_status": before.status,
                        "launched": launched,
                    }),
                })
            })
        });
        let (applied, _) = self
            .ledgered(s, cx, view.id, "apply", call.attempt, change)
            .await?;
        Ok(applied)
    }

    async fn diff_transition(
        &self,
        s: &Service,
        cx: &Ctx,
        view: &ProposalView,
    ) -> Result<DiffDoc, ApplyError> {
        let (_, which) = target(view)?;
        let command = command_of(view)?;
        let (row, _, _) = read_target(s, cx, which).await?;
        let row_of = |field: &str, after: Value, before: Value| DiffRow {
            field: field.to_owned(),
            label: label(field),
            value_type: value_type(field),
            before,
            after,
            source: None,
            confidence: view.payload.get("confidence").and_then(Value::as_f64),
            edited: None,
            proposed: None,
        };
        let recorded = |field: &str| {
            view.applied
                .as_ref()
                .and_then(|a| a.inverse.get(field))
                .cloned()
        };
        let validated = |field: &str| view.validated.as_ref().and_then(|v| v.get(field)).cloned();
        let mut rows = Vec::new();
        if let LifecycleCommand::CorrectVerdict(c) = &command {
            let before = validated("verdict").unwrap_or_else(|| {
                row.verdict
                    .as_ref()
                    .and_then(|v| v.get("learn").cloned())
                    .unwrap_or(Value::Null)
            });
            rows.push(row_of("verdict", json!(c.learn.trim()), before));
            return Ok(DiffDoc::EntityPatch { rows });
        }
        let from_status = recorded("from_status")
            .or_else(|| validated("status"))
            .unwrap_or_else(|| json!(row.status));
        let to_status = from_status
            .as_str()
            .and_then(CampaignStatus::parse)
            .and_then(|from| lifecycle::step(from, command.action()))
            .map_or_else(
                || from_status.clone(),
                |step| match step {
                    Step::Move(to) => json!(to.as_str()),
                    Step::Noop | Step::InPlace => from_status.clone(),
                },
            );
        rows.push(row_of("status", to_status, from_status));
        let mut details: BTreeMap<&str, Value> = BTreeMap::new();
        match &command {
            LifecycleCommand::Pause(p) => {
                details.insert("note", json!(p.note));
            }
            LifecycleCommand::Stop(x) => {
                details.insert("reason", json!(x.reason.as_str()));
                details.insert("note", json!(x.note));
                details.insert("open_tasks", json!(x.open_tasks.as_str()));
            }
            LifecycleCommand::Close(c) => {
                details.insert("met", json!(c.verdict.met));
                details.insert("decision", json!(c.verdict.decision.as_str()));
                details.insert("learn", json!(c.verdict.learn.trim()));
            }
            LifecycleCommand::Reopen(r) => {
                details.insert("reason", json!(r.reason.trim()));
            }
            _ => {}
        }
        rows.extend(
            details
                .into_iter()
                .map(|(field, after)| row_of(field, after, Value::Null)),
        );
        Ok(DiffDoc::EntityPatch { rows })
    }
}
