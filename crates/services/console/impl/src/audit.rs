//! Content-free security audits, synchronous with the operation they describe.
use crate::ConsoleError;
use serde_json::Value;
use wrapt_core::{Actor, Ctx};
use wrapt_db::Tx;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};

pub(crate) async fn record(
    tx: &mut Tx,
    cx: &Ctx,
    actor: Option<Actor>,
    action: &str,
    details: Value,
    denied: bool,
) -> Result<(), ConsoleError> {
    let mut draft = AuditDraft::new(
        AuditCategory::Security,
        action,
        if denied {
            AuditOutcome::Denied
        } else {
            AuditOutcome::Success
        },
    )
    .details(details);
    draft.request_id = Some(cx.request_id());
    audit::record_as(tx, actor.as_ref().unwrap_or_else(|| cx.actor()), draft)
        .await
        .map_err(ConsoleError::internal)?;
    Ok(())
}
