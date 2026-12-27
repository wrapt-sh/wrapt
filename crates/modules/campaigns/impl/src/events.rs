//! Event registration and emission helpers (ADR-0006). Every event is an activity entry (see `activity.rs`).

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::service::unavailable;
use serde::Serialize;
use serde_json::Value;
use wrapt_campaigns_api::CampaignsError;
use wrapt_campaigns_api::{
    AgentEngagedV1, CampaignClosedV1, CampaignCompletedV1, CampaignCreatedV1, CampaignDeletedV1,
    CampaignLaunchedV1, CampaignMeasuringV1, CampaignPausedV1, CampaignReopenedV1,
    CampaignResumedV1, CampaignStoppedV1, CampaignUpdatedV1, FieldChange, GoalChangedV1, GoalSetV1,
    ImportAccountStatusChangedV1, ImportObjectMappedV1, ImportRunCompletedV1, LeadLinkedV1,
    LeadUnlinkedV1, LinkArchivedV1, LinkCreatedV1, MODULE, PartnerUpdatedV1, ReadoutRecordedV1,
    SpendDeletedV1, SpendRecordedV1, SpendUpdatedV1,
};
use wrapt_events::{Emitter, EventSpec, ModuleEvents};

use crate::SCHEMA;

/// Every Campaigns event, version 1 (`campaigns.partner.updated` arrives with CM4).
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: MODULE,
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new("campaigns.campaign.created")
                .version::<CampaignCreatedV1>(1)
                .activity(),
            EventSpec::new("campaigns.campaign.updated")
                .version::<CampaignUpdatedV1>(1)
                .activity(),
            EventSpec::new("campaigns.campaign.launched")
                .version::<CampaignLaunchedV1>(1)
                .activity(),
            EventSpec::new("campaigns.campaign.paused")
                .version::<CampaignPausedV1>(1)
                .activity(),
            EventSpec::new("campaigns.campaign.resumed")
                .version::<CampaignResumedV1>(1)
                .activity(),
            EventSpec::new("campaigns.campaign.stopped")
                .version::<CampaignStoppedV1>(1)
                .activity(),
            EventSpec::new("campaigns.campaign.completed")
                .version::<CampaignCompletedV1>(1)
                .activity(),
            EventSpec::new("campaigns.campaign.measuring")
                .version::<CampaignMeasuringV1>(1)
                .activity(),
            EventSpec::new("campaigns.campaign.closed")
                .version::<CampaignClosedV1>(1)
                .activity(),
            EventSpec::new("campaigns.campaign.reopened")
                .version::<CampaignReopenedV1>(1)
                .activity(),
            EventSpec::new("campaigns.campaign.deleted")
                .version::<CampaignDeletedV1>(1)
                .activity(),
            EventSpec::new("campaigns.agent.engaged")
                .version::<AgentEngagedV1>(1)
                .activity(),
            EventSpec::new("campaigns.goal.set")
                .version::<GoalSetV1>(1)
                .activity(),
            EventSpec::new("campaigns.goal.changed")
                .version::<GoalChangedV1>(1)
                .activity(),
            EventSpec::new("campaigns.readout.recorded")
                .version::<ReadoutRecordedV1>(1)
                .activity(),
            EventSpec::new("campaigns.link.created")
                .version::<LinkCreatedV1>(1)
                .activity(),
            EventSpec::new("campaigns.link.archived")
                .version::<LinkArchivedV1>(1)
                .activity(),
            EventSpec::new("campaigns.lead.linked")
                .version::<LeadLinkedV1>(1)
                .activity(),
            EventSpec::new("campaigns.lead.unlinked")
                .version::<LeadUnlinkedV1>(1)
                .activity(),
            EventSpec::new("campaigns.spend.recorded")
                .version::<SpendRecordedV1>(1)
                .activity(),
            EventSpec::new("campaigns.spend.updated")
                .version::<SpendUpdatedV1>(1)
                .activity(),
            EventSpec::new("campaigns.spend.deleted")
                .version::<SpendDeletedV1>(1)
                .activity(),
            EventSpec::new("campaigns.partner.updated")
                .version::<PartnerUpdatedV1>(1)
                .activity(),
            // The ad-spend import (CM6a). The run and the account touch no one campaign, so they
            // have no activity entry; a mapping names the campaign it moves spend to or from.
            EventSpec::new("campaigns.import.run_completed").version::<ImportRunCompletedV1>(1),
            EventSpec::new("campaigns.import.account_status_changed")
                .version::<ImportAccountStatusChangedV1>(1),
            EventSpec::new("campaigns.import.object_mapped")
                .version::<ImportObjectMappedV1>(1)
                .activity(),
        ],
        describer: Some(Arc::new(crate::activity::CampaignsDescriber)),
    }
}

/// Records `from -> to` under `key` when they differ.
pub(crate) fn diff<T: Serialize>(
    changes: &mut BTreeMap<String, FieldChange>,
    key: &str,
    from: &T,
    to: &T,
) -> Result<(), CampaignsError> {
    let from = serde_json::to_value(from).map_err(unavailable)?;
    let to = serde_json::to_value(to).map_err(unavailable)?;
    if from != to {
        changes.insert(key.to_owned(), FieldChange { from, to });
    }
    Ok(())
}

/// The facets every campaign event carries: routing attributes only.
pub(crate) fn facets(status: &str, kind: &str) -> serde_json::Map<String, Value> {
    let mut m = serde_json::Map::new();
    m.insert("status".into(), Value::String(status.to_owned()));
    m.insert("type".into(), Value::String(kind.to_owned()));
    m
}
