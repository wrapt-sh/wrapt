//! The ClickHouse sink: one `INSERT` per table through `insert_client()` with the settings
//! pinned in `wrapt-analytics-ingest::insert` and the batch's deduplication token.

use async_trait::async_trait;
use clickhouse::{Client, Row, RowWrite};
use wrapt_analytics_ingest::insert::{INSERT_SETTINGS, TOKEN_SETTING, token};
use wrapt_analytics_ingest::rows::IngestCounterRow;
use wrapt_clickhouse::ClickHouse;

use super::{CounterSink, EventSink, SinkError, Table};
use crate::batch::SealedBatch;

/// Inserts into the analytics database.
#[derive(Debug, Clone)]
pub struct ClickHouseSink {
    client: Client,
}

impl ClickHouseSink {
    /// A sink over `handle`, writing to `database`.
    #[must_use]
    pub fn new(handle: &ClickHouse, database: &str) -> Self {
        Self {
            client: handle.insert_client().with_database(database),
        }
    }

    async fn insert_rows<T>(
        &self,
        table: Table,
        batch: &SealedBatch,
        rows: &[T],
    ) -> Result<(), SinkError>
    where
        T: for<'a> Row<Value<'a> = T> + RowWrite,
    {
        self.insert_named(table.name(), token(batch.id, table.token_part()), rows)
            .await
    }

    async fn insert_named<T>(
        &self,
        table: &str,
        deduplication_token: String,
        rows: &[T],
    ) -> Result<(), SinkError>
    where
        T: for<'a> Row<Value<'a> = T> + RowWrite,
    {
        let mut client = self.client.clone();
        for (name, value) in INSERT_SETTINGS {
            client = client.with_setting(*name, *value);
        }
        client = client.with_setting(TOKEN_SETTING, deduplication_token);
        let unavailable = |e: clickhouse::error::Error| SinkError::Unavailable(e.to_string());
        let mut insert = client.insert::<T>(table).await.map_err(unavailable)?;
        for row in rows {
            insert.write(row).await.map_err(unavailable)?;
        }
        insert.end().await.map_err(unavailable)
    }
}

#[async_trait]
impl EventSink for ClickHouseSink {
    async fn insert(&self, table: Table, batch: &SealedBatch) -> Result<(), SinkError> {
        match table {
            Table::Events => self.insert_rows(table, batch, &batch.rows.events).await,
            Table::ConsentRecords => {
                self.insert_rows(table, batch, &batch.rows.consent_records)
                    .await
            }
            Table::IdentifyPiiQueue => {
                self.insert_rows(table, batch, &batch.rows.identify_rows)
                    .await
            }
            Table::ForwardContext => {
                self.insert_rows(table, batch, &batch.rows.forward_rows)
                    .await
            }
        }
    }
}

#[async_trait]
impl CounterSink for ClickHouseSink {
    async fn insert_counters(
        &self,
        id: uuid::Uuid,
        rows: &[IngestCounterRow],
    ) -> Result<(), SinkError> {
        self.insert_named("ingest_counters", token(id, Some("counters")), rows)
            .await
    }
}
