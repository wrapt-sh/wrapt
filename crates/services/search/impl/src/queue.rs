//! The queue of records whose documents the index reads again (`search.queue`).
//!
//! `wrapt_api_v1.search_queue` puts a record in: the [`search.indexer`](crate::CONSUMER_NAME)
//! consumer after an event of the server, a plugin's own program for its own records. A record
//! leaves when it has been indexed. One that fails is tried again later and holds nobody back, and
//! the records of a plugin that is away wait for it without counting an attempt.

use std::collections::BTreeSet;
use std::time::Duration;

use futures_util::stream::{FuturesUnordered, StreamExt as _};
use sqlx::{query, query_as};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::{Db, Tx};
use wrapt_events::BatchGate;
use wrapt_jobs::{JobWakes, JobsError, Singletons};
use wrapt_search_api::SearchProvider;

use crate::SCHEMA;
use crate::indexer::{IndexError, Indexer};
use crate::providers::Providers;

/// The singleton the queue is worked off under, and its name on the channel `jobs_wake`: who puts
/// records in sends it after the commit, so they are indexed at once.
pub const QUEUE_WAKE: &str = "search.queue";

/// How long the queue waits for a wake before it looks anyway. Also the pause before a record that
/// failed for the first time is tried again.
const POLL: Duration = Duration::from_secs(10);

/// Entities indexed in one transaction (as in backfill): a chunk holds its row locks and documents
/// in memory.
const CHUNK: usize = 25;

/// A record that waits.
#[derive(Debug, Clone, sqlx::FromRow)]
struct Line {
    entity_id: Uuid,
    /// Whether the record itself is indexed, not only what its events touched.
    itself: bool,
    /// The events for which the provider is asked what else they touched.
    events: Vec<String>,
    turn: Uuid,
}

/// How working off the records of one module ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum End {
    /// Nothing is due any more.
    Done,
    /// The program that has the documents is not there; the records wait.
    Away(String),
    /// It was told to stop, or may not start now.
    Stopped,
}

/// Puts `ids` into the queue of `module`; see the function for `event` and `itself`.
pub(crate) async fn put(
    tx: &mut Tx,
    module: &str,
    ids: &[Uuid],
    event: Option<&str>,
    itself: bool,
) -> Result<(), sqlx::Error> {
    query("SELECT wrapt_api_v1.search_queue($1, $2, $3, $4)")
        .bind(module)
        .bind(ids)
        .bind(event)
        .bind(itself)
        .execute(&mut **tx)
        .await
        .map(drop)
}

/// The queue with the providers that know the documents. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Queue {
    providers: Providers,
    db: Db,
    cx: Ctx,
}

impl Queue {
    pub(crate) fn new(providers: Providers, db: Db, cx: Ctx) -> Self {
        Self { providers, db, cx }
    }

    /// Indexes what is due for `provider`, oldest first, until nothing is left.
    pub(crate) async fn work_off(
        &self,
        provider: &dyn SearchProvider,
        may_start: impl Fn() -> Option<wrapt_events::BatchHold>,
    ) -> Result<End, IndexError> {
        let indexer = self.providers.indexer(&self.db);
        loop {
            let Some(_hold) = may_start() else {
                return Ok(End::Stopped);
            };
            let lines = self.due(provider.module()).await?;
            if lines.is_empty() {
                return Ok(End::Done);
            }
            match self.index(&indexer, provider, &lines).await {
                Ok(()) => {
                    self.done(provider.module(), &lines).await?;
                    continue;
                }
                Err(IndexError::Away(why)) => return Ok(End::Away(why)),
                Err(_) => {}
            }
            // One of them fails: alone, it fails only for itself.
            for line in &lines {
                match self
                    .index(&indexer, provider, std::slice::from_ref(line))
                    .await
                {
                    Ok(()) => {
                        self.done(provider.module(), std::slice::from_ref(line))
                            .await?;
                    }
                    Err(IndexError::Away(why)) => return Ok(End::Away(why)),
                    Err(error) => self.later(provider.module(), line, &error).await?,
                }
            }
        }
    }

    /// Indexes the records of `lines` and what their events touched.
    async fn index(
        &self,
        indexer: &Indexer,
        provider: &dyn SearchProvider,
        lines: &[Line],
    ) -> Result<(), IndexError> {
        let mut ids: Vec<Uuid> = lines
            .iter()
            .filter(|l| l.itself)
            .map(|l| l.entity_id)
            .collect();
        for line in lines {
            for event in &line.events {
                ids.extend(
                    provider
                        .also_affected(&self.cx, event, line.entity_id)
                        .await?,
                );
            }
        }
        for chunk in ids.chunks(CHUNK) {
            for (entity, result) in indexer.index_entities(&self.cx, provider, chunk).await? {
                let outcome = result?;
                tracing::debug!(%entity, ?outcome, "search index updated");
            }
        }
        Ok(())
    }

    async fn begin(&self) -> Result<Tx, IndexError> {
        Tx::begin(&self.db, SCHEMA, &self.cx)
            .await
            .map_err(|e| IndexError::from_db(&e))
    }

    async fn due(&self, module: &str) -> Result<Vec<Line>, IndexError> {
        let mut tx = self.begin().await?;
        let lines = query_as(
            "SELECT entity_id, itself, events, turn FROM search.queue \
             WHERE module = $1 AND due_at <= clock_timestamp() ORDER BY due_at, entity_id LIMIT $2",
        )
        .bind(module)
        .bind(i64::try_from(CHUNK).unwrap_or(i64::MAX))
        .fetch_all(&mut *tx)
        .await
        .map_err(IndexError::from_sqlx)?;
        tx.commit().await.map_err(|e| IndexError::from_db(&e))?;
        Ok(lines)
    }

    /// Takes `lines` out, except one that was put in again meanwhile.
    async fn done(&self, module: &str, lines: &[Line]) -> Result<(), IndexError> {
        let mut tx = self.begin().await?;
        // Locked in the order of the ids, as `search_queue` locks them.
        query(
            "WITH mine AS (SELECT q.entity_id FROM search.queue q \
               JOIN unnest($2::uuid[], $3::uuid[]) AS d(id, turn) \
                 ON q.entity_id = d.id AND q.turn = d.turn \
               WHERE q.module = $1 ORDER BY q.entity_id FOR UPDATE OF q) \
             DELETE FROM search.queue q USING mine \
             WHERE q.module = $1 AND q.entity_id = mine.entity_id",
        )
        .bind(module)
        .bind(lines.iter().map(|l| l.entity_id).collect::<Vec<_>>())
        .bind(lines.iter().map(|l| l.turn).collect::<Vec<_>>())
        .execute(&mut *tx)
        .await
        .map_err(IndexError::from_sqlx)?;
        tx.commit().await.map_err(|e| IndexError::from_db(&e))
    }

    /// Tries `line` again later: after 10 s, then twice as long each time up to an hour, and after a
    /// day when trying again cannot help.
    async fn later(&self, module: &str, line: &Line, error: &IndexError) -> Result<(), IndexError> {
        let hopeless = matches!(error, IndexError::Permanent(_));
        let mut tx = self.begin().await?;
        let attempts: Option<i64> = sqlx::query_scalar(
            "UPDATE search.queue q SET attempts = q.attempts + 1, last_error = left($4, 500), \
               due_at = clock_timestamp() + CASE WHEN $5 THEN interval '1 day' \
                 ELSE least(interval '10 seconds' * 2 ^ least(q.attempts, 10), interval '1 hour') END \
             WHERE q.module = $1 AND q.entity_id = $2 AND q.turn = $3 RETURNING q.attempts",
        )
        .bind(module)
        .bind(line.entity_id)
        .bind(line.turn)
        .bind(error.to_string())
        .bind(hopeless)
        .fetch_optional(&mut *tx)
        .await
        .map_err(IndexError::from_sqlx)?;
        tx.commit().await.map_err(|e| IndexError::from_db(&e))?;
        if let Some(attempts) = attempts {
            // Refs and counts only, never content.
            if hopeless {
                tracing::error!(module, entity = %line.entity_id, attempts, %error, "a record cannot be indexed");
            } else {
                tracing::warn!(module, entity = %line.entity_id, attempts, %error, "a record was not indexed; it is tried again");
            }
        }
        Ok(())
    }
}

/// Works off the queue for as long as the server runs: the records plugins put in, and those that
/// failed before. Every provider has its own turn, so one that is slow or away delays nobody else.
#[derive(Clone)]
pub struct QueueRunner {
    queue: Queue,
    wakes: JobWakes,
    gate: Option<BatchGate>,
}

impl QueueRunner {
    /// A runner over the queue of `db`, woken by [`QUEUE_WAKE`] through `wakes`.
    #[must_use]
    pub fn new(providers: Providers, db: Db, cx: Ctx, wakes: JobWakes) -> Self {
        Self {
            queue: Queue::new(providers, db, cx),
            wakes,
            gate: None,
        }
    }

    /// Asks `gate` before every batch, as consumers of events do.
    #[must_use]
    pub fn with_gate(mut self, gate: BatchGate) -> Self {
        self.gate = Some(gate);
        self
    }

    /// Runs under the singleton [`QUEUE_WAKE`] until `shutdown` resolves; the batch in progress is
    /// finished first.
    ///
    /// # Errors
    /// As for [`Singletons::run`].
    pub async fn run_as_singleton(
        self,
        singletons: &Singletons,
        shutdown: impl Future<Output = ()> + Send,
    ) -> Result<(), JobsError> {
        singletons
            .run(QUEUE_WAKE, shutdown, |leader| {
                let runner = self.clone();
                async move { runner.run_loop(leader.stopping()).await }
            })
            .await
    }

    /// Indexes everything that is due now.
    ///
    /// # Errors
    /// [`IndexError`] for a failure of the queue itself; that of a record is written into its line.
    pub async fn run_once(&self) -> Result<(), IndexError> {
        let never = CancellationToken::new();
        for provider in self.queue.providers.iter() {
            self.turn(provider.as_ref(), &never).await?;
        }
        Ok(())
    }

    async fn turn(
        &self,
        provider: &dyn SearchProvider,
        stop: &CancellationToken,
    ) -> Result<End, IndexError> {
        self.queue
            .work_off(provider, || {
                if stop.is_cancelled() {
                    return None;
                }
                match &self.gate {
                    Some(gate) => gate(QUEUE_WAKE),
                    None => Some(Box::new(())),
                }
            })
            .await
    }

    async fn run_loop(&self, stop: &CancellationToken) {
        let wake = self.wakes.notify_for(QUEUE_WAKE);
        let (bell, _) = watch::channel(());
        let mut served = BTreeSet::new();
        let mut serving = FuturesUnordered::new();
        while !stop.is_cancelled() {
            // A plugin that came meanwhile gets its turn too.
            for provider in self.queue.providers.iter() {
                let module = provider.module();
                if served.insert(module) {
                    serving.push(self.serve(module, bell.subscribe(), stop));
                }
            }
            tokio::select! {
                () = stop.cancelled() => {}
                () = wake.notified() => {}
                () = tokio::time::sleep(POLL) => {}
                Some(gone) = serving.next() => {
                    served.remove(gone);
                }
            }
            bell.send_replace(());
        }
        // The batches in progress end.
        while serving.next().await.is_some() {}
    }

    /// Works for `module` until nobody provides it any more.
    async fn serve(
        &self,
        module: &'static str,
        mut bell: watch::Receiver<()>,
        stop: &CancellationToken,
    ) -> &'static str {
        let mut away = false;
        loop {
            let mut all = self.queue.providers.iter();
            let Some(provider) = all.find(|p| p.module() == module) else {
                return module;
            };
            match self.turn(provider.as_ref(), stop).await {
                Ok(End::Away(why)) if !away => {
                    away = true;
                    tracing::info!(module, %why, "records wait to be indexed until their plugin is back");
                }
                Ok(End::Away(_)) => {}
                Ok(End::Done | End::Stopped) => away = false,
                Err(error) => {
                    tracing::warn!(module, %error, "the search queue could not be read; trying again");
                }
            }
            tokio::select! {
                () = stop.cancelled() => return module,
                _ = bell.changed() => {}
            }
        }
    }
}
