//! The CRM's side of the drift checker's port: the same snapshots the write paths and the
//! back-fill use, read in a transaction of its own (design D7).

use std::sync::Arc;

use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_directory_api::{
    AccountUpsert, DirectoryError, ErasedLedger, ErasedProbe, MirrorSelect, MirrorSource,
    MirroredLink, OrganizationMirror, PersonMirror, RuleSet,
};

use super::rules;
use super::snapshot::{self, AccountSelect, Select};
use crate::service::Failure;
use crate::{CrmDeps, SCHEMA};

/// The CRM's rows as the drift checker reads them.
pub(crate) struct CrmMirrorSource {
    deps: CrmDeps,
}

fn unavailable(error: &Failure) -> DirectoryError {
    let kind = match error {
        Failure::Db(_) => "database",
        _ => "crm",
    };
    tracing::warn!(kind, "the crm mirror source could not read");
    DirectoryError::Unavailable
}

fn select(select: MirrorSelect) -> Select {
    match select {
        MirrorSelect::After { after, limit } => Select::After { after, limit },
        MirrorSelect::Ids(ids) => Select::Many(ids),
    }
}

impl CrmMirrorSource {
    async fn begin(&self, cx: &Ctx) -> Result<Tx, DirectoryError> {
        Tx::begin(&self.deps.db, SCHEMA, cx)
            .await
            .map_err(|e| unavailable(&Failure::Db(e)))
    }
}

#[async_trait::async_trait]
impl MirrorSource for CrmMirrorSource {
    fn plugin(&self) -> &'static str {
        crate::MODULE
    }

    async fn people(
        &self,
        cx: &Ctx,
        wanted: MirrorSelect,
    ) -> Result<Vec<PersonMirror>, DirectoryError> {
        let mut tx = self.begin(cx).await?;
        let rows = snapshot::people(&mut tx, select(wanted)).await;
        let _ = tx.rollback().await;
        Ok(rows
            .map_err(|e| unavailable(&e))?
            .into_iter()
            .map(|p| PersonMirror {
                upsert: p.upsert,
                emails: p.emails,
                works_at: p.works_at,
            })
            .collect())
    }

    async fn organizations(
        &self,
        cx: &Ctx,
        wanted: MirrorSelect,
    ) -> Result<Vec<OrganizationMirror>, DirectoryError> {
        let mut tx = self.begin(cx).await?;
        let rows = snapshot::companies(&mut tx, select(wanted)).await;
        let _ = tx.rollback().await;
        Ok(rows
            .map_err(|e| unavailable(&e))?
            .into_iter()
            .map(|c| OrganizationMirror {
                upsert: c.upsert,
                domains: c.domains,
                links: c
                    .accounts
                    .into_iter()
                    .map(|l| MirroredLink {
                        account: l.account,
                        linked: l.linked,
                    })
                    .collect(),
            })
            .collect())
    }

    async fn accounts(
        &self,
        cx: &Ctx,
        after: Option<(String, String)>,
        limit: i64,
    ) -> Result<Vec<AccountUpsert>, DirectoryError> {
        let mut tx = self.begin(cx).await?;
        let rows = snapshot::accounts(&mut tx, AccountSelect::After { after, limit }).await;
        let _ = tx.rollback().await;
        rows.map_err(|e| unavailable(&e))
    }

    async fn rules(&self, cx: &Ctx) -> Result<Option<RuleSet>, DirectoryError> {
        let mut tx = self.begin(cx).await?;
        let set = rules::rule_set(&mut tx).await;
        let _ = tx.rollback().await;
        set.map(Some).map_err(|e| unavailable(&e))
    }
}

/// The CRM's ledger of erased addresses, read by the Directory's resolver (ADR-0126 section 10:
/// the CRM's keyed hashes cannot be converted, so the Directory asks the CRM through this port).
/// It reads the ledger whatever the CRM's own state: an erased address stays erased while the
/// CRM is off.
pub(crate) struct CrmErasedLedger {
    db: wrapt_db::Db,
}

#[async_trait::async_trait]
impl ErasedLedger for CrmErasedLedger {
    async fn is_erased(&self, cx: &Ctx, probe: &ErasedProbe<'_>) -> Result<bool, DirectoryError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| unavailable(&Failure::Db(e)))?;
        let erased = crate::matching::erased::is_erased(&mut tx, probe.match_key).await;
        let _ = tx.rollback().await;
        erased.map_err(|e| unavailable(&Failure::Db(wrapt_db::DbError::from_sqlx(e))))
    }
}

/// The ledger of the addresses the CRM erased, for the Directory's resolver.
#[must_use]
pub fn erased_ledger(deps: CrmDeps) -> Arc<dyn ErasedLedger> {
    erased_ledger_in(deps.db)
}

/// [`erased_ledger`] over the database alone: the Directory's writer needs it while the CRM's
/// own dependencies are still being built (they hold the Directory's writer).
#[must_use]
pub fn erased_ledger_in(db: wrapt_db::Db) -> Arc<dyn ErasedLedger> {
    Arc::new(CrmErasedLedger { db })
}

/// The source the drift checker compares the Directory with.
#[must_use]
pub fn mirror_source(deps: CrmDeps) -> Arc<dyn MirrorSource> {
    Arc::new(CrmMirrorSource { deps })
}
