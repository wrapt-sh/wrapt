//! The paired runners the move's checks list (OV4g, plan D5, D11): confirmed pairings with the
//! direction they are linked in, by profile name.

use wrapt_threads_api::{PairedRunnerLink, ThreadsError};

use crate::service::{Service, unavailable};

impl Service {
    /// The confirmed pairings, oldest first. Administrator.
    pub(crate) async fn paired_runner_links_impl(
        &self,
        cx: &wrapt_core::Ctx,
    ) -> Result<Vec<PairedRunnerLink>, ThreadsError> {
        self.move_admin(cx)?;
        let mut tx = self.begin(cx).await?;
        let rows: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT profile, link_direction FROM threads.runner_pairing
             WHERE state = 'confirmed' ORDER BY created_at, profile",
        )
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
