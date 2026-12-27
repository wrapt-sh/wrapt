//! The registry's events (ADR-0012 outbox, ADR-0006): registration and emission. The subject of
//! every event is the project, as the external reference `projects:<project id>`.

use serde::Serialize;
use uuid::Uuid;
use wrapt_core::Version;
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, Emitter, EventDraft, EventSpec, Events, ModuleEvents, Subject};
use wrapt_projects_api::MODULE;
use wrapt_projects_api::events::{
    MEMBER_ADDED, MEMBER_REMOVED, MEMBER_ROLE_CHANGED, MODULE_DISABLED, MODULE_ENABLED,
    PROJECT_ARCHIVED, PROJECT_CREATED, PROJECT_UPDATED,
};
use wrapt_projects_api::{
    MemberAddedV1, MemberRemovedV1, MemberRoleChangedV1, ModuleDisabledV1, ModuleEnabledV1,
    ProjectArchivedV1, ProjectCreatedV1, ProjectUpdatedV1, ProjectsError,
};

use crate::SCHEMA;
use crate::error::internal;

/// Registers every projects event. Pass to `Events::builder().module(..)`.
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: MODULE,
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new(PROJECT_CREATED).version::<ProjectCreatedV1>(1),
            EventSpec::new(PROJECT_UPDATED).version::<ProjectUpdatedV1>(1),
            EventSpec::new(PROJECT_ARCHIVED).version::<ProjectArchivedV1>(1),
            EventSpec::new(MEMBER_ADDED).version::<MemberAddedV1>(1),
            EventSpec::new(MEMBER_REMOVED).version::<MemberRemovedV1>(1),
            EventSpec::new(MEMBER_ROLE_CHANGED).version::<MemberRoleChangedV1>(1),
            EventSpec::new(MODULE_ENABLED).version::<ModuleEnabledV1>(1),
            EventSpec::new(MODULE_DISABLED).version::<ModuleDisabledV1>(1),
        ],
        describer: None,
    }
}

/// The subject of an event about `project`.
pub(crate) fn subject(project: Uuid, version: Option<Version>) -> Result<Subject, ProjectsError> {
    let reference = ExternalRef::new("projects", &project.to_string())
        .map(Ref::External)
        .map_err(|e| internal(&e))?;
    Ok(Subject {
        reference,
        id: project,
        version,
    })
}

/// Writes one event in `tx`.
pub(crate) async fn emit(
    events: &Events,
    tx: &mut Tx,
    event_type: &str,
    project: Uuid,
    version: Option<Version>,
    payload: &impl Serialize,
) -> Result<(), ProjectsError> {
    let draft = EventDraft::new(
        event_type,
        subject(project, version)?,
        payload,
        AclSnapshot::org(),
    )
    .map_err(|e| internal(&e))?;
    events.emit(tx, draft).await.map_err(|e| internal(&e))?;
    Ok(())
}
