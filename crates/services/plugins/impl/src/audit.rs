//! Audit records of the service: every state change is recorded as `plugins.<action>` with the
//! plugin id and the states, never content (the content gate).

use serde_json::json;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_events::audit;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome};
use wrapt_plugins_api::PluginsError;

use crate::error::internal;

/// Records `plugins.<action>` about `plugin` moving `from` one state `to` another, in `tx` (the
/// writing transaction).
pub(crate) async fn record(
    tx: &mut Tx,
    cx: &Ctx,
    action: &str,
    plugin: &str,
    from: &str,
    to: &str,
) -> Result<(), PluginsError> {
    let mut draft = AuditDraft::new(
        AuditCategory::Security,
        format!("plugins.{action}"),
        AuditOutcome::Success,
    )
    .details(json!({"plugin": plugin, "from": from, "to": to}));
    draft.request_id = Some(cx.request_id());
    audit::record(tx, draft).await.map_err(|e| internal(&e))?;
    Ok(())
}

/// Records `plugins.<action>` as [`record`] does, for a change that is part of the cascade of the
/// foundation `cascade` (the foundation's own change names itself).
pub(crate) async fn record_cascade(
    tx: &mut Tx,
    cx: &Ctx,
    action: &str,
    plugin: &str,
    from: &str,
    to: &str,
    cascade: &str,
) -> Result<(), PluginsError> {
    let mut draft = AuditDraft::new(
        AuditCategory::Security,
        format!("plugins.{action}"),
        AuditOutcome::Success,
    )
    .details(json!({"plugin": plugin, "from": from, "to": to, "cascade": cascade}));
    draft.request_id = Some(cx.request_id());
    audit::record(tx, draft).await.map_err(|e| internal(&e))?;
    Ok(())
}

/// Records `plugins.<action>` with free-form `details` (ids, counts and codes; never content or
/// URLs), in `tx`.
pub(crate) async fn record_details(
    tx: &mut Tx,
    cx: &Ctx,
    action: &str,
    outcome: AuditOutcome,
    details: serde_json::Value,
) -> Result<(), PluginsError> {
    let mut draft = AuditDraft::new(
        AuditCategory::Security,
        format!("plugins.{action}"),
        outcome,
    )
    .details(details);
    draft.request_id = Some(cx.request_id());
    audit::record(tx, draft).await.map_err(|e| internal(&e))?;
    Ok(())
}
