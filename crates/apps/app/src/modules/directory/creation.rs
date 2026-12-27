//! Creating people through the Directory for the plugins that did it through the CRM (DR5b design
//! D6, ADR-0126 section 5). Each caller keeps calling the CRM while the CRM answers; when it
//! cannot (its plugin is off or its kill switch is), the caller's adapter uses [`Creator`]: the
//! plugin's delegated writer in a transaction of the plugin's own schema, so the plugin id is the
//! `source_plugin` of everything written and the Directory reverse-writes the legacy CRM rows the
//! CRM adopts when it is back.

use std::sync::Arc;

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::{Db, Schema, Tx};
use wrapt_directory_api::{DirectoryError, DirectoryWrites, EnsurePerson, Ensured};

use super::resolve::crm_project_in;
use super::{DirectoryGate, gate, writes_of};
use crate::Platform;

/// A plugin's way to find or create a person in the Directory.
#[derive(Clone)]
pub(crate) struct Creator {
    db: Db,
    schema: Schema,
    writer: Arc<dyn DirectoryWrites>,
    projects: wrapt_projects::Projects,
    gate: DirectoryGate,
}

impl Creator {
    /// The creator of `plugin`, whose own schema is `schema`.
    pub(crate) fn new(p: &Platform, plugin: &str, schema: Schema) -> Self {
        Self {
            db: p.db.clone(),
            schema,
            writer: writes_of(p, plugin),
            projects: p.projects.clone(),
            gate: gate(p),
        }
    }

    /// Whether the Directory serves right now (enabled, copy complete and clean); creating
    /// before that could duplicate a person the CRM knows.
    pub(crate) async fn serves(&self, cx: &Ctx) -> bool {
        self.gate.serves(cx).await
    }

    /// The project the CRM would use for `cx`.
    pub(crate) async fn project(&self, cx: &Ctx) -> Result<Uuid, DirectoryError> {
        crm_project_in(&self.projects, cx).await.map_err(|error| {
            tracing::warn!(%error, "directory creation: the project is unavailable");
            DirectoryError::Unavailable
        })
    }

    /// `ensure_person` as the plugin, in its own transaction.
    pub(crate) async fn ensure(
        &self,
        cx: &Ctx,
        request: &EnsurePerson,
    ) -> Result<Ensured, DirectoryError> {
        // A deadlock or serialization failure aborts the transaction (`Transient`, whether the
        // write or the commit raised it); it runs again whole, a bounded number of times. Every
        // attempt re-reads the erasure ledgers and the existing identifiers, so a rerun never
        // creates twice nor re-creates an erased value.
        let policy = wrapt_db::RetryPolicy::default();
        let mut attempt = 1_u32;
        loop {
            let mut tx = Tx::begin(&self.db, self.schema.clone(), cx)
                .await
                .map_err(|error| {
                    tracing::warn!(%error, "directory creation: no transaction");
                    DirectoryError::Unavailable
                })?;
            // The error to answer after the last attempt, and whether a rerun can help.
            let (error, rerun) = match self.writer.ensure_person(&mut tx, request).await {
                Ok(out) => match tx.commit().await {
                    Ok(()) => return Ok(out),
                    Err(error) => {
                        tracing::warn!(%error, "directory creation: commit failed");
                        (
                            DirectoryError::Unavailable,
                            wrapt_db::Transient::is_transient_conflict(&error),
                        )
                    }
                },
                Err(error) => {
                    let rerun = error.is_transient();
                    let _ = tx.rollback().await;
                    (error, rerun)
                }
            };
            if !rerun || attempt >= policy.max_attempts {
                return Err(error);
            }
            let nanos = cx.now().as_jiff().subsec_nanosecond().unsigned_abs();
            let jitter = f64::from(nanos % 2000) / 1000.0 - 1.0;
            tokio::time::sleep(policy.delay(attempt, jitter)).await;
            attempt += 1;
        }
    }
}
