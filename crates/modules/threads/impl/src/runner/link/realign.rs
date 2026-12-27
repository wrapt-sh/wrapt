//! After a move: the paired runners follow the direction the new Wrapt runs in (OV4g, plan
//! 2026-12-05 D5, "The new server"). Called by `after_move_restore` in the restored copy's own
//! transaction, with that copy's own pairing settings.
//!
//! * a server (`runner_dials`): every confirmed `wrapt_dials` pairing becomes `runner_dials`,
//!   keeping its `link_address` for a way back, waiting for the machine to dial;
//! * a computer (`wrapt_dials`): every confirmed `runner_dials` pairing becomes `wrapt_dials`
//!   with the address Wrapt knows for it (the pairing's address, a kept `link_address`, or the
//!   public IPv4 of the live cloud server it is a member of, on port 8097), else it stays as it
//!   is and shows `unreachable` / `needs_relay`.
//!
//! Pending and ended pairings are left alone. Each change is audited once; a second run finds
//! nothing to change.

use serde_json::json;
use sqlx::Row as _;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::Tx;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_runner_pairing::LinkDirection;

use super::dial::DEFAULT_PORT;
use crate::service::Failure;

/// The audit action of one realigned pairing.
pub(crate) const ACTION: &str = "threads.runner_link_moved";

/// Aligns the confirmed pairings with `target`, the direction this copy runs in. Returns how
/// many pairings changed.
pub(crate) async fn realign(
    tx: &mut Tx,
    target: LinkDirection,
    now: Timestamp,
) -> Result<u32, Failure> {
    let mut changed = 0;
    match target {
        LinkDirection::RunnerDials => {
            let rows = sqlx::query(
                "UPDATE threads.runner_pairing
                    SET link_direction = 'runner_dials', link_state = 'waiting',
                        link_detail = 'moved', link_changed_at = $1,
                        moved_acked_at = NULL, moved_to = NULL
                  WHERE state = 'confirmed' AND link_direction = 'wrapt_dials'
              RETURNING id, profile",
            )
            .bind(now)
            .fetch_all(&mut **tx)
            .await?;
            for row in &rows {
                audited(tx, row, "wrapt_dials", "runner_dials", "waiting", "moved").await?;
                changed += 1;
            }
        }
        LinkDirection::WraptDials => {
            let candidates = sqlx::query(
                "SELECT p.id, p.profile, COALESCE(NULLIF(p.address, ''), NULLIF(p.link_address, ''),
                    (SELECT s.public_ipv4 || ':' || $1::text
                       FROM threads.cloud_server_member m
                       JOIN threads.cloud_server s ON s.id = m.server_id
                      WHERE m.profile = p.profile AND m.fingerprint = p.fingerprint
                        AND s.state = 'running' AND COALESCE(s.public_ipv4, '') <> ''
                      ORDER BY s.created_at DESC LIMIT 1)) AS address
                   FROM threads.runner_pairing p
                  WHERE p.state = 'confirmed' AND p.link_direction = 'runner_dials'
                  ORDER BY p.created_at",
            )
            .bind(DEFAULT_PORT.to_string())
            .fetch_all(&mut **tx)
            .await?;
            for candidate in &candidates {
                let id: Uuid = candidate.try_get("id")?;
                let address: Option<String> = candidate.try_get("address")?;
                let updated = if let Some(address) = address {
                    sqlx::query(
                        "UPDATE threads.runner_pairing
                            SET link_direction = 'wrapt_dials', link_address = $2,
                                link_state = 'waiting', link_detail = 'moved',
                                link_changed_at = $3, moved_acked_at = NULL, moved_to = NULL
                          WHERE id = $1 RETURNING id, profile",
                    )
                    .bind(id)
                    .bind(address)
                    .bind(now)
                    .fetch_optional(&mut **tx)
                    .await?
                    .map(|row| (row, "wrapt_dials", "waiting", "moved"))
                } else {
                    sqlx::query(
                        "UPDATE threads.runner_pairing
                            SET link_state = 'unreachable', link_detail = 'needs_relay',
                                link_changed_at = $2, moved_acked_at = NULL, moved_to = NULL
                          WHERE id = $1
                            AND (link_state IS DISTINCT FROM 'unreachable'
                                 OR link_detail IS DISTINCT FROM 'needs_relay')
                      RETURNING id, profile",
                    )
                    .bind(id)
                    .bind(now)
                    .fetch_optional(&mut **tx)
                    .await?
                    .map(|row| (row, "runner_dials", "unreachable", "needs_relay"))
                };
                if let Some((row, to, state, detail)) = updated {
                    audited(tx, &row, "runner_dials", to, state, detail).await?;
                    changed += 1;
                }
            }
        }
    }
    Ok(changed)
}

/// One audit row for a changed pairing; no key material, only names and states.
async fn audited(
    tx: &mut Tx,
    row: &sqlx::postgres::PgRow,
    from: &str,
    to: &str,
    state: &str,
    detail: &str,
) -> Result<(), Failure> {
    let id: Uuid = row.try_get("id")?;
    let profile: String = row.try_get("profile")?;
    audit::record(
        tx,
        AuditDraft::new(AuditCategory::Security, ACTION, AuditOutcome::Success).details(json!({
            "pairing": id.to_string(),
            "runner": profile,
            "from": from,
            "to": to,
            "link_state": state,
            "link_detail": detail,
        })),
    )
    .await?;
    Ok(())
}
