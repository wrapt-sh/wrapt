//! Where each paired runner stands after a move (OV4g, plan D6): the confirmed pairings with the
//! link state the moved server last recorded, in the words the moved-server page shows.

use wrapt_threads_api::{RunnerFollow, RunnerFollowState, ThreadsError};

use crate::service::{Service, unavailable};

/// A pairing's profile, link direction, link state, link detail and whether it is Wrapt's home.
type PairingRow = (String, Option<String>, Option<String>, Option<String>, bool);

/// The follow state of a pairing from its recorded link state and detail.
fn state_of(link_state: Option<&str>, link_detail: Option<&str>) -> RunnerFollowState {
    if link_detail == Some("needs_relay") {
        return RunnerFollowState::NeedsRelay;
    }
    match link_state {
        Some("connected") => RunnerFollowState::Connected,
        Some("waiting") => RunnerFollowState::Waiting,
        _ => RunnerFollowState::Unreachable,
    }
}

impl Service {
    /// The confirmed pairings with their follow state, oldest first. Administrator.
    pub(crate) async fn runner_follow_impl(
        &self,
        cx: &wrapt_core::Ctx,
    ) -> Result<Vec<RunnerFollow>, ThreadsError> {
        self.move_admin(cx)?;
        let mut tx = self.begin(cx).await?;
        let rows: Vec<PairingRow> = sqlx::query_as(
            "SELECT profile, link_direction, link_state, link_detail, home_reserved_at IS NOT NULL
             FROM threads.runner_pairing WHERE state = 'confirmed' ORDER BY created_at, profile",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(rows
            .into_iter()
            .map(
                |(name, direction, state, detail, this_machine)| RunnerFollow {
                    name,
                    direction: direction.unwrap_or_default(),
                    state: state_of(state.as_deref(), detail.as_deref()),
                    this_machine,
                },
            )
            .collect())
    }
}
