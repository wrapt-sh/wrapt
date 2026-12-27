//! The module's event types (ADR-0101 "Implementation notes", ADR-0006). `imported` arrives with the
//! task that emits it.

use std::sync::Arc;

use wrapt_boards_api::{
    BoardAgentEditedV1, BoardArchivedV1, BoardCreatedV1, BoardDeletedV1, BoardEditedV1,
    BoardMovedV1, BoardRenamedV1, BoardRestoredV1, BoardSharedV1, BoardTemplateSavedV1, MODULE,
};
use wrapt_events::{ActivityDescriber, ActivityDraft, Emitter, Event, EventSpec, ModuleEvents};

use crate::SCHEMA;

pub(crate) const BOARD_CREATED: &str = "boards.board.created";
pub(crate) const BOARD_RENAMED: &str = "boards.board.renamed";
pub(crate) const BOARD_MOVED: &str = "boards.board.moved";
pub(crate) const BOARD_SHARED: &str = "boards.board.shared";
pub(crate) const BOARD_ARCHIVED: &str = "boards.board.archived";
pub(crate) const BOARD_RESTORED: &str = "boards.board.restored";
pub(crate) const BOARD_DELETED: &str = "boards.board.deleted";
pub(crate) const BOARD_EDITED: &str = "boards.board.edited";
pub(crate) const BOARD_AGENT_EDITED: &str = "boards.board.agent_edited";
pub(crate) const TEMPLATE_SAVED: &str = "boards.template.saved";

/// The module's event types.
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: MODULE,
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new(BOARD_CREATED)
                .version::<BoardCreatedV1>(1)
                .activity(),
            EventSpec::new(BOARD_RENAMED)
                .version::<BoardRenamedV1>(1)
                .activity(),
            EventSpec::new(BOARD_MOVED)
                .version::<BoardMovedV1>(1)
                .activity(),
            EventSpec::new(BOARD_SHARED).version::<BoardSharedV1>(1),
            EventSpec::new(BOARD_ARCHIVED)
                .version::<BoardArchivedV1>(1)
                .activity(),
            EventSpec::new(BOARD_RESTORED)
                .version::<BoardRestoredV1>(1)
                .activity(),
            EventSpec::new(BOARD_DELETED)
                .version::<BoardDeletedV1>(1)
                .activity(),
            EventSpec::new(BOARD_EDITED)
                .version::<BoardEditedV1>(1)
                .activity(),
            EventSpec::new(BOARD_AGENT_EDITED)
                .version::<BoardAgentEditedV1>(1)
                .activity(),
            EventSpec::new(TEMPLATE_SAVED)
                .version::<BoardTemplateSavedV1>(1)
                .activity(),
        ],
        describer: Some(Arc::new(BoardsDescriber)),
    }
}

/// Describes the Boards events that make the permanent history. Summaries name boards by
/// reference, never by title.
struct BoardsDescriber;

impl ActivityDescriber for BoardsDescriber {
    fn describe(&self, event: &Event) -> Vec<ActivityDraft> {
        let reference = &event.subject.reference;
        let (kind, text) = match event.event_type.as_str() {
            BOARD_CREATED => ("created", format!("Created [[{reference}]]")),
            BOARD_RENAMED => ("renamed", format!("Renamed [[{reference}]]")),
            BOARD_MOVED => {
                // Folder ids only: neither the folder's name nor the board's title is named.
                if event.payload.get("to_folder").is_some_and(|f| !f.is_null()) {
                    ("moved", format!("Moved [[{reference}]] to a folder"))
                } else {
                    ("moved", format!("Took [[{reference}]] out of its folder"))
                }
            }
            BOARD_ARCHIVED => ("archived", format!("Archived [[{reference}]]")),
            BOARD_DELETED => ("deleted", format!("Deleted [[{reference}]]")),
            BOARD_RESTORED => ("restored", format!("Restored [[{reference}]]")),
            BOARD_EDITED => ("edited", format!("Edited [[{reference}]]")),
            BOARD_AGENT_EDITED => ("agent_edited", format!("An agent edited [[{reference}]]")),
            TEMPLATE_SAVED => (
                "template_saved",
                format!("Saved [[{reference}]] as a template"),
            ),
            _ => return Vec::new(),
        };
        vec![ActivityDraft::new(kind, text, event.payload.clone())]
    }
}
