//! The search service's C15 privacy handler and registry entry (ADR-0019, plan D7 and D11
//! "search", phase 2).
//!
//! The index holds derived copies of titles, subtitles, bodies and keywords. It never exports
//! them (the sources do) and it cannot be redacted by string replacement: a document is rebuilt
//! by its module's provider. The handler therefore runs in phase 2, after the sources were
//! redacted, finds the documents that still carry an identifier, and re-indexes each entity
//! through [`Indexer::index_entity`]. The provider reads the redacted source and replaces the
//! stored documents; when it returns nothing (the entity is gone), or no provider owns the
//! reference any more, or it fails for good, the entity's documents are deleted. Documents of
//! entities under a legal hold stay: their sources are kept as they are.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::refs::Ref;
use wrapt_db::{Db, Tx};
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry, PrivacyError,
    PrivacyHandler, Redactor, SubjectIdentifiers,
};

use crate::SCHEMA;
use crate::indexer::{IndexError, IndexOutcome, Indexer};
use crate::providers::Providers;

/// The module name of the entry.
pub const MODULE: &str = "search";

const DOCUMENT: &str = "search.document";

/// The search registry entry: every table of the `search` schema and the handler. It has no
/// retention rule: documents live as long as their source entity.
#[must_use]
pub fn privacy_entry(handler: Arc<SearchPrivacy>) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .phase(Phase::Derived)
        .category(CategoryUse::new(
            Category::Work,
            "Find records by text: derived copies of titles, subtitles, bodies and keywords",
            LegalBasis::LegitimateInterest,
            &[DOCUMENT],
        ))
        .not_personal(&["search.entity_state", "search.backfill", "search.queue"])
        .handler(handler)
}

/// The privacy operations of the search service.
#[derive(Clone)]
pub struct SearchPrivacy {
    indexer: Indexer,
    providers: Providers,
}

impl std::fmt::Debug for SearchPrivacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SearchPrivacy").finish_non_exhaustive()
    }
}

#[derive(FromRow)]
struct Doc {
    entity_id: Uuid,
    #[sqlx(rename = "ref")]
    reference: String,
    title: String,
    subtitle: Option<String>,
    body: String,
    keywords: Vec<String>,
}

fn unavailable(error: impl std::fmt::Display) -> PrivacyError {
    PrivacyError::Unavailable(error.to_string())
}

impl SearchPrivacy {
    /// The handler over an indexer (and so its database) and the registered providers.
    #[must_use]
    pub fn new(indexer: Indexer, providers: Providers) -> Self {
        Self { indexer, providers }
    }

    fn db(&self) -> &Db {
        self.indexer.db()
    }

    async fn begin(&self, cx: &PrivacyCtx) -> Result<Tx, PrivacyError> {
        if !cx.ctx.principal().is_system() {
            return Err(PrivacyError::Forbidden);
        }
        Tx::begin(self.db(), SCHEMA, &cx.ctx)
            .await
            .map_err(unavailable)
    }

    /// The documents that still carry an identifier, per entity: its reference and how many
    /// documents match.
    async fn matching(
        &self,
        cx: &PrivacyCtx,
        redactor: &Redactor,
    ) -> Result<BTreeMap<Uuid, (String, u64)>, PrivacyError> {
        let mut found = BTreeMap::new();
        if redactor.is_empty() {
            return Ok(found);
        }
        let mut tx = self.begin(cx).await?;
        let docs: Vec<Doc> = sqlx::query_as(
            "SELECT entity_id, ref, title, subtitle, body, keywords FROM search.document \
             WHERE title ILIKE ANY($1) OR subtitle ILIKE ANY($1) OR body ILIKE ANY($1) \
                OR keyword_text ILIKE ANY($1) OR array_to_string(keywords, ' ') ILIKE ANY($1) \
             ORDER BY entity_id, doc_id",
        )
        .bind(redactor.like_patterns())
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        for doc in docs {
            let hit = redactor.matches(&doc.title)
                || doc.subtitle.as_deref().is_some_and(|t| redactor.matches(t))
                || redactor.matches(&doc.body)
                || doc.keywords.iter().any(|k| redactor.matches(k));
            if hit {
                found
                    .entry(doc.entity_id)
                    .or_insert_with(|| (doc.reference.clone(), 0))
                    .1 += 1;
            }
        }
        Ok(found)
    }

    /// Deletes every document of `entity`; returns how many.
    async fn delete_documents(&self, cx: &PrivacyCtx, entity: Uuid) -> Result<u64, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let n = sqlx::query("DELETE FROM search.document WHERE entity_id = $1")
            .bind(entity)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
        tx.commit().await.map_err(unavailable)?;
        Ok(n)
    }

    /// Deletes the documents of `entity` until `module` can be asked for them again.
    async fn delete_until_back(
        &self,
        cx: &PrivacyCtx,
        module: &str,
        entity: Uuid,
    ) -> Result<u64, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        crate::queue::put(&mut tx, module, &[entity], None, true)
            .await
            .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        self.delete_documents(cx, entity).await
    }

    async fn document_count(&self, cx: &PrivacyCtx, entity: Uuid) -> Result<u64, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let n: i64 =
            sqlx::query_scalar("SELECT count(*) FROM search.document WHERE entity_id = $1")
                .bind(entity)
                .fetch_one(&mut *tx)
                .await
                .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(u64::try_from(n).unwrap_or(0))
    }
}

#[async_trait]
impl PrivacyHandler for SearchPrivacy {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        if !cx.ctx.principal().is_system() {
            return Err(PrivacyError::Forbidden);
        }
        let redactor = Redactor::new(s)?;
        let count: u64 = self
            .matching(cx, &redactor)
            .await?
            .values()
            .map(|v| v.1)
            .sum();
        Ok(if count > 0 {
            vec![Finding {
                store: DOCUMENT.to_owned(),
                relation: "text".to_owned(),
                count,
            }]
        } else {
            Vec::new()
        })
    }

    /// Nothing: the index holds derived copies, and the sources export the originals.
    async fn export(
        &self,
        cx: &PrivacyCtx,
        _s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        if !cx.ctx.principal().is_system() {
            return Err(PrivacyError::Forbidden);
        }
        Ok(ExportBundle::new(MODULE))
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        _mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        if !cx.ctx.principal().is_system() {
            return Err(PrivacyError::Forbidden);
        }
        let redactor = Redactor::new(s)?;
        let mut report = EraseReport::new();
        let (mut reindexed, mut deleted, mut held) = (0u64, 0u64, 0u64);
        for (entity, (reference, matched)) in self.matching(cx, &redactor).await? {
            if cx.holds.is_held(entity) {
                held += matched;
                continue;
            }
            let provider = reference
                .parse::<Ref>()
                .ok()
                .and_then(|r| self.providers.for_ref(&r));
            let Some(provider) = provider else {
                // No module owns the reference any more: the copy cannot be rebuilt.
                deleted += self.delete_documents(cx, entity).await?;
                continue;
            };
            let before = self.document_count(cx, entity).await?;
            match self
                .indexer
                .index_entity(&cx.ctx, provider.as_ref(), entity)
                .await
            {
                Ok(IndexOutcome::Indexed(_)) => reindexed += 1,
                Ok(IndexOutcome::Deleted) => deleted += before,
                Ok(IndexOutcome::Unchanged | IndexOutcome::Stale) => {
                    tracing::warn!(%entity, "search privacy: the source still matches; the documents stay");
                }
                Err(IndexError::Retryable(m)) => return Err(PrivacyError::Unavailable(m)),
                // Its plugin is off or removed: the copy goes now, and the record waits in the
                // queue until the plugin is back.
                Err(IndexError::Away(_)) => {
                    deleted += self
                        .delete_until_back(cx, provider.module(), entity)
                        .await?;
                }
                // A source that cannot be read for good must not keep the identifier alive.
                Err(IndexError::Permanent(m)) => {
                    tracing::warn!(%entity, error = %m, "search privacy: re-indexing failed for good; deleting the documents");
                    deleted += self.delete_documents(cx, entity).await?;
                }
            }
        }
        report.add(DOCUMENT, EraseAction::Redacted, reindexed);
        report.add(DOCUMENT, EraseAction::Deleted, deleted);
        if held > 0 {
            report.add(
                DOCUMENT,
                EraseAction::Retained {
                    reason: "legal hold".to_owned(),
                },
                held,
            );
        }
        Ok(report)
    }

    /// Nothing: documents live as long as their entities, and the indexer follows deletions.
    async fn expire(
        &self,
        cx: &PrivacyCtx,
        _cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        if !cx.ctx.principal().is_system() {
            return Err(PrivacyError::Forbidden);
        }
        Ok(ExpireReport::new())
    }
}
