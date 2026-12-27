//! Audit records of the service (plan D8): `Security` for verify, retry, overrides and holds,
//! `DomainWrite` for intake, reject and close, `SensitiveRead` for the export download. Details
//! hold ids, counts and rule keys only: never an identifier, a reason or a note.

use serde_json::Value;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_events::audit;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome};

use crate::error::{AdminResult, PrivacyAdminError};
use crate::events::request_ref;

/// Records an audit entry in `tx`. `request` becomes the entry's subject when given.
pub(crate) async fn record(
    tx: &mut Tx,
    cx: &Ctx,
    category: AuditCategory,
    action: &str,
    request: Option<Uuid>,
    details: Value,
) -> AdminResult<()> {
    let mut draft = AuditDraft::new(category, action, AuditOutcome::Success).details(details);
    if let Some(id) = request {
        draft = draft.subject(request_ref(id)?, id);
    }
    draft.request_id = Some(cx.request_id());
    audit::record(tx, draft).await.map_err(|e| {
        tracing::error!(error = %e, "privacy: audit write failed");
        PrivacyAdminError::Internal
    })?;
    Ok(())
}
