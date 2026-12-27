//! Proposal timelines carry keys and closed codes, never proposal values or decision text.
use serde_json::json;
use wrapt_events::{ActivityDescriber, ActivityDraft, Event};
use wrapt_shell_api::events::ProposalEventV1;
pub(crate) struct ReviewActivity;
impl ActivityDescriber for ReviewActivity {
    fn describe(&self, event: &Event) -> Vec<ActivityDraft> {
        if event
            .facets
            .as_ref()
            .and_then(|f| f.get("test"))
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        {
            return Vec::new();
        }
        let Some(state) = event.event_type.strip_prefix("review.proposal.") else {
            return Vec::new();
        };
        let verb = match state {
            "submitted" => "Proposed",
            "approved" => "Approved",
            "applied" => "Applied",
            "failed" => "Could not apply",
            "rejected" => "Rejected",
            "auto_applied" => "Automatically applied",
            "reverted" => "Reverted",
            _ => return Vec::new(),
        };
        let Ok(p) = serde_json::from_value::<ProposalEventV1>(event.payload.clone()) else {
            return Vec::new();
        };
        vec![
            ActivityDraft::new(
                state,
                format!("{verb} [[{}]]", p.key),
                json!({"proposal_id":p.id,"key":p.key,"reason_code":p.reason_code}),
            )
            .related(std::iter::once(p.id.as_uuid()).chain(p.source_id)),
        ]
    }
}
