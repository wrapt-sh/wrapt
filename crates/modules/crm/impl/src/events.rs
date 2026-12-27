//! One permanent activity entry per activity event (CC4 D12). Deal entries list the company in
//! `related_ids`, so `activity:C-n` shows deal changes.

use serde::de::DeserializeOwned;
use uuid::Uuid;
use wrapt_crm_api::{
    CompanyAccountLinkedV1, CompanyAccountUnlinkedV1, CompanyCreatedV1, CompanyDeletedV1,
    CompanyMergedV1, CompanyRestoredV1, CompanyUpdatedV1, DealCreatedV1, DealUpdatedV1,
    PersonCreatedV1, PersonMergedV1, PersonUpdatedV1, SignalAcknowledgedV1,
};
use wrapt_events::{ActivityDescriber, ActivityDraft, Event};

pub(crate) struct CrmDescriber;

fn one<T: DeserializeOwned>(
    event: &Event,
    kind: &str,
    verb: &str,
    related: impl FnOnce(&T) -> Option<Uuid>,
) -> Vec<ActivityDraft> {
    let Ok(payload) = serde_json::from_value::<T>(event.payload.clone()) else {
        return Vec::new();
    };
    let draft = ActivityDraft::new(
        kind,
        format!("{verb} [[{}]]", event.subject.reference),
        event.payload.clone(),
    );
    vec![match related(&payload) {
        Some(id) => draft.related([id]),
        None => draft,
    }]
}

impl ActivityDescriber for CrmDescriber {
    fn describe(&self, event: &Event) -> Vec<ActivityDraft> {
        match event.event_type.as_str() {
            "crm.company.created" => one::<CompanyCreatedV1>(event, "created", "Created", |_| None),
            "crm.company.updated" => one::<CompanyUpdatedV1>(event, "updated", "Updated", |_| None),
            "crm.company.deleted" => one::<CompanyDeletedV1>(event, "deleted", "Deleted", |_| None),
            "crm.company.restored" => {
                one::<CompanyRestoredV1>(event, "restored", "Restored", |_| None)
            }
            "crm.company.merged" => {
                let Ok(p) = serde_json::from_value::<CompanyMergedV1>(event.payload.clone()) else {
                    return Vec::new();
                };
                vec![ActivityDraft::new(
                    "merged",
                    format!(
                        "Merged {} ([[{}]]) into this company",
                        p.from.name, p.from.reference
                    ),
                    event.payload.clone(),
                )]
            }
            "crm.person.merged" => {
                let Ok(p) = serde_json::from_value::<PersonMergedV1>(event.payload.clone()) else {
                    return Vec::new();
                };
                vec![ActivityDraft::new(
                    "merged",
                    format!("Merged [[{}]] into this person", p.from.reference),
                    event.payload.clone(),
                )]
            }
            "crm.signal.acknowledged" => one::<SignalAcknowledgedV1>(
                event,
                "acknowledged",
                "Acknowledged a signal of",
                |_| None,
            ),
            "crm.company_account.linked" => {
                one::<CompanyAccountLinkedV1>(event, "linked", "Linked an account to", |_| None)
            }
            "crm.company_account.unlinked" => one::<CompanyAccountUnlinkedV1>(
                event,
                "unlinked",
                "Unlinked an account from",
                |_| None,
            ),
            "crm.person.created" => one::<PersonCreatedV1>(event, "created", "Created", |_| None),
            "crm.person.updated" => one::<PersonUpdatedV1>(event, "updated", "Updated", |_| None),
            "crm.deal.created" => {
                one::<DealCreatedV1>(event, "created", "Created", |p| Some(p.company_id))
            }
            "crm.deal.updated" => {
                // A held meeting that fulfilled the next action reads "Completed by M-43".
                if let Some(meeting) = event
                    .payload
                    .pointer("/changes/completed_by/to")
                    .and_then(serde_json::Value::as_str)
                {
                    return one::<DealUpdatedV1>(event, "completed", "Completed by", |p| {
                        Some(p.company_id)
                    })
                    .into_iter()
                    .map(|mut d| {
                        d.summary = format!("Completed by [[{meeting}]]");
                        d
                    })
                    .collect();
                }
                // A private meeting is not named.
                if event
                    .payload
                    .pointer("/changes/completed_by_meeting")
                    .is_some()
                {
                    return one::<DealUpdatedV1>(event, "completed", "Completed by", |p| {
                        Some(p.company_id)
                    })
                    .into_iter()
                    .map(|mut d| {
                        d.summary = "Completed by a meeting".to_owned();
                        d
                    })
                    .collect();
                }
                one::<DealUpdatedV1>(event, "updated", "Updated", |p| Some(p.company_id))
            }
            _ => Vec::new(),
        }
    }
}
