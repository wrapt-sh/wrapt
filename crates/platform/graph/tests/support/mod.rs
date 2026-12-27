//! Shared test support (plan T6, D9): the fixture registry, a migrated database with the fixture
//! key sequences, transactions as each fixture module, user contexts and a recording sink.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use futures_core::future::BoxFuture;
use sqlx::{AssertSqlSafe, Executor};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, DataClassSet, Principal, PrincipalKind, Role};
use wrapt_core::refs::{Prefix, keyseq};
use wrapt_core::time::Clock;
use wrapt_db::{Schema, Tx};
use wrapt_events::Events;
use wrapt_graph::{
    ChildSpec, Graph, GraphError, GraphEvent, GraphEventSink, GraphRegistry, LinkKindSpec,
    ModuleGraph, NamespaceSpec, OutboxSink, PrefixSpec,
};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_testkit::{TestDb, manual_clock};

pub mod write;

pub const WIDGETS: Schema = Schema::new("fx_widgets");
pub const GADGETS: Schema = Schema::new("fx_gadgets");

pub const WG: Prefix = Prefix::new("WG");
pub const GD: Prefix = Prefix::new("GD");

pub const FIXTURE_PREFIXES: [(Prefix, &str); 2] =
    [(WG, "harness_fx_widgets"), (GD, "harness_fx_gadgets")];

/// `WG` (auto-detect, child `part`), `GD` (no auto-detect), namespace `gx`, link kind `fx_blocks`.
pub fn fixture_registry() -> GraphRegistry {
    GraphRegistry::builder()
        .module(ModuleGraph {
            schema: WIDGETS,
            module: "widgets",
            prefixes: &[PrefixSpec {
                prefix: WG,
                module: "widgets",
                entity_type: "widget",
                children: &[ChildSpec {
                    kind: "part",
                    route: "/widgets/{key}/parts/{number}",
                }],
                autodetect: true,
                route: "/widgets/{key}",
                previous_owner: None,
            }],
            namespaces: &[],
            link_kinds: &[LinkKindSpec {
                kind: "fx_blocks",
                label: "blocks",
                inverse_label: "blocked by",
                symmetric: false,
                allowed_from: Some(&["WG"]),
                allowed_to: Some(&["WG", "GD"]),
            }],
        })
        .module(ModuleGraph {
            schema: GADGETS,
            module: "gadgets",
            prefixes: &[PrefixSpec {
                prefix: GD,
                module: "gadgets",
                entity_type: "gadget",
                children: &[],
                autodetect: false,
                route: "/gadgets/{key}",
                previous_owner: None,
            }],
            namespaces: &[NamespaceSpec {
                namespace: "gx",
                entity_type: "gadget_account",
                route: "/gadgets/accounts/{id}",
            }],
            link_kinds: &[],
        })
        .build()
        .unwrap()
}

/// Records every event in order.
#[derive(Debug, Default)]
pub struct RecordingSink {
    events: Mutex<Vec<GraphEvent>>,
}

impl RecordingSink {
    pub fn events(&self) -> Vec<GraphEvent> {
        self.events.lock().unwrap().clone()
    }

    pub fn take(&self) -> Vec<GraphEvent> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
}

impl GraphEventSink for RecordingSink {
    fn record<'a>(
        &'a self,
        _tx: &'a mut Tx,
        event: GraphEvent,
    ) -> BoxFuture<'a, Result<(), GraphError>> {
        Box::pin(async move {
            self.events.lock().unwrap().push(event);
            Ok(())
        })
    }
}

/// A migrated test database with the fixture sequences, and a synced [`Graph`].
pub struct GraphDb {
    pub test: TestDb,
    pub graph: Graph,
    pub sink: Arc<RecordingSink>,
}

/// Creates the key sequences of the fixture prefixes and grants their usage, exactly as
/// `xtask new-prefix` would write them, as `harness_migrator`.
pub async fn create_fixture_sequences(test: &TestDb) {
    let mut conn = test.admin().acquire().await.unwrap();
    let mut statements = vec![
        "BEGIN".to_owned(),
        "SET LOCAL ROLE harness_migrator".to_owned(),
    ];
    for (prefix, role) in FIXTURE_PREFIXES {
        statements.push(keyseq::create_sequence_sql(prefix));
        statements.push(keyseq::grant_usage_sql(prefix, role).unwrap());
    }
    statements.push("COMMIT".to_owned());
    for s in statements {
        (&mut *conn).execute(AssertSqlSafe(s)).await.unwrap();
    }
}

/// `TestDb::new()` plus the fixture sequences, then `sync_registry`.
pub async fn graph_db() -> GraphDb {
    let test = TestDb::new().await.unwrap();
    create_fixture_sequences(&test).await;
    seed_users(&test).await;
    let sink = Arc::new(RecordingSink::default());
    let graph = Graph::with_sink(fixture_registry(), sink.clone());
    graph
        .sync_registry(test.db(), &user_ctx("alice"))
        .await
        .unwrap();
    GraphDb { test, graph, sink }
}

/// The fictional users the tests write as `created_by` or mention, by name and number.
/// `graph.link.created_by` and `graph.user_mention.user_id` reference `identity."user"`
/// (ADR-0009 D14), so each must exist before it is used.
const SEEDED: [(&str, u128); 4] = [("alice", 1), ("bob", 2), ("carol", 3), ("dave", 5)];

fn seeded_uuid(n: u128) -> Uuid {
    Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0000 + n)
}

/// Seeds the fictional users through `wrapt-identity`.
pub async fn seed_users(test: &TestDb) {
    let identity = Identity::new(
        IdentityDeps {
            db: test.db().clone(),
            clock: manual_clock(),
            sink: Arc::new(TracingSink),
            membership: Vec::new(),
        },
        IdentityConfig::new("http://localhost:5173".parse().unwrap()),
        &RuntimeEnv {
            env_name: "development".to_owned(),
            listen_addrs: vec!["127.0.0.1:0".parse().unwrap()],
            in_container: false,
        },
    )
    .unwrap();
    let emails: Vec<String> = SEEDED
        .iter()
        .map(|(name, _)| format!("{name}@wrapt.example"))
        .collect();
    let handles: Vec<String> = SEEDED.iter().map(|(name, _)| format!("@{name}")).collect();
    let names: Vec<String> = SEEDED
        .iter()
        .map(|(name, _)| format!("Fictional {name}"))
        .collect();
    let seeds: Vec<SeedUser<'_>> = SEEDED
        .iter()
        .enumerate()
        .map(|(i, (_, n))| SeedUser {
            id: UserId::from_uuid(seeded_uuid(*n)),
            email: &emails[i],
            handle: &handles[i],
            display_name: &names[i],
            role: Role::Member,
        })
        .collect();
    identity.seed_users(&seeds).await.unwrap();
}

/// A principal for the visibility tests: the first id is the user, the rest are groups; the
/// held data classes are `classes`.
pub fn principal(role: Role, ids: &[Uuid], classes: &[DataClass]) -> Principal {
    let (first, groups) = ids.split_first().expect("a principal needs a user id");
    Principal::new(UserId::from_uuid(*first), role, PrincipalKind::Session)
        .with_groups(groups.iter().copied())
        .with_data_classes(classes.iter().copied().collect::<DataClassSet>())
}

/// As [`graph_db`], but the graph records its events through an [`OutboxSink`] into the outbox
/// of the returned [`Events`] (the `graph.*` types and the platform consumers).
pub async fn outbox_db() -> (GraphDb, Events) {
    let test = TestDb::new().await.unwrap();
    create_fixture_sequences(&test).await;
    seed_users(&test).await;
    let events = Events::builder()
        .module(wrapt_graph::events::module_events())
        .build()
        .unwrap();
    let graph = Graph::with_sink(
        fixture_registry(),
        Arc::new(OutboxSink::new(events.clone())),
    );
    graph
        .sync_registry(test.db(), &user_ctx("alice"))
        .await
        .unwrap();
    let sink = Arc::new(RecordingSink::default());
    (GraphDb { test, graph, sink }, events)
}

/// A fictional user's id (stable per name).
pub fn user_id(name: &str) -> UserId {
    let (_, n) = SEEDED
        .iter()
        .find(|(seeded, _)| *seeded == name)
        .unwrap_or_else(|| panic!("unknown fictional user {name}"));
    UserId::from_uuid(seeded_uuid(*n))
}

/// A request context for a fictional user (`alice`, `bob`, `carol`).
pub fn user_ctx(name: &str) -> Ctx {
    let clock: Arc<dyn Clock> = manual_clock();
    let id = user_id(name);
    let principal = Principal::new(id, Role::Member, PrincipalKind::Session);
    Ctx::builder(Actor::User { user_id: id }, principal, clock)
        .build()
        .unwrap()
}

pub async fn widgets_tx(g: &GraphDb, user: &str) -> Tx {
    Tx::begin(g.test.db(), WIDGETS, &user_ctx(user))
        .await
        .unwrap()
}

pub async fn gadgets_tx(g: &GraphDb, user: &str) -> Tx {
    Tx::begin(g.test.db(), GADGETS, &user_ctx(user))
        .await
        .unwrap()
}

pub async fn graph_tx(g: &GraphDb, user: &str) -> Tx {
    Tx::begin(g.test.db(), wrapt_graph::SCHEMA, &user_ctx(user))
        .await
        .unwrap()
}
