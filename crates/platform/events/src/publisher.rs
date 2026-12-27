//! The outbox publisher (plan D7, ADR-0006 "Storage"): gives committed outbox rows their
//! `feed_seq` in batches and wakes readers.
//!
//! Writers never touch `feed_seq`. Numbering happens in one place, one transaction at a time,
//! under an advisory lock, and only sees rows that are already committed. A reader that has read
//! up to `feed_seq = n` therefore never sees a row numbered below `n` appear later: the numbers
//! of a batch are assigned after the batch's rows committed, in `occurred_at, id` order, and a
//! later batch only gets higher numbers. A rolled-back batch leaves a gap in the numbers, which
//! readers skip.

use std::collections::BTreeSet;
use std::future::Future;
use std::time::Duration;

use wrapt_core::Ctx;
use wrapt_db::{Db, Tx};

use crate::SCHEMA;
use crate::error::EventsError;
use crate::feed::CHANNEL;
use crate::registry::Events;
use crate::wake::{self, WAKE_CHANNEL};

/// The transaction-level advisory lock that serialises publishers (two instances during a
/// failover take turns instead of numbering the same rows). Arbitrary but fixed: the bytes spell
/// `HE_EVTP` plus a version byte. It must not be used for any other lock.
pub const PUBLISHER_LOCK_KEY: i64 = 0x4845_5f45_5654_5001;

/// Publisher settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublisherConfig {
    /// The most rows one batch numbers.
    pub batch_size: u32,
    /// How long [`Publisher::run`] waits after a batch that was not full.
    pub idle_poll: Duration,
}

impl Default for PublisherConfig {
    fn default() -> Self {
        Self {
            batch_size: 500,
            idle_poll: Duration::from_millis(100),
        }
    }
}

/// What one batch did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchOutcome {
    /// How many rows got a `feed_seq`.
    pub published: usize,
    /// The highest `feed_seq` given, if any row was published.
    pub max_feed_seq: Option<i64>,
}

/// Numbers outbox rows. Make one with [`Events::publisher`].
#[derive(Debug, Clone)]
pub struct Publisher {
    events: Events,
    db: Db,
    cx: Ctx,
    config: PublisherConfig,
}

impl Events {
    /// A publisher with the default [`PublisherConfig`]. `cx` is the system context.
    #[must_use]
    pub fn publisher(&self, db: Db, cx: Ctx) -> Publisher {
        self.publisher_with_config(db, cx, PublisherConfig::default())
    }

    /// A publisher with `config`.
    #[must_use]
    pub fn publisher_with_config(&self, db: Db, cx: Ctx, config: PublisherConfig) -> Publisher {
        Publisher {
            events: self.clone(),
            db,
            cx,
            config,
        }
    }
}

impl Publisher {
    /// The same publisher with other settings.
    #[must_use]
    pub fn with_config(mut self, config: PublisherConfig) -> Self {
        self.config = config;
        self
    }

    /// Numbers up to `batch_size` unpublished rows in one transaction, in `occurred_at, id`
    /// order, commits, and then notifies `events_wake` (the highest number and the batch's types) and `events_feed`
    /// (the highest number) in one statement. Sets
    /// `events_publish_lag_seconds` to the age of the oldest row of the batch at publication.
    ///
    /// # Errors
    /// A database error; nothing is published then. A failed notification is logged, not
    /// returned: the batch is committed and readers poll anyway.
    #[tracing::instrument(skip_all)]
    pub async fn publish_batch(&self) -> Result<BatchOutcome, EventsError> {
        // An idle poll is this one statement: no lock, no `UPDATE`. A row that commits right
        // after the probe is numbered by the next poll.
        let mut probe = Tx::begin(&self.db, SCHEMA, &self.cx).await?;
        let pending: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM events.outbox WHERE feed_seq IS NULL)",
        )
        .fetch_one(&mut *probe)
        .await?;
        probe.commit().await?;
        if !pending {
            return Ok(BatchOutcome {
                published: 0,
                max_feed_seq: None,
            });
        }
        let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx).await?;
        // Its own statement, so the UPDATE below takes its snapshot after any publisher that
        // held the lock has committed.
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(PUBLISHER_LOCK_KEY)
            .execute(&mut *tx)
            .await?;
        let rows = sqlx::query!(
            r#"UPDATE events.outbox o SET feed_seq = s.seq, published_at = now()
               FROM (SELECT id, occurred_at, nextval('events.feed_seq') AS seq
                     FROM (SELECT id, occurred_at FROM events.outbox
                           WHERE feed_seq IS NULL ORDER BY occurred_at, id LIMIT $1) q) s
               WHERE o.id = s.id AND o.occurred_at = s.occurred_at
               RETURNING o.feed_seq AS "feed_seq!",
                         extract(epoch FROM (o.published_at - o.occurred_at))::float8
                             AS "lag_seconds!",
                         o.type AS "event_type!""#,
            i64::from(self.config.batch_size)
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;

        let outcome = BatchOutcome {
            published: rows.len(),
            max_feed_seq: rows.iter().map(|r| r.feed_seq).max(),
        };
        if let Some(max) = outcome.max_feed_seq {
            // The oldest row has the largest lag: all share one `published_at`.
            let lag = rows.iter().map(|r| r.lag_seconds).fold(0.0_f64, f64::max);
            self.events.metrics().set_publish_lag_seconds(lag);
            let types: BTreeSet<String> = rows.iter().map(|r| r.event_type.clone()).collect();
            // Outside any transaction: the batch is committed and the notifications are
            // wake-ups. One statement sends both: the typed `events_wake` first, then the bare
            // `events_feed` from the row the CTE produced, so the order follows from the data
            // dependency. Older workers read only the bare one.
            if let Err(error) = sqlx::query(
                "WITH w AS (SELECT pg_notify($1, $2) AS sent) SELECT pg_notify($3, $4) FROM w",
            )
            .bind(WAKE_CHANNEL)
            .bind(wake::batch_payload(max, &types))
            .bind(CHANNEL)
            .bind(max.to_string())
            .execute(self.db.pool())
            .await
            {
                tracing::warn!(%error, "events notification failed");
            }
        }
        Ok(outcome)
    }

    /// Publishes until `shutdown` resolves. After a full batch it goes on at once; otherwise it
    /// waits `idle_poll` or the shutdown. A shutdown never interrupts a batch: `run` returns
    /// `Ok(())` after the current one. A database error is logged and retried after `idle_poll`;
    /// it does not end the loop.
    ///
    /// # Errors
    /// None today; the signature leaves room for fatal configuration errors.
    pub async fn run(self, shutdown: impl Future<Output = ()> + Send) -> Result<(), EventsError> {
        self.run_loop(shutdown).await;
        Ok(())
    }

    /// The body of [`run`](Self::run), reusable from `&self`.
    pub(crate) async fn run_loop(&self, shutdown: impl Future<Output = ()> + Send) {
        tokio::pin!(shutdown);
        let full = usize::try_from(self.config.batch_size).unwrap_or(usize::MAX);
        loop {
            let again = match self.publish_batch().await {
                Ok(outcome) => outcome.published >= full,
                Err(error) => {
                    tracing::error!(%error, "the outbox publisher failed; retrying");
                    false
                }
            };
            if again {
                tokio::select! {
                    biased;
                    () = &mut shutdown => return,
                    () = std::future::ready(()) => {}
                }
            } else {
                tokio::select! {
                    () = &mut shutdown => return,
                    () = tokio::time::sleep(self.config.idle_poll) => {}
                }
            }
        }
    }
}
