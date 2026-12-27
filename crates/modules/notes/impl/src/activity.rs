//! The activity describer of the Notes events (plan D17): created, renamed, edited, edit
//! reverted, moved, trashed, restored, attached, detached. Summaries name pages by reference, never by title.
//!
//! `notes.note.edited` entries of one actor on one page and ACL within five minutes coalesce
//! into one: the authors are merged, the time range grows and the counts add up.

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use wrapt_events::{ActivityDescriber, ActivityDraft, ActivityEntry, Event};
use wrapt_notes_api::{
    EditAuthor, EditRevertedV1, NoteAttachmentV1, NoteCreatedV1, NoteEditedV1, NoteMovedV1,
    NoteRenamedV1, NoteTrashBatchV1,
};

use crate::events::{
    EDIT_REVERTED, NOTE_ATTACHED, NOTE_CREATED, NOTE_DETACHED, NOTE_EDITED, NOTE_MOVED,
    NOTE_RENAMED, NOTE_RESTORED, NOTE_TRASHED,
};

/// Describes the Notes events that make the permanent history.
pub(crate) struct NotesDescriber;

fn one<T: DeserializeOwned>(event: &Event, kind: &str, verb: &str) -> Vec<ActivityDraft> {
    if serde_json::from_value::<T>(event.payload.clone()).is_err() {
        return Vec::new();
    }
    vec![ActivityDraft::new(
        kind,
        format!("{verb} [[{}]]", event.subject.reference),
        event.payload.clone(),
    )]
}

fn attachment(event: &Event, kind: &str, verb: &str, prep: &str) -> Vec<ActivityDraft> {
    let Ok(payload) = serde_json::from_value::<NoteAttachmentV1>(event.payload.clone()) else {
        return Vec::new();
    };
    vec![
        ActivityDraft::new(
            kind,
            format!(
                "{verb} [[{}]] {prep} [[{}]]",
                event.subject.reference, payload.target
            ),
            event.payload.clone(),
        )
        .related(payload.target_id),
    ]
}

fn edited(event: &Event) -> Vec<ActivityDraft> {
    let Ok(payload) = serde_json::from_value::<NoteEditedV1>(event.payload.clone()) else {
        return Vec::new();
    };
    let at = serde_json::to_value(event.occurred_at).unwrap_or(Value::Null);
    let mut data = event.payload.clone();
    data["from"] = at.clone();
    data["to"] = at;
    data["edits"] = json!(1);
    let _ = payload;
    vec![
        ActivityDraft::new(
            "edited",
            format!("Edited [[{}]]", event.subject.reference),
            data,
        )
        .coalesce_key("edited"),
    ]
}

fn authors_of(value: &Value) -> Vec<EditAuthor> {
    serde_json::from_value(value.get("authors").cloned().unwrap_or(Value::Null)).unwrap_or_default()
}

fn count(value: &Value, key: &str) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or(0)
}

impl ActivityDescriber for NotesDescriber {
    fn describe(&self, event: &Event) -> Vec<ActivityDraft> {
        match event.event_type.as_str() {
            NOTE_CREATED => one::<NoteCreatedV1>(event, "created", "Created"),
            NOTE_RENAMED => one::<NoteRenamedV1>(event, "renamed", "Renamed"),
            NOTE_EDITED => edited(event),
            EDIT_REVERTED => {
                one::<EditRevertedV1>(event, "edit_reverted", "Reverted an agent edit of")
            }
            NOTE_MOVED => one::<NoteMovedV1>(event, "moved", "Moved"),
            NOTE_TRASHED => one::<NoteTrashBatchV1>(event, "trashed", "Moved to the trash"),
            NOTE_RESTORED => one::<NoteTrashBatchV1>(event, "restored", "Restored"),
            NOTE_ATTACHED => attachment(event, "attached", "Attached", "to"),
            NOTE_DETACHED => attachment(event, "detached", "Detached", "from"),
            _ => Vec::new(),
        }
    }

    /// Merges two edits of one actor: the authors are united, the range grows, the changed
    /// blocks and edits add up and the newest document version wins. Nothing is lost: the
    /// merged entry names every author and the whole time range.
    fn coalesce(&self, previous: &ActivityEntry, next: &ActivityDraft) -> Option<ActivityDraft> {
        if previous.kind != "edited" || next.kind != "edited" {
            return None;
        }
        let mut authors = authors_of(&previous.data);
        for author in authors_of(&next.data) {
            if !authors.contains(&author) {
                authors.push(author);
            }
        }
        let mut data = next.data.clone();
        data["authors"] = serde_json::to_value(&authors).ok()?;
        data["from"] =
            previous.data.get("from").cloned().unwrap_or_else(|| {
                serde_json::to_value(previous.occurred_at).unwrap_or(Value::Null)
            });
        data["blocks_changed"] =
            json!(count(&previous.data, "blocks_changed") + count(&next.data, "blocks_changed"));
        data["doc_version"] =
            json!(count(&previous.data, "doc_version").max(count(&next.data, "doc_version")));
        let edits = count(&previous.data, "edits").max(1) + count(&next.data, "edits").max(1);
        data["edits"] = json!(edits);
        // One edit record explains one change only.
        data["agent_edit_id"] = Value::Null;
        let mut draft = ActivityDraft::new(
            "edited",
            format!("Edited [[{}]] ({edits} edits)", previous.subject_ref),
            data,
        )
        .coalesce_key("edited");
        draft.notable = previous.notable || next.notable;
        draft.related_ids = previous.related_ids.clone();
        Some(draft)
    }
}
