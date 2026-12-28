//! Creating people through the Directory for the plugins that did it through the CRM (DR5b design
//! D6, ADR-0126 section 5). Each caller keeps calling the CRM while the CRM answers; when it
//! cannot (its plugin is off or its kill switch is), the caller's adapter uses [`Creator`]: the
//! plugin's delegated writer in a transaction of the plugin's own schema, so the plugin id is the
//! `source_plugin` of everything written and the Directory reverse-writes the legacy CRM rows the
//! CRM adopts when it is back.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{Db, Schema, Tx};
use wrapt_directory_api::{
    DirectoryError, DirectoryWrites, EnsureOrganization, EnsurePerson, Ensured, EnsuredOrganization,
};

use super::resolve::crm_project_in;
use super::{DirectoryGate, gate, writes_of};
use crate::Platform;

/// Runs `$call` in a transaction of the plugin's own. A deadlock or serialization failure aborts
/// the transaction (`Transient`, whether the write or the commit raised it); it runs again whole,
/// a bounded number of times. Every attempt re-reads the switch, the erasure ledgers and the
/// existing identifiers, so a rerun never creates twice nor re-creates an erased value.
macro_rules! rerun {
    ($self:ident, $cx:ident, |$tx:ident| $call:expr) => {{
        let policy = wrapt_db::RetryPolicy::default();
        let mut attempt = 1_u32;
        loop {
            let mut own = $self.begin($cx).await?;
            let $tx = &mut own;
            // The error to answer after the last attempt, and whether a rerun can help.
            let (error, rerun) = match $call {
                Ok(out) => match own.commit().await {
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
                    let _ = own.rollback().await;
                    (error, rerun)
                }
            };
            if !rerun || attempt >= policy.max_attempts {
                return Err(error);
            }
            let nanos = $cx.now().as_jiff().subsec_nanosecond().unsigned_abs();
            let jitter = f64::from(nanos % 2000) / 1000.0 - 1.0;
            tokio::time::sleep(policy.delay(attempt, jitter)).await;
            attempt += 1;
        }
    }};
}

/// A plugin's way to find or create a person in the Directory.
#[derive(Clone)]
pub(crate) struct Creator {
    db: Db,
    schema: Schema,
    writer: Arc<dyn DirectoryWrites>,
    projects: wrapt_projects::Projects,
    privacy: wrapt_privacy::Privacy,
    gate: DirectoryGate,
}

/// How many statements of a source one transaction looks at.
const STATEMENTS: i64 = 200;

impl Creator {
    /// The creator of `plugin`, whose own schema is `schema`.
    pub(crate) fn new(p: &Platform, plugin: &str, schema: Schema) -> Self {
        Self {
            db: p.db.clone(),
            schema,
            writer: writes_of(p, plugin),
            projects: p.projects.clone(),
            privacy: p.privacy.clone(),
            gate: gate(p),
        }
    }

    /// The database of the plugin's transactions.
    pub(crate) const fn db(&self) -> &Db {
        &self.db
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

    /// The project of what a creation source makes (ADR-0112, ADR-0126 section 6): the one of the
    /// product, site or meeting it came from while projects are kept apart, else the CRM's. A
    /// row without a project belongs to the first one.
    pub(crate) async fn source_project(
        &self,
        cx: &Ctx,
        own: Option<Uuid>,
    ) -> Result<Uuid, DirectoryError> {
        if self.projects.isolation_on() {
            return Ok(own.unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID));
        }
        self.project(cx).await
    }

    /// Since when an administrator has the plugin's creation source `source` on.
    pub(crate) async fn source_on_since(
        &self,
        cx: &Ctx,
        source: &str,
    ) -> Result<Option<Timestamp>, DirectoryError> {
        let mut tx = self.begin(cx).await?;
        let since = self.writer.source_on_since(&mut tx, source).await;
        let _ = tx.rollback().await;
        since
    }

    /// Which of `ids` exist only because a creation source made them.
    pub(crate) async fn source_made(
        &self,
        cx: &Ctx,
        ids: &[Uuid],
    ) -> Result<BTreeMap<Uuid, String>, DirectoryError> {
        let mut tx = self.begin(cx).await?;
        let made = self.writer.source_made(&mut tx, ids).await;
        let _ = tx.rollback().await;
        made
    }

    /// `ensure_person` as the plugin, in its own transaction.
    pub(crate) async fn ensure(
        &self,
        cx: &Ctx,
        request: &EnsurePerson,
    ) -> Result<Ensured, DirectoryError> {
        rerun!(self, cx, |tx| self.writer.ensure_person(tx, request).await)
    }

    /// `ensure_organization` as the plugin, in its own transaction.
    pub(crate) async fn ensure_organization(
        &self,
        cx: &Ctx,
        request: &EnsureOrganization,
    ) -> Result<EnsuredOrganization, DirectoryError> {
        rerun!(self, cx, |tx| self
            .writer
            .ensure_organization(tx, request)
            .await)
    }

    /// Ends what the creation sources of the plugin wrote about an address the plugin keeps
    /// nowhere any more (ADR-0126 section 10); returns how many statements ended. `kept` answers
    /// which of the addresses it still keeps; when it fails, nothing of the page ends. A person
    /// under a legal hold keeps everything. Runs whatever the state of the plugin is; while the
    /// Directory is being purged there is nothing to do.
    pub(crate) async fn end_unkept<'a>(
        &self,
        cx: &Ctx,
        kept: impl Fn(Vec<String>) -> BoxFuture<'a, Result<HashSet<String>, DirectoryError>>,
    ) -> Result<u64, DirectoryError> {
        let holds = self.privacy.snapshot_holds().await.map_err(|error| {
            tracing::warn!(%error, "directory statements: the legal holds are unavailable");
            DirectoryError::Unavailable
        })?;
        let mut total = 0;
        let mut after = None;
        loop {
            let mut tx = self.begin(cx).await?;
            let page = self
                .writer
                .source_statements_after(&mut tx, after, STATEMENTS)
                .await;
            let page = match page {
                Err(DirectoryError::Fenced) => return Ok(total),
                page => page?,
            };
            let Some(last) = page.last() else {
                return Ok(total);
            };
            after = Some(last.id);
            let kept = kept(page.iter().map(|s| s.address.clone()).collect()).await?;
            let over: Vec<Uuid> = page
                .iter()
                .filter(|s| !kept.contains(&s.address) && !holds.is_held(s.person))
                .map(|s| s.id)
                .collect();
            if over.is_empty() {
                let _ = tx.rollback().await;
                continue;
            }
            total += self.writer.end_source_statements(&mut tx, &over).await?;
            tx.commit().await.map_err(|error| {
                tracing::warn!(%error, "directory statements: commit failed");
                DirectoryError::Unavailable
            })?;
        }
    }

    async fn begin(&self, cx: &Ctx) -> Result<Tx, DirectoryError> {
        Tx::begin(&self.db, self.schema.clone(), cx)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "directory creation: no transaction");
                DirectoryError::Unavailable
            })
    }
}
