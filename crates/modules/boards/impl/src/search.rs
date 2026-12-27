//! Boards' C12 provider (plan BD1b task 6, ADR-0101 "Search"): a live board is one `main`
//! document (the title, weighted, with the text of its items as the body) and one `block` part
//! for each item that has text, so a word on a board is found and the hit opens `B-n#item`.
//!
//! The provider reads the stored rows and not the module gate, so the indexer can reconcile
//! existing boards while Boards is turned off. Every document carries the board's own ACL
//! columns (visibility, principals, data class), so a restricted board never reaches another
//! user's results.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;
use wrapt_boards_api::{MODULE, PREFIX};
use wrapt_core::Ctx;
use wrapt_core::actor::{Actor, ActorKind};
use wrapt_core::principal::DataClass;
use wrapt_db::{Db, Tx};
use wrapt_search_api::{
    Anchor, DocAcl, EntityDocs, Part, ProviderError, SearchDoc, SearchProvider, Visibility,
};

use crate::SCHEMA;

const KIND: &str = "board";
const PREFIXES: &[&str] = &["B"];
const TRIGGERS: &[&str] = &[
    "boards.board.created",
    "boards.board.renamed",
    "boards.board.shared",
    "boards.board.archived",
    "boards.board.restored",
    "boards.board.deleted",
    "boards.board.edited",
    "boards.template.saved",
];

/// The most bytes of text in the main document's body.
const MAIN_BODY_BYTES: usize = 32 * 1024;
/// The most `block` parts of one board (the indexer takes 200 documents per entity, one is the
/// main document): frames first, then the other items by id.
const MAX_PARTS: i64 = 150;

/// The module's search provider, reading Boards rows in its own schema transaction.
#[must_use]
pub fn search_provider(db: Db) -> Arc<dyn SearchProvider> {
    Arc::new(BoardsSearch { db })
}

struct BoardsSearch {
    db: Db,
}

fn retryable<T>(_: T) -> ProviderError {
    ProviderError::Retryable("the boards search store is unavailable".into())
}

fn permanent<T>(_: T) -> ProviderError {
    ProviderError::Permanent("a board search row has invalid metadata".into())
}

fn cut_bytes(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn acl_of(
    visibility: &str,
    principals: Vec<Uuid>,
    data_class: Option<&str>,
) -> Result<DocAcl, ProviderError> {
    let visibility = match visibility {
        "org" => Visibility::Org,
        "restricted" => Visibility::Restricted,
        _ => return Err(permanent(())),
    };
    let data_classes = data_class
        .map(str::parse::<DataClass>)
        .transpose()
        .map_err(permanent)?
        .into_iter()
        .collect();
    Ok(DocAcl {
        visibility,
        principals,
        data_classes,
    })
}

#[async_trait]
impl SearchProvider for BoardsSearch {
    fn module(&self) -> &'static str {
        MODULE
    }

    fn kinds(&self) -> &'static [&'static str] {
        &[KIND]
    }

    fn prefixes(&self) -> &'static [&'static str] {
        PREFIXES
    }

    fn triggers(&self) -> &'static [&'static str] {
        TRIGGERS
    }

    async fn documents(
        &self,
        cx: &Ctx,
        entity_id: Uuid,
    ) -> Result<Option<EntityDocs>, ProviderError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(retryable)?;
        // While a plugin purge runs (the fence is set) nothing is indexed: a delayed index
        // operation must not rebuild the documents the purge removes (PL7). The fence row is
        // read `FOR SHARE`, so a purge that sets it waits for this read to end.
        if crate::fence::is_set(&mut tx).await.map_err(retryable)? {
            tx.rollback().await.map_err(retryable)?;
            return Ok(None);
        }
        let row = sqlx::query(
            "SELECT number, version, title, owner_id, visibility, acl_principals, data_class,
                    created_via, updated_at, is_template, template_category
             FROM boards.board WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(entity_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(retryable)?;
        let Some(row) = row else {
            tx.rollback().await.map_err(retryable)?;
            return Ok(None);
        };
        let items: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT item_id, type, text FROM boards.item_index
             WHERE board_id = $1 AND text <> ''
             ORDER BY (type = 'frame') DESC, item_id",
        )
        .bind(entity_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(retryable)?;
        tx.rollback().await.map_err(retryable)?;

        let number: i64 = row.try_get("number").map_err(permanent)?;
        let version: i64 = row.try_get("version").map_err(permanent)?;
        let title: String = row.try_get("title").map_err(permanent)?;
        let owner: Uuid = row.try_get("owner_id").map_err(permanent)?;
        let visibility: String = row.try_get("visibility").map_err(permanent)?;
        let principals: Vec<Uuid> = row.try_get("acl_principals").map_err(permanent)?;
        let data_class: Option<String> = row.try_get("data_class").map_err(permanent)?;
        let created_via: Value = row.try_get("created_via").map_err(permanent)?;
        let is_template: bool = row.try_get("is_template").map_err(permanent)?;
        let acl = acl_of(&visibility, principals, data_class.as_deref())?;
        let by_agent = serde_json::from_value::<Actor>(created_via)
            .is_ok_and(|actor| actor.kind() == ActorKind::Agent);
        let key = format!("{PREFIX}-{number}");

        let body = items
            .iter()
            .map(|(_, _, text)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let main = SearchDoc::main(title.clone(), acl.clone())
            .with_body(cut_bytes(&body, MAIN_BODY_BYTES))
            .with_keywords([key.clone()])
            .with_facet("created_by_agent", by_agent)
            .with_facet("is_template", is_template)
            .with_affinity(vec![owner]);
        let mut docs = vec![main];
        let limit = usize::try_from(MAX_PARTS).unwrap_or(usize::MAX);
        for (item, kind, text) in items.iter().take(limit) {
            docs.push(
                SearchDoc::main(title.clone(), acl.clone())
                    .with_part(
                        Part::Block,
                        Some(Anchor::Block {
                            block_id: item.clone(),
                        }),
                    )
                    .with_subtitle(kind.clone())
                    .with_body(text.clone()),
            );
        }
        Ok(Some(EntityDocs {
            reference: key.parse().map_err(permanent)?,
            kind: KIND.into(),
            source_version: version,
            updated_at: row.try_get("updated_at").map_err(permanent)?,
            docs,
        }))
    }

    async fn list_ids(
        &self,
        cx: &Ctx,
        kind: &str,
        after: Option<Uuid>,
        limit: u32,
    ) -> Result<Vec<Uuid>, ProviderError> {
        if kind != KIND {
            return Ok(Vec::new());
        }
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(retryable)?;
        if crate::fence::is_set(&mut tx).await.map_err(retryable)? {
            tx.rollback().await.map_err(retryable)?;
            return Ok(Vec::new());
        }
        let ids = sqlx::query_scalar(
            "SELECT id FROM boards.board WHERE deleted_at IS NULL AND ($1::uuid IS NULL OR id > $1)
             ORDER BY id LIMIT $2",
        )
        .bind(after)
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await
        .map_err(retryable)?;
        tx.rollback().await.map_err(retryable)?;
        Ok(ids)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_prefix_text_is_the_modules_prefix() {
        assert_eq!(super::PREFIXES, [wrapt_boards_api::PREFIX.as_str()]);
    }

    #[test]
    fn bodies_are_cut_on_a_character_boundary() {
        let text = "é".repeat(20_000);
        let cut = super::cut_bytes(&text, super::MAIN_BODY_BYTES);
        assert!(cut.len() <= super::MAIN_BODY_BYTES && cut.len() >= super::MAIN_BODY_BYTES - 1);
    }
}
