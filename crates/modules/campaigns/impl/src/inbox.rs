//! The Campaigns Inbox vocabulary (CMP-FR-10, module author guide section 5):
//!
//! * `campaigns.assigned` (event class): you became a campaign's owner, raised by a pure
//!   describer over `campaigns.campaign.created` and the owner change in
//!   `campaigns.campaign.updated`. Nothing is raised for a person who made themselves the owner.
//! * `campaigns.date_passed` (condition class): a planned campaign is past its start date, or a
//!   live one is past its end date. The daily job `campaigns.date_reminders` raises it for the
//!   owner; it ends when the campaign moves on and its check keeps it only while the date is still
//!   passed. Reminding never changes a campaign.
//!
//! * `campaigns.access_expiring` (event class): a partner's trial access ends within two weeks;
//!   the daily job `campaigns.access_reminders` raises it for the owner after it made the task.
//!
//! Titles name the campaign by key, never by name or content.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_campaigns_api::{CampaignCreatedV1, CampaignUpdatedV1, PREFIX};
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_db::Tx;
use wrapt_shell_api::{
    Channel, ConditionCheck, ConditionItem, EventView, InboxClass, InboxDescriber, InboxDraft,
    InboxTypeSpec, Lifecycle, PrimaryAction, Severity,
};

use crate::{LateCampaigns, SCHEMA};

/// The type id of "you now own this campaign".
pub const ASSIGNED: &str = "campaigns.assigned";
/// The type id of "a campaign's start or end date has passed".
pub const DATE_PASSED: &str = "campaigns.date_passed";

/// The type id of "a readout window is ready to be taken".
pub const READOUT_DUE: &str = "campaigns.readout_due";
/// The type id of "a campaign's goal is behind its curve".
pub const PACING_BEHIND: &str = "campaigns.pacing_behind";
/// The type id of "a guardrail metric is worse than its tolerance".
pub const GUARDRAIL_BREACHED: &str = "campaigns.guardrail_breached";
/// The type id of "self-reported answers match no campaign".
pub const UNMAPPED_ANSWER: &str = "campaigns.unmapped_answer";
/// The type id of "a partner's trial access ends soon".
pub const ACCESS_EXPIRING: &str = "campaigns.access_expiring";

/// The type id of "an ad account of the spend import needs attention".
pub const AD_ACCOUNT_ATTENTION: &str = "campaigns.ad_account_attention";
/// The type id of "an ad platform access token expires soon".
pub const AD_TOKEN_EXPIRING: &str = "campaigns.ad_token_expiring";

const CREATED: &str = "campaigns.campaign.created";
const UPDATED: &str = "campaigns.campaign.updated";

/// Events that end a date reminder: the campaign moved on.
const DATE_PASSED_RESOLVE: &[&str] = &[
    "campaigns.campaign.launched",
    "campaigns.campaign.stopped",
    "campaigns.campaign.completed",
    "campaigns.campaign.deleted",
];

/// The Campaigns Inbox types, registered by the shell adapter before its registry is built.
#[must_use]
pub fn inbox_types() -> Vec<InboxTypeSpec> {
    vec![
        InboxTypeSpec {
            id: ASSIGNED,
            class: InboxClass::Assignment,
            severity: Severity::Info,
            lifecycle: Lifecycle::Event,
            group_key: None,
            default_channels: &[Channel::InApp, Channel::EmailImmediate],
            resolve_on: &[],
            rate_limit_per_hour: 20,
            done_allowed: true,
        },
        InboxTypeSpec {
            id: READOUT_DUE,
            class: InboxClass::ActionItem,
            severity: Severity::Info,
            lifecycle: Lifecycle::Event,
            group_key: None,
            default_channels: &[Channel::InApp, Channel::EmailDigest],
            resolve_on: &[],
            rate_limit_per_hour: 20,
            done_allowed: true,
        },
        InboxTypeSpec {
            id: PACING_BEHIND,
            class: InboxClass::ActionItem,
            severity: Severity::Info,
            lifecycle: Lifecycle::Condition,
            group_key: None,
            default_channels: &[Channel::InApp, Channel::EmailDigest],
            resolve_on: DATE_PASSED_RESOLVE,
            rate_limit_per_hour: 20,
            done_allowed: false,
        },
        InboxTypeSpec {
            id: GUARDRAIL_BREACHED,
            class: InboxClass::ActionItem,
            severity: Severity::Info,
            lifecycle: Lifecycle::Condition,
            group_key: None,
            default_channels: &[Channel::InApp, Channel::EmailDigest],
            resolve_on: DATE_PASSED_RESOLVE,
            rate_limit_per_hour: 20,
            done_allowed: false,
        },
        InboxTypeSpec {
            id: UNMAPPED_ANSWER,
            class: InboxClass::ActionItem,
            severity: Severity::Info,
            lifecycle: Lifecycle::Event,
            group_key: None,
            default_channels: &[Channel::InApp],
            resolve_on: &[],
            rate_limit_per_hour: 20,
            done_allowed: true,
        },
        InboxTypeSpec {
            id: DATE_PASSED,
            class: InboxClass::ActionItem,
            severity: Severity::Info,
            lifecycle: Lifecycle::Condition,
            group_key: None,
            default_channels: &[Channel::InApp, Channel::EmailDigest],
            resolve_on: DATE_PASSED_RESOLVE,
            rate_limit_per_hour: 20,
            done_allowed: false,
        },
        InboxTypeSpec {
            id: AD_ACCOUNT_ATTENTION,
            class: InboxClass::ActionItem,
            severity: Severity::Info,
            lifecycle: Lifecycle::Condition,
            group_key: None,
            default_channels: &[Channel::InApp, Channel::EmailDigest],
            resolve_on: &[],
            rate_limit_per_hour: 20,
            done_allowed: false,
        },
        InboxTypeSpec {
            id: AD_TOKEN_EXPIRING,
            class: InboxClass::ActionItem,
            severity: Severity::Info,
            lifecycle: Lifecycle::Event,
            group_key: None,
            default_channels: &[Channel::InApp, Channel::EmailDigest],
            resolve_on: &[],
            rate_limit_per_hour: 20,
            done_allowed: true,
        },
        InboxTypeSpec {
            id: ACCESS_EXPIRING,
            class: InboxClass::ActionItem,
            severity: Severity::Info,
            lifecycle: Lifecycle::Event,
            group_key: None,
            default_channels: &[Channel::InApp, Channel::EmailDigest],
            resolve_on: &[],
            rate_limit_per_hour: 20,
            done_allowed: true,
        },
    ]
}

/// The pure describers of the events that call for an Inbox item.
#[must_use]
pub fn inbox_describers() -> Vec<(&'static str, Arc<dyn InboxDescriber>)> {
    vec![
        (CREATED, Arc::new(Assigned) as Arc<dyn InboxDescriber>),
        (UPDATED, Arc::new(Assigned) as Arc<dyn InboxDescriber>),
    ]
}

struct Assigned;

fn is_campaign(ev: &EventView) -> bool {
    ev.subject_ref
        .to_string()
        .starts_with(&format!("{}-", PREFIX.as_str()))
}

/// The person who became the owner, if the event made someone one.
fn new_owner(ev: &EventView) -> Option<Uuid> {
    match ev.event_type.as_str() {
        CREATED => serde_json::from_value::<CampaignCreatedV1>(ev.payload.clone())
            .ok()
            .map(|p| p.owner_id),
        UPDATED => {
            let p = serde_json::from_value::<CampaignUpdatedV1>(ev.payload.clone()).ok()?;
            p.changes.get("owner")?.to.as_str()?.parse().ok()
        }
        _ => None,
    }
}

impl InboxDescriber for Assigned {
    fn describe(&self, ev: &EventView) -> Vec<InboxDraft> {
        if !is_campaign(ev) {
            return Vec::new();
        }
        let Some(owner) = new_owner(ev).filter(|o| *o != ev.actor.user_id().as_uuid()) else {
            return Vec::new();
        };
        vec![InboxDraft {
            project_id: None,
            type_id: ASSIGNED.to_owned(),
            recipients: vec![UserId::from_uuid(owner)],
            subject_ref: Some(ev.subject_ref.clone()),
            source_ref: None,
            title: format!("You now own {}", ev.subject_ref),
            body_md: String::new(),
            due_at: None,
            group_vars: Default::default(),
            primary_action: PrimaryAction::Open,
            dedupe_key: Some(format!("assigned:{}", ev.subject_id)),
            test: false,
        }]
    }
}

/// Which date passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Passed {
    /// A planned campaign past its start date.
    Start,
    /// A live campaign past its end date.
    End,
}

impl Passed {
    pub(crate) const fn word(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::End => "end",
        }
    }
}

/// The dedupe key of a date reminder: one open item per campaign and date.
pub(crate) fn date_passed_key(id: Uuid, passed: Passed) -> String {
    format!("date_passed:{id}:{}", passed.word())
}

/// The dedupe key of an access reminder: one open item per partner and expiry date.
pub(crate) fn access_expiring_key(partner: Uuid, expires_at: &str) -> String {
    format!("{ACCESS_EXPIRING}:{partner}:{expires_at}")
}

/// The Campaigns condition checks; the late cell is filled in every process role.
#[must_use]
pub fn condition_checks(late: LateCampaigns) -> Vec<(&'static str, Arc<dyn ConditionCheck>)> {
    vec![
        (
            DATE_PASSED,
            Arc::new(DateStillPassed { late: late.clone() }) as Arc<dyn ConditionCheck>,
        ),
        (
            PACING_BEHIND,
            Arc::new(StillBehind { late: late.clone() }) as Arc<dyn ConditionCheck>,
        ),
        (
            GUARDRAIL_BREACHED,
            Arc::new(StillBreached { late: late.clone() }) as Arc<dyn ConditionCheck>,
        ),
        (
            AD_ACCOUNT_ATTENTION,
            Arc::new(StillNeedsAttention { late }) as Arc<dyn ConditionCheck>,
        ),
    ]
}

/// The dedupe key of a behind-pace item: one open item per campaign.
pub(crate) fn pacing_behind_key(id: Uuid) -> String {
    format!("pacing_behind:{id}")
}

/// The dedupe key of a guardrail item: one open item per campaign and metric.
pub(crate) fn guardrail_key(id: Uuid, metric: &str) -> String {
    format!("guardrail:{id}:{metric}")
}

/// The dedupe key of a ready-readout item: one per campaign and window.
pub(crate) fn readout_due_key(id: Uuid, window: &str) -> String {
    format!("readout_due:{id}:{window}")
}

/// The dedupe key of the daily unmapped-answers item: one open item per person.
pub(crate) fn unmapped_key(owner: Uuid) -> String {
    format!("unmapped:{owner}")
}

/// Reads the job-kept pacing state of the campaign the item names; a failed read keeps the item.
async fn pacing_state_of(
    late: &LateCampaigns,
    cx: &Ctx,
    id: Uuid,
) -> Option<Option<(String, serde_json::Value)>> {
    let deps = late.deps()?;
    // fence-ok: a read.
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.ok()?;
    let state = crate::lead_repo::pacing_state(&mut tx, id).await;
    let _ = tx.rollback().await;
    state.ok().map(|s| s.map(|s| (s.label, s.guardrail)))
}

/// A behind-pace item stays while the last pacing run found the campaign behind.
struct StillBehind {
    late: LateCampaigns,
}

#[async_trait]
impl ConditionCheck for StillBehind {
    async fn still_true(&self, cx: &Ctx, item: &ConditionItem) -> bool {
        let Some(id) = item
            .dedupe_key
            .as_deref()
            .and_then(|k| k.strip_prefix("pacing_behind:"))
            .and_then(|id| id.parse::<Uuid>().ok())
        else {
            return false;
        };
        match pacing_state_of(&self.late, cx, id).await {
            Some(Some((label, _))) => label == "behind",
            Some(None) => false,
            None => true,
        }
    }
}

/// A guardrail item stays while the last pacing run found the metric breached.
struct StillBreached {
    late: LateCampaigns,
}

#[async_trait]
impl ConditionCheck for StillBreached {
    async fn still_true(&self, cx: &Ctx, item: &ConditionItem) -> bool {
        let mut parts = item
            .dedupe_key
            .as_deref()
            .and_then(|k| k.strip_prefix("guardrail:"))
            .map(|rest| rest.splitn(2, ':'));
        let (Some(id), Some(metric)) = (
            parts
                .as_mut()
                .and_then(Iterator::next)
                .and_then(|id| id.parse::<Uuid>().ok()),
            parts.as_mut().and_then(Iterator::next),
        ) else {
            return false;
        };
        match pacing_state_of(&self.late, cx, id).await {
            Some(Some((_, guardrail))) => guardrail
                .get("breached")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|a| a.iter().any(|m| m.as_str() == Some(metric))),
            Some(None) => false,
            None => true,
        }
    }
}

/// An ad-account item stays while the account's status is one that needs a person. A failed read
/// keeps the item.
struct StillNeedsAttention {
    late: LateCampaigns,
}

#[async_trait]
impl ConditionCheck for StillNeedsAttention {
    async fn still_true(&self, cx: &Ctx, item: &ConditionItem) -> bool {
        let Some(deps) = self.late.deps() else {
            return true;
        };
        let Some(id) = item
            .dedupe_key
            .as_deref()
            .and_then(|k| k.strip_prefix("ad_account_attention:"))
            .and_then(|id| id.parse::<Uuid>().ok())
        else {
            return false;
        };
        // fence-ok: a read.
        let Ok(mut tx) = Tx::begin(&deps.db, SCHEMA, cx).await else {
            return true;
        };
        let status: Result<Option<String>, _> =
            sqlx::query_scalar("SELECT status FROM campaigns.ad_account WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await;
        let _ = tx.rollback().await;
        match status {
            Ok(Some(s)) => crate::import::status::PROBLEM.contains(&s.as_str()),
            Ok(None) => false,
            Err(_) => true,
        }
    }
}

/// A date reminder stays while the campaign is still planned past its start or live past its end.
/// A failed read cannot prove it ended, so the item stays.
struct DateStillPassed {
    late: LateCampaigns,
}

#[async_trait]
impl ConditionCheck for DateStillPassed {
    async fn still_true(&self, cx: &Ctx, item: &ConditionItem) -> bool {
        let Some(deps) = self.late.deps() else {
            return true;
        };
        let mut parts = item
            .dedupe_key
            .as_deref()
            .and_then(|k| k.strip_prefix("date_passed:"))
            .map(|rest| rest.split(':'));
        let (Some(id), Some(which)) = (
            parts
                .as_mut()
                .and_then(Iterator::next)
                .and_then(|id| id.parse::<Uuid>().ok()),
            parts.as_mut().and_then(Iterator::next),
        ) else {
            return false;
        };
        // fence-ok: a read.
        let Ok(mut tx) = Tx::begin(&deps.db, SCHEMA, cx).await else {
            return true;
        };
        let Some(today) = crate::jobs::today(deps.clock.as_ref()) else {
            return true;
        };
        let held: Result<Option<bool>, _> = sqlx::query_scalar(
            "SELECT CASE $2 \
               WHEN 'start' THEN status = 'planned' AND start_date < $3 \
               WHEN 'end' THEN status = 'live' AND end_date < $3 \
               ELSE false END \
             FROM campaigns.campaign WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(id)
        .bind(which)
        .bind(today)
        .fetch_optional(&mut *tx)
        .await;
        let _ = tx.rollback().await;
        match held {
            Ok(held) => held == Some(true),
            Err(_) => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use wrapt_core::actor::Actor;

    use super::*;

    const ME: u128 = 0x0192_0000_0000_7000_8000_0000_0000_0001;
    const OWNER: u128 = 0x0192_0000_0000_7000_8000_0000_0000_0002;

    fn view(kind: &str, payload: Value, actor: u128) -> EventView {
        EventView {
            event_type: kind.to_owned(),
            schema_version: 1,
            occurred_at: "2026-11-01T10:00:00Z".parse().unwrap(),
            actor: Actor::User {
                user_id: UserId::from_uuid(Uuid::from_u128(actor)),
            },
            subject_ref: "MC-7".parse().unwrap(),
            subject_id: Uuid::from_u128(7),
            subject_version: None,
            payload,
            facets: None,
        }
    }

    fn created(owner: u128) -> Value {
        json!({"number": 7, "slug": "spring-launch", "name": "Spring", "type": "webinar",
            "status": "draft", "owner_id": Uuid::from_u128(owner), "visibility": "org"})
    }

    #[test]
    fn a_new_owner_is_told_unless_they_made_themselves_the_owner() {
        let d = Assigned.describe(&view(CREATED, created(OWNER), ME));
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].type_id, ASSIGNED);
        assert_eq!(
            d[0].recipients,
            vec![UserId::from_uuid(Uuid::from_u128(OWNER))]
        );
        assert_eq!(d[0].title, "You now own MC-7");
        assert!(
            Assigned
                .describe(&view(CREATED, created(ME), ME))
                .is_empty()
        );
    }

    #[test]
    fn an_owner_change_raises_for_the_new_owner_only() {
        let changed = json!({"changes": {"owner": {"from": Uuid::from_u128(ME), "to": Uuid::from_u128(OWNER)}}});
        let d = Assigned.describe(&view(UPDATED, changed, ME));
        assert_eq!(d.len(), 1);
        assert_eq!(
            d[0].recipients,
            vec![UserId::from_uuid(Uuid::from_u128(OWNER))]
        );
        assert_eq!(
            d[0].dedupe_key.as_deref(),
            Some(&*format!("assigned:{}", Uuid::from_u128(7)))
        );
        // Other edits and an owner who changed themselves in raise nothing.
        let other = json!({"changes": {"name": {"from": "a", "to": "b"}}});
        assert!(Assigned.describe(&view(UPDATED, other, ME)).is_empty());
        let own = json!({"changes": {"owner": {"from": Uuid::from_u128(OWNER), "to": Uuid::from_u128(ME)}}});
        assert!(Assigned.describe(&view(UPDATED, own, ME)).is_empty());
    }

    #[test]
    fn other_subjects_and_malformed_payloads_raise_nothing() {
        let mut ev = view(CREATED, created(OWNER), ME);
        ev.subject_ref = "T-1".parse().unwrap();
        assert!(Assigned.describe(&ev).is_empty());
        assert!(
            Assigned
                .describe(&view(CREATED, json!({"x": 1}), ME))
                .is_empty()
        );
    }

    #[test]
    fn the_types_are_registered_with_their_lifecycles() {
        let types = inbox_types();
        assert_eq!(types.len(), 9);
        let of = |id: &str| types.iter().find(|t| t.id == id).unwrap();
        assert_eq!(of(ASSIGNED).lifecycle, Lifecycle::Event);
        assert_eq!(of(READOUT_DUE).lifecycle, Lifecycle::Event);
        assert_eq!(of(UNMAPPED_ANSWER).lifecycle, Lifecycle::Event);
        assert_eq!(of(ACCESS_EXPIRING).lifecycle, Lifecycle::Event);
        assert_eq!(of(AD_ACCOUNT_ATTENTION).lifecycle, Lifecycle::Condition);
        assert_eq!(of(AD_TOKEN_EXPIRING).lifecycle, Lifecycle::Event);
        for id in [DATE_PASSED, PACING_BEHIND, GUARDRAIL_BREACHED] {
            assert_eq!(of(id).lifecycle, Lifecycle::Condition);
            assert!(of(id).resolve_on.contains(&"campaigns.campaign.launched"));
        }
    }
}
