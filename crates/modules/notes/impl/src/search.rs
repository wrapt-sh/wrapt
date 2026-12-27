//! Notes' C12 provider (plan D19, ADR-0011): a live page is one `main` document (title, the start
//! of the text, key, facets, affinity) plus one `block` part for each of the projection's parts,
//! so a word anywhere in a page is found, and the hit opens the section it is in.
//!
//! The provider reads the stored rows and not the module gate, so the indexer can reconcile
//! existing pages while Notes is turned off (plan D22).

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::{Actor, ActorKind};
use wrapt_core::principal::DataClass;
use wrapt_db::{Db, Tx};
use wrapt_notes_api::{MODULE, PREFIX};
use wrapt_search_api::{
    Anchor, DocAcl, EntityDocs, Part, ProviderError, SearchDoc, SearchProvider, Visibility,
};

use crate::SCHEMA;

const KIND: &str = "note";
const PREFIXES: &[&str] = &["N"];
const TRIGGERS: &[&str] = &[
    "notes.note.created",
    "notes.note.updated",
    "notes.note.renamed",
    "notes.note.edited",
    "notes.note.moved",
    "notes.note.trashed",
    "notes.note.restored",
    "notes.note.purged",
];

/// The most bytes of text in the main document's body (SV1's body limit).
const MAIN_BODY_BYTES: usize = 32 * 1024;

/// The module's search provider, reading Notes rows in its own schema transaction.
#[must_use]
pub fn search_provider(db: Db) -> Arc<dyn SearchProvider> {
    Arc::new(NotesSearch { db })
}

struct NotesSearch {
    db: Db,
}

fn retryable<T>(_: T) -> ProviderError {
    ProviderError::Retryable("the notes search store is unavailable".into())
}

fn permanent<T>(_: T) -> ProviderError {
    ProviderError::Permanent("a note search row has invalid metadata".into())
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
impl SearchProvider for NotesSearch {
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
        let row = sqlx::query(
            "SELECT n.number, n.version, n.title, n.owner_id, n.space_id, n.visibility,
                    n.acl_principals, n.data_class, n.created_via, n.updated_at, s.kind AS space_kind,
                    p.plain_text, p.sections
             FROM notes.note n
             JOIN notes.space s ON s.id = n.space_id
             LEFT JOIN notes.projection p ON p.note_id = n.id
             WHERE n.id = $1 AND n.deleted_at IS NULL",
        )
        .bind(entity_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(retryable)?;
        tx.rollback().await.map_err(retryable)?;
        let Some(row) = row else { return Ok(None) };

        let number: i64 = row.try_get("number").map_err(permanent)?;
        let version: i64 = row.try_get("version").map_err(permanent)?;
        let title: String = row.try_get("title").map_err(permanent)?;
        let owner: Uuid = row.try_get("owner_id").map_err(permanent)?;
        let space: Uuid = row.try_get("space_id").map_err(permanent)?;
        let space_kind: String = row.try_get("space_kind").map_err(permanent)?;
        let visibility: String = row.try_get("visibility").map_err(permanent)?;
        let principals: Vec<Uuid> = row.try_get("acl_principals").map_err(permanent)?;
        let data_class: Option<String> = row.try_get("data_class").map_err(permanent)?;
        let created_via: Value = row.try_get("created_via").map_err(permanent)?;
        let plain: Option<String> = row.try_get("plain_text").map_err(permanent)?;
        let sections: Option<Value> = row.try_get("sections").map_err(permanent)?;
        let acl = acl_of(&visibility, principals, data_class.as_deref())?;
        let by_agent = serde_json::from_value::<Actor>(created_via)
            .is_ok_and(|actor| actor.kind() == ActorKind::Agent);
        let key = format!("{PREFIX}-{number}");
        let plain = plain.unwrap_or_default();

        let main = SearchDoc::main(title.clone(), acl.clone())
            .with_body(cut_bytes(&plain, MAIN_BODY_BYTES))
            .with_keywords([key.clone()])
            .with_facet("space_id", space.to_string())
            .with_facet("space_kind", space_kind)
            .with_facet("created_by_agent", by_agent)
            .with_affinity(vec![owner]);
        let mut docs = vec![main];
        for section in sections.iter().filter_map(Value::as_array).flatten() {
            let text = section["text"].as_str().unwrap_or_default();
            if text.is_empty() {
                continue;
            }
            let heading = section["heading"].as_str().unwrap_or_default();
            let part_title = if heading.is_empty() { &title } else { heading };
            let anchor = section["anchor_id"].as_str().map(|id| Anchor::Block {
                block_id: id.to_owned(),
            });
            docs.push(
                SearchDoc::main(part_title, acl.clone())
                    .with_part(Part::Block, anchor)
                    .with_body(text),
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

    async fn also_affected(
        &self,
        cx: &Ctx,
        event_type: &str,
        entity_id: Uuid,
    ) -> Result<Vec<Uuid>, ProviderError> {
        // One trash or restore event covers the whole subtree under the page it names.
        if !matches!(event_type, "notes.note.trashed" | "notes.note.restored") {
            return Ok(Vec::new());
        }
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(retryable)?;
        // Only the pages the event changed: below a trashed subject, the pages of its own trash
        // batch; below a live (restored) subject, the live pages. Older trashed pages below it
        // stay out, and the walk does not enter them.
        let ids = sqlx::query_scalar(
            "WITH RECURSIVE root AS (
                SELECT id, deleted_at IS NULL AS live, trash_batch FROM notes.note WHERE id = $1),
             sub AS (
                SELECT n.id FROM notes.note n JOIN root r ON n.parent_id = r.id
                 WHERE CASE WHEN r.live THEN n.deleted_at IS NULL
                            ELSE n.trash_batch = r.trash_batch END
                UNION ALL
                SELECT c.id FROM notes.note c JOIN sub ON c.parent_id = sub.id, root r
                 WHERE CASE WHEN r.live THEN c.deleted_at IS NULL
                            ELSE c.trash_batch = r.trash_batch END)
             SELECT id FROM sub ORDER BY id LIMIT 1001",
        )
        .bind(entity_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(retryable)?;
        tx.rollback().await.map_err(retryable)?;
        Ok(ids)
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
        let ids = sqlx::query_scalar(
            "SELECT id FROM notes.note WHERE deleted_at IS NULL AND ($1::uuid IS NULL OR id > $1)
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
        assert_eq!(super::PREFIXES, [wrapt_notes_api::PREFIX.as_str()]);
    }

    #[test]
    fn bodies_are_cut_on_a_character_boundary() {
        let text = "é".repeat(20_000);
        let cut = super::cut_bytes(&text, super::MAIN_BODY_BYTES);
        assert!(cut.len() <= super::MAIN_BODY_BYTES && cut.len() >= super::MAIN_BODY_BYTES - 1);
    }
}
