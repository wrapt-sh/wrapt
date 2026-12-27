//! The Inbox vocabulary of tracking health (DT6b I4, PA-FR-48): `product.tracking_degraded`, from
//! the event `product.tracking.health_degraded`. The recipient is the event's owner, carried in
//! the payload (a describer is pure and reads no identity). Titles name the event and the
//! namespace and carry numbers only.

use std::sync::Arc;

use wrapt_analytics_api::HealthKind;
use wrapt_analytics_api::events::{TRACKING_HEALTH_DEGRADED, TrackingHealthDegradedV1};
use wrapt_core::id::UserId;
use wrapt_shell_api::{
    Channel, EventView, InboxClass, InboxDescriber, InboxDraft, InboxTypeSpec, Lifecycle,
    PrimaryAction, Severity,
};

/// A key event's tracking is degraded.
pub const TRACKING_DEGRADED: &str = "product.tracking_degraded";

/// The Inbox types of tracking health, registered by the shell adapter.
#[must_use]
pub fn inbox_types() -> Vec<InboxTypeSpec> {
    vec![InboxTypeSpec {
        id: TRACKING_DEGRADED,
        class: InboxClass::Alert,
        severity: Severity::Warn,
        lifecycle: Lifecycle::Event,
        group_key: None,
        default_channels: &[Channel::InApp, Channel::EmailDigest],
        resolve_on: &[],
        rate_limit_per_hour: 20,
        done_allowed: true,
    }]
}

/// The describer of the event that calls for an Inbox item.
#[must_use]
pub fn inbox_describers() -> Vec<(&'static str, Arc<dyn InboxDescriber>)> {
    vec![(
        TRACKING_HEALTH_DEGRADED,
        Arc::new(Notice) as Arc<dyn InboxDescriber>,
    )]
}

struct Notice;

impl InboxDescriber for Notice {
    fn describe(&self, ev: &EventView) -> Vec<InboxDraft> {
        if ev.event_type != TRACKING_HEALTH_DEGRADED {
            return Vec::new();
        }
        let Ok(p) = serde_json::from_value::<TrackingHealthDegradedV1>(ev.payload.clone()) else {
            return Vec::new();
        };
        if p.recipients.is_empty() {
            return Vec::new();
        }
        let (title, body) = match p.kind {
            HealthKind::Volume => (
                format!(
                    "Event {} is far below its usual level in {} ({} against about {:.0})",
                    p.event, p.namespace, p.observed, p.expected
                ),
                format!(
                    "In the two hours from {} to {} there were {} events, against a mean of {:.1} \
                     for the same hours on the same weekday over the previous four weeks. Check \
                     the tracking code and the release that touched it.",
                    p.window_start, p.window_end, p.observed, p.expected
                ),
            ),
            HealthKind::Violations => (
                format!(
                    "Event {} breaks its definition in {} ({} of {} messages)",
                    p.event,
                    p.namespace,
                    p.observed,
                    p.expected.round()
                ),
                format!(
                    "In the two hours from {} to {}, {} of {:.0} messages of the event did not \
                     match its registry entry. The ingestion health page lists the rules and \
                     properties.",
                    p.window_start, p.window_end, p.observed, p.expected
                ),
            ),
        };
        vec![InboxDraft {
            project_id: None,
            type_id: TRACKING_DEGRADED.to_owned(),
            recipients: p
                .recipients
                .iter()
                .copied()
                .map(UserId::from_uuid)
                .collect(),
            subject_ref: None,
            source_ref: Some(format!("event:{}:{}", p.namespace, p.event)),
            title,
            body_md: body,
            due_at: None,
            group_vars: Default::default(),
            primary_action: PrimaryAction::Open,
            dedupe_key: Some(format!(
                "tracking:{}:{}:{}",
                p.namespace,
                p.event,
                p.kind.as_str()
            )),
            test: false,
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrapt_core::actor::Actor;

    fn view(kind: HealthKind, recipients: Vec<uuid::Uuid>) -> EventView {
        let payload = TrackingHealthDegradedV1 {
            namespace: "acme.example".into(),
            event: "signup_completed".into(),
            kind,
            observed: 3,
            expected: 80.0,
            window_start: "2026-10-27T08:00:00Z".into(),
            window_end: "2026-10-27T10:00:00Z".into(),
            recipients,
        };
        EventView {
            event_type: TRACKING_HEALTH_DEGRADED.into(),
            schema_version: 1,
            occurred_at: wrapt_core::Timestamp::from_jiff("2026-10-27T10:00:00Z".parse().unwrap()),
            actor: Actor::System {
                user_id: UserId::from_uuid(uuid::Uuid::nil()),
                component: "analytics".into(),
            },
            subject_ref: "product:tracking-x"
                .parse()
                .unwrap_or_else(|_| panic!("a reference")),
            subject_id: uuid::Uuid::nil(),
            subject_version: None,
            payload: serde_json::to_value(payload).unwrap(),
            facets: None,
        }
    }

    #[test]
    fn the_owner_gets_one_item_with_numbers_and_a_dedupe_key() {
        let owner = uuid::Uuid::from_u128(7);
        let drafts = Notice.describe(&view(HealthKind::Volume, vec![owner]));
        assert_eq!(drafts.len(), 1);
        let d = &drafts[0];
        assert_eq!(d.type_id, TRACKING_DEGRADED);
        assert_eq!(d.recipients, vec![UserId::from_uuid(owner)]);
        assert!(d.title.contains("signup_completed") && d.title.contains("3 against about 80"));
        assert_eq!(
            d.dedupe_key.as_deref(),
            Some("tracking:acme.example:signup_completed:volume")
        );
        let v = Notice.describe(&view(HealthKind::Violations, vec![owner]));
        assert!(v[0].title.contains("3 of 80 messages"));
        assert!(v[0].dedupe_key.as_deref().unwrap().ends_with(":violations"));
    }

    #[test]
    fn an_event_without_a_recipient_makes_no_item() {
        assert!(
            Notice
                .describe(&view(HealthKind::Volume, vec![]))
                .is_empty()
        );
    }
}
