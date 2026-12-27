//! Agent write classification (plan amendment A1). An agent's descriptive
//! edits of an existing campaign and the creation of a draft without goal, budget or tasks are
//! direct; goal, target, budget and every status change are proposals; spend and delete are
//! refused. The gate that submits proposals is CM1 group B4: until it is wired, the service
//! refuses a proposal-class write from an agent instead of applying it.

use wrapt_authz::{WriteDecision, agent_write_policy};
use wrapt_campaigns_api::{CampaignPatch, CampaignsError, CreateCampaign};
use wrapt_core::Ctx;
use wrapt_core::actor::{Actor, AgentKind};
use wrapt_core::principal::{PolicyMode, PrincipalKind};

/// Who is calling (plan amendment A2): a person, or one of three kinds of agent. A personal access
/// token is an external agent and takes the agent path like the MCP gateway does for Boards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Caller {
    Person,
    Thread,
    Loop,
    Pat,
}

impl Caller {
    pub(crate) fn of(cx: &Ctx) -> Self {
        let principal = cx.principal();
        if let Actor::Agent { agent, .. } = cx.actor() {
            return match agent.kind {
                // An Ask turn reads for the person, as a thread does (ADR-0129).
                AgentKind::Thread | AgentKind::Ask => Self::Thread,
                AgentKind::LoopRun => Self::Loop,
            };
        }
        if let Some(scope) = &principal.agent {
            return if scope.subject.to_string().starts_with("L-") {
                Self::Loop
            } else {
                Self::Thread
            };
        }
        match principal.kind {
            PrincipalKind::Agent => Self::Thread,
            PrincipalKind::Pat => Self::Pat,
            _ => Self::Person,
        }
    }

    pub(crate) fn is_agent(self) -> bool {
        self != Self::Person
    }

    /// The source an agent's writes are counted under: the thread or loop-run reference, or
    /// `pat` for an external agent (the user id follows in the actor key).
    pub(crate) fn source(cx: &Ctx) -> Option<String> {
        if Self::of(cx) == Self::Person {
            return None;
        }
        match (cx.actor(), &cx.principal().agent) {
            (Actor::Agent { agent, .. }, _) => Some(agent.reference.to_string()),
            (_, Some(scope)) => Some(scope.subject.to_string()),
            _ => Some("pat".to_owned()),
        }
    }

    /// `<source>:<user id>`: the key idempotency rows and the rate limit are scoped by.
    pub(crate) fn actor_key(cx: &Ctx) -> String {
        format!(
            "{}:{}",
            Self::source(cx).unwrap_or_else(|| "person".to_owned()),
            cx.principal().user_id
        )
    }
}

/// What the token's `campaigns:write` policy says about a direct-class write. The campaign's own
/// agent policy does not exist in CM1, so the token policy alone decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direct {
    /// Apply now.
    Apply,
    /// `record_only`: nothing changes, the intent is recorded.
    Record,
}

/// The token policy for a write of the direct class.
///
/// # Errors
/// `Forbidden` for `deny`, `review` and `direct_above`: only a `direct` grant writes without
/// review (CM1), and `record_only` records the intent.
pub(crate) fn direct_policy(cx: &Ctx) -> Result<Direct, CampaignsError> {
    let scope = "campaigns:write"
        .parse()
        .map_err(|_| CampaignsError::Unavailable)?;
    match agent_write_policy(cx.principal(), scope) {
        WriteDecision::Apply => Ok(Direct::Apply),
        WriteDecision::Deny => Err(CampaignsError::Forbidden),
        WriteDecision::Gate(PolicyMode::RecordOnly) => Ok(Direct::Record),
        WriteDecision::Gate(_) => Err(CampaignsError::Forbidden),
    }
}

/// What a tool says of a campaign it created or changed: no people, no free text.
pub(crate) fn applied_value(campaign: &wrapt_campaigns_api::Campaign) -> serde_json::Value {
    serde_json::json!({
        "status": "applied",
        "campaign": campaign.key,
        "name": campaign.name,
        "slug": campaign.slug,
        "state": campaign.status,
        "version": campaign.version,
    })
}

/// What a tool says of a link batch it created.
pub(crate) fn links_value(
    key: &str,
    links: &[wrapt_campaigns_api::NewLinkResult],
) -> serde_json::Value {
    let warnings: Vec<&String> = links.iter().flat_map(|l| l.warnings.iter()).collect();
    serde_json::json!({
        "status": "applied",
        "campaign": key,
        "links": links.iter().map(|l| &l.link).collect::<Vec<_>>(),
        "warnings": warnings,
    })
}

/// What a tool says of a partner it created or changed: ids, stage and version only, no names and
/// no text, so a replay discloses nothing the caller has since lost (plan D5).
pub(crate) fn partner_value(
    campaign: &str,
    id: uuid::Uuid,
    stage: wrapt_campaigns_api::PartnerStage,
    version: wrapt_core::Version,
) -> serde_json::Value {
    serde_json::json!({
        "status": "applied",
        "campaign": campaign,
        "partner_id": id,
        "stage": stage.as_str(),
        "version": version,
    })
}

/// What a tool says of a feedback item it added or routed: ids and keys only.
pub(crate) fn feedback_value(
    campaign: &str,
    partner: uuid::Uuid,
    feedback: &crate::partner_repo::FeedbackRow,
) -> serde_json::Value {
    feedback_json(
        campaign,
        partner,
        feedback.id,
        feedback.task_key.as_deref(),
        feedback.product_note_key.as_deref(),
    )
}

/// The same value from the pieces, for a caller that holds the DTO and not the row.
pub(crate) fn feedback_json(
    campaign: &str,
    partner: uuid::Uuid,
    feedback: uuid::Uuid,
    task_key: Option<&str>,
    product_note_key: Option<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "status": "applied",
        "campaign": campaign,
        "partner_id": partner,
        "feedback_id": feedback,
        "task_key": task_key,
        "product_note_key": product_note_key,
    })
}

/// How an agent's write is treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    /// Applied immediately, within the grant's policy.
    Direct,
    /// Held for review through the proposal gate.
    Proposal,
}

/// A goal set or change is always a proposal.
pub(crate) const GOAL: Class = Class::Proposal;

/// A patch is direct only when every field it touches is descriptive: name, description,
/// audience, channels and the links and assets list. Anything else (budget, dates, owner, team,
/// type, visibility, slug, the not-trackable reason) is a commitment.
pub(crate) fn classify_patch(patch: &CampaignPatch) -> Class {
    let commitment = patch.campaign_type.is_some()
        || patch.owner.is_some()
        || patch.team.is_some()
        || patch.start.is_some()
        || patch.end.is_some()
        || patch.budget_planned.is_some()
        || patch.visibility.is_some()
        || patch.slug.is_some()
        || patch.not_trackable_reason.is_some();
    if commitment {
        Class::Proposal
    } else {
        Class::Direct
    }
}

/// Whether a create body carries a commitment an agent may not make in the same call.
pub(crate) fn commitment_in_create(input: &CreateCampaign) -> bool {
    input.goal.is_some() || input.budget_planned.is_some() || input.seed_tasks == Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrapt_campaigns_api::{CampaignType, Money, SetGoal};

    #[test]
    fn descriptive_patches_are_direct_and_commitments_are_proposals() {
        let direct = CampaignPatch {
            name: Some("New name".into()),
            description: Some(None),
            audience: Some("Developers".into()),
            channels: Some(vec!["linkedin".into()]),
            links: Some(vec![]),
            ..CampaignPatch::default()
        };
        assert_eq!(classify_patch(&direct), Class::Direct);
        assert_eq!(classify_patch(&CampaignPatch::default()), Class::Direct);
        for p in [
            CampaignPatch {
                budget_planned: Some(Some(Money {
                    amount_minor: 1,
                    currency: "USD".into(),
                })),
                ..CampaignPatch::default()
            },
            CampaignPatch {
                budget_planned: Some(None),
                ..CampaignPatch::default()
            },
            CampaignPatch {
                campaign_type: Some(CampaignType::Event),
                ..CampaignPatch::default()
            },
            CampaignPatch {
                start: Some(None),
                ..CampaignPatch::default()
            },
            CampaignPatch {
                visibility: Some(wrapt_campaigns_api::Visibility::Org),
                ..CampaignPatch::default()
            },
            CampaignPatch {
                slug: Some("abc".into()),
                ..CampaignPatch::default()
            },
            CampaignPatch {
                not_trackable_reason: Some(None),
                ..CampaignPatch::default()
            },
            CampaignPatch {
                team: Some(vec![]),
                ..CampaignPatch::default()
            },
        ] {
            assert_eq!(classify_patch(&p), Class::Proposal, "{p:?}");
        }
    }

    #[test]
    fn a_create_with_goal_budget_or_seed_tasks_is_a_commitment() {
        let plain = CreateCampaign {
            name: "Webinar".into(),
            ..CreateCampaign::default()
        };
        assert!(!commitment_in_create(&plain));
        assert!(!commitment_in_create(&CreateCampaign {
            seed_tasks: Some(false),
            ..plain.clone()
        }));
        assert!(commitment_in_create(&CreateCampaign {
            seed_tasks: Some(true),
            ..plain.clone()
        }));
        assert!(commitment_in_create(&CreateCampaign {
            budget_planned: Some(Money {
                amount_minor: 0,
                currency: "USD".into()
            }),
            ..plain.clone()
        }));
        let goal = SetGoal {
            metric_key: "MET-1".into(),
            model: None,
            target: 1.0,
            direction: None,
            due_date: "2026-12-01".parse().unwrap(),
            window_days: None,
            lookback_days: None,
            curve: None,
            secondary: None,
            guardrails: None,
            reason: None,
        };
        assert!(commitment_in_create(&CreateCampaign {
            goal: Some(goal),
            ..plain
        }));
    }
}
