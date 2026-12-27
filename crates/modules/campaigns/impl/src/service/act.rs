//! Lifecycle actions: one transition, one event, idempotent when the result state is reached.

use serde_json::json;
use wrapt_authz::Action;
use wrapt_campaigns_api::{
    Campaign, CampaignClosedV1, CampaignCompletedV1, CampaignLaunchedV1, CampaignMeasuringV1,
    CampaignPausedV1, CampaignReopenedV1, CampaignResumedV1, CampaignStatus, CampaignStoppedV1,
    CampaignUpdatedV1, CampaignsError, CloseCampaign, CorrectVerdict, FieldChange,
    LifecycleAction as A, LifecycleCommand, NewVerdict, PauseCampaign, ReopenCampaign,
    StopCampaign, VerdictComputed, VerdictWaiver, WindowKey, WriteOutcome,
};
use wrapt_core::{Ctx, Version};
use wrapt_db::Tx;
use wrapt_graph::EntityMetaPatch;

use super::gate::Gated;
use super::readouts::windows_of;
use super::view::StoredVerdict;
use super::write::{check_version, money};
use super::{
    Failure, Service, in_tx, invalid, is_agent, next_version, require_row, role_of, unavailable,
};
use crate::events::facets;
use crate::lead_repo;
use crate::lifecycle::{
    self, LaunchFacts, PlanFacts, Role, Step, check_close, check_launch, check_plan, check_stop,
};
use crate::repo::{self, CampaignRow, Which};
use crate::verdict::{self, VerdictError};
use crate::windows::date_of;

const MAX_NOTE: usize = 2000;
const MAX_LEARN: usize = 4000;

fn note(text: Option<&str>, pointer: &str) -> Result<Option<String>, CampaignsError> {
    match text.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) if t.chars().count() > MAX_NOTE => {
            Err(invalid(pointer, "The note is at most 2000 characters."))
        }
        Some(t) => Ok(Some(t.to_owned())),
        None => Ok(None),
    }
}

fn required_text(text: &str, pointer: &str, max: usize) -> Result<String, CampaignsError> {
    let t = text.trim();
    if t.is_empty() || t.chars().count() > max {
        return Err(invalid(
            pointer,
            "The text is required and too long texts are refused.",
        ));
    }
    Ok(t.to_owned())
}

impl Service {
    pub(crate) async fn act_in(
        &self,
        cx: &Ctx,
        key: &str,
        command: LifecycleCommand,
        expected: Option<Version>,
    ) -> Result<WriteOutcome<Campaign>, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        self.prep_command(&command)?;
        if is_agent(cx) {
            // Every lifecycle action of an agent is a proposal.
            if expected.is_none() {
                return Err(CampaignsError::PreconditionRequired.into());
            }
            return match self.propose_transition(cx, key, &command, expected).await? {
                Gated::Proposed(p) => Ok(WriteOutcome::Proposed(p)),
                // Already in the state the action leads to: nothing to propose.
                Gated::NoChange => Ok(WriteOutcome::Applied(self.get_in(cx, key).await?)),
            };
        }
        // The close's computed verdict is read before the transaction: ports never run inside one.
        let computed = self.precompute_close(cx, key, &command).await;
        let (s, caller) = (self.clone(), cx.clone());
        let cmd = command.clone();
        let (campaign, _) = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, cmd, computed) = (s.clone(), caller.clone(), cmd.clone(), computed.clone());
            Box::pin(async move { s.act_tx(tx, &cx, which, cmd, expected, computed).await })
        })
        .await?;
        Ok(WriteOutcome::Applied(campaign))
    }

    /// Checks an action's input before any row is touched.
    pub(crate) fn prep_command(&self, command: &LifecycleCommand) -> Result<(), CampaignsError> {
        match command {
            LifecycleCommand::Pause(PauseCampaign { note: n }) => {
                note(n.as_deref(), "/note")?;
            }
            LifecycleCommand::Stop(StopCampaign { note: n, .. }) => {
                note(n.as_deref(), "/note")?;
            }
            LifecycleCommand::Reopen(ReopenCampaign { reason }) => {
                required_text(reason, "/reason", 500)?;
            }
            LifecycleCommand::CorrectVerdict(CorrectVerdict { learn, reason }) => {
                required_text(learn, "/learn", MAX_LEARN)?;
                required_text(reason, "/reason", 500)?;
            }
            LifecycleCommand::Close(CloseCampaign { verdict }) => {
                required_text(&verdict.learn, "/verdict/learn", MAX_LEARN)?;
                if let Some(m) = &verdict.cost_per_result {
                    money(m, "/verdict/cost_per_result")?;
                }
                if let Some(o) = &verdict.override_ {
                    required_text(&o.reason, "/verdict/override/reason", 500)?;
                }
                if let Some(w) = &verdict.waive {
                    required_text(&w.reason, "/verdict/waive/reason", 500)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The verdict a `close` computes (decision 11); `None` for any other action or when the goal
    /// cannot be measured.
    pub(crate) async fn precompute_close(
        &self,
        cx: &Ctx,
        key: &str,
        command: &LifecycleCommand,
    ) -> Option<VerdictComputed> {
        if matches!(command, LifecycleCommand::Close(_)) {
            self.computed_for_close(cx, key).await
        } else {
            None
        }
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) async fn act_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        command: LifecycleCommand,
        expected: Option<Version>,
        computed: Option<VerdictComputed>,
    ) -> Result<(Campaign, bool), Failure> {
        let action = command.action();
        let old = repo::read_campaign(tx, cx.principal(), which, true).await?;
        require_row(cx, Action::Write, &old.guard())?;
        self.project_writable(cx, old.guard().project).await?;
        let team = repo::team(tx, old.id).await?;
        let role = role_of(cx, &old, &team);
        if !role.edits() {
            return Err(CampaignsError::Forbidden.into());
        }
        action_allowed(role, action)?;
        let from = CampaignStatus::parse(&old.status).ok_or_else(|| unavailable("status"))?;
        if lifecycle::closed_refuses(from, Some(action)) {
            return Err(CampaignsError::Closed.into());
        }
        check_version(expected, old.version)?;
        let step = lifecycle::step(from, action)
            .ok_or(CampaignsError::InvalidTransition { from, action })?;
        if step == Step::Noop {
            if action == A::Stop && old.stop_cancel_pending {
                // A6: a replayed stop finishes what a failed job left undone.
                self.enqueue_job(tx, crate::jobs::CANCEL_TASKS, &old)
                    .await?;
            }
            return Ok((self.campaign_view(tx, cx, &old).await?, false));
        }
        let mut r = old.clone();
        let now = cx.now();
        let mut launched = false;
        match &command {
            LifecycleCommand::Plan => {
                check_plan(&PlanFacts {
                    owner_set: true,
                    start: old.start_date,
                    channels: &old.channels,
                })
                .map_err(guard)?;
            }
            LifecycleCommand::Launch => {
                let goal = repo::current_goal(tx, old.id).await?;
                let has_link = repo::has_tracked_link(tx, old.id).await?;
                check_launch(&LaunchFacts {
                    has_goal: goal.is_some(),
                    slug: &old.slug,
                    has_tracked_link: has_link,
                    not_trackable_reason: old.not_trackable_reason.as_deref(),
                })
                .map_err(guard)?;
                if let Some(g) = goal.filter(|g| g.metric_version.is_none()) {
                    // A7: the goal is pinned to the catalog's current version at launch.
                    let metric = self
                        .deps
                        .metrics
                        .metric(cx, &g.metric_key)
                        .await
                        .map_err(unavailable)?
                        .ok_or(CampaignsError::UnknownMetric)?;
                    repo::pin_goal(tx, old.id, g.version, metric.version).await?;
                }
                r.launched_at = Some(now);
                launched = true;
            }
            LifecycleCommand::Pause(p) => {
                r.paused_note = note(p.note.as_deref(), "/note")?;
            }
            LifecycleCommand::Resume => r.paused_note = None,
            LifecycleCommand::Stop(s) => {
                check_stop(Some(s.reason)).map_err(guard)?;
                r.stop_reason = Some(s.reason.as_str().to_owned());
                r.stop_note = note(s.note.as_deref(), "/note")?;
                r.stop_by = Some(cx.actor().user_id().as_uuid());
                r.stopped_at = Some(now);
                r.paused_note = None;
                // A6: the durable flag that the `campaigns.cancel_tasks` job works off.
                r.stop_cancel_pending = s.open_tasks == wrapt_campaigns_api::OpenTasks::Cancel;
            }
            LifecycleCommand::Complete => r.completed_at = Some(now),
            LifecycleCommand::Measure => {}
            LifecycleCommand::Close(CloseCampaign { verdict }) => {
                // The computed verdict decides `met` unless the closer overrides it with a reason.
                let resolved = verdict::resolve(
                    computed.as_ref().map(|c| c.met),
                    verdict.met,
                    verdict.override_.as_ref().map(|o| o.reason.as_str()),
                )
                .map_err(|e| match e {
                    VerdictError::OverrideReasonRequired => CampaignsError::OverrideReasonRequired,
                    VerdictError::MetRequired => invalid(
                        "/verdict/met",
                        "Required when the goal could not be evaluated.",
                    ),
                })?;
                let waived = self.close_checks(tx, cx, &old, verdict).await?;
                r.verdict = Some(
                    serde_json::to_value(StoredVerdict {
                        met: resolved.met,
                        decision: verdict.decision,
                        cost_per_result: verdict.cost_per_result.clone(),
                        learn: verdict.learn.trim().to_owned(),
                        computed: computed.clone(),
                        override_: verdict.override_.clone(),
                        waiver: verdict.waive.as_ref().map(|w| VerdictWaiver {
                            reason: w.reason.trim().to_owned(),
                            windows: waived.clone(),
                        }),
                        corrections: Vec::new(),
                        by: cx.actor().user_id().as_uuid(),
                        at: now,
                    })
                    .map_err(unavailable)?,
                );
                r.closed_at = Some(now);
                r.paused_note = None;
                let _ = waived;
            }
            LifecycleCommand::Reopen(_) => {
                r.stopped_at = None;
                r.stop_reason = None;
                r.stop_note = None;
                r.stop_by = None;
                r.stop_cancel_pending = false;
            }
            LifecycleCommand::CorrectVerdict(c) => {
                let mut v: StoredVerdict = serde_json::from_value(
                    old.verdict.clone().ok_or_else(|| unavailable("verdict"))?,
                )
                .map_err(unavailable)?;
                v.corrections.push(super::view::StoredCorrection {
                    at: now,
                    by: cx.actor().user_id().as_uuid(),
                    reason: c.reason.trim().to_owned(),
                    was: std::mem::replace(&mut v.learn, c.learn.trim().to_owned()),
                });
                r.verdict = Some(serde_json::to_value(v).map_err(unavailable)?);
            }
        }
        if let Step::Move(to) = step {
            r.status = to.as_str().to_owned();
        }
        r.version = next_version(old.version)?;
        r.updated_at = now;
        r.updated_by = cx.actor().user_id().as_uuid();
        r.updated_via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        repo::save_campaign(tx, &r).await?;
        if launched {
            // Decision 10: the launch annotation is made by a job queued in this transaction, so
            // a launch that commits always gets one, on the direct and the proposal path alike.
            self.enqueue_job(tx, crate::jobs::ANNOTATE_LAUNCH, &r)
                .await?;
        }
        if matches!(command, LifecycleCommand::Stop(_)) && r.stop_cancel_pending {
            // A6: the open tasks are cancelled by a job; the flag stays until none is open.
            self.enqueue_job(tx, crate::jobs::CANCEL_TASKS, &r).await?;
        }
        // Pauses are recorded so pacing leaves the paused days out (decision 13).
        if from == CampaignStatus::Paused && r.status != "paused" {
            lead_repo::close_pause(tx, r.id, now).await?;
        } else if from != CampaignStatus::Paused && r.status == "paused" {
            lead_repo::open_pause(tx, r.id, now).await?;
        }
        if r.status != old.status {
            self.deps
                .graph
                .update_entity(
                    tx,
                    r.id,
                    EntityMetaPatch {
                        title: None,
                        chip_state: Some(Some(r.status.clone())),
                        acl: None,
                    },
                )
                .await?;
        }
        self.emit_action(tx, &command, from, &old, &r).await?;
        let view = self.campaign_view(tx, cx, &r).await?;
        Ok((view, launched))
    }

    /// The close guards (a verdict, every window taken or waived) and the waiver rows for the
    /// windows that are neither; returns the waived windows.
    async fn close_checks(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &CampaignRow,
        verdict: &NewVerdict,
    ) -> Result<Vec<WindowKey>, Failure> {
        let rows = repo::readouts(tx, row.id).await?;
        let windows = windows_of(row, &rows, date_of(cx.now()));
        let reason = verdict.waive.as_ref().map(|w| w.reason.as_str());
        let open = check_close(true, &windows, reason).map_err(guard)?;
        let mut waived = Vec::new();
        for w in open {
            repo::insert_waiver(
                tx,
                row.id,
                w.key.as_str(),
                reason.unwrap_or_default().trim(),
                cx.actor().user_id().as_uuid(),
                cx.now(),
                w.from,
            )
            .await?;
            waived.push(w.key);
        }
        Ok(waived)
    }

    async fn emit_action(
        &self,
        tx: &mut Tx,
        command: &LifecycleCommand,
        from: CampaignStatus,
        old: &CampaignRow,
        r: &CampaignRow,
    ) -> Result<(), Failure> {
        let f = facets(&r.status, &r.kind);
        match command {
            LifecycleCommand::Plan => {
                let mut changes = std::collections::BTreeMap::new();
                changes.insert(
                    "status".to_owned(),
                    FieldChange {
                        from: json!(old.status),
                        to: json!(r.status),
                    },
                );
                self.emit(
                    tx,
                    "campaigns.campaign.updated",
                    r,
                    &CampaignUpdatedV1 {
                        changes,
                        ..Default::default()
                    },
                    f,
                )
                .await
            }
            LifecycleCommand::Launch => {
                self.emit(
                    tx,
                    "campaigns.campaign.launched",
                    r,
                    &CampaignLaunchedV1 { from },
                    f,
                )
                .await
            }
            LifecycleCommand::Pause(p) => {
                let payload = CampaignPausedV1 {
                    has_note: r.paused_note.is_some() || p.note.is_some(),
                };
                self.emit(tx, "campaigns.campaign.paused", r, &payload, f)
                    .await
            }
            LifecycleCommand::Resume => {
                self.emit(
                    tx,
                    "campaigns.campaign.resumed",
                    r,
                    &CampaignResumedV1 {},
                    f,
                )
                .await
            }
            LifecycleCommand::Stop(s) => {
                let payload = CampaignStoppedV1 {
                    from,
                    reason: s.reason,
                    open_tasks: s.open_tasks,
                };
                self.emit(tx, "campaigns.campaign.stopped", r, &payload, f)
                    .await
            }
            LifecycleCommand::Complete => {
                self.emit(
                    tx,
                    "campaigns.campaign.completed",
                    r,
                    &CampaignCompletedV1 {},
                    f,
                )
                .await
            }
            LifecycleCommand::Measure => {
                self.emit(
                    tx,
                    "campaigns.campaign.measuring",
                    r,
                    &CampaignMeasuringV1 { from },
                    f,
                )
                .await
            }
            LifecycleCommand::Close(c) => {
                let stored = r
                    .verdict
                    .as_ref()
                    .and_then(|v| serde_json::from_value::<StoredVerdict>(v.clone()).ok());
                let met = stored.as_ref().is_some_and(|v| v.met);
                let waived = stored
                    .and_then(|v| v.waiver)
                    .map(|w| w.windows)
                    .unwrap_or_default();
                let payload = CampaignClosedV1 {
                    met,
                    decision: c.verdict.decision,
                    waived,
                };
                self.emit(tx, "campaigns.campaign.closed", r, &payload, f)
                    .await
            }
            LifecycleCommand::Reopen(x) => {
                let payload = CampaignReopenedV1 {
                    reason: x.reason.trim().to_owned(),
                };
                self.emit(tx, "campaigns.campaign.reopened", r, &payload, f)
                    .await
            }
            LifecycleCommand::CorrectVerdict(_) => {
                let count = |row: &CampaignRow| {
                    row.verdict
                        .as_ref()
                        .and_then(|v| v.get("corrections"))
                        .and_then(|c| c.as_array())
                        .map_or(0, Vec::len)
                };
                let mut changes = std::collections::BTreeMap::new();
                changes.insert(
                    "verdict.corrections".to_owned(),
                    FieldChange {
                        from: json!(count(old)),
                        to: json!(count(r)),
                    },
                );
                self.emit(
                    tx,
                    "campaigns.campaign.updated",
                    r,
                    &CampaignUpdatedV1 {
                        changes,
                        ..Default::default()
                    },
                    f,
                )
                .await
            }
        }
    }
}

/// The roles an action asks for beyond editing: reopen is an administrator's, measure and the
/// verdict correction are the owner's or an administrator's.
pub(crate) fn action_allowed(role: Role, action: A) -> Result<(), CampaignsError> {
    match action {
        A::Reopen if role != Role::Admin => Err(CampaignsError::NotAdmin),
        A::Measure | A::CorrectVerdict if !matches!(role, Role::Admin | Role::Owner) => {
            Err(CampaignsError::Forbidden)
        }
        _ => Ok(()),
    }
}

fn guard(g: wrapt_campaigns_api::GuardKind) -> CampaignsError {
    CampaignsError::GuardFailed { guard: g }
}
