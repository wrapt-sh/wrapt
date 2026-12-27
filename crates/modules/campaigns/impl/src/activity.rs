//! One permanent activity entry per campaign change. Summaries name the campaign by key and the
//! kind of change, never content: descriptions, verdict text, notes and amounts stay out of the
//! one-line text (the payloads are bounded the same way).

use serde::de::DeserializeOwned;
use serde_json::Value;
use wrapt_campaigns_api::{
    CampaignClosedV1, CampaignStoppedV1, GoalChangedV1, GoalSetV1, ImportObjectMappedV1,
    LeadLinkedV1, LeadUnlinkedV1, LinkArchivedV1, LinkCreatedV1, PartnerChange, PartnerUpdatedV1,
    ReadoutRecordedV1, SpendDeletedV1, SpendRecordedV1, SpendUpdatedV1,
};
use wrapt_events::{ActivityDescriber, ActivityDraft, Event};

pub(crate) struct CampaignsDescriber;

fn parse<T: DeserializeOwned>(payload: &Value) -> Option<T> {
    serde_json::from_value(payload.clone()).ok()
}

fn fields<'a>(changes: impl Iterator<Item = &'a String>) -> String {
    changes.map(String::as_str).collect::<Vec<_>>().join(", ")
}

/// The display name of an ad platform.
fn platform_label(platform: &str) -> &'static str {
    match platform {
        "meta" => "Meta Ads",
        "google" => "Google Ads",
        "linkedin" => "LinkedIn Ads",
        _ => "an ad platform",
    }
}

/// The drafts for one event type, from its subject key and payload.
pub(crate) fn describe(event_type: &str, subject: &str, payload: &Value) -> Vec<ActivityDraft> {
    let key = format!("[[{subject}]]");
    let draft = |kind: &str, summary: String| ActivityDraft::new(kind, summary, payload.clone());
    let one = |d: ActivityDraft| vec![d];
    match event_type {
        "campaigns.campaign.created" => one(draft("created", format!("Created {key}"))),
        "campaigns.campaign.updated" => {
            let Some(p) = parse::<wrapt_campaigns_api::CampaignUpdatedV1>(payload) else {
                return Vec::new();
            };
            if let Some(counts) = p.changes.get("attendee_import") {
                let linked = counts.to.get("linked").and_then(Value::as_u64).unwrap_or(0);
                return one(draft(
                    "attendees_imported",
                    format!("Imported attendees into {key}: {linked} linked"),
                ));
            }
            let mut names: Vec<&str> = p.changes.keys().map(String::as_str).collect();
            if p.description_changed {
                names.push("description");
            }
            one(draft(
                "updated",
                format!("Updated {key}: {}", names.join(", ")),
            ))
        }
        "campaigns.campaign.launched" => {
            one(draft("launched", format!("Launched {key}")).notable())
        }
        "campaigns.campaign.paused" => one(draft("paused", format!("Paused {key}"))),
        "campaigns.campaign.resumed" => one(draft("resumed", format!("Resumed {key}"))),
        "campaigns.campaign.stopped" => {
            let Some(p) = parse::<CampaignStoppedV1>(payload) else {
                return Vec::new();
            };
            one(draft(
                "stopped",
                format!("Stopped {key} ({})", p.reason.as_str().replace('_', " ")),
            )
            .notable())
        }
        "campaigns.campaign.completed" => one(draft("completed", format!("Completed {key}"))),
        "campaigns.campaign.measuring" => {
            one(draft("measuring", format!("Started measuring {key}")))
        }
        "campaigns.campaign.closed" => {
            let Some(p) = parse::<CampaignClosedV1>(payload) else {
                return Vec::new();
            };
            one(draft(
                "closed",
                format!("Closed {key}: decision {}", p.decision.as_str()),
            )
            .notable())
        }
        "campaigns.campaign.reopened" => {
            one(draft("reopened", format!("Reopened {key}")).notable())
        }
        "campaigns.campaign.deleted" => one(draft("deleted", format!("Deleted {key}"))),
        "campaigns.agent.engaged" => {
            let Some(p) = parse::<wrapt_campaigns_api::AgentEngagedV1>(payload) else {
                return Vec::new();
            };
            one(draft(
                "agent_engaged",
                format!("Agent {} started working on {key}", p.source),
            ))
        }
        "campaigns.goal.set" => {
            let Some(p) = parse::<GoalSetV1>(payload) else {
                return Vec::new();
            };
            one(draft(
                "goal_set",
                format!("Set the goal of {key} to {}", p.metric_key),
            ))
        }
        "campaigns.goal.changed" => {
            let Some(p) = parse::<GoalChangedV1>(payload) else {
                return Vec::new();
            };
            one(draft(
                "goal_changed",
                format!("Changed the goal of {key}: {}", fields(p.changes.keys())),
            ))
        }
        "campaigns.readout.recorded" => {
            let Some(p) = parse::<ReadoutRecordedV1>(payload) else {
                return Vec::new();
            };
            let verb = match p.kind.as_str() {
                "waiver" => "Waived",
                "agent_draft" => "Drafted",
                _ => "Took",
            };
            one(draft(
                "readout",
                format!("{verb} the {} readout of {key}", p.window.as_str()),
            ))
        }
        "campaigns.lead.linked" => {
            let Some(p) = parse::<LeadLinkedV1>(payload) else {
                return Vec::new();
            };
            one(draft(
                "lead_linked",
                format!(
                    "Linked [[{}]] to {key} ({})",
                    p.person,
                    p.basis.as_str().replace('_', " ")
                ),
            ))
        }
        "campaigns.lead.unlinked" => {
            let Some(p) = parse::<LeadUnlinkedV1>(payload) else {
                return Vec::new();
            };
            one(draft(
                "lead_unlinked",
                format!(
                    "Unlinked [[{}]] from {key} ({})",
                    p.person,
                    p.basis.as_str().replace('_', " ")
                ),
            ))
        }
        "campaigns.link.created" => {
            let Some(p) = parse::<LinkCreatedV1>(payload) else {
                return Vec::new();
            };
            one(draft(
                "link_created",
                format!("Added the tracked link {} to {key}", p.code),
            ))
        }
        "campaigns.link.archived" => {
            let Some(p) = parse::<LinkArchivedV1>(payload) else {
                return Vec::new();
            };
            one(draft(
                "link_archived",
                format!("Archived the tracked link {} of {key}", p.code),
            ))
        }
        "campaigns.spend.recorded" => {
            let Some(p) = parse::<SpendRecordedV1>(payload) else {
                return Vec::new();
            };
            match p.imported_from.as_deref() {
                Some(platform) => one(draft(
                    "spend_imported",
                    format!(
                        "Imported spend from {} into {key}",
                        platform_label(platform)
                    ),
                )),
                None => one(draft("spend_recorded", format!("Recorded spend on {key}"))),
            }
        }
        "campaigns.spend.updated" => {
            let Some(p) = parse::<SpendUpdatedV1>(payload) else {
                return Vec::new();
            };
            match p.imported_from.as_deref() {
                Some(platform) => one(draft(
                    "spend_import_revised",
                    format!(
                        "Revised imported spend from {} on {key}",
                        platform_label(platform)
                    ),
                )),
                None => one(draft(
                    "spend_updated",
                    format!(
                        "Edited a spend entry of {key}: {}",
                        fields(p.changes.keys())
                    ),
                )),
            }
        }
        "campaigns.spend.deleted" => {
            let imported = parse::<SpendDeletedV1>(payload).and_then(|p| p.imported_from);
            match imported {
                Some(platform) => one(draft(
                    "spend_import_removed",
                    format!(
                        "Removed imported spend from {} from {key}",
                        platform_label(&platform)
                    ),
                )),
                None => one(draft(
                    "spend_deleted",
                    format!("Deleted a spend entry of {key}"),
                )),
            }
        }
        "campaigns.import.object_mapped" => {
            let Some(p) = parse::<ImportObjectMappedV1>(payload) else {
                return Vec::new();
            };
            let what = format!(
                "{} {}",
                platform_label(&p.platform),
                if p.object_kind == "adset" {
                    "ad set"
                } else {
                    "campaign"
                }
            );
            match (p.action.as_str(), p.how.as_deref()) {
                ("mapped", how) => one(draft(
                    "import_object_mapped",
                    match how {
                        Some(how) => format!("Mapped a {what} to {key} ({how})"),
                        None => format!("Mapped a {what} to {key}"),
                    },
                )),
                _ => one(draft(
                    "import_object_unmapped",
                    format!("Unmapped a {what} from {key}"),
                )),
            }
        }
        "campaigns.partner.updated" => {
            let Some(p) = parse::<PartnerUpdatedV1>(payload) else {
                return Vec::new();
            };
            describe_partner(&key, &p, &draft)
        }
        _ => Vec::new(),
    }
}

/// A partner change as one sentence from the payload alone: no names, quotes or addresses.
fn describe_partner(
    key: &str,
    p: &PartnerUpdatedV1,
    draft: &dyn Fn(&str, String) -> ActivityDraft,
) -> Vec<ActivityDraft> {
    let stage = |s: Option<wrapt_campaigns_api::PartnerStage>| {
        s.map_or_else(String::new, |s| s.as_str().replace('_', " "))
    };
    let field = |name: &str| {
        p.fields
            .iter()
            .find(|f| f.field == name)
            .and_then(|f| f.to.as_str().map(str::to_owned))
    };
    let (kind, summary) = match p.change {
        PartnerChange::Created => ("partner_added", format!("Added a partner to {key}")),
        PartnerChange::Stage => (
            "partner_stage",
            format!(
                "Moved a partner of {key} from {} to {}",
                stage(p.from_stage),
                stage(p.to_stage)
            ),
        ),
        PartnerChange::Access => (
            "partner_access",
            match field("kind") {
                Some(kind) => format!(
                    "Recorded {} access for a partner of {key}",
                    kind.replace('_', " ")
                ),
                None => format!("Recorded access for a partner of {key}"),
            },
        ),
        PartnerChange::DeliverableAdded => (
            "partner_deliverable",
            format!("Added a deliverable to a partner of {key}"),
        ),
        PartnerChange::DeliverablePublished => (
            "partner_deliverable_published",
            format!("A partner of {key} published a deliverable"),
        ),
        PartnerChange::DeliverableUpdated => (
            "partner_deliverable",
            format!("Changed a deliverable of a partner of {key}"),
        ),
        PartnerChange::Reach => (
            "partner_reach",
            format!("Updated the reach of a partner of {key}"),
        ),
        PartnerChange::Link => (
            "partner_link",
            match field("link_code") {
                Some(code) => format!("Made the partner link {code} for {key}"),
                None => format!("Made a partner link for {key}"),
            },
        ),
        PartnerChange::FeedbackAdded => (
            "partner_feedback",
            format!("Added partner feedback to {key}"),
        ),
        PartnerChange::FeedbackRouted => (
            "partner_feedback_routed",
            format!(
                "Sent partner feedback of {key} to {}",
                match p.route {
                    Some(wrapt_campaigns_api::FeedbackRoute::Product) =>
                        "the product feedback space",
                    _ => "a task",
                }
            ),
        ),
        PartnerChange::Updated => (
            "partner_updated",
            format!(
                "Edited a partner of {key}: {}",
                fields(p.fields.iter().map(|f| &f.field))
            ),
        ),
        PartnerChange::Merged => ("partner_merged", format!("Merged two partners of {key}")),
        PartnerChange::Removed => ("partner_removed", format!("Removed a partner from {key}")),
    };
    vec![draft(kind, summary)]
}

impl ActivityDescriber for CampaignsDescriber {
    fn describe(&self, event: &Event) -> Vec<ActivityDraft> {
        describe(
            &event.event_type,
            &event.subject.reference.to_string(),
            &event.payload,
        )
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[allow(clippy::needless_pass_by_value)]
    fn summary(event_type: &str, payload: Value) -> String {
        let drafts = describe(event_type, "MC-7", &payload);
        assert_eq!(drafts.len(), 1, "{event_type}");
        drafts[0].summary.clone()
    }

    #[test]
    fn an_attendee_import_is_one_entry_with_its_count_and_no_person() {
        let d = describe(
            "campaigns.campaign.updated",
            "MC-7",
            &json!({"changes": {"attendee_import": {"from": null, "to": {"linked": 12, "already_linked": 3, "retracted": 1}}}}),
        );
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].summary, "Imported attendees into [[MC-7]]: 12 linked");
    }

    #[test]
    fn field_changes_name_the_fields_and_never_the_values() {
        let s = summary(
            "campaigns.campaign.updated",
            json!({"changes": {"name": {"from": "Old", "to": "Secret launch"},
                "owner": {"from": "a", "to": "b"}}}),
        );
        assert_eq!(s, "Updated [[MC-7]]: name, owner");
        assert!(!s.contains("Secret"));
    }

    #[test]
    fn lifecycle_moves_read_as_sentences() {
        assert_eq!(
            summary("campaigns.campaign.launched", json!({"from": "planned"})),
            "Launched [[MC-7]]"
        );
        assert_eq!(
            summary(
                "campaigns.campaign.stopped",
                json!({"from": "live", "reason": "goal_met_early", "open_tasks": "keep"})
            ),
            "Stopped [[MC-7]] (goal met early)"
        );
        assert_eq!(
            summary(
                "campaigns.campaign.closed",
                json!({"met": true, "decision": "scale", "waived": []})
            ),
            "Closed [[MC-7]]: decision scale"
        );
        assert_eq!(
            summary(
                "campaigns.campaign.reopened",
                json!({"reason": "Restarted"})
            ),
            "Reopened [[MC-7]]"
        );
    }

    #[test]
    fn goals_readouts_links_and_spend_are_described_without_amounts() {
        assert_eq!(
            summary(
                "campaigns.goal.set",
                json!({"version": 1, "metric_key": "MET-3", "model": "first", "target": 10.0, "due_date": "2026-12-01"})
            ),
            "Set the goal of [[MC-7]] to MET-3"
        );
        assert_eq!(
            summary(
                "campaigns.goal.changed",
                json!({"version": 2, "changes": {"target": {"from": 10.0, "to": 12.0}}})
            ),
            "Changed the goal of [[MC-7]]: target"
        );
        assert_eq!(
            summary(
                "campaigns.readout.recorded",
                json!({"id": "0192f000-0000-7000-8000-000000000001", "window": "launch_30", "kind": "waiver"})
            ),
            "Waived the launch_30 readout of [[MC-7]]"
        );
        assert_eq!(
            summary(
                "campaigns.link.created",
                json!({"code": "ab12cd", "channel": "linkedin"})
            ),
            "Added the tracked link ab12cd to [[MC-7]]"
        );
        let s = summary(
            "campaigns.spend.recorded",
            json!({"id": "0192f000-0000-7000-8000-000000000002", "amount_minor": 123_456, "currency": "USD"}),
        );
        assert_eq!(s, "Recorded spend on [[MC-7]]");
        assert_eq!(
            summary(
                "campaigns.spend.updated",
                json!({"id": "0192f000-0000-7000-8000-000000000002", "changes": {"amount": {"from": 1, "to": 2}}})
            ),
            "Edited a spend entry of [[MC-7]]: amount"
        );
    }

    #[test]
    fn imported_spend_reads_as_imported_from_the_platform_and_a_mapping_names_the_campaign_only() {
        let id = "0192f000-0000-7000-8000-000000000002";
        assert_eq!(
            summary(
                "campaigns.spend.recorded",
                json!({"id": id, "amount_minor": 1200, "currency": "USD", "imported_from": "meta"})
            ),
            "Imported spend from Meta Ads into [[MC-7]]"
        );
        assert_eq!(
            summary(
                "campaigns.spend.updated",
                json!({"id": id, "changes": {"amount_minor": {"from": 1, "to": 2}}, "imported_from": "meta"})
            ),
            "Revised imported spend from Meta Ads on [[MC-7]]"
        );
        assert_eq!(
            summary(
                "campaigns.spend.deleted",
                json!({"id": id, "imported_from": "meta"})
            ),
            "Removed imported spend from Meta Ads from [[MC-7]]"
        );
        assert_eq!(
            summary(
                "campaigns.import.object_mapped",
                json!({"object_id": id, "platform": "meta", "object_kind": "campaign", "action": "mapped", "how": "utm", "to": "MC-7"})
            ),
            "Mapped a Meta Ads campaign to [[MC-7]] (utm)"
        );
        assert_eq!(
            summary(
                "campaigns.import.object_mapped",
                json!({"object_id": id, "platform": "meta", "object_kind": "adset", "action": "unmapped", "from": "MC-7"})
            ),
            "Unmapped a Meta Ads ad set from [[MC-7]]"
        );
        // The run and the account have no campaign to describe.
        assert!(describe("campaigns.import.run_completed", "MC-7", &json!({})).is_empty());
    }

    #[test]
    fn lead_links_name_the_person_by_key_and_never_the_evidence_or_reason() {
        assert_eq!(
            summary(
                "campaigns.lead.linked",
                json!({"campaign": "MC-7", "person": "P-3", "basis": "self_reported", "models": []})
            ),
            "Linked [[P-3]] to [[MC-7]] (self reported)"
        );
        let s = summary(
            "campaigns.lead.unlinked",
            json!({"campaign": "MC-7", "person": "P-3", "basis": "manual", "reason": "Secret reason"}),
        );
        assert_eq!(s, "Unlinked [[P-3]] from [[MC-7]] (manual)");
        assert!(!s.contains("Secret"));
    }

    #[test]
    fn every_partner_change_is_described_from_the_event_alone() {
        let id = "0192f000-0000-7000-8000-000000000003";
        let event = |change: &str, extra: Value| {
            let mut p = json!({"campaign": "MC-7", "partner_id": id, "change": change});
            p.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            summary("campaigns.partner.updated", p)
        };
        let none = json!({});
        assert_eq!(
            event("created", none.clone()),
            "Added a partner to [[MC-7]]"
        );
        assert_eq!(
            event(
                "stage",
                json!({"from_stage": "researching", "to_stage": "access_granted"})
            ),
            "Moved a partner of [[MC-7]] from researching to access granted"
        );
        assert_eq!(
            event(
                "access",
                json!({"fields": [{"field": "kind", "from": null, "to": "free_plan"}]})
            ),
            "Recorded free plan access for a partner of [[MC-7]]"
        );
        assert_eq!(
            event("access", none.clone()),
            "Recorded access for a partner of [[MC-7]]"
        );
        assert_eq!(
            event("deliverable_added", none.clone()),
            "Added a deliverable to a partner of [[MC-7]]"
        );
        assert_eq!(
            event("deliverable_published", none.clone()),
            "A partner of [[MC-7]] published a deliverable"
        );
        assert_eq!(
            event("deliverable_updated", none.clone()),
            "Changed a deliverable of a partner of [[MC-7]]"
        );
        assert_eq!(
            event("reach", none.clone()),
            "Updated the reach of a partner of [[MC-7]]"
        );
        assert_eq!(
            event(
                "link",
                json!({"fields": [{"field": "link_code", "from": null, "to": "ab12cd"}]})
            ),
            "Made the partner link ab12cd for [[MC-7]]"
        );
        assert_eq!(
            event("feedback_added", none.clone()),
            "Added partner feedback to [[MC-7]]"
        );
        assert_eq!(
            event("feedback_routed", json!({"route": "task"})),
            "Sent partner feedback of [[MC-7]] to a task"
        );
        assert_eq!(
            event("feedback_routed", json!({"route": "product"})),
            "Sent partner feedback of [[MC-7]] to the product feedback space"
        );
        assert_eq!(
            event(
                "updated",
                json!({"fields": [{"field": "outlet", "from": null, "to": null}, {"field": "fee", "from": null, "to": null}]})
            ),
            "Edited a partner of [[MC-7]]: outlet, fee"
        );
        assert_eq!(
            event("merged", none.clone()),
            "Merged two partners of [[MC-7]]"
        );
        assert_eq!(event("removed", none), "Removed a partner from [[MC-7]]");
    }

    #[test]
    fn a_malformed_or_unknown_event_describes_nothing() {
        assert!(describe("campaigns.campaign.updated", "MC-7", &json!({"nope": 1})).is_empty());
        assert!(describe("campaigns.unknown", "MC-7", &json!({})).is_empty());
    }
}
