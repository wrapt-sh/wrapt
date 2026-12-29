//! The service's events (plan D10): `files.file.uploaded` and `files.file.removed`. The subject
//! of both is the **owner** entity (its ref and id, no version), so the change feed delivers
//! them as updates of the owner and the owner's timeline shows them.

use std::sync::Arc;

use serde_json::{Map, Value, json};
use wrapt_db::Tx;
use wrapt_events::{
    AclSnapshot, ActivityDescriber, ActivityDraft, Emitter, Event, EventDraft, EventSpec, Events,
    ModuleEvents, Subject,
};
use wrapt_files_api::{FileRemovedV1, FileUploadedV1, FilesError, Purpose};

use crate::SCHEMA;
use crate::error;
use crate::owner::{LoadedOwner, event_visibility};

/// `files.file.uploaded`.
pub const UPLOADED: &str = "files.file.uploaded";
/// `files.file.removed`.
pub const REMOVED: &str = "files.file.removed";

/// The events this crate registers: two types, both on the owner's activity timeline.
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: "files",
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new(UPLOADED)
                .version::<FileUploadedV1>(1)
                .activity(),
            EventSpec::new(REMOVED)
                .version::<FileRemovedV1>(1)
                .activity(),
        ],
        describer: Some(Arc::new(Describer)),
    }
}

struct Describer;

/// A filename inside a Markdown code span: backticks cannot close it.
fn code(name: &str) -> String {
    format!("`{}`", name.replace('`', "'"))
}

impl ActivityDescriber for Describer {
    fn describe(&self, event: &Event) -> Vec<ActivityDraft> {
        let name = event.payload["filename"].as_str().unwrap_or("a file");
        let data = json!({
            "file_id": event.payload["file_id"],
            "filename": name,
        });
        match event.event_type.as_str() {
            UPLOADED => vec![ActivityDraft::new(
                "file_attached",
                format!("attached {}", code(name)),
                data,
            )],
            REMOVED => vec![ActivityDraft::new(
                "file_removed",
                format!("removed attachment {}", code(name)),
                data,
            )],
            _ => Vec::new(),
        }
    }
}

fn subject(owner: &LoadedOwner) -> Subject {
    Subject {
        reference: owner.owner.reference.clone(),
        id: owner.owner.id,
        version: None,
    }
}

fn acl(owner: &LoadedOwner) -> AclSnapshot {
    AclSnapshot {
        project_id: None,
        also_projects: Vec::new(),
        shared_projects: Vec::new(),
        contacts: Vec::new(),
        besides_contacts: None,
        data_classes: Vec::new(),
        visibility: event_visibility(owner.acl.visibility),
        principals: owner.acl.principals.clone(),
        data_class: owner.acl.data_class.map(|c| c.as_str().to_owned()),
    }
    .with_classes(owner.classes)
}

fn facets(purpose: Purpose) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("purpose".to_owned(), json!(purpose.as_str()));
    map
}

/// Emits `files.file.uploaded` in the writing transaction.
pub(crate) async fn uploaded(
    events: &Events,
    tx: &mut Tx,
    owner: &LoadedOwner,
    payload: &FileUploadedV1,
) -> Result<(), FilesError> {
    let draft = EventDraft::new(UPLOADED, subject(owner), payload, acl(owner))
        .map_err(|e| error::internal(&e))?
        .facets(facets(payload.purpose));
    events
        .emit(tx, draft)
        .await
        .map_err(|e| error::internal(&e))?;
    Ok(())
}

/// Emits `files.file.removed` in the writing transaction.
pub(crate) async fn removed(
    events: &Events,
    tx: &mut Tx,
    owner: &LoadedOwner,
    purpose: Purpose,
    payload: &FileRemovedV1,
) -> Result<(), FilesError> {
    let draft = EventDraft::new(REMOVED, subject(owner), payload, acl(owner))
        .map_err(|e| error::internal(&e))?
        .facets(facets(purpose));
    events
        .emit(tx, draft)
        .await
        .map_err(|e| error::internal(&e))?;
    Ok(())
}
