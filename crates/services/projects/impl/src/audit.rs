//! Audit records of the registry: every change is recorded with ids and field names, never names
//! or descriptions (the content gate).

use serde_json::Value;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_db::Tx;
use wrapt_events::audit;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome};
use wrapt_projects_api::ProjectsError;

use crate::error::internal;

/// Records `action` about `project` in `tx` (the writing transaction).
pub(crate) async fn record(
    tx: &mut Tx,
    cx: &Ctx,
    category: AuditCategory,
    action: &str,
    project: Uuid,
    details: Value,
) -> Result<(), ProjectsError> {
    let reference = ExternalRef::new("projects", &project.to_string())
        .map(Ref::External)
        .map_err(|e| internal(&e))?;
    let mut draft = AuditDraft::new(category, action, AuditOutcome::Success)
        .subject(reference, project)
        .details(details);
    draft.request_id = Some(cx.request_id());
    audit::record(tx, draft).await.map_err(|e| internal(&e))?;
    Ok(())
}
