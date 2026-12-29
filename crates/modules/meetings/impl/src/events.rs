//! The Meetings events (plan D14) and the helper that writes them with the meeting's ACL
//! snapshot, in the writing transaction.

use serde::Serialize;
use std::sync::Arc;
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::refs::Ref;
use wrapt_db::Tx;
use wrapt_events::{
    AclSnapshot, ActivityDescriber, ActivityDraft, Emitter, Event, EventDraft, EventSpec,
    ModuleEvents, Subject,
};
use wrapt_graph::Acl;
use wrapt_meetings_api::events::{
    ACTION_ITEM_EXTRACTED, ACTION_ITEM_SUPERSEDED, ActionItemExtractedV1, ActionItemSupersededV1,
    CALENDAR_CONNECT_NEEDED, CAPTURE_FAILED, CAPTURE_IMPORTED, CONSENT_OBJECTED,
    CalendarConnectNeededV1, CaptureFailedV1, CaptureImportedV1, ConsentObjectedV1,
    DECISION_RECORDED, DecisionRecordedV1, MEETING_ACL_CHANGED, MEETING_CANCELLED, MEETING_DELETED,
    MEETING_HELD, MEETING_RECORDED, MEETING_RECORDING_SKIPPED, MEETING_SCHEDULED,
    MEETING_SUMMARIZED, MEETING_TRANSCRIBED, MEETING_UPDATED, MeetingAclChangedV1,
    MeetingCancelledV1, MeetingDeletedV1, MeetingHeldV1, MeetingRecordedV1,
    MeetingRecordingSkippedV1, MeetingRecordingSkippedV2, MeetingScheduledV1, MeetingSummarizedV1,
    MeetingTranscribedV1, MeetingUpdatedV1,
};
use wrapt_meetings_api::{MODULE, MeetingCategory, MeetingKind, MeetingVisibility};

use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::failure::Failure;

/// The M0 events, version 1. `summarized` has an activity entry.
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: MODULE,
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new(CAPTURE_IMPORTED).version::<CaptureImportedV1>(1),
            EventSpec::new(CAPTURE_FAILED).version::<CaptureFailedV1>(1),
            EventSpec::new(MEETING_TRANSCRIBED).version::<MeetingTranscribedV1>(1),
            EventSpec::new(MEETING_HELD).version::<MeetingHeldV1>(1),
            EventSpec::new(MEETING_RECORDED).version::<MeetingRecordedV1>(1),
            EventSpec::new(MEETING_RECORDING_SKIPPED)
                .version::<MeetingRecordingSkippedV1>(1)
                .version_upcast::<MeetingRecordingSkippedV2>(2, Ok),
            EventSpec::new(MEETING_SUMMARIZED)
                .version::<MeetingSummarizedV1>(1)
                .activity(),
            EventSpec::new(ACTION_ITEM_EXTRACTED).version::<ActionItemExtractedV1>(1),
            EventSpec::new(ACTION_ITEM_SUPERSEDED).version::<ActionItemSupersededV1>(1),
            EventSpec::new(DECISION_RECORDED).version::<DecisionRecordedV1>(1),
            EventSpec::new(MEETING_UPDATED).version::<MeetingUpdatedV1>(1),
            EventSpec::new(MEETING_ACL_CHANGED).version::<MeetingAclChangedV1>(1),
            EventSpec::new(CONSENT_OBJECTED).version::<ConsentObjectedV1>(1),
            EventSpec::new(MEETING_DELETED).version::<MeetingDeletedV1>(1),
            EventSpec::new(MEETING_SCHEDULED).version::<MeetingScheduledV1>(1),
            EventSpec::new(MEETING_CANCELLED).version::<MeetingCancelledV1>(1),
            EventSpec::new(CALENDAR_CONNECT_NEEDED).version::<CalendarConnectNeededV1>(1),
        ],
        describer: Some(Arc::new(MeetingsDescriber)),
    }
}

/// What an event about a meeting needs to know of it.
#[derive(Debug, Clone)]
pub(crate) struct Facts {
    pub id: Uuid,
    pub number: i64,
    pub version: i64,
    pub title: String,
    pub kind: MeetingKind,
    pub category: MeetingCategory,
    pub privacy: MeetingVisibility,
    pub owner: Option<Uuid>,
    pub acl: Acl,
    /// The meeting's project (ADR-0112); null before the backfill. Stamped on the event.
    pub project: Option<Uuid>,
    /// The other projects the meeting is shared with (PJ4S); stamped on the event's ACL snapshot
    /// as alternative audiences.
    pub shared: Vec<Uuid>,
}

impl Facts {
    pub(crate) fn key(&self) -> String {
        format!("M-{}", self.number)
    }

    /// The title, only where the event's ACL is the whole organisation's (standard, classified,
    /// imported meetings; plan D14).
    pub(crate) fn event_title(&self) -> Option<String> {
        (self.acl.visibility == Visibility::Org).then(|| self.title.clone())
    }

    /// Content of the meeting for an event: only where the event's ACL is the organisation's.
    pub(crate) fn event_text(&self, text: &str) -> Option<String> {
        (self.acl.visibility == Visibility::Org).then(|| text.to_owned())
    }

    pub(crate) fn snapshot(&self) -> AclSnapshot {
        AclSnapshot {
            project_id: self.project,
            also_projects: Vec::new(),
            shared_projects: self.shared.clone(),
            contacts: Vec::new(),
            besides_contacts: None,
            visibility: match self.acl.visibility {
                Visibility::Org => wrapt_events::Visibility::Org,
                Visibility::Restricted => wrapt_events::Visibility::Restricted,
            },
            principals: self.acl.principals.clone(),
            data_class: self.acl.data_class.map(|c| c.as_str().to_owned()),
            // A meeting carries at most one class (`recordings.private`), so no extra set.
            data_classes: Vec::new(),
        }
    }
}

/// Writes one event about `facts` in `tx`.
pub(crate) async fn emit(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    facts: &Facts,
    event_type: &str,
    payload: &impl Serialize,
) -> Result<(), Failure> {
    let subject = Subject {
        reference: facts
            .key()
            .parse::<Ref>()
            .map_err(|_| Failure::Invalid("bad meeting key"))?,
        id: facts.id,
        version: wrapt_core::Version::try_from(facts.version).ok(),
    };
    let draft = EventDraft::new(event_type, subject, payload, facts.snapshot())?;
    deps.events.emit(tx, draft).await?;
    Ok(())
}

/// Writes `meetings.meeting.updated` for the change of `fields` (names only) in `tx`: search
/// reindexes on it (plan D16). Call it after the meeting's version was bumped.
pub(crate) async fn emit_updated(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    id: Uuid,
    fields: &[&str],
) -> Result<(), Failure> {
    emit_updated_with(deps, tx, id, fields, None).await
}

/// As [`emit_updated`], naming the held evidence when it became a stronger one.
pub(crate) async fn emit_updated_with(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    id: Uuid,
    fields: &[&str],
    evidence: Option<wrapt_meetings_api::HeldEvidence>,
) -> Result<(), Failure> {
    let facts = crate::meeting::facts(tx, id).await?;
    emit(
        deps,
        tx,
        &facts,
        MEETING_UPDATED,
        &MeetingUpdatedV1 {
            meeting_id: id,
            meeting: facts.key(),
            fields: fields.iter().map(|f| (*f).to_owned()).collect(),
            kind: facts.kind,
            category: facts.category.into(),
            visibility: facts.privacy,
            title: facts.event_title(),
            evidence,
        },
    )
    .await
}

/// Activity for the meeting events (plan D14): one line per summarized meeting, with counts. The
/// title appears only when the payload carries it, which is for standard meetings.
pub struct MeetingsDescriber;

impl ActivityDescriber for MeetingsDescriber {
    fn describe(&self, event: &Event) -> Vec<ActivityDraft> {
        if event.event_type != MEETING_SUMMARIZED {
            return Vec::new();
        }
        let Ok(p) = serde_json::from_value::<MeetingSummarizedV1>(event.payload.clone()) else {
            return Vec::new();
        };
        let name = p
            .title
            .clone()
            .unwrap_or_else(|| format!("[[{}]]", p.meeting));
        let summary = format!(
            "summarized {name}: {} action item{}, {} linked to tasks",
            p.action_items,
            if p.action_items == 1 { "" } else { "s" },
            p.linked_tasks
        );
        let data = serde_json::json!({
            "chapters": p.chapters,
            "decisions": p.decisions,
            "action_items": p.action_items,
            "linked_tasks": p.linked_tasks,
            "mentions": p.mentions,
            "topics": p.topics,
        });
        vec![ActivityDraft::new("summarized", summary, data)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrapt_core::principal::DataClass;
    use wrapt_graph::Acl;

    fn facts(acl: Acl) -> Facts {
        Facts {
            id: Uuid::nil(),
            number: 1,
            version: 1,
            title: "Fictional sync".into(),
            kind: MeetingKind::Internal,
            category: MeetingCategory::Team,
            privacy: MeetingVisibility::Standard,
            owner: None,
            acl,
            project: None,
            shared: Vec::new(),
        }
    }

    #[test]
    fn content_leaves_only_with_an_organisation_wide_acl() {
        let standard = facts(Acl::org());
        assert_eq!(standard.event_text("Ship it").as_deref(), Some("Ship it"));
        assert_eq!(standard.event_title().as_deref(), Some("Fictional sync"));
        let private = facts(Acl {
            visibility: Visibility::Restricted,
            principals: vec![Uuid::from_u128(1)],
            data_class: Some(DataClass::RecordingsPrivate),
        });
        assert_eq!(private.event_text("Ship it"), None);
        assert_eq!(private.event_title(), None);
    }
}
