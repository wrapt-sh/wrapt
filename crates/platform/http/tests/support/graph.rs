//! A migrated database with the link graph for the collection-query tests (plan T16): the graph
//! registry with the `WG` and `GD` prefixes, their key sequences and grants (as `wrapt-graph`'s
//! own tests set them up), and helpers that seed widgets, gadgets and links.
//!
//! A widget created through [`QueryDb::widget`] is registered in `graph.entity` with the same id
//! and number as its `fx_widgets.widget` row, as the fixture's create handler will do; bulk seeding
//! ([`QueryDb::bulk_widgets`]) writes the table only, for tests that need rows and not links.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use sqlx::{AssertSqlSafe, Executor, query};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, Principal, PrincipalKind, Role};
use wrapt_core::refs::{HumanKey, Prefix, keyseq};
use wrapt_core::time::{Clock, Date, Timestamp};
use wrapt_db::{Schema, Tx};
use wrapt_graph::{
    Access, Acl, ChildSpec, Graph, GraphRegistry, LinkKindSpec, LinkSource, ModuleGraph,
    NamespaceSpec, NewEntity, NewLink, PrefixSpec, Visibility,
};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_testkit::{TestDb, manual_clock};

pub const WIDGETS: Schema = Schema::new("fx_widgets");
pub const GADGETS: Schema = Schema::new("fx_gadgets");

pub const WG: Prefix = Prefix::new("WG");
pub const GD: Prefix = Prefix::new("GD");

/// A fictional instant (the test clock).
pub fn now() -> Timestamp {
    "2026-10-22T12:00:00Z".parse().unwrap()
}

/// `WG` (with the child kind `part`), `GD`, and the directed link kind `fx_blocks` (a widget
/// blocks a widget or a gadget); the platform kinds (`relates_to` is symmetric) come with every
/// registry.
pub fn graph_registry() -> GraphRegistry {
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

/// A fictional user's id (stable per number).
pub fn user(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(
        0x0192_0000_0000_7000_8000_0000_0000_0000 + n,
    ))
}

pub fn ctx(user: UserId) -> Ctx {
    let clock: Arc<dyn Clock> = manual_clock();
    Ctx::builder(Actor::User { user_id: user }, member(user), clock)
        .build()
        .unwrap()
}

/// How many fictional users `QueryDb::new` seeds: `user(1)` to `user(SEEDED_USERS)`.
/// `graph.link.created_by` references `identity."user"` (ADR-0009 D14).
pub const SEEDED_USERS: u128 = 9;

/// Seeds `user(1)` to `user(SEEDED_USERS)` through `wrapt-identity`.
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
    let ns: Vec<u128> = (1..=SEEDED_USERS).collect();
    let emails: Vec<String> = ns
        .iter()
        .map(|n| format!("user{n}@wrapt.example"))
        .collect();
    let handles: Vec<String> = ns.iter().map(|n| format!("@user{n}")).collect();
    let names: Vec<String> = ns.iter().map(|n| format!("Fictional user {n}")).collect();
    let seeds: Vec<SeedUser<'_>> = ns
        .iter()
        .enumerate()
        .map(|(i, n)| SeedUser {
            id: user(*n),
            email: &emails[i],
            handle: &handles[i],
            display_name: &names[i],
            role: Role::Member,
        })
        .collect();
    identity.seed_users(&seeds).await.unwrap();
}

/// A member whose principals are just their own id.
pub fn member(user: UserId) -> Principal {
    Principal::new(user, Role::Member, PrincipalKind::Session)
}

/// A guest, who sees only what names them.
pub fn guest(user: UserId) -> Principal {
    Principal::new(user, Role::Guest, PrincipalKind::Session)
}

/// The columns of one widget to seed.
#[derive(Debug, Clone)]
pub struct Seed {
    pub title: String,
    pub note: Option<String>,
    pub status: &'static str,
    pub priority: Option<i64>,
    pub due_on: Option<Date>,
    pub created_at: Timestamp,
    pub assignee: Option<Uuid>,
    pub gadget: Option<Uuid>,
    pub labels: Vec<String>,
    pub acl: Acl,
    pub archived_at: Option<Timestamp>,
    pub deleted_at: Option<Timestamp>,
}

impl Seed {
    /// An org-visible `todo` widget created at the test clock, everything else empty.
    pub fn new(title: &str) -> Self {
        Self {
            title: title.to_owned(),
            note: None,
            status: "todo",
            priority: None,
            due_on: None,
            created_at: now(),
            assignee: None,
            gadget: None,
            labels: Vec::new(),
            acl: Acl::org(),
            archived_at: None,
            deleted_at: None,
        }
    }

    pub fn status(mut self, status: &'static str) -> Self {
        self.status = status;
        self
    }

    pub fn priority(mut self, priority: i64) -> Self {
        self.priority = Some(priority);
        self
    }

    pub fn assignee(mut self, user: UserId) -> Self {
        self.assignee = Some(user.as_uuid());
        self
    }

    pub fn gadget(mut self, id: Uuid) -> Self {
        self.gadget = Some(id);
        self
    }

    pub fn labels(mut self, labels: &[&str]) -> Self {
        self.labels = labels.iter().map(|l| (*l).to_owned()).collect();
        self
    }

    pub fn due(mut self, date: &str) -> Self {
        self.due_on = Some(date.parse().unwrap());
        self
    }

    pub fn created(mut self, at: &str) -> Self {
        self.created_at = at.parse().unwrap();
        self
    }

    pub fn note(mut self, note: &str) -> Self {
        self.note = Some(note.to_owned());
        self
    }

    pub fn archived(mut self, at: &str) -> Self {
        self.archived_at = Some(at.parse().unwrap());
        self
    }

    pub fn deleted(mut self, at: &str) -> Self {
        self.deleted_at = Some(at.parse().unwrap());
        self
    }

    pub fn restricted_to(mut self, principals: &[Uuid]) -> Self {
        self.acl = Acl {
            visibility: Visibility::Restricted,
            principals: principals.to_vec(),
            data_class: self.acl.data_class,
        };
        self
    }

    pub fn data_class(mut self, class: DataClass) -> Self {
        self.acl.data_class = Some(class);
        self
    }
}

/// A test database with the graph registry synced and the `WG`/`GD` sequences created.
pub struct QueryDb {
    pub test: TestDb,
    pub graph: Graph,
}

impl QueryDb {
    pub async fn new() -> Self {
        let test = TestDb::new().await.unwrap();
        create_sequences(&test).await;
        seed_users(&test).await;
        let graph = Graph::new(graph_registry());
        graph.sync_registry(test.db(), &ctx(user(1))).await.unwrap();
        Self { test, graph }
    }

    /// A transaction as the widgets module, for the given user.
    pub async fn widgets_tx(&self, user_id: UserId) -> Tx {
        Tx::begin(self.test.db(), WIDGETS, &ctx(user_id))
            .await
            .unwrap()
    }

    /// Registers a gadget in `graph.entity` and returns its id and key.
    pub async fn gadget(&self, title: &str) -> (Uuid, HumanKey) {
        self.gadget_with(title, Acl::org()).await
    }

    pub async fn gadget_with(&self, title: &str, acl: Acl) -> (Uuid, HumanKey) {
        let id = Uuid::now_v7();
        let mut tx = Tx::begin(self.test.db(), GADGETS, &ctx(user(1)))
            .await
            .unwrap();
        let key = self
            .graph
            .register_entity(
                &mut tx,
                NewEntity {
                    id,
                    prefix: GD,
                    title: title.to_owned(),
                    chip_state: None,
                    acl,
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        (id, key)
    }

    /// Creates a widget: registered in the graph, then its row with the same id and the key's
    /// number, in one transaction.
    pub async fn widget(&self, seed: Seed) -> (Uuid, HumanKey) {
        let id = Uuid::now_v7();
        let mut tx = self.widgets_tx(user(1)).await;
        let key = self
            .graph
            .register_entity(
                &mut tx,
                NewEntity {
                    id,
                    prefix: WG,
                    title: seed.title.clone(),
                    chip_state: None,
                    acl: seed.acl.clone(),
                },
            )
            .await
            .unwrap();
        query(
            "INSERT INTO fx_widgets.widget
                (id, title, note, due_on, created_at, updated_at, number, status, priority, labels,
                 assignee, gadget_id, visibility, acl_principals, data_class, archived_at, deleted_at)
             VALUES ($1, $2, $3, $4, $5, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)",
        )
        .bind(id)
        .bind(&seed.title)
        .bind(&seed.note)
        .bind(seed.due_on)
        .bind(seed.created_at)
        .bind(i64::try_from(key.number()).unwrap())
        .bind(seed.status)
        .bind(seed.priority)
        .bind(&seed.labels)
        .bind(seed.assignee)
        .bind(seed.gadget)
        .bind(seed.acl.visibility.as_str())
        .bind(&seed.acl.principals)
        .bind(seed.acl.data_class.map(DataClass::as_str))
        .bind(seed.archived_at)
        .bind(seed.deleted_at)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        (id, key)
    }

    /// Links two entities as the system (no read check).
    pub async fn link(&self, from: Uuid, to: Uuid, kind: &str) {
        let mut tx = self.widgets_tx(user(1)).await;
        self.graph
            .link(
                &mut tx,
                Access::System,
                NewLink {
                    from,
                    to,
                    kind: kind.to_owned(),
                    source: LinkSource::User,
                    anchor: None,
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    /// Inserts widget rows only (no graph entity, no number), through the admin pool in one
    /// statement; every row is org-visible. Returns the ids in input order.
    pub async fn bulk_widgets(&self, seeds: &[Seed]) -> Vec<Uuid> {
        let ids: Vec<Uuid> = seeds.iter().map(|_| Uuid::now_v7()).collect();
        let col = |f: &dyn Fn(&Seed) -> Option<String>| -> Vec<Option<String>> {
            seeds.iter().map(f).collect()
        };
        query(
            "INSERT INTO fx_widgets.widget
                (id, title, note, due_on, created_at, updated_at, status, priority, labels,
                 assignee, gadget_id, archived_at, deleted_at)
             SELECT t.id, t.title, t.note, t.due_on, t.created_at, t.created_at, t.status,
                    t.priority,
                    CASE WHEN t.labels = '' THEN '{}'::text[] ELSE string_to_array(t.labels, ',') END,
                    t.assignee, t.gadget_id, t.archived_at, t.deleted_at
             FROM unnest($1::uuid[], $2::text[], $3::text[], $4::date[], $5::timestamptz[],
                         $6::text[], $7::int8[], $8::text[], $9::uuid[], $10::uuid[],
                         $11::timestamptz[], $12::timestamptz[])
                  AS t(id, title, note, due_on, created_at, status, priority, labels, assignee,
                       gadget_id, archived_at, deleted_at)",
        )
        .bind(&ids)
        .bind(seeds.iter().map(|s| s.title.clone()).collect::<Vec<_>>())
        .bind(col(&|s| s.note.clone()))
        .bind(seeds.iter().map(|s| s.due_on).collect::<Vec<_>>())
        .bind(seeds.iter().map(|s| s.created_at).collect::<Vec<_>>())
        .bind(seeds.iter().map(|s| s.status.to_owned()).collect::<Vec<_>>())
        .bind(seeds.iter().map(|s| s.priority).collect::<Vec<_>>())
        .bind(seeds.iter().map(|s| s.labels.join(",")).collect::<Vec<_>>())
        .bind(seeds.iter().map(|s| s.assignee).collect::<Vec<_>>())
        .bind(seeds.iter().map(|s| s.gadget).collect::<Vec<_>>())
        .bind(seeds.iter().map(|s| s.archived_at).collect::<Vec<_>>())
        .bind(seeds.iter().map(|s| s.deleted_at).collect::<Vec<_>>())
        .execute(self.test.admin())
        .await
        .unwrap();
        ids
    }
}

/// Creates the key sequences of the `WG` and `GD` prefixes and grants their usage, exactly as
/// `xtask new-prefix` writes them, as `harness_migrator`.
async fn create_sequences(test: &TestDb) {
    let mut conn = test.admin().acquire().await.unwrap();
    let mut statements = vec![
        "BEGIN".to_owned(),
        "SET LOCAL ROLE harness_migrator".to_owned(),
    ];
    for (prefix, role) in [(WG, "harness_fx_widgets"), (GD, "harness_fx_gadgets")] {
        statements.push(keyseq::create_sequence_sql(prefix));
        statements.push(keyseq::grant_usage_sql(prefix, role).unwrap());
    }
    statements.push("COMMIT".to_owned());
    for s in statements {
        (&mut *conn).execute(AssertSqlSafe(s)).await.unwrap();
    }
}
