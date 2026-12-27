//! The proposal gate for an agent's commitments (plan amendment A1): goal set
//! or change, `target`, `budget_planned`, dates, owner, team, type, visibility, slug, the
//! not-trackable reason and every lifecycle action are filed through `ProposalService::gate` and
//! answer `202 proposed`; nothing changes until a person approves. The handlers'
//! `policy_floor = Review` and the draft's `review_required` hold the proposal for review whatever
//! the grant's own policy says (a `direct` grant included); a stricter token policy (`deny`) is
//! kept and refuses the write. Also here: the `agent_action` audit of every agent write.

use std::sync::Arc;

use serde_json::Value;
use uuid::Uuid;
use wrapt_authz::{Action, WriteDecision, agent_write_policy};
use wrapt_campaigns_api::{
    CampaignPatch, CampaignPlan, CampaignsError, LifecycleAction, LifecycleCommand, ProposalRef,
    SetGoal,
};
use wrapt_core::{Ctx, Version};
use wrapt_shell_api::{GateOutcome, ProposalAcl, ProposalDraft, ProposalService, ShellError};

use super::write::check_version;
use super::{Failure, Service, invalid, is_agent, require_open, require_row, role_of, unavailable};
use crate::apply::{
    COMMITMENT_KIND, LAUNCH_KIND, PLAN_KIND, TRANSITION_KIND, commitment_payload, launch_payload,
    plan_payload, transition_payload,
};
use crate::lifecycle::{self, Step};
use crate::repo::{self, CampaignRow};

/// What the gate did with a lifecycle action of an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Gated {
    /// Filed for review.
    Proposed(ProposalRef),
    /// The campaign already is in the state the action leads to.
    NoChange,
}

fn shell_failure(error: ShellError, expected: Option<Version>) -> CampaignsError {
    match error {
        ShellError::NotFound => CampaignsError::NotFound,
        ShellError::Forbidden | ShellError::PolicyRefused(_) => CampaignsError::Forbidden,
        ShellError::Invalid(message) => {
            tracing::debug!(%message, "the proposal gate refused a draft");
            invalid("/", "The proposal was refused.")
        }
        ShellError::Conflict(_) => CampaignsError::Conflict,
        ShellError::Stale { current } | ShellError::RevertConflict { current } => {
            let version = current
                .get("version")
                .and_then(Value::as_i64)
                .and_then(|v| Version::try_from(v).ok())
                .or(expected);
            version.map_or(CampaignsError::Conflict, |current| {
                CampaignsError::VersionConflict { current }
            })
        }
        ShellError::VersionConflict => expected.map_or(CampaignsError::Conflict, |current| {
            CampaignsError::VersionConflict { current }
        }),
        other => unavailable(other),
    }
}

impl Service {
    fn proposals(&self) -> Result<Arc<dyn ProposalService>, CampaignsError> {
        self.deps
            .gate
            .get()
            .cloned()
            .ok_or_else(|| unavailable("the proposal gate is not bound"))
    }

    /// The campaign as the proposer sees it, before anything is filed: not readable is
    /// `NotFound`, not editable is `Forbidden`, closed is `Closed` (except for the verdict
    /// correction), and a stale `If-Match` is refused now rather than at approval.
    pub(crate) async fn precheck(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
        action: Option<LifecycleAction>,
    ) -> Result<(CampaignRow, lifecycle::Role), Failure> {
        let which = repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let mut tx = self.begin_read(cx).await?;
        let row = repo::read_campaign(&mut tx, cx.principal(), which, false).await?;
        require_row(cx, Action::Write, &row.guard())?;
        self.project_writable(cx, row.guard().project).await?;
        let team = repo::team(&mut tx, row.id).await?;
        tx.rollback().await.map_err(Failure::from)?;
        let role = role_of(cx, &row, &team);
        if !role.edits() {
            return Err(CampaignsError::Forbidden.into());
        }
        if action != Some(LifecycleAction::CorrectVerdict) {
            require_open(&row)?;
        }
        check_version(expected, row.version)?;
        Ok((row, role))
    }

    /// Files a draft through the gate and returns the proposal key. A `deny` policy is kept as
    /// `Forbidden`; the draft is always held for review.
    async fn gate_draft(
        &self,
        cx: &Ctx,
        kind: &str,
        target: Option<&str>,
        payload: Value,
        expected: Option<Version>,
        acl: Option<ProposalAcl>,
    ) -> Result<ProposalRef, CampaignsError> {
        Ok(self
            .gate_draft_filed(cx, kind, target, payload, expected, acl)
            .await?
            .0)
    }

    /// As [`Self::gate_draft`], also saying whether the gate only recorded the intent
    /// (`record_only`), so nothing waits for review.
    pub(crate) async fn gate_draft_filed(
        &self,
        cx: &Ctx,
        kind: &str,
        target: Option<&str>,
        payload: Value,
        expected: Option<Version>,
        acl: Option<ProposalAcl>,
    ) -> Result<(ProposalRef, bool), CampaignsError> {
        self.module_access(cx, Action::Write)?;
        let scope = "campaigns:write".parse().map_err(unavailable)?;
        if agent_write_policy(cx.principal(), scope) == WriteDecision::Deny {
            return Err(CampaignsError::Forbidden);
        }
        let request = super::request::Request::current();
        let draft = ProposalDraft {
            kind: kind.to_owned(),
            target_ref: target
                .map(|t| t.parse().map_err(|_| CampaignsError::NotFound))
                .transpose()?,
            payload,
            rationale_md: request.as_ref().and_then(|r| r.reason.clone()),
            sources: Vec::new(),
            confidence: request.as_ref().and_then(|r| r.confidence),
            source_ref: None,
            reviewers: Vec::new(),
            // A tool call derives the key from its own, so a retry finds the same proposal.
            idempotency_key: request.as_ref().map_or_else(
                || Uuid::now_v7().to_string(),
                super::request::Request::gate_key,
            ),
            test: false,
            acl,
            review_required: true,
            project: None,
        };
        let outcome = self
            .proposals()?
            .gate(cx, draft)
            .await
            .map_err(|e| shell_failure(e, expected))?;
        match outcome {
            GateOutcome::Proposed(key) | GateOutcome::Pending(key) => Ok((
                ProposalRef {
                    key: key.to_string(),
                },
                false,
            )),
            GateOutcome::Recorded(key) => Ok((
                ProposalRef {
                    key: key.to_string(),
                },
                true,
            )),
            GateOutcome::Denied => Err(CampaignsError::Forbidden),
            // The handlers' floor and `review_required` make this impossible; a proposal that
            // applied anyway is reported as a failure so nobody retries a change that happened.
            GateOutcome::Applied { .. } => Err(unavailable("a commitment proposal was applied")),
        }
    }

    /// An agent's goal, patch of commitments, or both, as one `campaigns.commitment` proposal.
    pub(crate) async fn propose_commitment(
        &self,
        cx: &Ctx,
        key: &str,
        patch: Option<&CampaignPatch>,
        goal: Option<&SetGoal>,
        expected: Option<Version>,
    ) -> Result<ProposalRef, Failure> {
        self.enabled(cx)?;
        let base = expected.ok_or(CampaignsError::PreconditionRequired)?;
        let (row, _) = self.precheck(cx, key, expected, None).await?;
        if let Some(g) = goal {
            // The same early refusals the direct path gives.
            let status = wrapt_campaigns_api::CampaignStatus::parse(&row.status)
                .ok_or_else(|| unavailable("status"))?;
            let early = matches!(
                status,
                wrapt_campaigns_api::CampaignStatus::Draft
                    | wrapt_campaigns_api::CampaignStatus::Planned
            );
            if !early && super::goals::clean_reason(g)?.is_none() {
                return Err(CampaignsError::GoalReasonRequired.into());
            }
        }
        let payload = commitment_payload(patch, goal, base).map_err(unavailable)?;
        Ok(self
            .gate_draft(
                cx,
                COMMITMENT_KIND,
                Some(&row.key()),
                payload,
                expected,
                None,
            )
            .await?)
    }

    /// An agent's spend entry as one `campaigns.spend` proposal: a person's yes records it.
    pub(crate) async fn propose_spend(
        &self,
        cx: &Ctx,
        key: &str,
        entry: &wrapt_campaigns_api::NewSpend,
    ) -> Result<ProposalRef, Failure> {
        self.enabled(cx)?;
        let (row, _) = self.precheck(cx, key, None, None).await?;
        let company = self.company_currency(row.guard().project).await?;
        super::spend::check_new_spend(entry, &company)?;
        let payload = crate::apply::spend_payload(entry).map_err(unavailable)?;
        Ok(self
            .gate_draft(
                cx,
                crate::apply::SPEND_KIND,
                Some(&row.key()),
                payload,
                None,
                None,
            )
            .await?)
    }

    /// An agent's whole campaign plan as one `campaigns.plan` proposal: nothing is created until a
    /// person approves. The plan is checked as far as it can be without writing (names, dates,
    /// sizes, the goal's metric read as the caller).
    pub(crate) async fn propose_plan(
        &self,
        cx: &Ctx,
        plan: &CampaignPlan,
    ) -> Result<ProposalRef, Failure> {
        self.enabled(cx)?;
        self.module_access(cx, Action::Write)?;
        self.check_plan(cx, plan).await?;
        let acl =
            (plan.visibility == Some(wrapt_campaigns_api::Visibility::Restricted)).then(|| {
                let owner = plan
                    .owner
                    .map_or_else(|| cx.actor().user_id().as_uuid(), |u| u.as_uuid());
                ProposalAcl {
                    visibility: wrapt_authz::Visibility::Restricted,
                    acl_principals: vec![owner],
                    data_class: None,
                }
            });
        let payload = plan_payload(plan).map_err(unavailable)?;
        Ok(self
            .gate_draft(cx, PLAN_KIND, None, payload, None, acl)
            .await?)
    }

    /// An agent's lifecycle action as one `campaigns.transition` (or `campaigns.launch`)
    /// proposal.
    pub(crate) async fn propose_transition(
        &self,
        cx: &Ctx,
        key: &str,
        command: &LifecycleCommand,
        expected: Option<Version>,
    ) -> Result<Gated, Failure> {
        self.enabled(cx)?;
        let base = expected.ok_or(CampaignsError::PreconditionRequired)?;
        let action = command.action();
        // The role an action asks for beyond editing (reopen is an administrator's) is enforced
        // on the approver when the proposal applies, not on the agent that files it.
        let (row, _) = self.precheck(cx, key, expected, Some(action)).await?;
        let from = wrapt_campaigns_api::CampaignStatus::parse(&row.status)
            .ok_or_else(|| unavailable("status"))?;
        if lifecycle::closed_refuses(from, Some(action)) {
            return Err(CampaignsError::Closed.into());
        }
        match lifecycle::step(from, action)
            .ok_or(CampaignsError::InvalidTransition { from, action })?
        {
            Step::Noop => return Ok(Gated::NoChange),
            Step::Move(_) | Step::InPlace => {}
        }
        // A launch is its own kind (plan decision D1); every other action stays a transition.
        let (kind, payload) = if action == LifecycleAction::Launch {
            (LAUNCH_KIND, launch_payload(base))
        } else {
            (
                TRANSITION_KIND,
                transition_payload(command, base).map_err(unavailable)?,
            )
        };
        Ok(Gated::Proposed(
            self.gate_draft(cx, kind, Some(&row.key()), payload, expected, None)
                .await?,
        ))
    }

    /// Writes the `agent_action` audit row of an agent's write (90-day retention, privacy
    /// `expire`). Only agents are audited; a failure to write the row is logged, never returned,
    /// so the audit cannot turn a held proposal into an error that an agent would retry.
    pub(crate) async fn audit_agent(
        &self,
        cx: &Ctx,
        action: &str,
        key: Option<&str>,
        outcome: AuditOutcome<'_>,
    ) {
        if !is_agent(cx) {
            return;
        }
        let (outcome, proposal) = match outcome {
            AuditOutcome::Applied => ("applied", None),
            AuditOutcome::Proposed(p) => ("proposed", Some(p)),
            AuditOutcome::Refused => ("refused", None),
            AuditOutcome::Ignore => return,
        };
        let written = async {
            let mut tx = self.begin(cx).await?;
            let campaign = match key.and_then(repo::parse_key) {
                Some(repo::Which::Number(n)) => repo::campaign_id_of_number(&mut tx, n).await?,
                Some(repo::Which::Id(id)) => Some(id),
                None => None,
            };
            repo::insert_agent_action(
                &mut tx,
                &repo::AgentAction {
                    campaign,
                    action,
                    outcome,
                    proposal_key: proposal,
                    on_behalf_of: cx.principal().user_id.as_uuid(),
                    actor: serde_json::to_value(cx.actor()).map_err(unavailable)?,
                    at: cx.now(),
                },
            )
            .await?;
            tx.commit().await.map_err(Failure::from)
        }
        .await;
        if written.is_err() {
            tracing::warn!(action, "the agent action audit row could not be written");
        }
    }
}

/// How an agent's write ended, for the audit row.
pub(crate) enum AuditOutcome<'a> {
    Applied,
    Proposed(&'a str),
    Refused,
    /// An error that is not a refusal of a write (a missing campaign, invalid input).
    Ignore,
}

impl<'a> AuditOutcome<'a> {
    /// The audit outcome of a write that may have been held.
    pub(crate) fn of<T>(
        r: &'a Result<wrapt_campaigns_api::WriteOutcome<T>, CampaignsError>,
    ) -> Self {
        match r {
            Ok(wrapt_campaigns_api::WriteOutcome::Applied(_)) => Self::Applied,
            Ok(wrapt_campaigns_api::WriteOutcome::Proposed(p)) => Self::Proposed(&p.key),
            Err(e) => Self::of_error(e),
        }
    }

    /// The audit outcome of a write that is applied or fails.
    pub(crate) fn plain<T>(r: &'a Result<T, CampaignsError>) -> Self {
        match r {
            Ok(_) => Self::Applied,
            Err(e) => Self::of_error(e),
        }
    }

    fn of_error(e: &CampaignsError) -> Self {
        match e {
            CampaignsError::Forbidden
            | CampaignsError::AgentUnsupported
            | CampaignsError::CommitmentInCreate
            | CampaignsError::NotAdmin => Self::Refused,
            _ => Self::Ignore,
        }
    }
}
