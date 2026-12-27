//! Campaigns' C12 provider: a live campaign is one `main` document with the name as its title,
//! the description's text as the body and the key and slug as keywords, filterable by `status`
//! and `type`. The provider reads the stored rows and not the module gate, so the indexer can
//! reconcile existing campaigns while Campaigns is turned off. Every document carries the
//! campaign's own ACL columns, so a restricted campaign never reaches another user's results, and
//! a deleted campaign has no documents.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;
use wrapt_campaigns_api::{MODULE, PREFIX};
use wrapt_core::Ctx;
use wrapt_core::principal::DataClass;
use wrapt_db::{Db, Tx};
use wrapt_search_api::{DocAcl, EntityDocs, ProviderError, SearchDoc, SearchProvider, Visibility};

use crate::SCHEMA;

const KIND: &str = "campaign";
const PREFIXES: &[&str] = &["MC"];
const TRIGGERS: &[&str] = &[
    "campaigns.campaign.created",
    "campaigns.campaign.updated",
    "campaigns.campaign.launched",
    "campaigns.campaign.paused",
    "campaigns.campaign.resumed",
    "campaigns.campaign.stopped",
    "campaigns.campaign.completed",
    "campaigns.campaign.measuring",
    "campaigns.campaign.closed",
    "campaigns.campaign.reopened",
    "campaigns.campaign.deleted",
];

/// The most bytes of description text in the body.
const BODY_BYTES: usize = 32 * 1024;

/// The module's search provider, reading Campaigns rows in its own schema transaction.
#[must_use]
pub fn search_provider(db: Db) -> Arc<dyn SearchProvider> {
    Arc::new(CampaignsSearch { db })
}

struct CampaignsSearch {
    db: Db,
}

fn retryable<T>(_: T) -> ProviderError {
    ProviderError::Retryable("the campaigns search store is unavailable".into())
}

fn permanent<T>(_: T) -> ProviderError {
    ProviderError::Permanent("a campaign search row has invalid metadata".into())
}

fn cut_bytes(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The text of a description document: every `text` string in it, in document order, one per
/// line.
pub(crate) fn plain_text(doc: &Value) -> String {
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(map) => {
                if let Some(Value::String(s)) = map.get("text") {
                    out.push(s.clone());
                }
                for (k, child) in map {
                    if k != "text" {
                        walk(child, out);
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|i| walk(i, out)),
            _ => {}
        }
    }
    let mut parts = Vec::new();
    walk(doc, &mut parts);
    parts.join("\n")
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
impl SearchProvider for CampaignsSearch {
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
        // A delayed index operation after a purge began finds nothing and rebuilds nothing.
        if crate::fence::is_set(&mut tx).await.map_err(retryable)? {
            tx.rollback().await.map_err(retryable)?;
            return Ok(None);
        }
        let row = sqlx::query(
            "SELECT number, version, slug, name, type, status, owner_id, visibility, \
                    acl_principals, data_class, description, updated_at \
             FROM campaigns.campaign WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(entity_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(retryable)?;
        tx.rollback().await.map_err(retryable)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let number: i64 = row.try_get("number").map_err(permanent)?;
        let slug: String = row.try_get("slug").map_err(permanent)?;
        let name: String = row.try_get("name").map_err(permanent)?;
        let kind: String = row.try_get("type").map_err(permanent)?;
        let status: String = row.try_get("status").map_err(permanent)?;
        let owner: Uuid = row.try_get("owner_id").map_err(permanent)?;
        let visibility: String = row.try_get("visibility").map_err(permanent)?;
        let principals: Vec<Uuid> = row.try_get("acl_principals").map_err(permanent)?;
        let data_class: Option<String> = row.try_get("data_class").map_err(permanent)?;
        let description: Option<Value> = row.try_get("description").map_err(permanent)?;
        let acl = acl_of(&visibility, principals, data_class.as_deref())?;
        let key = format!("{PREFIX}-{number}");
        let body = description.as_ref().map(plain_text).unwrap_or_default();
        let doc = SearchDoc::main(name, acl)
            .with_body(cut_bytes(&body, BODY_BYTES))
            .with_keywords([key.clone(), slug])
            .with_facet("status", status)
            .with_facet("type", kind)
            .with_affinity(vec![owner]);
        Ok(Some(EntityDocs {
            reference: key.parse().map_err(permanent)?,
            kind: KIND.into(),
            source_version: row.try_get("version").map_err(permanent)?,
            updated_at: row.try_get("updated_at").map_err(permanent)?,
            docs: vec![doc],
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
            "SELECT id FROM campaigns.campaign \
             WHERE deleted_at IS NULL AND ($1::uuid IS NULL OR id > $1) ORDER BY id LIMIT $2",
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
    use serde_json::json;

    #[test]
    fn the_prefix_text_is_the_modules_prefix() {
        assert_eq!(super::PREFIXES, [wrapt_campaigns_api::PREFIX.as_str()]);
    }

    #[test]
    fn description_text_is_every_text_leaf_in_order() {
        let doc = json!({"type": "doc", "content": [
            {"type": "paragraph", "content": [{"type": "text", "text": "Meet the founders"}]},
            {"type": "paragraph", "content": [{"type": "text", "text": "at the spring event"}]}]});
        assert_eq!(
            super::plain_text(&doc),
            "Meet the founders\nat the spring event"
        );
        assert_eq!(super::plain_text(&json!({})), "");
    }

    #[test]
    fn bodies_are_cut_on_a_character_boundary() {
        let text = "é".repeat(20_000);
        let cut = super::cut_bytes(&text, super::BODY_BYTES);
        assert!(cut.len() <= super::BODY_BYTES && cut.len() >= super::BODY_BYTES - 1);
    }
}
