//! The module's event types (plan D17). Space events are emitted by the spaces service; the
//! page events are registered here and emitted by the page groups.

use std::sync::Arc;

use wrapt_events::{Emitter, EventSpec, ModuleEvents};
use wrapt_notes_api::{
    EditRevertedV1, MODULE, NoteAttachmentV1, NoteCreatedV1, NoteEditedV1, NoteMovedV1,
    NoteRenamedV1, NoteShareRoleChangedV1, NoteSharedV1, NoteTrashBatchV1, NoteUpdatedV1,
    SpaceArchivedV1, SpaceCreatedV1, SpaceMemberAddedV1, SpaceMemberRemovedV1,
    SpaceMemberRoleChangedV1, SpaceUpdatedV1, VersionCreatedV1,
};

use crate::SCHEMA;

pub(crate) const NOTE_CREATED: &str = "notes.note.created";
pub(crate) const NOTE_UPDATED: &str = "notes.note.updated";
pub(crate) const NOTE_RENAMED: &str = "notes.note.renamed";
pub(crate) const NOTE_EDITED: &str = "notes.note.edited";
pub(crate) const EDIT_REVERTED: &str = "notes.edit.reverted";
pub(crate) const NOTE_MOVED: &str = "notes.note.moved";
pub(crate) const NOTE_TRASHED: &str = "notes.note.trashed";
pub(crate) const NOTE_RESTORED: &str = "notes.note.restored";
pub(crate) const NOTE_PURGED: &str = "notes.note.purged";
pub(crate) const NOTE_ATTACHED: &str = "notes.note.attached";
pub(crate) const NOTE_DETACHED: &str = "notes.note.detached";
pub(crate) const NOTE_SHARED: &str = "notes.note.shared";
pub(crate) const NOTE_UNSHARED: &str = "notes.note.unshared";
pub(crate) const NOTE_SHARE_ROLE_CHANGED: &str = "notes.note.share_role_changed";

pub(crate) const SPACE_CREATED: &str = "notes.space.created";
pub(crate) const SPACE_UPDATED: &str = "notes.space.updated";
pub(crate) const SPACE_ARCHIVED: &str = "notes.space.archived";
pub(crate) const SPACE_MEMBER_ADDED: &str = "notes.space.member_added";
pub(crate) const SPACE_MEMBER_REMOVED: &str = "notes.space.member_removed";
pub(crate) const SPACE_MEMBER_ROLE_CHANGED: &str = "notes.space.member_role_changed";

/// The module's event types. The note events are registered for the groups that emit them.
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: MODULE,
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new(SPACE_CREATED).version::<SpaceCreatedV1>(1),
            EventSpec::new(SPACE_UPDATED).version::<SpaceUpdatedV1>(1),
            EventSpec::new(SPACE_ARCHIVED).version::<SpaceArchivedV1>(1),
            EventSpec::new(SPACE_MEMBER_ADDED).version::<SpaceMemberAddedV1>(1),
            EventSpec::new(SPACE_MEMBER_REMOVED).version::<SpaceMemberRemovedV1>(1),
            EventSpec::new(SPACE_MEMBER_ROLE_CHANGED).version::<SpaceMemberRoleChangedV1>(1),
            EventSpec::new(NOTE_CREATED)
                .version::<NoteCreatedV1>(1)
                .activity(),
            EventSpec::new(NOTE_UPDATED).version::<NoteUpdatedV1>(1),
            EventSpec::new(NOTE_RENAMED)
                .version::<NoteRenamedV1>(1)
                .activity(),
            EventSpec::new(NOTE_EDITED)
                .version::<NoteEditedV1>(1)
                .activity(),
            EventSpec::new(NOTE_MOVED)
                .version::<NoteMovedV1>(1)
                .activity(),
            EventSpec::new(NOTE_TRASHED)
                .version::<NoteTrashBatchV1>(1)
                .activity(),
            EventSpec::new(NOTE_RESTORED)
                .version::<NoteTrashBatchV1>(1)
                .activity(),
            EventSpec::new(NOTE_PURGED).version::<NoteTrashBatchV1>(1),
            EventSpec::new(NOTE_ATTACHED)
                .version::<NoteAttachmentV1>(1)
                .activity(),
            EventSpec::new(NOTE_DETACHED)
                .version::<NoteAttachmentV1>(1)
                .activity(),
            // Who has a page is in its Share dialog and in the audit log, not in its activity.
            EventSpec::new(NOTE_SHARED).version::<NoteSharedV1>(1),
            EventSpec::new(NOTE_UNSHARED).version::<NoteSharedV1>(1),
            EventSpec::new(NOTE_SHARE_ROLE_CHANGED).version::<NoteShareRoleChangedV1>(1),
            EventSpec::new("notes.version.created").version::<VersionCreatedV1>(1),
            EventSpec::new(EDIT_REVERTED)
                .version::<EditRevertedV1>(1)
                .activity(),
        ],
        describer: Some(Arc::new(crate::activity::NotesDescriber)),
    }
}
