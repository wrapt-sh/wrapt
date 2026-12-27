//! Every Campaigns event type is registered and accepts its version-one payload.

use serde::Serialize;
use wrapt_campaigns_api::{
    CampaignClosedV1, CampaignCompletedV1, CampaignCreatedV1, CampaignDeletedV1,
    CampaignLaunchedV1, CampaignMeasuringV1, CampaignPausedV1, CampaignReopenedV1,
    CampaignResumedV1, CampaignStatus, CampaignStoppedV1, CampaignType, CampaignUpdatedV1,
    Decision, OpenTasks, StopReason, Visibility,
};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, Subject};
use wrapt_testkit::assert_emitted;

use crate::support::{Fx, member, user};

async fn emit_and_assert<P: Serialize>(fx: &Fx, kind: &str, payload: &P) {
    let cx = fx.cx(member(1));
    let mut tx = Tx::begin(fx.test.db(), wrapt_campaigns::SCHEMA, &cx)
        .await
        .unwrap();
    let subject = Subject {
        reference: "MC-1".parse().unwrap(),
        id: uuid::Uuid::now_v7(),
        version: wrapt_core::Version::try_from(1).ok(),
    };
    let draft = EventDraft::new(kind, subject, payload, AclSnapshot::org()).unwrap();
    fx.events.emit(&mut tx, draft).await.unwrap();
    assert_emitted!(tx, kind, subject = "MC-1");
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn the_campaign_events_accept_their_payloads() {
    let fx = Fx::new().await;
    emit_and_assert(
        &fx,
        "campaigns.campaign.created",
        &CampaignCreatedV1 {
            number: 1,
            slug: "spring-webinar".into(),
            name: "Spring webinar".into(),
            campaign_type: CampaignType::Webinar,
            status: CampaignStatus::Draft,
            owner_id: user(1).as_uuid(),
            visibility: Visibility::Org,
            start: None,
            end: None,
            channels: vec![],
            budget_planned_minor: None,
            budget_currency: None,
            template_id: None,
        },
    )
    .await;
    emit_and_assert(
        &fx,
        "campaigns.campaign.updated",
        &CampaignUpdatedV1 {
            changes: Default::default(),
            description_changed: true,
            description_bytes_before: 10,
            description_bytes_after: 0,
        },
    )
    .await;
    emit_and_assert(
        &fx,
        "campaigns.campaign.launched",
        &CampaignLaunchedV1 {
            from: CampaignStatus::Planned,
        },
    )
    .await;
    emit_and_assert(
        &fx,
        "campaigns.campaign.paused",
        &CampaignPausedV1 { has_note: true },
    )
    .await;
    emit_and_assert(&fx, "campaigns.campaign.resumed", &CampaignResumedV1 {}).await;
    emit_and_assert(
        &fx,
        "campaigns.campaign.stopped",
        &CampaignStoppedV1 {
            from: CampaignStatus::Live,
            reason: StopReason::Budget,
            open_tasks: OpenTasks::Keep,
        },
    )
    .await;
    emit_and_assert(&fx, "campaigns.campaign.completed", &CampaignCompletedV1 {}).await;
    emit_and_assert(
        &fx,
        "campaigns.campaign.measuring",
        &CampaignMeasuringV1 {
            from: CampaignStatus::Stopped,
        },
    )
    .await;
    emit_and_assert(
        &fx,
        "campaigns.campaign.closed",
        &CampaignClosedV1 {
            met: true,
            decision: Decision::Scale,
            waived: vec![],
        },
    )
    .await;
    emit_and_assert(
        &fx,
        "campaigns.campaign.reopened",
        &CampaignReopenedV1 {
            reason: "Budget returned".into(),
        },
    )
    .await;
    emit_and_assert(&fx, "campaigns.campaign.deleted", &CampaignDeletedV1 {}).await;
}

#[tokio::test]
async fn an_event_type_of_another_module_is_refused() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut tx = Tx::begin(fx.test.db(), wrapt_campaigns::SCHEMA, &cx)
        .await
        .unwrap();
    let subject = Subject {
        reference: "MC-1".parse().unwrap(),
        id: uuid::Uuid::now_v7(),
        version: None,
    };
    let draft = EventDraft::new(
        "crm.company.created",
        subject,
        &CampaignDeletedV1 {},
        AclSnapshot::org(),
    )
    .unwrap();
    assert!(fx.events.emit(&mut tx, draft).await.is_err());
}
