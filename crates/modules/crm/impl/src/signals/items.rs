//! Writing feed items (CC5 D4). One statement per item: a replaceable fact updates the stored row
//! only when its `as_of` is later (`Newer`); a derived item is rewritten (`Replace`); a decision
//! is written once (`Once`).

use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::Tx;

use super::resolve::Resolved;
use crate::service::timeline::Refresh;
use crate::service::{Failure, Service};

/// How an existing row with the same `dedupe_key` is treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    /// Update when the stored `source_as_of` is empty or earlier.
    Newer,
    /// Always update (an item derived from state tables).
    Replace,
    /// Never update.
    Once,
}

/// What the write did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Put {
    Inserted(Uuid),
    Updated(Uuid),
    Stale,
}

/// One item of the feed.
#[derive(Debug, Clone)]
pub(super) struct FeedItem {
    pub(super) kind: &'static str,
    pub(super) source_module: &'static str,
    pub(super) occurred_at: Timestamp,
    pub(super) dedupe_key: String,
    pub(super) visibility_ref: String,
    pub(super) visibility_entity_id: Uuid,
    pub(super) subject_ref: Option<String>,
    pub(super) data_class: Option<&'static str>,
    pub(super) payload: Value,
    pub(super) as_of: Option<Timestamp>,
}

impl Service {
    /// Writes `item` for `company` and refreshes the company summary when anything changed.
    pub(super) async fn put_item(
        &self,
        tx: &mut Tx,
        company: &Resolved,
        item: &FeedItem,
        mode: Mode,
    ) -> Result<Put, Failure> {
        self.put_item_with(tx, company, item, mode, &mut Refresh::Now)
            .await
    }

    /// [`put_item`](Self::put_item) with the summary refresh either done now or recorded for the
    /// caller to run once for a batch.
    pub(super) async fn put_item_with(
        &self,
        tx: &mut Tx,
        company: &Resolved,
        item: &FeedItem,
        mode: Mode,
        refresh: &mut Refresh<'_>,
    ) -> Result<Put, Failure> {
        let conflict = match mode {
            Mode::Once => "ON CONFLICT (dedupe_key) DO NOTHING".to_owned(),
            Mode::Newer | Mode::Replace => {
                let guard = if mode == Mode::Newer {
                    " WHERE timeline_item.source_as_of IS NULL \
                       OR timeline_item.source_as_of < EXCLUDED.source_as_of"
                } else {
                    ""
                };
                format!(
                    "ON CONFLICT (dedupe_key) DO UPDATE SET occurred_at = EXCLUDED.occurred_at, \
                     subject_ref = EXCLUDED.subject_ref, visibility_ref = EXCLUDED.visibility_ref, \
                     visibility_entity_id = EXCLUDED.visibility_entity_id, \
                     data_class = EXCLUDED.data_class, payload = EXCLUDED.payload, \
                     source_as_of = EXCLUDED.source_as_of, updated_at = EXCLUDED.updated_at{guard}"
                )
            }
        };
        let sql = format!(
            "INSERT INTO crm.timeline_item (id, company_id, occurred_at, kind, source_module, \
             subject_ref, visibility_ref, visibility_entity_id, data_class, dedupe_key, payload, \
             source_as_of, updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) \
             {conflict} RETURNING id, (xmax = 0) AS inserted"
        );
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(Uuid::now_v7())
            .bind(company.id)
            .bind(item.occurred_at)
            .bind(item.kind)
            .bind(item.source_module)
            .bind(&item.subject_ref)
            .bind(&item.visibility_ref)
            .bind(item.visibility_entity_id)
            .bind(item.data_class)
            .bind(&item.dedupe_key)
            .bind(&item.payload)
            .bind(item.as_of)
            .bind(self.deps.clock.now())
            .fetch_optional(&mut **tx)
            .await?;
        let Some(row) = row else {
            return Ok(Put::Stale);
        };
        self.refresh_or_defer(tx, refresh, company.id).await?;
        let id: Uuid = row.try_get("id")?;
        Ok(if row.try_get::<bool, _>("inserted")? {
            Put::Inserted(id)
        } else {
            Put::Updated(id)
        })
    }
}
