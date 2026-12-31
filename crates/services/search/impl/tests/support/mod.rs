//! Shared test support: an in-memory search provider, a migrated database with an indexer, and
//! helpers to read the index back.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::type_complexity
)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use sqlx::{PgPool, query_as, query_scalar};
use tokio::sync::Notify;
use uuid::Uuid;
use wrapt_core::refs::Ref;
use wrapt_core::time::SystemClock;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Db;
use wrapt_search::Indexer;
use wrapt_search_api::{DocAcl, EntityDocs, ProviderError, SearchDoc, SearchProvider};
use wrapt_testkit::TestDb;

pub mod bulk;
pub mod corpus;
pub mod jobs;
pub mod kinds;
pub mod pinned;
pub mod synth;
pub mod widgets;

pub const WIDGET_CREATED: &str = "widgets.widget.created";
pub const WIDGET_UPDATED: &str = "widgets.widget.updated";
pub const WIDGET_DELETED: &str = "widgets.widget.deleted";

/// What the fixture provider knows about one entity.
#[derive(Debug, Clone)]
pub struct Fixture {
    pub reference: Ref,
    pub kind: String,
    pub version: i64,
    pub updated_at: Timestamp,
    pub docs: Vec<SearchDoc>,
}

impl Fixture {
    /// A widget `WG-<n>` at version 1 with one main document.
    pub fn widget(n: u64, title: &str) -> Self {
        Self {
            reference: format!("WG-{n}").parse().unwrap(),
            kind: "widget".to_owned(),
            version: 1,
            updated_at: "2026-10-20T10:00:00Z".parse().unwrap(),
            docs: vec![SearchDoc::main(title, DocAcl::org())],
        }
    }

    #[must_use]
    pub fn version(mut self, version: i64) -> Self {
        self.version = version;
        self
    }

    #[must_use]
    pub fn docs(mut self, docs: Vec<SearchDoc>) -> Self {
        self.docs = docs;
        self
    }
}

/// Released by the test to let a gated `documents` call return.
pub struct Gate {
    pub reached: Arc<Notify>,
    pub release: Arc<Notify>,
}

/// An in-memory [`SearchProvider`] over entities the test puts in.
pub struct FixtureProvider {
    module: &'static str,
    kinds: &'static [&'static str],
    prefixes: &'static [&'static str],
    triggers: &'static [&'static str],
    state: Mutex<BTreeMap<Uuid, Fixture>>,
    gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
    pub documents_calls: AtomicUsize,
    pub list_calls: AtomicUsize,
    fail_documents: Mutex<Option<ProviderError>>,
    /// Fails the `n`th (1-based) call of `list_ids` once.
    fail_list_at: Mutex<Option<usize>>,
    /// Holds the `n`th call of `list_ids` after it computed its answer.
    list_gate: Mutex<Option<(usize, Arc<Notify>, Arc<Notify>)>>,
    /// Entities `list_ids` does not return although `documents` still knows them.
    hidden: Mutex<Vec<Uuid>>,
    /// What `also_affected` names for every event.
    also: Mutex<Vec<Uuid>>,
    /// When set, `documents_held` returns a hold that is counted here (like Tasks' open
    /// transaction).
    holds: Mutex<Option<Arc<HoldStats>>>,
    /// Fails the `n`th (1-based) `documents` call, counted over all calls, once.
    fail_documents_at: Mutex<Option<(usize, ProviderError)>>,
    /// The documents are in another program: `Some(true)` while it is away.
    elsewhere: Mutex<Option<bool>>,
}

/// How many holds a provider has handed out are alive, and the most that were alive at once.
#[derive(Default)]
pub struct HoldStats {
    live: AtomicUsize,
    pub max_live: AtomicUsize,
    pub created: AtomicUsize,
}

impl HoldStats {
    pub fn live(&self) -> usize {
        self.live.load(Ordering::SeqCst)
    }
}

struct CountedHold(Arc<HoldStats>);

impl CountedHold {
    fn new(stats: &Arc<HoldStats>) -> Self {
        let now = stats.live.fetch_add(1, Ordering::SeqCst) + 1;
        stats.max_live.fetch_max(now, Ordering::SeqCst);
        stats.created.fetch_add(1, Ordering::SeqCst);
        Self(stats.clone())
    }
}

impl Drop for CountedHold {
    fn drop(&mut self) {
        self.0.live.fetch_sub(1, Ordering::SeqCst);
    }
}

impl FixtureProvider {
    pub fn new(
        module: &'static str,
        kinds: &'static [&'static str],
        prefixes: &'static [&'static str],
        triggers: &'static [&'static str],
    ) -> Arc<Self> {
        Arc::new(Self {
            module,
            kinds,
            prefixes,
            triggers,
            state: Mutex::new(BTreeMap::new()),
            gate: Mutex::new(None),
            documents_calls: AtomicUsize::new(0),
            list_calls: AtomicUsize::new(0),
            fail_documents: Mutex::new(None),
            fail_list_at: Mutex::new(None),
            list_gate: Mutex::new(None),
            hidden: Mutex::new(Vec::new()),
            also: Mutex::new(Vec::new()),
            holds: Mutex::new(None),
            fail_documents_at: Mutex::new(None),
            elsewhere: Mutex::new(None),
        })
    }

    /// The `widgets` provider: kind `widget`, prefix `WG`, the three widget events.
    pub fn widgets() -> Arc<Self> {
        Self::new(
            "widgets",
            &["widget"],
            &["WG"],
            &[WIDGET_CREATED, WIDGET_UPDATED, WIDGET_DELETED],
        )
    }

    pub fn put(&self, id: Uuid, fixture: Fixture) {
        self.state.lock().unwrap().insert(id, fixture);
    }

    pub fn set_also_affected(&self, ids: Vec<Uuid>) {
        *self.also.lock().unwrap() = ids;
    }

    pub fn remove(&self, id: Uuid) {
        self.state.lock().unwrap().remove(&id);
    }

    pub fn fixture(&self, id: Uuid) -> Fixture {
        self.state.lock().unwrap().get(&id).cloned().unwrap()
    }

    pub fn ids(&self) -> Vec<Uuid> {
        self.state.lock().unwrap().keys().copied().collect()
    }

    /// The next `documents` call reads its state, then waits for the gate before returning it.
    pub fn gate_next_documents(&self) -> Gate {
        let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        *self.gate.lock().unwrap() = Some((reached.clone(), release.clone()));
        Gate { reached, release }
    }

    pub fn fail_next_documents(&self, error: ProviderError) {
        *self.fail_documents.lock().unwrap() = Some(error);
    }

    /// The `n`th (1-based, counted over all calls) `list_ids` call reads its page, then waits.
    pub fn gate_list_call(&self, n: usize) -> Gate {
        let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        *self.list_gate.lock().unwrap() = Some((n, reached.clone(), release.clone()));
        Gate { reached, release }
    }

    /// `list_ids` stops returning `id` (the entity still exists for `documents`).
    pub fn hide_from_list(&self, id: Uuid) {
        self.hidden.lock().unwrap().push(id);
    }

    /// From now on the documents are in another program, which is there or `away`.
    pub fn elsewhere(&self, away: bool) {
        *self.elsewhere.lock().unwrap() = Some(away);
    }

    fn there(&self) -> Result<(), ProviderError> {
        match *self.elsewhere.lock().unwrap() {
            Some(true) => Err(ProviderError::Away("the plugin is off".into())),
            _ => Ok(()),
        }
    }

    pub fn calls(&self) -> usize {
        self.documents_calls.load(Ordering::SeqCst)
    }

    pub fn fail_documents_at_call(&self, n: usize, error: ProviderError) {
        *self.fail_documents_at.lock().unwrap() = Some((n, error));
    }

    /// `documents_held` returns a counted hold from now on.
    pub fn track_holds(&self) -> Arc<HoldStats> {
        let stats = Arc::new(HoldStats::default());
        *self.holds.lock().unwrap() = Some(stats.clone());
        stats
    }

    pub fn fail_list_at_call(&self, n: usize) {
        *self.fail_list_at.lock().unwrap() = Some(n);
    }
}

#[async_trait]
impl SearchProvider for FixtureProvider {
    fn module(&self) -> &'static str {
        self.module
    }

    fn kinds(&self) -> &'static [&'static str] {
        self.kinds
    }

    fn prefixes(&self) -> &'static [&'static str] {
        self.prefixes
    }

    fn triggers(&self) -> &'static [&'static str] {
        self.triggers
    }

    fn remote(&self) -> bool {
        self.elsewhere.lock().unwrap().is_some()
    }

    async fn documents(
        &self,
        _cx: &Ctx,
        entity_id: Uuid,
    ) -> Result<Option<EntityDocs>, ProviderError> {
        self.there()?;
        let call = self.documents_calls.fetch_add(1, Ordering::SeqCst) + 1;
        {
            let mut at = self.fail_documents_at.lock().unwrap();
            if at.as_ref().is_some_and(|(n, _)| *n == call) {
                return Err(at.take().unwrap().1);
            }
        }
        if let Some(error) = self.fail_documents.lock().unwrap().take() {
            return Err(error);
        }
        let snapshot = self.state.lock().unwrap().get(&entity_id).cloned();
        let gate = self.gate.lock().unwrap().take();
        if let Some((reached, release)) = gate {
            reached.notify_one();
            release.notified().await;
        }
        Ok(snapshot.map(|f| EntityDocs {
            reference: f.reference,
            kind: f.kind,
            source_version: f.version,
            updated_at: f.updated_at,
            docs: f.docs,
        }))
    }

    async fn documents_held(
        &self,
        cx: &Ctx,
        entity_id: Uuid,
    ) -> Result<(Option<EntityDocs>, Option<wrapt_search_api::IndexHold>), ProviderError> {
        let docs = self.documents(cx, entity_id).await?;
        let stats = self.holds.lock().unwrap().clone();
        let hold = stats.map(|s| Box::new(CountedHold::new(&s)) as wrapt_search_api::IndexHold);
        Ok((docs, hold))
    }

    async fn also_affected(
        &self,
        _cx: &Ctx,
        _event_type: &str,
        _entity_id: Uuid,
    ) -> Result<Vec<Uuid>, ProviderError> {
        self.there()?;
        Ok(self.also.lock().unwrap().clone())
    }

    async fn list_ids(
        &self,
        _cx: &Ctx,
        kind: &str,
        after: Option<Uuid>,
        limit: u32,
    ) -> Result<Vec<Uuid>, ProviderError> {
        self.there()?;
        let call = self.list_calls.fetch_add(1, Ordering::SeqCst) + 1;
        {
            let mut fail = self.fail_list_at.lock().unwrap();
            if *fail == Some(call) {
                *fail = None;
                return Err(ProviderError::Retryable("injected list failure".into()));
            }
        }
        let page: Vec<Uuid> = {
            let state = self.state.lock().unwrap();
            let hidden = self.hidden.lock().unwrap();
            state
                .iter()
                .filter(|(id, f)| {
                    f.kind == kind && after.is_none_or(|a| **id > a) && !hidden.contains(id)
                })
                .map(|(id, _)| *id)
                .take(limit as usize)
                .collect()
        };
        let gate = {
            let mut slot = self.list_gate.lock().unwrap();
            if slot.as_ref().is_some_and(|(n, _, _)| *n == call) {
                slot.take()
            } else {
                None
            }
        };
        if let Some((_, reached, release)) = gate {
            reached.notify_one();
            release.notified().await;
        }
        Ok(page)
    }
}

/// A migrated database and an indexer over it.
pub struct Env {
    pub test: TestDb,
    pub db: Db,
    pub indexer: Indexer,
    pub cx: Ctx,
}

pub fn system_cx() -> Ctx {
    Ctx::system("search.test", Arc::new(SystemClock))
}

pub async fn env() -> Env {
    let test = TestDb::new().await.unwrap();
    let db = test.db().with_statement_timeout(Duration::from_secs(60));
    Env {
        indexer: Indexer::new(db.clone()),
        test,
        db,
        cx: system_cx(),
    }
}

impl Env {
    pub fn pool(&self) -> &PgPool {
        self.test.admin()
    }

    /// `(doc_id, part, title)` of an entity's documents, ordered by title then part.
    pub async fn docs_of(&self, entity_id: Uuid) -> Vec<(Uuid, String, String)> {
        query_as(
            "SELECT doc_id, part, title FROM search.document WHERE entity_id = $1 \
             ORDER BY title, part, doc_id",
        )
        .bind(entity_id)
        .fetch_all(self.pool())
        .await
        .unwrap()
    }

    pub async fn doc_ids(&self, entity_id: Uuid) -> Vec<Uuid> {
        let mut ids: Vec<Uuid> = self
            .docs_of(entity_id)
            .await
            .into_iter()
            .map(|d| d.0)
            .collect();
        ids.sort_unstable();
        ids
    }

    pub async fn doc_count(&self) -> i64 {
        query_scalar("SELECT count(*) FROM search.document")
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    /// `(ref, kind, source_version)` of an entity's state row.
    pub async fn state_of(&self, entity_id: Uuid) -> Option<(String, String, i64)> {
        query_as("SELECT ref, kind, source_version FROM search.entity_state WHERE entity_id = $1")
            .bind(entity_id)
            .fetch_optional(self.pool())
            .await
            .unwrap()
    }

    pub async fn indexed_at(&self, entity_id: Uuid) -> Timestamp {
        query_scalar("SELECT indexed_at FROM search.entity_state WHERE entity_id = $1")
            .bind(entity_id)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }
}

/// Waits until a session of the test database waits for a lock, so a test knows the call under
/// test is blocked without sleeping a fixed time.
pub async fn wait_for_lock_waiter(pool: &PgPool) {
    for _ in 0..400 {
        let waiting: i64 = query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("no session waited for a lock");
}
