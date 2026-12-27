//! Keyboard shortcut overrides (plan BD7c1 task A1, PRD-11 section 4): one row per person in
//! `boards.user_shortcut`, replaced as a whole. The server checks the shape (the chord grammar
//! and the size cap); conflicts depend on the client's registry and stay there.

use std::collections::BTreeMap;

use uuid::Uuid;
use wrapt_authz::module_readable;
use wrapt_boards_api::{BoardShortcuts, BoardsError, MODULE, check_shortcuts};
use wrapt_core::Ctx;

use crate::service::{Failure, Service, is_agent};

fn me(cx: &Ctx) -> Uuid {
    cx.principal().user_id.as_uuid()
}

impl Service {
    /// The caller can use the module (guests too: it is their own preference).
    fn shortcuts_gate(&self, cx: &Ctx) -> Result<(), BoardsError> {
        self.enabled(cx)?;
        if module_readable(cx.principal(), MODULE) {
            Ok(())
        } else {
            Err(BoardsError::NotFound)
        }
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn shortcuts_get(&self, cx: &Ctx) -> Result<BoardShortcuts, Failure> {
        self.shortcuts_gate(cx)?;
        let mut tx = self.begin(cx).await?;
        let stored: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT bindings FROM boards.user_shortcut WHERE user_id = $1")
                .bind(me(cx))
                .fetch_optional(&mut *tx)
                .await?;
        tx.rollback().await?;
        // A row this code did not write reads as "no overrides" rather than failing the screen.
        let bindings: BTreeMap<String, String> = stored
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        Ok(BoardShortcuts { bindings })
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn shortcuts_replace(
        &self,
        cx: &Ctx,
        input: BoardShortcuts,
    ) -> Result<BoardShortcuts, Failure> {
        self.shortcuts_gate(cx)?;
        if is_agent(cx) {
            return Err(BoardsError::Forbidden.into());
        }
        check_shortcuts(&input).map_err(BoardsError::Invalid)?;
        let mut tx = self.begin_write(cx).await?;
        if input.bindings.is_empty() {
            sqlx::query("DELETE FROM boards.user_shortcut WHERE user_id = $1")
                .bind(me(cx))
                .execute(&mut *tx)
                .await?;
        } else {
            let bindings =
                serde_json::to_value(&input.bindings).map_err(crate::service::unavailable)?;
            sqlx::query(
                "INSERT INTO boards.user_shortcut (user_id, bindings, updated_at)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (user_id) DO UPDATE
                    SET bindings = EXCLUDED.bindings, updated_at = EXCLUDED.updated_at",
            )
            .bind(me(cx))
            .bind(bindings)
            .bind(cx.now())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(input)
    }
}
