//! What other modules may ask of the console's recordings (ADR-0019, plan D11 "console").

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::Ctx;

/// Why a recording operation failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsoleError {
    /// The caller is not the system.
    #[error("forbidden")]
    Forbidden,
    /// The database or the recording store is unavailable; try again.
    #[error("console recordings unavailable: {0}")]
    Unavailable(String),
}

/// The console service as other modules see it.
#[wrapt_core::contract]
#[async_trait]
pub trait ConsoleService: Send + Sync {
    /// Deletes the recordings of the given threads: their objects, staging keys and rows (the
    /// recording bindings stay as tombstones, so a purged recording id cannot be rebound). It
    /// is idempotent and returns how many chunks it deleted. Threads calls it when it erases a
    /// thread's transcript.
    ///
    /// # Errors
    /// [`ConsoleError::Forbidden`] unless the caller is the system; [`ConsoleError::Unavailable`]
    /// when the store or the database fails (the rows that could not be deleted stay).
    async fn purge_thread_recordings(
        &self,
        cx: &Ctx,
        thread_ids: &[Uuid],
    ) -> Result<u64, ConsoleError>;
}
