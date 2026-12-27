//! Analytics' ledger of erased addresses, read by the Directory before it creates a person
//! (ADR-0126 sections 8 and 10: every tombstone format applicable to an address is asked).
//!
//! `analytics.erasure_tombstone` keeps `SHA-256(normalised email)` for 60 days. Its other kinds
//! (user, visitor and person ids) are not keyed by an address and do not apply to a new one.
//! The ledger reads whatever the plugin's state: an erased address stays erased while Analytics
//! is off.

use std::sync::Arc;

use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_directory_api::{DirectoryError, ErasedLedger, ErasedProbe};

use crate::SCHEMA;
use crate::identity::{Candidate, TombstoneKind, tombstoned_among};

struct AnalyticsErasedLedger {
    db: wrapt_db::Db,
}

#[async_trait::async_trait]
impl ErasedLedger for AnalyticsErasedLedger {
    async fn is_erased(&self, cx: &Ctx, probe: &ErasedProbe<'_>) -> Result<bool, DirectoryError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|_| DirectoryError::Unavailable)?;
        let found = tombstoned_among(
            &mut tx,
            &[Candidate::new(TombstoneKind::Email, "", probe.email)],
        )
        .await;
        let _ = tx.rollback().await;
        found
            .map(|hits| !hits.is_empty())
            .map_err(|_| DirectoryError::Unavailable)
    }
}

/// The ledger of the addresses Analytics erased, for the Directory's `ensure_person`, over the
/// database alone (the Directory's writer is built before the plugins' own dependencies).
#[must_use]
pub fn erased_ledger_in(db: wrapt_db::Db) -> Arc<dyn ErasedLedger> {
    Arc::new(AnalyticsErasedLedger { db })
}
