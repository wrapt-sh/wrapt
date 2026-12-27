//! Shared runner and deterministic data generator for query source/decimal properties.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{id::UserId, query::QueryRequest};
use wrapt_http::{
    ApiError,
    query::{FieldRegistry, QueryResult, RunInputs, RunOptions, run_with},
};

use super::graph::{QueryDb, member};

pub async fn run(
    db: &QueryDb,
    registry: &FieldRegistry,
    body: &Value,
    who: UserId,
    options: RunOptions<'_>,
) -> Result<QueryResult<Uuid>, ApiError> {
    let request: QueryRequest = serde_json::from_value(body.clone()).unwrap();
    let viewer = member(who);
    let mut tx = db.widgets_tx(who).await;
    let result = run_with(
        &mut tx,
        &db.graph,
        registry,
        &request,
        &RunInputs {
            principal: &viewer,
            me: who,
            now: "2026-10-24T10:30:00Z".parse().unwrap(),
        },
        options,
        "w.id",
        |row| row.try_get("id"),
    )
    .await;
    tx.rollback().await.unwrap();
    result
}

// splitmix64, as used by tests/oracle. Every data set is reproducible from its case seed.
pub struct Rng(u64);

impl Rng {
    pub const fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}
