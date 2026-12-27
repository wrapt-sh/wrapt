//! The activity describer of the comment events (plan D10): "Commented on [[REF]]", never the
//! body. Only `created` is marked for activity; edits and deletes are not timeline entries.

use serde_json::json;
use wrapt_events::{ActivityDescriber, ActivityDraft, Event};
use wrapt_shell_api::events::{COMMENT_CREATED, CommentEventV1};

/// Writes one entry for a created comment.
pub(crate) struct CommentActivity;

impl ActivityDescriber for CommentActivity {
    fn describe(&self, event: &Event) -> Vec<ActivityDraft> {
        if event.event_type != COMMENT_CREATED {
            return Vec::new();
        }
        let Ok(payload) = serde_json::from_value::<CommentEventV1>(event.payload.clone()) else {
            return Vec::new();
        };
        let reference = &event.subject.reference;
        let verb = if payload.parent_id.is_some() {
            "Replied on"
        } else {
            "Commented on"
        };
        vec![ActivityDraft::new(
            "commented",
            format!("{verb} [[{reference}]]"),
            json!({
                "comment_id": payload.id,
                "parent_id": payload.parent_id,
            }),
        )]
    }
}
