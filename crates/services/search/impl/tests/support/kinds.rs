//! The six fixture kinds of plan SV1b D2 (task `T`, note `N`, meeting `M`, person `P`, company
//! `C`, deal `D`) under their owners' module names, a graph registry for them, and
//! a reusable *world*: a migrated test database with the graph synced, an indexer, fixture
//! providers and a [`Search`] over a pool of a chosen size running as the production role.
//!
//! ```ignore
//! let world = kinds::world(30).await;                       // pool of 30 `harness_app` connections
//! bulk::load(&world.test.connect_options(), &corpus, &LoadOptions::default()).await?;
//! // or index hand-written entities through the real indexer:
//! world.providers.put(&entity);
//! world.index(&entity).await;
//! let hits = world.search.query(&kinds::cx_for(kinds::bench_viewer()), request).await?;
//! world.close().await;
//! ```
//!
//! Entities are inserted with explicit numbers, so no key sequence is touched.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_panics_doc,
    clippy::must_use_candidate
)]

use std::sync::Arc;
use std::time::Duration;

use sqlx::raw_sql;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, Principal, PrincipalKind, Role};
use wrapt_core::refs::Prefix;
use wrapt_core::time::{Clock, ManualClock};
use wrapt_db::{Db, DbConfig, ProcessKind, Schema};
use wrapt_graph::{Graph, GraphRegistry, ModuleGraph, PrefixSpec};
use wrapt_search::{Indexer, Search, SearchDeps};
use wrapt_testkit::TestDb;

use super::synth::{self, Entity, Kind};
use super::{Fixture, FixtureProvider, system_cx};

const fn spec(
    prefix: &'static str,
    module: &'static str,
    entity_type: &'static str,
    route: &'static str,
) -> PrefixSpec {
    PrefixSpec {
        prefix: Prefix::new(prefix),
        module,
        entity_type,
        children: &[],
        autodetect: true,
        route,
        previous_owner: None,
    }
}

static TASKS: [PrefixSpec; 1] = [spec("T", "tasks", "task", "/tasks/{key}")];
static NOTES: [PrefixSpec; 1] = [spec("N", "notes", "note", "/notes/{key}")];
static MEETINGS: [PrefixSpec; 1] = [spec("M", "meetings", "meeting", "/meetings/{key}")];
static CRM: [PrefixSpec; 3] = [
    spec("P", "crm", "person", "/crm/people/{key}"),
    spec("C", "crm", "company", "/crm/companies/{key}"),
    spec("D", "crm", "deal", "/crm/deals/{key}"),
];

fn module(
    schema: &'static str,
    module: &'static str,
    prefixes: &'static [PrefixSpec],
) -> ModuleGraph {
    ModuleGraph {
        schema: Schema::new(schema),
        module,
        prefixes,
        namespaces: &[],
        link_kinds: &[],
    }
}

/// The registry of the six fixture prefixes.
pub fn registry() -> GraphRegistry {
    GraphRegistry::builder()
        .module(module("tasks", "tasks", &TASKS))
        .module(module("notes", "notes", &NOTES))
        .module(module("meetings", "meetings", &MEETINGS))
        .module(module("crm", "crm", &CRM))
        .build()
        .unwrap()
}

/// One in-memory provider per module (`tasks`, `notes`, `meetings`, `crm`), so the
/// `module` column of indexed rows is the owner's.
pub struct Providers {
    all: Vec<Arc<FixtureProvider>>,
}

pub fn providers() -> Providers {
    Providers {
        all: vec![
            FixtureProvider::new("tasks", &["task"], &["T"], &[]),
            FixtureProvider::new("notes", &["note"], &["N"], &[]),
            FixtureProvider::new("meetings", &["meeting"], &["M"], &[]),
            FixtureProvider::new("crm", &["person", "company", "deal"], &["P", "C", "D"], &[]),
        ],
    }
}

impl Providers {
    /// The provider that owns `kind`.
    pub fn for_kind(&self, kind: Kind) -> Arc<FixtureProvider> {
        self.all
            .iter()
            .find(|p| p.module() == kind.module())
            .cloned()
            .unwrap()
    }

    /// Gives the owner's provider the entity's documents (version 1).
    pub fn put(&self, e: &Entity) {
        let docs = e.to_entity_docs();
        self.for_kind(e.kind).put(
            e.id,
            Fixture {
                reference: docs.reference,
                kind: docs.kind,
                version: docs.source_version,
                updated_at: docs.updated_at,
                docs: docs.docs,
            },
        );
    }
}

use wrapt_search_api::SearchProvider as _;

/// A principal for pool user `k`... or any user id, as a member with the given data classes.
pub fn principal_of(user: uuid::Uuid, classes: &[DataClass]) -> Principal {
    let mut p = Principal::new(
        UserId::from_uuid(user),
        Role::Member,
        PrincipalKind::Session,
    );
    for c in classes {
        p.data_classes.insert(*c);
    }
    p
}

/// The benchmark viewer: user 0 of the pool, a member with no data classes.
pub fn bench_viewer() -> Principal {
    principal_of(synth::viewer(), &[])
}

/// A context for `principal` whose clock is fixed at the corpus `t0` (2026-10-24T12:00:00Z).
pub fn cx_for(principal: Principal) -> Ctx {
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(synth::t0()));
    Ctx::builder(
        Actor::User {
            user_id: principal.user_id,
        },
        principal,
        clock,
    )
    .build()
    .unwrap()
}

/// The server's `[db]` settings when only a URL is configured: the defaults the composed app's
/// pool runs with (`acquire_timeout_ms`, the statement timeout of `ProcessKind::Server`).
pub fn server_db_config() -> DbConfig {
    serde_json::from_value(serde_json::json!({"url": "postgres://harness_app@db.example/harness"}))
        .unwrap()
}

/// A pool of `size` connections that run as `harness_app` (the production role), as `TestDb`'s,
/// with the server's acquire and statement timeouts.
pub fn app_db(test: &TestDb, size: u32) -> Db {
    let server = server_db_config();
    let pool = Db::pool_options(size, server.acquire_timeout())
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                raw_sql("SET SESSION AUTHORIZATION harness_app")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_lazy_with(test.connect_options());
    Db::from_pool(pool, server.statement_timeout_for(ProcessKind::Server))
}

/// The world the eval and the benchmark search in.
pub struct SearchWorld {
    /// The database (migrated, the six prefixes registered in the graph).
    pub test: TestDb,
    pub graph: Graph,
    /// An indexer over the test database's own small app pool.
    pub indexer: Indexer,
    /// Fixture providers for the real indexer (hand-written entities).
    pub providers: Providers,
    /// The query service over the pool of `pool_size` connections.
    pub search: Search,
    pub app: Db,
    pub pool_size: u32,
}

/// A fresh world whose search pool holds `pool_size` connections.
pub async fn world(pool_size: u32) -> SearchWorld {
    let test = TestDb::new().await.unwrap();
    let graph = Graph::new(registry());
    graph.sync_registry(test.db(), &system_cx()).await.unwrap();
    let app = app_db(&test, pool_size);
    let search = Search::new(SearchDeps {
        db: app.clone(),
        graph: graph.clone(),
        projects: None,
    });
    let indexer = Indexer::new(test.db().with_statement_timeout(Duration::from_secs(60)));
    SearchWorld {
        test,
        graph,
        indexer,
        providers: providers(),
        search,
        app,
        pool_size,
    }
}

impl SearchWorld {
    /// Indexes one entity through the real indexer; its `put` into [`Self::providers`] is done
    /// here too. (The graph row is not written: use `graph.entity` inserts or the bulk loader.)
    pub async fn index(&self, e: &Entity) {
        self.providers.put(e);
        self.indexer
            .index_entity(&system_cx(), self.providers.for_kind(e.kind).as_ref(), e.id)
            .await
            .unwrap();
    }

    /// Closes the pools and drops the database.
    pub async fn close(self) {
        self.app.pool().close().await;
        self.test.close().await.unwrap();
    }
}
