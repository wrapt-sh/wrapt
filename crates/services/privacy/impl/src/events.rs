//! The service's events (plan D8): registration and emission. Payloads live in
//! `wrapt_privacy_api::events`; they hold ids, type, status and dates, never identifiers.
//!
//! The subject of every event is the request (`privacy:request:<id>`). The ACL is restricted to
//! nobody: the events feed the Inbox (the shell adapter addresses the active admins itself) and
//! must not appear in a member's change feed.

use uuid::Uuid;
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, Emitter, EventDraft, EventSpec, Events, ModuleEvents, Subject};
use wrapt_privacy_api::events::{
    REQUEST_AT_RISK, REQUEST_COMPLETED, REQUEST_DUE_SOON, REQUEST_OPENED, RequestAtRiskV1,
    RequestCompletedV1, RequestDueSoonV1, RequestOpenedV1,
};

use crate::SCHEMA;
use crate::error::{AdminResult, PrivacyAdminError};

/// Registers the four privacy events. Pass to `Events::builder().module(..)`.
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: wrapt_privacy_api::MODULE,
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new(REQUEST_OPENED).version::<RequestOpenedV1>(1),
            EventSpec::new(REQUEST_COMPLETED).version::<RequestCompletedV1>(1),
            EventSpec::new(REQUEST_DUE_SOON).version::<RequestDueSoonV1>(1),
            EventSpec::new(REQUEST_AT_RISK).version::<RequestAtRiskV1>(1),
        ],
        describer: None,
    }
}

/// The reference of a request: `privacy:request:<id>`.
///
/// # Errors
/// [`PrivacyAdminError::Internal`] never in practice (the grammar admits the text).
pub fn request_ref(request_id: Uuid) -> AdminResult<Ref> {
    ExternalRef::new("privacy", &format!("request:{request_id}"))
        .map(Ref::External)
        .map_err(|_| PrivacyAdminError::Internal)
}

/// Writes an event about `request_id` in `tx`.
pub(crate) async fn emit(
    events: &Events,
    tx: &mut Tx,
    event_type: &str,
    request_id: Uuid,
    payload: &impl serde::Serialize,
) -> AdminResult<()> {
    let subject = Subject {
        reference: request_ref(request_id)?,
        id: request_id,
        version: None,
    };
    let draft = EventDraft::new(
        event_type,
        subject,
        payload,
        AclSnapshot::restricted(Vec::new()),
    )?;
    events.emit(tx, draft).await?;
    Ok(())
}
