//! The `campaigns.launch` proposal (plan decision D1): planned to live and nothing else. Pause,
//! resume, stop, complete, close and reopen stay on `campaigns.transition`, so proposals already
//! in the queue keep applying. The preview is the launch checklist; the guards of the direct path
//! (a goal, a slug, a tracked link or a reason for not tracking) run when it applies, and the
//! launch annotation is written after the commit, best effort, as for a direct launch.

use serde_json::{Map, Value, json};
use wrapt_authz::Action;
use wrapt_campaigns_api::{CampaignStatus, CampaignsError, LifecycleAction as A, LifecycleCommand};
use wrapt_core::{Ctx, ErrorCode, Version};
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, DiffDoc, DiffRow, DiffValueType, PolicyFloor, ProposalView,
    Validated,
};

use super::{
    Handler, base_version, classes, from_error, label, read_target, refused, target, unknown, work,
};
use crate::lifecycle::{self, Step};
use crate::repo;
use crate::service::{Service, require_row, role_of};

/// A launch: a planned campaign goes live.
pub const LAUNCH_KIND: &str = "campaigns.launch";

/// The payload of a `campaigns.launch` proposal.
pub(crate) fn launch_payload(base: Version) -> Value {
    json!({ "base_version": base })
}

impl Handler {
    pub(super) async fn validate_launch(
        &self,
        s: &Service,
        cx: &Ctx,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        if edits.or(view.edits.as_ref()).is_some() {
            return Err(refused(
                ErrorCode::Forbidden,
                "a launch has nothing to edit",
            ));
        }
        let (_, which) = target(view)?;
        let (row, team, _) = read_target(s, cx, which).await?;
        require_row(cx, Action::Write, &row.guard()).map_err(|e| from_error(e, false))?;
        if !role_of(cx, &row, &team).edits() {
            return Err(from_error(CampaignsError::Forbidden, false));
        }
        let from = CampaignStatus::parse(&row.status).ok_or_else(unknown)?;
        if lifecycle::closed_refuses(from, Some(A::Launch)) {
            return Err(from_error(CampaignsError::Closed, false));
        }
        // Planned to live only; a campaign that is already live has nothing left to launch.
        if from != CampaignStatus::Planned
            || lifecycle::step(from, A::Launch) != Some(Step::Move(CampaignStatus::Live))
        {
            return Err(from_error(
                CampaignsError::InvalidTransition {
                    from,
                    action: A::Launch,
                },
                false,
            ));
        }
        let mut current = Map::new();
        current.insert("status".to_owned(), json!(row.status));
        Ok(Validated {
            version: Some(row.version),
            fields: vec!["status".to_owned()],
            field_classes: classes(&row),
            current,
            policy_floor: Some(PolicyFloor::Review),
            acl: None,
        })
    }

    pub(super) async fn apply_launch(
        &self,
        s: &Service,
        cx: &Ctx,
        call: &ApplyCall<'_>,
    ) -> Result<Applied, ApplyError> {
        let view = call.view.clone();
        let (_, which) = target(&view)?;
        let base = base_version(&view)?;
        if call.edits.or(view.edits.as_ref()).is_some() {
            return Err(refused(
                ErrorCode::Forbidden,
                "a launch has nothing to edit",
            ));
        }
        let change = work(move |s, tx, cx| {
            Box::pin(async move {
                let before = repo::read_campaign(tx, cx.principal(), which, true).await?;
                crate::service::check_version(Some(base), before.version)?;
                // Planned to live only: a later pause or stop does not turn this into a resume.
                if before.status != CampaignStatus::Planned.as_str() {
                    let from = CampaignStatus::parse(&before.status);
                    return Err(match from {
                        Some(from) => CampaignsError::InvalidTransition {
                            from,
                            action: A::Launch,
                        },
                        None => CampaignsError::Unavailable,
                    }
                    .into());
                }
                let (campaign, launched) = s
                    .act_tx(tx, cx, which, LifecycleCommand::Launch, Some(base), None)
                    .await?;
                Ok(Applied {
                    version: Some(campaign.version),
                    created_ref: None,
                    created_id: None,
                    at: cx.now(),
                    inverse: json!({
                        "action": A::Launch.as_str(),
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

    pub(super) async fn diff_launch(
        &self,
        s: &Service,
        cx: &Ctx,
        view: &ProposalView,
    ) -> Result<DiffDoc, ApplyError> {
        let (_, which) = target(view)?;
        let (row, team, goal) = read_target(s, cx, which).await?;
        let confidence = view.payload.get("confidence").and_then(Value::as_f64);
        let row_of =
            |field: &str, value_type: DiffValueType, before: Value, after: Value| DiffRow {
                field: field.to_owned(),
                label: label(field),
                value_type,
                before,
                after,
                source: None,
                confidence,
                edited: None,
                proposed: None,
            };
        let from = view
            .applied
            .as_ref()
            .and_then(|a| a.inverse.get("from_status").cloned())
            .or_else(|| {
                view.validated
                    .as_ref()
                    .and_then(|v| v.get("status"))
                    .cloned()
            })
            .unwrap_or_else(|| json!(row.status));
        let mut rows = vec![row_of(
            "status",
            DiffValueType::Enum,
            from,
            json!(CampaignStatus::Live.as_str()),
        )];
        // The checklist a person reads before saying yes: what the campaign launches with. Each
        // row shows the same value before and after; nothing but the status changes.
        let date = |d: &Option<wrapt_core::Date>| serde_json::to_value(d).unwrap_or(Value::Null);
        let mut check = |field: &str, value_type: DiffValueType, value: Value| {
            rows.push(row_of(field, value_type, value.clone(), value));
        };
        check("owner", DiffValueType::People, json!([row.owner_id]));
        check("team", DiffValueType::People, json!(team));
        check("start", DiffValueType::Date, date(&row.start_date));
        check("end", DiffValueType::Date, date(&row.end_date));
        check(
            "goal",
            DiffValueType::Text,
            goal.as_ref().map_or(Value::Null, |g| {
                json!(format!(
                    "{} target {} by {}",
                    g.metric_key, g.target, g.due_date
                ))
            }),
        );
        let has_link = {
            let mut tx = s
                .begin(cx)
                .await
                .map_err(|f| super::from_failure(f, false))?;
            let found = repo::has_tracked_link(&mut tx, row.id).await;
            let _ = tx.rollback().await;
            found.map_err(|e| super::from_failure(e, false))?
        };
        check(
            "links",
            DiffValueType::Text,
            json!(if has_link {
                "tracked links in place".to_owned()
            } else if let Some(reason) = &row.not_trackable_reason {
                format!("not tracked: {}", super::redact(reason))
            } else {
                "no tracked link and no reason for not tracking".to_owned()
            }),
        );
        check(
            "budget_planned",
            DiffValueType::Money,
            match (row.budget_planned_minor, &row.budget_currency) {
                (Some(amount_minor), Some(currency)) => {
                    json!({"amount_minor": amount_minor, "currency": currency})
                }
                _ => Value::Null,
            },
        );
        Ok(DiffDoc::EntityPatch { rows })
    }
}
