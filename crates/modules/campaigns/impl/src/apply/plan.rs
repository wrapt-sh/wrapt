//! The `campaigns.plan` proposal (plan decision D8, amendment A1): an agent's whole campaign, a
//! draft with its goal, budget, tracked links, seed tasks, messages and measurement plan, created
//! when a person approves.
//!
//! Apply is a saga, because the tasks are made by another module and cannot share the transaction:
//!
//! 1. One Campaigns transaction creates the draft campaign with its goal and links and writes the
//!    saga row (`apply_ledger(proposal, 'plan_saga')`) holding the campaign key and which tasks are
//!    made. A retry finds the row and skips this step, so the proposal never makes a second
//!    campaign.
//! 2. Each task is made through Tasks with the stable key `plan:<proposal key>:<n>` and the
//!    campaign as its source; the saga row records it, so a retry makes only the missing ones.
//! 3. The ledger row of `apply` records the result in its own transaction. `Applied` is returned
//!    only after that; a crash between steps leaves the proposal retryable.
//!
//! A creation is not undone: `revert` is `Unsupported` (the campaign may have been worked on, and
//! deleting it would orphan the tasks that Tasks owns).

use std::sync::Arc;

use serde_json::{Map, Value, json};
use wrapt_campaigns_api::{CampaignPlan, NewCampaignTask};
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, DiffDoc, DiffField, ProposalAcl, ProposalView, Validated,
};

use super::{Handler, from_failure, invalid, ledger, redact, unknown};
use crate::repo;
use crate::service::{Service, in_tx};

/// A whole campaign plan, held for a person's yes.
pub const PLAN_KIND: &str = "campaigns.plan";

/// The saga's ledger operation.
const SAGA: &str = "plan_saga";

/// The payload of a `campaigns.plan` proposal.
pub(crate) fn plan_payload(plan: &CampaignPlan) -> Result<Value, serde_json::Error> {
    Ok(json!({ "plan": serde_json::to_value(plan)? }))
}

pub(super) fn plan_of(view: &ProposalView) -> Result<CampaignPlan, ApplyError> {
    let plan = view
        .payload
        .get("plan")
        .cloned()
        .ok_or_else(|| invalid("the plan is missing"))?;
    serde_json::from_value(plan).map_err(|_| invalid("the plan is invalid"))
}

/// The proposal's plan with the owner it stands for: the plan's own, else the person the agent
/// acted for.
fn effective(view: &ProposalView) -> Result<CampaignPlan, ApplyError> {
    let mut plan = plan_of(view)?;
    if plan.owner.is_none() {
        plan.owner = Some(UserId::from_uuid(view.created_by.as_uuid()));
    }
    Ok(plan)
}

fn acl_of(plan: &CampaignPlan) -> ProposalAcl {
    let restricted = plan.visibility == Some(wrapt_campaigns_api::Visibility::Restricted);
    ProposalAcl {
        visibility: if restricted {
            wrapt_authz::Visibility::Restricted
        } else {
            wrapt_authz::Visibility::Org
        },
        acl_principals: if restricted {
            plan.owner.map(|u| u.as_uuid()).into_iter().collect()
        } else {
            Vec::new()
        },
        data_class: None,
    }
}

/// What the fence says before a saga step.
enum Checkpoint {
    /// Go on, with the saga row as it now stands.
    Go(Value),
    /// The proposal is already applied: this is the result.
    Replayed(Value),
    /// This attempt is fenced.
    Fenced,
}

/// Reads the fence of `apply` before a step. `None` means go on; `Some` ends this attempt with the
/// recorded result or as fenced.
async fn checkpoint(
    s: &Service,
    cx: &Ctx,
    id: uuid::Uuid,
    through: i64,
) -> Result<Option<Result<Applied, ApplyError>>, ApplyError> {
    let seen = in_tx(&s.deps.db, cx, move |tx| {
        Box::pin(async move {
            let (fence, result) = ledger::lock(tx, id, "apply").await?;
            Ok(match result {
                Some(result) => Checkpoint::Replayed(result),
                None if through <= fence => Checkpoint::Fenced,
                None => Checkpoint::Go(Value::Null),
            })
        })
    })
    .await
    .map_err(|f| from_failure(f, false))?;
    Ok(match seen {
        Checkpoint::Go(_) => None,
        Checkpoint::Replayed(value) => Some(serde_json::from_value(value).map_err(|_| unknown())),
        Checkpoint::Fenced => Some(Err(ApplyError::Fenced)),
    })
}

enum Begun {
    Replayed(Value),
    Fenced,
    State(Value),
}

impl Handler {
    pub(super) async fn validate_plan(
        &self,
        s: &Service,
        cx: &Ctx,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        if edits.or(view.edits.as_ref()).is_some() {
            return Err(super::refused(
                wrapt_core::ErrorCode::Forbidden,
                "a plan is approved or rejected as it is",
            ));
        }
        let plan = effective(view)?;
        s.module_access(cx, wrapt_authz::Action::Write)
            .map_err(|e| super::from_error(e, false))?;
        s.check_plan(cx, &plan)
            .await
            .map_err(|f| from_failure(f, false))?;
        let value = serde_json::to_value(&plan).map_err(|_| unknown())?;
        let fields = value
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, v)| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty()))
            .map(|(k, _)| k.clone())
            .collect();
        Ok(Validated {
            version: None,
            fields,
            field_classes: Vec::new(),
            current: Map::new(),
            // A plan is never applied without a person.
            policy_floor: Some(wrapt_shell_api::PolicyFloor::Review),
            acl: Some(acl_of(&plan)),
        })
    }

    pub(super) async fn apply_plan(
        &self,
        s: &Service,
        cx: &Ctx,
        call: &ApplyCall<'_>,
    ) -> Result<Applied, ApplyError> {
        let view = call.view;
        if call.edits.or(view.edits.as_ref()).is_some() {
            return Err(super::refused(
                wrapt_core::ErrorCode::Forbidden,
                "a plan is approved or rejected as it is",
            ));
        }
        let plan = effective(view)?;
        let prepared = Arc::new(
            s.check_plan(cx, &plan)
                .await
                .map_err(|f| from_failure(f, false))?,
        );
        let tasks: Vec<NewCampaignTask> = plan.tasks.clone().unwrap_or_default();
        let id = view.id.as_uuid();
        let through = super::attempt(call.attempt);

        // Step 1: the draft, its goal and links, and the saga row, in one transaction.
        let slots = tasks.len();
        let begun = in_tx(&s.deps.db, cx, {
            let (s, caller, prepared) = (s.clone(), cx.clone(), prepared.clone());
            move |tx| {
                let (s, cx, prepared) = (s.clone(), caller.clone(), prepared.clone());
                Box::pin(async move {
                    let (fence, result) = ledger::lock(tx, id, "apply").await?;
                    if let Some(result) = result {
                        return Ok(Begun::Replayed(result));
                    }
                    if through <= fence {
                        return Ok(Begun::Fenced);
                    }
                    if let Some(state) = ledger::recorded(tx, id, SAGA).await? {
                        return Ok(Begun::State(state));
                    }
                    let (campaign, _, _) = s.create_prepared_tx(tx, &cx, &prepared).await?;
                    let state = json!({
                        "campaign": campaign.key,
                        "campaign_id": campaign.id.as_uuid(),
                        "version": campaign.version,
                        "done": vec![Value::Null; slots],
                    });
                    ledger::lock(tx, id, SAGA).await?;
                    ledger::record(tx, id, SAGA, &state).await?;
                    Ok(Begun::State(state))
                })
            }
        })
        .await
        .map_err(|f| from_failure(f, false))?;
        let mut state = match begun {
            Begun::Replayed(value) => {
                return serde_json::from_value(value).map_err(|_| unknown());
            }
            Begun::Fenced => return Err(ApplyError::Fenced),
            Begun::State(state) => state,
        };
        let key = state["campaign"].as_str().ok_or_else(unknown)?.to_owned();

        // Step 2: the tasks missing from the saga row, each under its stable key.
        let system = Ctx::system("campaigns.apply", s.deps.clock.clone());
        let which = repo::parse_key(&key).ok_or_else(unknown)?;
        for (n, task) in tasks.into_iter().enumerate() {
            if state["done"][n].is_string() {
                continue;
            }
            // A fenced attempt makes no further effect: the fence is read before every step.
            if let Some(stopped) = checkpoint(s, cx, id, through).await? {
                return stopped;
            }
            let row = {
                let mut tx = s.begin(&system).await.map_err(|f| from_failure(f, false))?;
                let read = repo::read_campaign(&mut tx, system.principal(), which, false).await;
                let _ = tx.rollback().await;
                read.map_err(|e| from_failure(e, false))?
            };
            let created = s
                .create_task_for(cx, &row, task, Some(format!("plan:{}:{n}", view.key)))
                .await
                .map_err(|f| from_failure(f, false))?;
            // Record the task with the fence read in the same transaction; the saga row is
            // merged, never overwritten, so a late attempt cannot erase another one's progress.
            let task_key = created.task_key;
            let merged = in_tx(&s.deps.db, cx, {
                let task_key = task_key.clone();
                move |tx| {
                    let task_key = task_key.clone();
                    Box::pin(async move {
                        let (fence, result) = ledger::lock(tx, id, "apply").await?;
                        if let Some(result) = result {
                            return Ok(Checkpoint::Replayed(result));
                        }
                        if through <= fence {
                            return Ok(Checkpoint::Fenced);
                        }
                        ledger::lock(tx, id, SAGA).await?;
                        let mut saved =
                            ledger::recorded(tx, id, SAGA).await?.unwrap_or(Value::Null);
                        saved["done"][n] = json!(task_key);
                        ledger::record(tx, id, SAGA, &saved).await?;
                        Ok(Checkpoint::Go(saved))
                    })
                }
            })
            .await
            .map_err(|f| from_failure(f, false))?;
            match merged {
                Checkpoint::Go(saved) => state = saved,
                Checkpoint::Replayed(value) => {
                    return serde_json::from_value(value).map_err(|_| unknown());
                }
                Checkpoint::Fenced => return Err(ApplyError::Fenced),
            }
        }

        // Step 3: the result, with the ledger row of `apply`.
        let applied = Applied {
            version: serde_json::from_value(state["version"].clone()).ok(),
            created_ref: key.parse().ok(),
            created_id: serde_json::from_value(state["campaign_id"].clone()).ok(),
            at: cx.now(),
            inverse: json!({"campaign": key, "tasks": state["done"]}),
        };
        let value = serde_json::to_value(&applied).map_err(|_| unknown())?;
        let recorded = in_tx(&s.deps.db, cx, move |tx| {
            let value = value.clone();
            Box::pin(async move {
                let (fence, result) = ledger::lock(tx, id, "apply").await?;
                if let Some(result) = result {
                    return Ok(Some(Some(result)));
                }
                // A fenced attempt never records the result (C8).
                if through <= fence {
                    return Ok(None);
                }
                ledger::record(tx, id, "apply", &value).await?;
                Ok(Some(None))
            })
        })
        .await
        .map_err(|f| from_failure(f, false))?;
        match recorded {
            None => Err(ApplyError::Fenced),
            Some(Some(first)) => serde_json::from_value(first).map_err(|_| unknown()),
            Some(None) => Ok(applied),
        }
    }

    pub(super) async fn diff_plan(&self, view: &ProposalView) -> Result<DiffDoc, ApplyError> {
        let plan = effective(view)?;
        let field = |label: &str, value: Value, ty: &str| DiffField {
            label: label.to_owned(),
            value,
            value_type: ty.to_owned(),
        };
        let section = |heading: String, body: String| json!({"heading": heading, "body": body});
        let mut fields = vec![field("Name", json!(redact(&plan.name)), "text")];
        if let Some(t) = plan.campaign_type {
            fields.push(field("Type", json!(t.as_str()), "enum"));
        }
        if let Some(o) = plan.owner {
            fields.push(field("Owner", json!([o.as_uuid()]), "people"));
        }
        if let Some(d) = plan.start {
            fields.push(field("Start", json!(d), "date"));
        }
        if let Some(d) = plan.end {
            fields.push(field("End", json!(d), "date"));
        }
        if let Some(b) = &plan.budget_planned {
            fields.push(field(
                "Budget",
                json!({"amount_minor": b.amount_minor, "currency": b.currency}),
                "money",
            ));
        }
        if let Some(g) = &plan.goal {
            fields.push(field(
                "Goal",
                json!(format!(
                    "{} target {} by {}",
                    g.metric_key, g.target, g.due_date
                )),
                "text",
            ));
        }
        // One field per section; an empty section is shown empty, never omitted.
        fields.push(field(
            "Channels",
            Value::Array(
                plan.channels
                    .iter()
                    .flatten()
                    .map(|c| section(redact(c), String::new()))
                    .collect(),
            ),
            "sections",
        ));
        fields.push(field(
            "Messages",
            Value::Array(
                plan.messages
                    .iter()
                    .flatten()
                    .map(|m| section(redact(&m.channel), redact(&m.text)))
                    .collect(),
            ),
            "sections",
        ));
        fields.push(field(
            "Tasks",
            Value::Array(
                plan.tasks
                    .iter()
                    .flatten()
                    .map(|t| {
                        let body = t.due_date.map(|d| format!("due {d}")).unwrap_or_default();
                        section(redact(&t.title), body)
                    })
                    .collect(),
            ),
            "sections",
        ));
        fields.push(field(
            "Links",
            Value::Array(
                plan.links
                    .iter()
                    .flatten()
                    .map(|l| {
                        section(
                            redact(&l.destination_url),
                            format!("{} / {}", redact(&l.utm_source), redact(&l.utm_medium)),
                        )
                    })
                    .collect(),
            ),
            "sections",
        ));
        fields.push(field(
            "Measurement plan",
            Value::Array(
                plan.measurement_plan
                    .iter()
                    .filter(|t| !t.trim().is_empty())
                    .map(|t| section("Measurement".to_owned(), redact(t)))
                    .collect(),
            ),
            "sections",
        ));
        Ok(DiffDoc::EntityCreate {
            entity_kind: "campaign".to_owned(),
            fields,
        })
    }
}
