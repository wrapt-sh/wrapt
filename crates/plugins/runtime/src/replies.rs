//! The first result of every call that writes, for a repeat with the same key.
//!
//! The table lies in the plugin's own schema, so it survives a restart of the program and goes
//! with the plugin's data. The runtime creates it, not the plugin's migrations.

use axum::body::Bytes;
use http::StatusCode;
use jiff::SignedDuration;
use sha2::{Digest as _, Sha256};
use sqlx::AssertSqlSafe;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::{Db, DbError, Schema, Tx};

/// After this time a call without a result is taken for one that ended with its program.
const LOST: SignedDuration = SignedDuration::from_secs(60);
/// How long a result is kept.
const KEPT: SignedDuration = SignedDuration::from_hours(24);

#[derive(Debug, Clone)]
pub(crate) struct Replies {
    db: Db,
    schema: Schema,
}

/// What to do with a call.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Claim {
    /// It is new: do it and store the result.
    New,
    /// It was done: answer this.
    Done(StatusCode, Bytes),
    /// The first attempt still runs.
    Running,
    /// The key belongs to another call.
    Other,
}

impl Replies {
    pub(crate) const fn new(db: Db, schema: Schema) -> Self {
        Self { db, schema }
    }

    fn sql(&self, text: &str) -> AssertSqlSafe<String> {
        // A schema name holds lower-case letters, digits and underscores only.
        AssertSqlSafe(text.replace("$schema", self.schema.name()))
    }

    /// Creates the table when it is missing and drops old results.
    pub(crate) async fn prepare(&self, cx: &Ctx) -> Result<(), DbError> {
        let mut tx = Tx::begin(&self.db, self.schema.clone(), cx).await?;
        sqlx::query(self.sql(
            "CREATE TABLE IF NOT EXISTS $schema.wrapt_reply (\
               key text PRIMARY KEY, request bytea NOT NULL, status integer, body bytea, \
               at timestamptz NOT NULL)",
        ))
        .execute(&mut *tx)
        .await?;
        sqlx::query(self.sql("DELETE FROM $schema.wrapt_reply WHERE at < $1"))
            .bind(before(cx.now(), KEPT))
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }

    pub(crate) async fn claim(
        &self,
        cx: &Ctx,
        key: &str,
        target: &str,
        body: &[u8],
    ) -> Result<Claim, DbError> {
        let request = Sha256::new()
            .chain_update(target)
            .chain_update([0])
            .chain_update(body)
            .finalize()
            .to_vec();
        let now = cx.now();
        let mut tx = Tx::begin(&self.db, self.schema.clone(), cx).await?;
        let new = sqlx::query(self.sql(
            "INSERT INTO $schema.wrapt_reply AS r (key, request, at) VALUES ($1, $2, $3) \
             ON CONFLICT (key) DO UPDATE SET at = $3 \
             WHERE r.status IS NULL AND r.request = $2 AND r.at < $4",
        ))
        .bind(key)
        .bind(&request)
        .bind(now)
        .bind(before(now, LOST))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let claim = if new == 1 {
            Claim::New
        } else {
            let (first, status, body): (Vec<u8>, Option<i32>, Option<Vec<u8>>) = sqlx::query_as(
                self.sql("SELECT request, status, body FROM $schema.wrapt_reply WHERE key = $1"),
            )
            .bind(key)
            .fetch_one(&mut *tx)
            .await?;
            match status
                .and_then(|s| u16::try_from(s).ok())
                .and_then(|s| StatusCode::from_u16(s).ok())
            {
                _ if first != request => Claim::Other,
                Some(status) => Claim::Done(status, body.unwrap_or_default().into()),
                None => Claim::Running,
            }
        };
        tx.commit().await?;
        Ok(claim)
    }

    /// Stores the result; `None` forgets the call, so it can be tried again.
    pub(crate) async fn finish(
        &self,
        cx: &Ctx,
        key: &str,
        result: Option<(StatusCode, &[u8])>,
    ) -> Result<(), DbError> {
        let mut tx = Tx::begin(&self.db, self.schema.clone(), cx).await?;
        match result {
            Some((status, body)) => {
                sqlx::query(
                    self.sql(
                        "UPDATE $schema.wrapt_reply SET status = $2, body = $3 WHERE key = $1",
                    ),
                )
                .bind(key)
                .bind(i32::from(status.as_u16()))
                .bind(body)
                .execute(&mut *tx)
                .await?;
            }
            None => {
                sqlx::query(self.sql("DELETE FROM $schema.wrapt_reply WHERE key = $1"))
                    .bind(key)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await
    }
}

fn before(now: Timestamp, by: SignedDuration) -> Timestamp {
    now.as_jiff()
        .checked_sub(by)
        .map_or(now, Timestamp::from_jiff)
}
