//! A provider reads through the same pool the indexer's transaction holds a connection of. With
//! many entities indexed at once on a small pool, unbounded concurrency would let every
//! connection be held by an indexer waiting for a second one; the gate of `Providers` keeps
//! connections free for the provider reads.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use support::system_cx;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Db;
use wrapt_search::{Indexer, Providers};
use wrapt_search_api::{DocAcl, EntityDocs, ProviderError, SearchDoc, SearchProvider};
use wrapt_testkit::TestDb;

/// A provider whose `documents` takes a connection of the indexer's own pool.
struct Nested {
    db: Db,
}

#[async_trait]
impl SearchProvider for Nested {
    fn module(&self) -> &'static str {
        "widgets"
    }
    fn kinds(&self) -> &'static [&'static str] {
        &["widget"]
    }
    fn prefixes(&self) -> &'static [&'static str] {
        &["WG"]
    }
    fn triggers(&self) -> &'static [&'static str] {
        &[]
    }
    async fn documents(
        &self,
        _cx: &Ctx,
        entity_id: Uuid,
    ) -> Result<Option<EntityDocs>, ProviderError> {
        let mut conn = self
            .db
            .pool()
            .acquire()
            .await
            .map_err(|e| ProviderError::Retryable(e.to_string()))?;
        sqlx::query("SELECT 1")
            .execute(&mut *conn)
            .await
            .map_err(|e| ProviderError::Retryable(e.to_string()))?;
        tokio::time::sleep(Duration::from_millis(20)).await;
        Ok(Some(EntityDocs {
            reference: format!("WG-{}", entity_id.as_u128() % 1_000_000 + 1)
                .parse()
                .unwrap(),
            kind: "widget".to_owned(),
            source_version: 1,
            updated_at: "2026-10-20T10:00:00Z".parse().unwrap(),
            docs: vec![SearchDoc::main("A widget", DocAcl::org())],
        }))
    }
    async fn list_ids(
        &self,
        _cx: &Ctx,
        _kind: &str,
        _after: Option<Uuid>,
        _limit: u32,
    ) -> Result<Vec<Uuid>, ProviderError> {
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn concurrent_indexing_on_a_small_pool_does_not_starve_the_provider_reads() {
    let test = TestDb::new().await.unwrap();
    let pool = Db::pool_options(2, Duration::from_secs(3))
        .connect_with(test.connect_options())
        .await
        .unwrap();
    let db = Db::from_pool(pool, Duration::from_secs(30));
    let provider: Arc<dyn SearchProvider> = Arc::new(Nested { db: db.clone() });
    let providers = Providers::new(vec![provider.clone()]).unwrap();
    let gate = providers.index_gate(&db);

    let mut tasks = Vec::new();
    for _ in 0..8 {
        let indexer = Indexer::new(db.clone()).with_gate(gate.clone());
        let provider = provider.clone();
        tasks.push(tokio::spawn(async move {
            indexer
                .index_entity(&system_cx(), provider.as_ref(), Uuid::now_v7())
                .await
        }));
    }
    for task in tasks {
        task.await.unwrap().expect("indexed without a pool timeout");
    }
}

/// Part of the pool is held for good by LISTEN sessions. A gate of half the pool size would admit
/// two indexers on the two free connections of this pool, each holding one and waiting for a
/// second until the checkout timed out; the gate counts what the pool can still hand out.
#[tokio::test]
async fn permanent_connections_are_not_counted_as_room_for_indexers() {
    let test = TestDb::new().await.unwrap();
    let pool = Db::pool_options(4, Duration::from_secs(3))
        .connect_with(test.connect_options())
        .await
        .unwrap();
    let db = Db::from_pool(pool, Duration::from_secs(30));
    // Two sessions that never give their connection back, as the LISTEN sessions do.
    let _listeners = (
        db.pool().acquire().await.unwrap(),
        db.pool().acquire().await.unwrap(),
    );
    let provider: Arc<dyn SearchProvider> = Arc::new(Nested { db: db.clone() });
    let providers = Providers::new(vec![provider.clone()]).unwrap();
    let gate = providers.index_gate(&db);

    let mut tasks = Vec::new();
    for _ in 0..8 {
        let indexer = Indexer::new(db.clone()).with_gate(gate.clone());
        let provider = provider.clone();
        tasks.push(tokio::spawn(async move {
            indexer
                .index_entity(&system_cx(), provider.as_ref(), Uuid::now_v7())
                .await
        }));
    }
    for task in tasks {
        task.await.unwrap().expect("indexed without a pool timeout");
    }
}
