//! The web module's Inbox vocabulary (DT5b B7): `web.tracking_anomaly`, from the event
//! `web.tracking.anomaly_detected`. The recipients are in the payload (the administrators; a
//! describer is pure and reads no identity). Titles name the property and the subject and carry
//! numbers only; the item has no subject entity because a goal is not a graph entity, so its
//! `source_ref` is `property:<slug>` (the renderer's link opens that website).

use std::sync::Arc;

use wrapt_core::id::UserId;
use wrapt_shell_api::{
    Channel, EventView, InboxClass, InboxDescriber, InboxDraft, InboxTypeSpec, Lifecycle,
    PrimaryAction, Severity,
};
use wrapt_web_api::events::{TRACKING_ANOMALY_DETECTED, TrackingAnomalyV1};

/// A goal or key event is far below its usual level.
pub const TRACKING_ANOMALY: &str = "web.tracking_anomaly";

/// The Inbox types of the web module, registered by the shell adapter.
#[must_use]
pub fn inbox_types() -> Vec<InboxTypeSpec> {
    vec![InboxTypeSpec {
        id: TRACKING_ANOMALY,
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

/// The describers of the web events that call for an Inbox item.
#[must_use]
pub fn inbox_describers() -> Vec<(&'static str, Arc<dyn InboxDescriber>)> {
    vec![(
        TRACKING_ANOMALY_DETECTED,
        Arc::new(TrackingNotice) as Arc<dyn InboxDescriber>,
    )]
}

struct TrackingNotice;

impl InboxDescriber for TrackingNotice {
    fn describe(&self, ev: &EventView) -> Vec<InboxDraft> {
        if ev.event_type != TRACKING_ANOMALY_DETECTED {
            return Vec::new();
        }
        let Ok(p) = serde_json::from_value::<TrackingAnomalyV1>(ev.payload.clone()) else {
            return Vec::new();
        };
        if p.recipients.is_empty() {
            return Vec::new();
        }
        let what = if p.subject_kind == "goal" {
            format!("Goal \"{}\"", p.subject_name)
        } else {
            format!("Event {}", p.subject_name)
        };
        vec![InboxDraft {
            project_id: None,
            type_id: TRACKING_ANOMALY.to_owned(),
            recipients: p
                .recipients
                .iter()
                .copied()
                .map(UserId::from_uuid)
                .collect(),
            subject_ref: None,
            source_ref: Some(format!("property:{}", p.property)),
            title: format!(
                "{what} is far below its usual level on {} ({} against about {:.0})",
                p.property_name, p.current, p.baseline
            ),
            body_md: format!(
                "In the last two complete hours ({} to {}) there were {} events, against a mean \
                 of {:.1} for the same hours on the same weekday over the previous four weeks. \
                 Check the tracker, consent banner and the page.",
                p.window_start, p.window_end, p.current, p.baseline
            ),
            due_at: None,
            group_vars: Default::default(),
            primary_action: PrimaryAction::Open,
            dedupe_key: Some(format!(
                "tracking:{}:{}:{}",
                p.property, p.subject_kind, p.subject
            )),
            test: false,
        }]
    }
}
