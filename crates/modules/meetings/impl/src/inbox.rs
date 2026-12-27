//! The Meetings Inbox vocabulary (plan D15): `meetings.recording_failed`, raised from
//! `meetings.capture.failed` for the meeting owner. Titles name the meeting key only, never a
//! title, a person or any content (ADR-0090).

use std::sync::Arc;

use wrapt_core::id::UserId;
use wrapt_meetings_api::events::{
    CALENDAR_CONNECT_NEEDED, CAPTURE_FAILED, CalendarConnectNeededV1, CaptureFailedV1,
};
use wrapt_shell_api::{
    Channel, EventView, InboxClass, InboxDescriber, InboxDraft, InboxTypeSpec, Lifecycle,
    PrimaryAction, Severity,
};

/// The import or the insights of a meeting failed.
pub const RECORDING_FAILED_TYPE: &str = "meetings.recording_failed";
/// A person whose meetings are imported has no Google Calendar connected (plan G6 7).
pub const CONNECT_CALENDAR_TYPE: &str = "meetings.connect_calendar";

/// A person's Google connection lacks the Meet or Drive scope, so their recordings cannot be
/// attached (CC1b D6, SHL-FR-85).
pub const RECONNECT_GOOGLE_TYPE: &str = "meetings.reconnect_google";

const CHANNELS: &[Channel] = &[Channel::InApp, Channel::EmailDigest];
const PROMPT_CHANNELS: &[Channel] = &[Channel::InApp];

/// The Meetings Inbox types, registered by the shell adapter before its registry is built.
#[must_use]
pub fn inbox_types() -> Vec<InboxTypeSpec> {
    vec![
        InboxTypeSpec {
            id: RECORDING_FAILED_TYPE,
            class: InboxClass::Alert,
            severity: Severity::Warn,
            lifecycle: Lifecycle::Event,
            group_key: Some("meetings.recording_failed:{meeting}"),
            default_channels: CHANNELS,
            resolve_on: &[],
            rate_limit_per_hour: 20,
            done_allowed: true,
        },
        // Ends when the person connects Google: the `calendar_connected` consumer resolves it
        // by its dedupe key (a person is prompted once, so one item per person).
        InboxTypeSpec {
            id: CONNECT_CALENDAR_TYPE,
            class: InboxClass::ActionItem,
            severity: Severity::Info,
            lifecycle: Lifecycle::Event,
            group_key: Some("meetings.connect_calendar:{user}"),
            default_channels: PROMPT_CHANNELS,
            resolve_on: &[],
            rate_limit_per_hour: 5,
            done_allowed: true,
        },
        // Raised once per person by the daily `meetings.reconnect_google` job; ended by the
        // `calendar_connected` consumer when the reconnected connection holds both scopes.
        InboxTypeSpec {
            id: RECONNECT_GOOGLE_TYPE,
            class: InboxClass::ActionItem,
            severity: Severity::Info,
            lifecycle: Lifecycle::Event,
            group_key: Some("meetings.reconnect_google:{user}"),
            default_channels: PROMPT_CHANNELS,
            resolve_on: &[],
            rate_limit_per_hour: 5,
            done_allowed: true,
        },
    ]
}

/// The describers of the Meetings events the Inbox listens to.
#[must_use]
pub fn inbox_describers() -> Vec<(&'static str, Arc<dyn InboxDescriber>)> {
    vec![
        (
            CAPTURE_FAILED,
            Arc::new(CaptureFailed) as Arc<dyn InboxDescriber>,
        ),
        (
            CALENDAR_CONNECT_NEEDED,
            Arc::new(ConnectNeeded) as Arc<dyn InboxDescriber>,
        ),
    ]
}

struct CaptureFailed;

impl InboxDescriber for CaptureFailed {
    fn describe(&self, event: &EventView) -> Vec<InboxDraft> {
        if event.event_type != CAPTURE_FAILED {
            return Vec::new();
        }
        let Ok(p) = serde_json::from_value::<CaptureFailedV1>(event.payload.clone()) else {
            return Vec::new();
        };
        // The recipients the event names (the meeting owner and the admins for an insights
        // failure), else the meeting owner; nobody to tell when neither is known.
        let mut recipients: Vec<UserId> = p
            .recipients
            .iter()
            .copied()
            .chain(p.owner_id)
            .map(UserId::from_uuid)
            .collect();
        recipients.sort_by_key(UserId::as_uuid);
        recipients.dedup();
        if recipients.is_empty() {
            return Vec::new();
        }
        let insights = p.stage.as_deref() == Some("insights");
        let recording = p.source.as_deref() == Some("recording");
        let (title, dedupe) = if recording {
            (
                format!(
                    "The video recording of [[{}]] could not be stored",
                    p.meeting
                ),
                format!("{RECORDING_FAILED_TYPE}:recording:{}", p.capture_id),
            )
        } else if insights {
            (
                format!("Insights for [[{}]] could not be generated", p.meeting),
                format!("{RECORDING_FAILED_TYPE}:{}:insights", p.capture_id),
            )
        } else {
            (
                format!("Importing the recording of [[{}]] failed", p.meeting),
                format!("{RECORDING_FAILED_TYPE}:{}", p.capture_id),
            )
        };
        vec![InboxDraft {
            project_id: None,
            type_id: RECORDING_FAILED_TYPE.to_owned(),
            recipients,
            subject_ref: Some(event.subject_ref.clone()),
            source_ref: Some(p.capture_id.to_string()),
            title,
            body_md: String::new(),
            due_at: None,
            group_vars: [("meeting".to_owned(), p.meeting.clone())].into(),
            primary_action: PrimaryAction::Open,
            dedupe_key: Some(dedupe),
            test: false,
        }]
    }
}

struct ConnectNeeded;

impl InboxDescriber for ConnectNeeded {
    fn describe(&self, event: &EventView) -> Vec<InboxDraft> {
        if event.event_type != CALENDAR_CONNECT_NEEDED {
            return Vec::new();
        }
        let Ok(p) = serde_json::from_value::<CalendarConnectNeededV1>(event.payload.clone()) else {
            return Vec::new();
        };
        // About the person, not the meeting: the item names no title, and it must reach a person
        // who cannot read a private meeting too, so it carries no subject.
        vec![InboxDraft {
            project_id: None,
            type_id: CONNECT_CALENDAR_TYPE.to_owned(),
            recipients: vec![UserId::from_uuid(p.user_id)],
            subject_ref: None,
            source_ref: Some(p.meeting.clone()),
            title: "Connect your Google Calendar".to_owned(),
            body_md: "Your meetings are imported from Granola notes. Connect your Google Calendar \
                      in Settings, My connections, so Wrapt knows the people, the times and \
                      which meetings are private before a note is shown. It takes one click."
                .to_owned(),
            due_at: None,
            group_vars: [("user".to_owned(), p.user_id.to_string())].into(),
            primary_action: PrimaryAction::Open,
            dedupe_key: Some(crate::calendar::connect::dedupe_key(p.user_id)),
            test: false,
        }]
    }
}
