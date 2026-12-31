//! Indexing entities (plan D7, and the batch plan 2026-12-02-search-indexer-batch): one search
//! transaction for a set of entities of one provider, each serialized by its row lock, replacing
//! an entity's whole document set only when it changed. A batch costs a constant number of
//! statements.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use sqlx::PgPool;
use sqlx::types::Json;
use sqlx::{Postgres, QueryBuilder, query, query_as, query_scalar};
use tokio::sync::Notify;
use uuid::Uuid;
use wrapt_core::refs::{KeyRef, Ref};
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{Db, DbError, Tx, TxOptions};
use wrapt_graph::Graph;
use wrapt_search_api::{EntityDocs, IndexHold, ProviderError, SearchProvider};

use crate::SCHEMA;
use crate::normalize::{EntityKey, NormalizedDoc, normalize};

/// The statement timeout of an indexing transaction.
const STATEMENT_TIMEOUT: Duration = Duration::from_secs(30);

/// Why an entity could not be indexed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IndexError {
    /// A temporary failure (a database error, a provider timeout): try again.
    #[error("retryable: {0}")]
    Retryable(String),
    /// A failure a retry cannot fix (a provider contract violation, a value the database cannot
    /// store).
    #[error("permanent: {0}")]
    Permanent(String),
    /// The program that has the documents is not running now.
    #[error("away: {0}")]
    Away(String),
}

impl IndexError {
    pub(crate) fn from_db(error: &DbError) -> Self {
        if error.sqlstate().is_some_and(|code| code.starts_with("22")) {
            Self::Permanent(error.to_string())
        } else {
            Self::Retryable(error.to_string())
        }
    }

    pub(crate) fn from_sqlx(error: sqlx::Error) -> Self {
        Self::from_db(&DbError::from_sqlx(error))
    }
}

impl From<ProviderError> for IndexError {
    fn from(error: ProviderError) -> Self {
        match error {
            ProviderError::Retryable(m) => Self::Retryable(format!("provider: {m}")),
            ProviderError::Permanent(m) => Self::Permanent(format!("provider: {m}")),
            ProviderError::Away(m) => Self::Away(m),
        }
    }
}

/// What indexing one entity did ([`Indexer::index_entity`], [`Indexer::index_entities`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexOutcome {
    /// The entity's documents were replaced by this many.
    Indexed(usize),
    /// The provider's set equals what is stored; the rows were kept.
    Unchanged,
    /// The provider returned nothing (the entity is gone): its documents were deleted.
    Deleted,
    /// The provider's set is older than the stored version and was ignored.
    Stale,
}

/// One result per entity of a batch, in order.
pub type IndexResults = Vec<(Uuid, Result<IndexOutcome, IndexError>)>;

/// An async hook: called with the entity id, awaited by the indexer.
#[doc(hidden)]
pub type Hook =
    std::sync::Arc<dyn Fn(Uuid) -> futures_core::future::BoxFuture<'static, ()> + Send + Sync>;

/// Hooks that let a test hold the indexer between its steps (plan D8, T3.3). They are `None` in
/// production: nothing but tests calls [`Indexer::with_hooks`].
///
/// A Cargo feature would keep them out of production builds, but `xtask arch-check` refuses the
/// crate's own dev-dependency that would turn it on (a service implementation may not depend on
/// a service implementation, itself included).
#[doc(hidden)]
#[derive(Clone, Default)]
pub struct IndexHooks {
    /// Runs after `BEGIN`, before the row lock is taken.
    pub after_begin: Option<Hook>,
    /// Runs after the row lock is held and the clock sampled, before the provider is called.
    pub after_lock: Option<Hook>,
    /// Runs after the provider has returned its documents, before they are written.
    pub after_documents: Option<Hook>,
}

/// The advisory-lock key text of a module's index (see `Indexer::index_entity`).
pub(crate) fn module_lock_key(module: &str) -> String {
    format!("search.module:{module}")
}

/// How long a waiting indexer sleeps before it looks at the pool again (a connection freed by
/// someone other than an indexer does not wake it).
const GATE_RECHECK: Duration = Duration::from_millis(100);

/// Bounds how many entities are indexed at once so the provider reads always find a connection.
///
/// An indexing transaction holds one connection while the provider reads the entity through the
/// same pool, which is a second checkout. If every connection were held by an indexer waiting
/// for a second one, nothing could proceed until the pool timed out. Part of the pool is held for
/// good (the LISTEN sessions of the realtime feed, the event feeds and the settings refresh), so
/// the gate does not divide the pool size: it counts the connections the pool can still hand out
/// (unopened capacity plus idle ones) and admits an indexer only when that leaves one for every
/// indexer already running and one for the newcomer's provider read. When nothing is running the
/// first indexer is admitted regardless, so a pool that is tight for other reasons only slows
/// indexing.
#[derive(Debug, Default)]
pub struct IndexGate {
    running: Mutex<usize>,
    freed: Notify,
}

/// An admitted indexer; dropping it admits the next waiter.
#[derive(Debug)]
pub struct IndexPermit<'a>(&'a IndexGate);

impl Drop for IndexPermit<'_> {
    fn drop(&mut self) {
        *self
            .0
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner) -= 1;
        self.0.freed.notify_waiters();
    }
}

impl IndexGate {
    /// A gate with nothing running.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether another indexer may start now, given the connections `pool` can still hand out.
    fn admits(running: usize, pool: &PgPool) -> bool {
        let unopened = pool
            .options()
            .get_max_connections()
            .saturating_sub(pool.size());
        let available = unopened as usize + pool.num_idle();
        running == 0 || available >= running + 2
    }

    /// Waits until an indexer may start on `pool`, and counts it as running until the permit
    /// drops.
    pub async fn acquire<'a>(&'a self, pool: &PgPool) -> IndexPermit<'a> {
        loop {
            // Registered before the check, so a permit dropped in between is not missed.
            let freed = self.freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            {
                let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
                if Self::admits(*running, pool) {
                    *running += 1;
                    return IndexPermit(self);
                }
            }
            let _ = tokio::time::timeout(GATE_RECHECK, freed).await;
        }
    }
}

/// Writes documents into the index. Cheap to clone.
#[derive(Clone)]
pub struct Indexer {
    db: Db,
    hooks: IndexHooks,
    gate: Option<Arc<IndexGate>>,
    graph: Option<Graph>,
}

impl std::fmt::Debug for Indexer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Indexer").finish_non_exhaustive()
    }
}

impl Indexer {
    /// An indexer over `db`.
    #[must_use]
    pub fn new(db: Db) -> Self {
        Self {
            db,
            hooks: IndexHooks::default(),
            gate: None,
            graph: None,
        }
    }

    /// Copies each entity's home project from `graph` into its documents
    /// (`search.document.project_id`, ADR-0112, plan decision 2). Without a graph the column is
    /// left as it is.
    #[must_use]
    pub fn with_graph(mut self, graph: Graph) -> Self {
        self.graph = Some(graph);
        self
    }

    /// The home project and shared projects of `ids` from the graph, read in one short
    /// transaction with one statement before the search transaction starts (an indexer never
    /// holds two connections). `None` without a graph; an entity the graph does not know is
    /// absent from the map.
    async fn projects_of_many(
        &self,
        cx: &Ctx,
        ids: &[Uuid],
    ) -> Result<Option<Projects>, IndexError> {
        let Some(graph) = &self.graph else {
            return Ok(None);
        };
        let mut tx = Tx::begin_with(
            &self.db,
            wrapt_graph::SCHEMA,
            cx,
            TxOptions {
                statement_timeout: Some(STATEMENT_TIMEOUT),
            },
        )
        .await
        .map_err(|e| IndexError::from_db(&e))?;
        let found = graph.project_and_shared_of_many(&mut tx, ids).await;
        let _ = tx.rollback().await;
        found
            .map(Some)
            .map_err(|e| IndexError::Retryable(format!("graph: {e}")))
    }

    /// Bounds the concurrent [`index_entity`](Self::index_entity) calls that share `gate`
    /// (see [`crate::Providers::index_gate`]).
    #[must_use]
    pub fn with_gate(mut self, gate: Arc<IndexGate>) -> Self {
        self.gate = Some(gate);
        self
    }

    /// Sets the test hooks.
    #[doc(hidden)]
    #[must_use]
    pub fn with_hooks(mut self, hooks: IndexHooks) -> Self {
        self.hooks = hooks;
        self
    }

    /// The database handle.
    #[must_use]
    pub const fn db(&self) -> &Db {
        &self.db
    }

    /// Re-indexes one entity from its provider (plan D7): a batch of one.
    ///
    /// A second indexer of the same entity waits for the first one's commit, so the later one's
    /// provider read is never older. `cx` is a system context: the provider reads as the platform.
    ///
    /// # Errors
    /// [`IndexError::Retryable`] for a database or retryable provider failure,
    /// [`IndexError::Permanent`] for a failure a retry cannot fix.
    #[tracing::instrument(skip_all, fields(entity = %entity_id, module = provider.module()))]
    pub async fn index_entity(
        &self,
        cx: &Ctx,
        provider: &dyn SearchProvider,
        entity_id: Uuid,
    ) -> Result<IndexOutcome, IndexError> {
        self.index_entities(cx, provider, &[entity_id])
            .await?
            .into_iter()
            .next()
            .map_or_else(
                || {
                    Err(IndexError::Retryable(
                        "the indexer returned no result".into(),
                    ))
                },
                |(_, result)| result,
            )
    }

    /// Re-indexes `ids` (duplicates are indexed once) of one provider in one search transaction
    /// with a constant number of statements, and answers one result per distinct id in order of
    /// first appearance.
    ///
    /// The rows are those [`index_entity`](Self::index_entity) writes. Row locks are taken in
    /// ascending id order, so two overlapping batches cannot deadlock, and held through the
    /// provider reads to the commit. A provider that returns a hold
    /// ([`SearchProvider::documents_held`]) is read one entity per transaction: reading stops at
    /// the first hold, what was read is written and committed, and the call goes on with the rest
    /// in a new transaction.
    ///
    /// A [`ProviderError::Permanent`] or a normalization failure fails that entity only (it keeps
    /// its rows); a database error a retry cannot fix (class 22) rolls the transaction back and
    /// replays its entities one per transaction, so only the failing one is `Permanent`. The
    /// outer error is for a failure that stops the call: a database or retryable provider
    /// failure rolls back the transaction in progress (earlier ones of the same call stay).
    ///
    /// # Errors
    /// [`IndexError::Retryable`] as above.
    #[tracing::instrument(skip_all, fields(entities = ids.len(), module = provider.module()))]
    pub async fn index_entities(
        &self,
        cx: &Ctx,
        provider: &dyn SearchProvider,
        ids: &[Uuid],
    ) -> Result<IndexResults, IndexError> {
        let mut seen = HashSet::with_capacity(ids.len());
        let unique: Vec<Uuid> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
        if unique.is_empty() {
            return Ok(Vec::new());
        }
        let _permit = match &self.gate {
            Some(gate) => Some(gate.acquire(self.db.pool()).await),
            None => None,
        };
        let projects = self.projects_of_many(cx, &unique).await?;
        let mut results = Vec::with_capacity(unique.len());
        let mut rest = unique.as_slice();
        while !rest.is_empty() {
            let end = self
                .index_transaction(cx, provider, rest, projects.as_ref(), false)
                .await?;
            let consumed = match end {
                TxEnd::Done {
                    consumed,
                    results: done,
                } => {
                    results.extend(done);
                    consumed
                }
                TxEnd::Replay { consumed } => {
                    tracing::warn!(
                        entities = consumed,
                        "a document the database refuses: replaying one entity per transaction"
                    );
                    for id in &rest[..consumed] {
                        let TxEnd::Done { results: one, .. } = self
                            .index_transaction(cx, provider, &[*id], projects.as_ref(), true)
                            .await?
                        else {
                            unreachable!("a replayed entity is never replayed again");
                        };
                        results.extend(one);
                    }
                    consumed
                }
            };
            rest = &rest[consumed..];
        }
        Ok(results)
    }

    /// One search transaction over `ids` (`replay`: one entity re-run alone after a database
    /// refusal). Reads the provider in order and stops after the first hold.
    #[allow(clippy::too_many_lines)]
    async fn index_transaction(
        &self,
        cx: &Ctx,
        provider: &dyn SearchProvider,
        ids: &[Uuid],
        projects: Option<&Projects>,
        replay: bool,
    ) -> Result<TxEnd, IndexError> {
        let mut tx = Tx::begin_with(
            &self.db,
            SCHEMA,
            cx,
            TxOptions {
                statement_timeout: Some(STATEMENT_TIMEOUT),
            },
        )
        .await
        .map_err(|e| IndexError::from_db(&e))?;
        if let Some(hook) = &self.hooks.after_begin {
            for id in ids {
                hook(*id).await;
            }
        }

        // 0. The module's index lock, shared: `SearchService::purge_module` takes it exclusive, so
        // it waits for an indexer that read the source before the purge, and an indexer that
        // starts after it reads the purged source. Taken before any row lock, as the purge takes
        // it before touching a row, so the two cannot deadlock.
        query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1, 0))")
            .bind(module_lock_key(provider.module()))
            .execute(&mut *tx)
            .await
            .map_err(IndexError::from_sqlx)?;

        // 1. The lock rows. They are never deleted, so the lock targets always exist; a
        // placeholder (empty ref and kind, version -1) stands in for an entity seen for the first
        // time. Inserted in ascending id order, then locked in ascending id order, so two
        // overlapping batches wait for each other and never deadlock.
        let inserted: HashSet<Uuid> = query_scalar(
            "INSERT INTO search.entity_state (entity_id, ref, kind, source_version, indexed_at, checked_at) \
             SELECT t.id, '', '', -1, clock_timestamp(), clock_timestamp() \
             FROM unnest($1::uuid[]) AS t(id) ORDER BY t.id \
             ON CONFLICT (entity_id) DO NOTHING RETURNING entity_id",
        )
        .bind(ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(IndexError::from_sqlx)?
        .into_iter()
        .collect();
        // The clock is read per row after its lock: `now()` is the transaction's start and may
        // predate a backfill run this transaction waited behind (plan D8).
        let locked: HashMap<Uuid, (i64, Timestamp)> = query_as::<_, (Uuid, i64, Timestamp)>(
            "SELECT entity_id, source_version, clock_timestamp() FROM ( \
               SELECT entity_id, source_version FROM search.entity_state \
               WHERE entity_id = ANY($1) ORDER BY entity_id FOR UPDATE) s",
        )
        .bind(ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(IndexError::from_sqlx)?
        .into_iter()
        .map(|(id, version, sampled)| (id, (version, sampled)))
        .collect();
        // The stored hashes, in their own statement after every lock: its snapshot is taken after
        // the waits, so it sees what the writers ahead of this transaction committed.
        let mut stored: HashMap<Uuid, Vec<(String, Vec<u8>)>> = HashMap::new();
        for (entity, part, hash) in query_as::<_, (Uuid, String, Vec<u8>)>(
            "SELECT entity_id, part, doc_sha256 FROM search.document WHERE entity_id = ANY($1)",
        )
        .bind(ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(IndexError::from_sqlx)?
        {
            stored.entry(entity).or_default().push((part, hash));
        }
        if let Some(hook) = &self.hooks.after_lock {
            for id in ids {
                hook(*id).await;
            }
        }

        // 2. The provider's current set of each entity, in order, until one returns a hold.
        let mut plans: Vec<(Uuid, Plan)> = Vec::with_capacity(ids.len());
        let mut holds: Vec<IndexHold> = Vec::new();
        for id in ids {
            let (found, hold) = match provider.documents_held(cx, *id).await {
                Ok(read) => read,
                Err(ProviderError::Permanent(m)) => {
                    plans.push((
                        *id,
                        Plan::Failed(IndexError::Permanent(format!("provider: {m}"))),
                    ));
                    continue;
                }
                Err(error) => {
                    let _ = tx.rollback().await;
                    return Err(error.into());
                }
            };
            if let Some(hook) = &self.hooks.after_documents {
                hook(*id).await;
            }
            let stored_version = locked.get(id).map_or(-1, |l| l.0);
            let stored_hashes = stored.get(id).map_or(&[][..], Vec::as_slice);
            plans.push((
                *id,
                plan_for(provider.module(), *id, found, stored_version, stored_hashes),
            ));
            if let Some(hold) = hold {
                // One entity per transaction while a provider holds something for it.
                holds.push(hold);
                break;
            }
        }
        let consumed = plans.len();

        // 3. Writes, each one set-based statement.
        let written = write_plans(
            &mut tx,
            provider.module(),
            &plans,
            &locked,
            &stored,
            &inserted,
            projects,
        )
        .await;
        if let Err(error) = written {
            let _ = tx.rollback().await;
            drop(holds);
            let error = IndexError::from_sqlx(error);
            return match error {
                IndexError::Permanent(m) if replay => Ok(TxEnd::Done {
                    consumed,
                    results: plans
                        .iter()
                        .map(|(id, _)| (*id, Err(IndexError::Permanent(m.clone()))))
                        .collect(),
                }),
                IndexError::Permanent(_) => Ok(TxEnd::Replay { consumed }),
                other => Err(other),
            };
        }
        // A hold ended the transaction early: the placeholders of the ids it did not reach go
        // away (the next transaction inserts them again), so none is committed for an entity
        // nothing has read yet.
        let unreached: Vec<Uuid> = ids[consumed..]
            .iter()
            .copied()
            .filter(|id| inserted.contains(id))
            .collect();
        if !unreached.is_empty() {
            let removed = query("DELETE FROM search.entity_state WHERE entity_id = ANY($1)")
                .bind(&unreached)
                .execute(&mut *tx)
                .await;
            if let Err(error) = removed {
                let _ = tx.rollback().await;
                drop(holds);
                return Err(IndexError::from_sqlx(error));
            }
        }
        tx.commit().await.map_err(|e| IndexError::from_db(&e))?;
        // The holds last past the commit.
        drop(holds);
        Ok(TxEnd::Done {
            consumed,
            results: plans
                .into_iter()
                .map(|(id, plan)| (id, plan.into_outcome()))
                .collect(),
        })
    }
}

/// The graph's projects of the entities of a batch: home project and shared projects.
type Projects = HashMap<Uuid, (Option<Uuid>, Vec<Uuid>)>;

/// How one search transaction ended.
enum TxEnd {
    /// Committed: the first `consumed` ids of the call are answered.
    Done {
        consumed: usize,
        results: IndexResults,
    },
    /// Rolled back on a database error a retry cannot fix: run the first `consumed` ids again,
    /// one per transaction.
    Replay { consumed: usize },
}

/// What to write for one entity.
enum Plan {
    /// The provider has nothing (or an empty set): delete the documents, touch the tombstone.
    Gone,
    /// The provider's set is older than the stored version: only `checked_at` moves.
    Stale,
    /// The provider's set equals the stored one: keep the rows.
    Keep(Set),
    /// The provider's set differs: replace the rows.
    Replace(Set, Vec<NormalizedDoc>),
    /// The entity could not be indexed; it is left as it was.
    Failed(IndexError),
}

/// The entity-level fields of a provider's answer.
struct Set {
    reference: String,
    kind: String,
    source_version: i64,
    updated_at: Timestamp,
}

impl Plan {
    fn into_outcome(self) -> Result<IndexOutcome, IndexError> {
        match self {
            Self::Gone => Ok(IndexOutcome::Deleted),
            Self::Stale => Ok(IndexOutcome::Stale),
            Self::Keep(_) => Ok(IndexOutcome::Unchanged),
            Self::Replace(_, docs) => Ok(IndexOutcome::Indexed(docs.len())),
            Self::Failed(error) => Err(error),
        }
    }
}

/// Decides what to do with one entity (plan D7, steps 3 to 5).
fn plan_for(
    module: &str,
    entity_id: Uuid,
    found: Option<EntityDocs>,
    stored_version: i64,
    stored_hashes: &[(String, Vec<u8>)],
) -> Plan {
    let Some(set) = found else {
        return Plan::Gone;
    };
    if set.docs.is_empty() {
        return Plan::Gone;
    }
    // A set older than the stored version.
    if set.source_version < stored_version {
        tracing::debug!(entity = %entity_id, "stale document set ignored");
        return Plan::Stale;
    }
    let reference = canonical(&set.reference);
    let key = EntityKey {
        module,
        kind: &set.kind,
        reference: &reference,
        updated_at: set.updated_at,
    };
    // Validate and normalize.
    let docs = match normalize(set.docs.clone(), &key) {
        Ok(docs) => docs,
        Err(e) => return Plan::Failed(IndexError::Permanent(format!("{reference}: {e}"))),
    };
    let mut stored: Vec<(&str, &[u8])> = stored_hashes
        .iter()
        .map(|(p, h)| (p.as_str(), h.as_slice()))
        .collect();
    let mut wanted: Vec<(&str, &[u8])> = docs
        .iter()
        .map(|d| (d.part.as_str(), d.sha256.as_slice()))
        .collect();
    stored.sort_unstable();
    wanted.sort_unstable();
    let unchanged = stored == wanted;
    let entity = Set {
        reference,
        kind: set.kind,
        source_version: set.source_version,
        updated_at: set.updated_at,
    };
    if unchanged {
        Plan::Keep(entity)
    } else {
        Plan::Replace(entity, docs)
    }
}

/// The write phase of a transaction (plan D7 step 6): set-based statements, each skipped when it
/// has nothing to do.
async fn write_plans(
    tx: &mut Tx,
    module: &str,
    plans: &[(Uuid, Plan)],
    locked: &HashMap<Uuid, (i64, Timestamp)>,
    stored: &HashMap<Uuid, Vec<(String, Vec<u8>)>>,
    inserted: &HashSet<Uuid>,
    projects: Option<&Projects>,
) -> Result<(), sqlx::Error> {
    let project_of = |id: &Uuid| -> Option<(Option<Uuid>, Vec<Uuid>)> {
        projects.map(|p| p.get(id).cloned().unwrap_or_default())
    };

    // An entity seen for the first time that failed leaves no row behind.
    let abandoned: Vec<Uuid> = plans
        .iter()
        .filter(|(id, plan)| matches!(plan, Plan::Failed(_)) && inserted.contains(id))
        .map(|(id, _)| *id)
        .collect();
    if !abandoned.is_empty() {
        query("DELETE FROM search.entity_state WHERE entity_id = ANY($1)")
            .bind(&abandoned)
            .execute(&mut **tx)
            .await?;
    }

    // Documents to delete: those of a gone entity and of a replaced set, where there are any.
    let deletes: Vec<Uuid> = plans
        .iter()
        .filter(|(id, plan)| {
            matches!(plan, Plan::Gone | Plan::Replace(..))
                && stored.get(id).is_some_and(|docs| !docs.is_empty())
        })
        .map(|(id, _)| *id)
        .collect();
    if !deletes.is_empty() {
        query("DELETE FROM search.document WHERE entity_id = ANY($1)")
            .bind(&deletes)
            .execute(&mut **tx)
            .await?;
    }

    // New documents, in statements of at most `INSERT_ROWS` rows (bind limit).
    let mut rows: Vec<InsertRow<'_>> = Vec::new();
    let projects_of_plans: Vec<Option<(Option<Uuid>, Vec<Uuid>)>> =
        plans.iter().map(|(id, _)| project_of(id)).collect();
    for ((id, plan), project) in plans.iter().zip(&projects_of_plans) {
        if let Plan::Replace(set, docs) = plan {
            for doc in docs {
                rows.push(InsertRow {
                    entity_id: *id,
                    module,
                    set,
                    project: project.as_ref().and_then(|(p, _)| *p),
                    shared: project.as_ref().map_or(&[][..], |(_, s)| s.as_slice()),
                    doc,
                });
            }
        }
    }
    for chunk in rows.chunks(INSERT_ROWS) {
        insert_documents(tx, chunk).await?;
    }

    // Kept sets follow the entity's version and, with a graph, its projects.
    let mut kept = KeptRows::default();
    for ((id, plan), project) in plans.iter().zip(&projects_of_plans) {
        if let Plan::Keep(set) = plan {
            kept.ids.push(*id);
            kept.versions.push(set.source_version);
            kept.graph.push(project.is_some());
            kept.projects.push(project.as_ref().and_then(|(p, _)| *p));
            kept.shared.push(
                project
                    .as_ref()
                    .map(|(_, s)| s.iter().map(Uuid::to_string).collect::<Vec<_>>().join(",")),
            );
        }
    }
    if !kept.ids.is_empty() {
        query(
            "UPDATE search.document d SET source_version = u.version, \
               project_id = CASE WHEN u.graph THEN u.project ELSE d.project_id END, \
               shared_project_ids = CASE WHEN u.graph \
                 THEN string_to_array(u.shared, ',')::uuid[] ELSE d.shared_project_ids END \
             FROM unnest($1::uuid[], $2::bigint[], $3::bool[], $4::uuid[], $5::text[]) \
               AS u(entity_id, version, graph, project, shared) \
             WHERE d.entity_id = u.entity_id AND (d.source_version <> u.version \
               OR (u.graph AND (d.project_id IS DISTINCT FROM u.project \
                 OR d.shared_project_ids IS DISTINCT FROM string_to_array(u.shared, ',')::uuid[])))",
        )
        .bind(&kept.ids)
        .bind(&kept.versions)
        .bind(&kept.graph)
        .bind(&kept.projects)
        .bind(&kept.shared)
        .execute(&mut **tx)
        .await?;
    }

    // The state of every entity that was read. A gone entity keeps its ref, kind and version and
    // only its times move; a stale one only its `checked_at`.
    let mut state = StateRows::default();
    for (id, plan) in plans {
        let (set, touch) = match plan {
            Plan::Gone => (None, true),
            Plan::Stale => (None, false),
            Plan::Keep(set) | Plan::Replace(set, _) => (Some(set), true),
            Plan::Failed(_) => continue,
        };
        state.ids.push(*id);
        state.refs.push(set.map(|s| s.reference.clone()));
        state.kinds.push(set.map(|s| s.kind.clone()));
        state.versions.push(set.map(|s| s.source_version));
        state.touch.push(touch);
        // Every id has a lock row: it was inserted before the locks were taken.
        state.sampled.push(
            locked
                .get(id)
                .map(|l| l.1)
                .ok_or(sqlx::Error::RowNotFound)?,
        );
    }
    if !state.ids.is_empty() {
        query(
            "UPDATE search.entity_state s SET ref = coalesce(u.ref, s.ref), \
               kind = coalesce(u.kind, s.kind), \
               source_version = coalesce(u.version, s.source_version), \
               indexed_at = CASE WHEN u.touch THEN u.sampled ELSE s.indexed_at END, \
               checked_at = greatest(s.checked_at, u.sampled) \
             FROM unnest($1::uuid[], $2::text[], $3::text[], $4::bigint[], $5::bool[], \
               $6::timestamptz[]) AS u(entity_id, ref, kind, version, touch, sampled) \
             WHERE s.entity_id = u.entity_id",
        )
        .bind(&state.ids)
        .bind(&state.refs)
        .bind(&state.kinds)
        .bind(&state.versions)
        .bind(&state.touch)
        .bind(&state.sampled)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

#[derive(Default)]
struct KeptRows {
    ids: Vec<Uuid>,
    versions: Vec<i64>,
    graph: Vec<bool>,
    projects: Vec<Option<Uuid>>,
    shared: Vec<Option<String>>,
}

#[derive(Default)]
struct StateRows {
    ids: Vec<Uuid>,
    refs: Vec<Option<String>>,
    kinds: Vec<Option<String>>,
    versions: Vec<Option<i64>>,
    touch: Vec<bool>,
    sampled: Vec<Timestamp>,
}

/// Rows per `INSERT` into `search.document`: 26 binds each against the 65,535 bind limit.
const INSERT_ROWS: usize = 2500;

struct InsertRow<'a> {
    entity_id: Uuid,
    module: &'a str,
    set: &'a Set,
    project: Option<Uuid>,
    shared: &'a [Uuid],
    doc: &'a NormalizedDoc,
}

async fn insert_documents(tx: &mut Tx, rows: &[InsertRow<'_>]) -> Result<(), sqlx::Error> {
    let mut builder = QueryBuilder::<Postgres>::new(
        "INSERT INTO search.document (doc_id, entity_id, ref, module, kind, part, anchor, title, \
           subtitle, body, keywords, keyword_text, facets, lang, visibility, acl_principals, \
           data_classes, affinity, occurred_at, updated_at, source_version, doc_sha256, project_id, \
           shared_project_ids, openers, plain) ",
    );
    builder.push_values(rows, |mut row, r| {
        let d = r.doc;
        row.push_bind(Uuid::now_v7())
            .push_bind(r.entity_id)
            .push_bind(&r.set.reference)
            .push_bind(r.module)
            .push_bind(&r.set.kind)
            .push_bind(d.part.as_str())
            .push_bind(&d.anchor)
            .push_bind(&d.title)
            .push_bind(&d.subtitle)
            .push_bind(&d.body)
            .push_bind(&d.keywords)
            .push_bind(&d.keyword_text)
            .push_bind(Json(&d.facets))
            .push_bind(d.lang.config())
            .push_unseparated("::text::regconfig")
            .push_bind(d.visibility)
            .push_bind(&d.acl_principals)
            .push_bind(&d.data_classes)
            .push_bind(&d.affinity)
            .push_bind(d.occurred_at)
            .push_bind(r.set.updated_at)
            .push_bind(r.set.source_version)
            .push_bind(&d.sha256)
            .push_bind(r.project)
            .push_bind(r.shared)
            .push_bind(&d.openers)
            .push_bind(d.plain);
    });
    builder.build().execute(&mut **tx).await?;
    Ok(())
}

/// The reference as stored: without an anchor.
fn canonical(reference: &Ref) -> String {
    match reference {
        Ref::Key(key) => Ref::Key(KeyRef {
            anchor: None,
            ..key.clone()
        })
        .to_string(),
        Ref::External(_) => reference.to_string(),
    }
}
