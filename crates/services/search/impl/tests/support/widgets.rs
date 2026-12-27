//! The `widgets` fixture module wired to the real graph and events: entities registered in the
//! graph, events emitted in an `fx_widgets` transaction, the search indexer as a consumer.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use schemars::JsonSchema;
use serde::Serialize;
use sqlx::{AssertSqlSafe, Executor};
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::refs::keyseq;
use wrapt_core::refs::{KeyRef, Prefix, Ref};
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, Version};
use wrapt_db::{Db, Schema, Tx};
use wrapt_events::{AclSnapshot, Emitter, EventDraft, EventSpec, Events, ModuleEvents, Subject};
use wrapt_graph::{
    Acl, EntityMetaPatch, Graph, GraphRegistry, ModuleGraph, NewEntity, OutboxSink, PrefixSpec,
};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_search::{Providers, indexer_consumer};
use wrapt_search_api::{DocAcl, SearchDoc};
use wrapt_testkit::{TestDb, manual_clock};

use super::{Env, Fixture, FixtureProvider, WIDGET_CREATED, WIDGET_DELETED, WIDGET_UPDATED};

pub const WIDGETS: Schema = Schema::new("fx_widgets");
pub const WG: Prefix = Prefix::new("WG");

#[derive(Serialize, JsonSchema)]
pub struct Payload {
    pub title: String,
}

pub fn widgets_graph() -> ModuleGraph {
    widgets_graph_for("widgets")
}

/// The widgets graph owned by `module` (a real module name when scopes matter, e.g. `tasks`).
pub fn widgets_graph_for(module: &'static str) -> ModuleGraph {
    ModuleGraph {
        schema: WIDGETS,
        module,
        prefixes: Box::leak(Box::new([PrefixSpec {
            prefix: WG,
            module,
            entity_type: "widget",
            children: &[],
            autodetect: true,
            route: "/widgets/{key}",
            previous_owner: None,
        }])),
        namespaces: &[],
        link_kinds: &[],
    }
}

pub fn widgets_events() -> ModuleEvents {
    ModuleEvents {
        schema: WIDGETS,
        module: "widgets",
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new(WIDGET_CREATED).version::<Payload>(1),
            EventSpec::new(WIDGET_UPDATED).version::<Payload>(1),
            EventSpec::new(WIDGET_DELETED).version::<Payload>(1),
        ],
        describer: None,
    }
}

/// `alice`'s fixed id, seeded as a user.
pub fn alice() -> UserId {
    UserId::from_uuid(Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0001))
}

pub fn alice_ctx() -> Ctx {
    let clock: Arc<dyn Clock> = manual_clock();
    let principal = Principal::new(alice(), Role::Member, PrincipalKind::Session);
    Ctx::builder(Actor::User { user_id: alice() }, principal, clock)
        .build()
        .unwrap()
}

pub struct WidgetsEnv {
    pub env: Env,
    pub graph: Graph,
    pub events: Events,
    pub provider: Arc<FixtureProvider>,
}

/// A migrated database with the `WG` key sequence, the seeded user, a graph that records its
/// events in the outbox, and `search.indexer` registered for the widgets provider.
pub async fn widgets_env() -> WidgetsEnv {
    widgets_env_for("widgets").await
}

/// [`widgets_env`] with the graph entities and the provider owned by `module`.
pub async fn widgets_env_for(module: &'static str) -> WidgetsEnv {
    let test = TestDb::new().await.unwrap();
    create_sequence(&test).await;
    seed_alice(&test).await;
    let provider = FixtureProvider::new(
        module,
        &["widget"],
        &["WG"],
        &[WIDGET_CREATED, WIDGET_UPDATED, WIDGET_DELETED],
    );
    let providers = Providers::new(vec![provider.clone()]).unwrap();
    let events = Events::builder()
        .module(wrapt_graph::events::module_events())
        .module(widgets_events())
        .consumer(indexer_consumer(providers.clone()))
        .without_platform_consumers()
        .build()
        .unwrap();
    let registry = GraphRegistry::builder()
        .module(widgets_graph_for(module))
        .build()
        .unwrap();
    let graph = Graph::with_sink(registry, Arc::new(OutboxSink::new(events.clone())));
    providers.attach_graph(graph.clone());
    graph.sync_registry(test.db(), &alice_ctx()).await.unwrap();
    let db: Db = test.db().with_statement_timeout(Duration::from_secs(60));
    let env = Env {
        indexer: wrapt_search::Indexer::new(db.clone()).with_graph(graph.clone()),
        test,
        db,
        cx: super::system_cx(),
    };
    WidgetsEnv {
        env,
        graph,
        events,
        provider,
    }
}

async fn create_sequence(test: &TestDb) {
    let mut conn = test.admin().acquire().await.unwrap();
    let statements = [
        "BEGIN".to_owned(),
        "SET LOCAL ROLE harness_migrator".to_owned(),
        keyseq::create_sequence_sql(WG),
        keyseq::grant_usage_sql(WG, "harness_fx_widgets").unwrap(),
        "COMMIT".to_owned(),
    ];
    for s in statements {
        (&mut *conn).execute(AssertSqlSafe(s)).await.unwrap();
    }
}

async fn seed_alice(test: &TestDb) {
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
    identity
        .seed_users(&[SeedUser {
            id: alice(),
            email: "alice@wrapt.example",
            handle: "@alice",
            display_name: "Fictional alice",
            role: Role::Member,
        }])
        .await
        .unwrap();
}

fn doc_for(title: &str, acl: &Acl) -> SearchDoc {
    let doc_acl = DocAcl {
        visibility: match acl.visibility {
            Visibility::Org => wrapt_search_api::Visibility::Org,
            Visibility::Restricted => wrapt_search_api::Visibility::Restricted,
        },
        principals: acl.principals.clone(),
        data_classes: acl.data_class.into_iter().collect(),
    };
    SearchDoc::main(title, doc_acl)
}

fn subject(reference: &Ref, id: Uuid, version: i64) -> Subject {
    Subject {
        reference: reference.clone(),
        id,
        version: Some(Version::try_from(version).unwrap()),
    }
}

impl WidgetsEnv {
    pub fn db(&self) -> &Db {
        self.env.test.db()
    }

    async fn tx(&self) -> Tx {
        Tx::begin(self.db(), WIDGETS, &alice_ctx()).await.unwrap()
    }

    async fn emit(
        &self,
        tx: &mut Tx,
        event: &str,
        reference: &Ref,
        id: Uuid,
        version: i64,
        title: &str,
    ) {
        let draft = EventDraft::new(
            event,
            subject(reference, id, version),
            &Payload {
                title: title.to_owned(),
            },
            AclSnapshot::org(),
        )
        .unwrap();
        self.events.emit(tx, draft).await.unwrap();
    }

    /// Registers a widget in the graph, gives the provider its documents and emits `created`,
    /// all in one `fx_widgets` transaction.
    pub async fn create(&self, title: &str, acl: Acl) -> (Uuid, Ref) {
        let id = Uuid::now_v7();
        let mut tx = self.tx().await;
        let key = self
            .graph
            .register_entity(
                &mut tx,
                NewEntity {
                    id,
                    prefix: WG,
                    title: title.to_owned(),
                    chip_state: None,
                    acl: acl.clone(),
                },
            )
            .await
            .unwrap();
        let reference = Ref::Key(KeyRef {
            key,
            child: None,
            anchor: None,
        });
        self.provider.put(id, fixture(&reference, 1, title, &acl));
        self.emit(&mut tx, WIDGET_CREATED, &reference, id, 1, title)
            .await;
        tx.commit().await.unwrap();
        (id, reference)
    }

    /// Renames the widget (version 2) and emits `updated`.
    pub async fn rename(&self, id: Uuid, reference: &Ref, version: i64, title: &str, acl: &Acl) {
        let mut tx = self.tx().await;
        self.provider
            .put(id, fixture(reference, version, title, acl));
        self.emit(&mut tx, WIDGET_UPDATED, reference, id, version, title)
            .await;
        tx.commit().await.unwrap();
    }

    /// Changes the ACL in the graph (which emits `graph.entity.acl_changed`) and in the provider.
    pub async fn set_acl(&self, id: Uuid, reference: &Ref, version: i64, title: &str, acl: Acl) {
        let mut tx = self.tx().await;
        self.graph
            .update_entity(
                &mut tx,
                id,
                EntityMetaPatch {
                    acl: Some(acl.clone()),
                    ..EntityMetaPatch::default()
                },
            )
            .await
            .unwrap();
        self.provider
            .put(id, fixture(reference, version, title, &acl));
        tx.commit().await.unwrap();
    }

    /// The provider forgets the widget and `deleted` is emitted.
    pub async fn delete(&self, id: Uuid, reference: &Ref, version: i64) {
        let mut tx = self.tx().await;
        self.provider.remove(id);
        self.emit(&mut tx, WIDGET_DELETED, reference, id, version, "")
            .await;
        tx.commit().await.unwrap();
    }

    /// Emits `updated` for a reference whose prefix no provider owns.
    pub async fn emit_foreign(&self) {
        let mut tx = self.tx().await;
        let reference: Ref = "ZZ-1".parse().unwrap();
        self.emit(&mut tx, WIDGET_UPDATED, &reference, Uuid::now_v7(), 1, "")
            .await;
        tx.commit().await.unwrap();
    }
}

pub fn fixture(reference: &Ref, version: i64, title: &str, acl: &Acl) -> Fixture {
    Fixture {
        reference: reference.clone(),
        kind: "widget".to_owned(),
        version,
        updated_at: "2026-10-20T10:00:00Z".parse().unwrap(),
        docs: vec![doc_for(title, acl)],
    }
}
