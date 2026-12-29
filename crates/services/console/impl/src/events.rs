//! Per-machine preview discovery events, with ACLs owned by Threads.
use crate::{ConsoleError, SCHEMA};
use wrapt_console_api::{
    PreviewAcl, PreviewOpenedV1, PreviewVisibility, SandboxState, access::AclVisibility,
};
use wrapt_db::Tx;
use wrapt_events::{
    AclSnapshot, Emitter, EventDraft, EventSpec, Events, ModuleEvents, Subject, Visibility,
};

pub(crate) const OPENED: &str = "console.preview.opened";

/// Registers the preview discovery event and its JSON schema.
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: "console",
        emitter: Emitter::Module,
        events: vec![EventSpec::new(OPENED).version::<PreviewOpenedV1>(1)],
        describer: None,
    }
}

pub(crate) async fn opened(
    events: &Events,
    tx: &mut Tx,
    sandbox: &SandboxState,
    port: u16,
    url: String,
) -> Result<(), ConsoleError> {
    let visibility = match sandbox.acl.visibility {
        AclVisibility::Org => Visibility::Org,
        AclVisibility::Restricted => Visibility::Restricted,
    };
    let acl = AclSnapshot {
        project_id: None,
        also_projects: Vec::new(),
        shared_projects: Vec::new(),
        contacts: Vec::new(),
        besides_contacts: None,
        data_classes: sandbox.acl.data_classes.clone(),
        visibility,
        principals: sandbox.acl.principals.clone(),
        data_class: sandbox.acl.data_class.clone(),
    };
    let payload = PreviewOpenedV1 {
        thread_key: sandbox.thread_key.clone(),
        port,
        url,
        acl: PreviewAcl {
            visibility: match visibility {
                Visibility::Org => PreviewVisibility::Org,
                Visibility::Restricted => PreviewVisibility::Restricted,
            },
            principals: acl.principals.clone(),
            data_class: acl.data_class.clone(),
        },
    };
    let draft = EventDraft::new(
        OPENED,
        Subject {
            reference: sandbox.thread_key.parse().map_err(ConsoleError::internal)?,
            id: sandbox.thread_id,
            version: None,
        },
        &payload,
        acl,
    )
    .map_err(ConsoleError::internal)?;
    events
        .emit(tx, draft)
        .await
        .map_err(ConsoleError::internal)?;
    Ok(())
}
