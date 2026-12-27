//! The paired runners a move to a computer cannot follow (OV4g, plan D8): confirmed pairings that
//! dial Wrapt and have no address Wrapt could dial instead. The rule is the one `realign` applies
//! when a copy restores on a computer: the pairing's own address, a kept `link_address`, or the
//! public IPv4 of the live cloud server it is a member of; with none, the runner needs a relay.

use wrapt_threads_api::{PairedRunnerLink, ThreadsError};

use super::dial::DEFAULT_PORT;
use crate::service::{Service, unavailable};

impl Service {
    /// The confirmed `runner_dials` pairings with no address to dial, oldest first.
    /// Administrator; read only.
    pub(crate) async fn runners_without_address_impl(
        &self,
        cx: &wrapt_core::Ctx,
    ) -> Result<Vec<PairedRunnerLink>, ThreadsError> {
        self.move_admin(cx)?;
        let mut tx = self.begin(cx).await?;
        let rows: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT p.profile, p.link_direction FROM threads.runner_pairing p
              WHERE p.state = 'confirmed' AND p.link_direction = 'runner_dials'
                AND COALESCE(NULLIF(p.address, ''), NULLIF(p.link_address, ''),
                    (SELECT s.public_ipv4 || ':' || $1::text
                       FROM threads.cloud_server_member m
                       JOIN threads.cloud_server s ON s.id = m.server_id
                      WHERE m.profile = p.profile AND m.fingerprint = p.fingerprint
                        AND s.state = 'running' AND COALESCE(s.public_ipv4, '') <> ''
                      ORDER BY s.created_at DESC LIMIT 1)) IS NULL
              ORDER BY p.created_at, p.profile",
        )
        .bind(DEFAULT_PORT.to_string())
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(rows
            .into_iter()
            .map(|(name, direction)| PairedRunnerLink {
                name,
                direction: direction.unwrap_or_default(),
            })
            .collect())
    }
}
