//! Audit records of the service (plan D8, D12): restricted downloads and legal-hold changes.
//! Details hold ids and class names only: never a URL, signature, filename or content.

use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::refs::Ref;
use wrapt_db::Tx;
use wrapt_events::audit;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome};
use wrapt_files_api::FilesError;

use crate::error;

fn draft(
    cx: &Ctx,
    category: AuditCategory,
    action: &str,
    owner: (Ref, Uuid),
    details: serde_json::Value,
) -> AuditDraft {
    let mut draft = AuditDraft::new(category, action, AuditOutcome::Success)
        .subject(owner.0, owner.1)
        .details(details);
    draft.request_id = Some(cx.request_id());
    draft
}

/// A download of a file whose owner is restricted or carries a data class
/// (`sensitive_read`, `files.download`). A failed write fails the download.
pub(crate) async fn download(
    tx: &mut Tx,
    cx: &Ctx,
    owner: (Ref, Uuid),
    file_id: Uuid,
    purpose: &str,
    data_class: Option<&str>,
) -> Result<(), FilesError> {
    let details = json!({
        "file_id": file_id.to_string(),
        "purpose": purpose,
        "data_class": data_class,
    });
    audit::record(
        tx,
        draft(
            cx,
            AuditCategory::SensitiveRead,
            "files.download",
            owner,
            details,
        ),
    )
    .await
    .map_err(|e| error::internal(&e))?;
    Ok(())
}

/// A legal-hold change (`security`, `files.legal_hold`).
pub(crate) async fn legal_hold(
    tx: &mut Tx,
    cx: &Ctx,
    owner: (Ref, Uuid),
    file_id: Uuid,
    hold: bool,
) -> Result<(), FilesError> {
    let details = json!({"file_id": file_id.to_string(), "hold": hold});
    audit::record(
        tx,
        draft(
            cx,
            AuditCategory::Security,
            "files.legal_hold",
            owner,
            details,
        ),
    )
    .await
    .map_err(|e| error::internal(&e))?;
    Ok(())
}
