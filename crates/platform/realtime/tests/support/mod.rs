//! Shared support of the database tests: a migrated database with the fixture modules, graph
//! writes that land in the outbox, widget events with `changes`, the hub with its tailer and
//! replayer, and clients that read what the hub queued for them.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Executor};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, DataClassSet, Principal, PrincipalKind, Role};
use wrapt_core::refs::{HumanKey, Prefix, Ref, keyseq};
use wrapt_core::time::Clock;
use wrapt_db::{Db, Schema, Tx};
use wrapt_events::{AclSnapshot, Emitter, EventDraft, EventSpec, Events, ModuleEvents, Subject};
use wrapt_graph::{
    Acl, ChildSpec, EntityMetaPatch, Graph, GraphRegistry, LinkKindSpec, ModuleGraph,
    NamespaceSpec, NewEntity, OutboxSink, PrefixSpec, Visibility,
};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_realtime::hub::{ConnHandle, ConnId, SubId, WsHub};
use wrapt_realtime::replay::{ReplayError, ReplayOutcome, Replayer};
use wrapt_realtime::tailer::FeedTailer;
use wrapt_realtime::{CollectionSpec, RealtimeConfig, RealtimeRegistry, Topic};
use wrapt_testkit::{TestDb, manual_clock};

pub const WIDGETS_SCHEMA: Schema = Schema::new("fx_widgets");
pub const GADGETS_SCHEMA: Schema = Schema::new("fx_gadgets");
pub const WG: Prefix = Prefix::new("WG");
pub const GD: Prefix = Prefix::new("GD");
const FIXTURE_PREFIXES: [(Prefix, &str); 2] =
    [(WG, "harness_fx_widgets"), (GD, "harness_fx_gadgets")];

pub const WIDGET_UPDATED: &str = "widgets.widget.updated";
pub const WIDGET_DELETED: &str = "widgets.widget.deleted";
pub const WIDGET_RESTORED: &str = "widgets.widget.restored";
/// A registry event of the projects module (the fixture declares it next to the widgets').
pub const PROJECT_MODULE_DISABLED: &str = "projects.module.disabled";
pub const PROJECT_MEMBER_REMOVED: &str = "projects.member.removed";

/// How long a test waits for a condition before it fails.
pub const CAP: Duration = Duration::from_secs(10);

/// `WG` (child `part`), `GD`, namespace `gx`, link kind `fx_blocks` (as the graph's tests).
pub fn fixture_registry() -> GraphRegistry {
    fixture_registry_in("widgets", "gadgets")
}

/// The fixture registry with the widgets owned by module `widgets_module` and the gadgets by
/// `gadgets_module` (scopes can only name the modules of `MODULES`, so a test of scoped tokens
/// registers them as `tasks` and `notes`).
pub fn fixture_registry_in(
    widgets_module: &'static str,
    gadgets_module: &'static str,
) -> GraphRegistry {
    GraphRegistry::builder()
        .module(ModuleGraph {
            schema: WIDGETS_SCHEMA,
            module: widgets_module,
            prefixes: Box::leak(Box::new([PrefixSpec {
                prefix: WG,
                module: widgets_module,
                entity_type: "widget",
                children: &[ChildSpec {
                    kind: "part",
                    route: "/widgets/{key}/parts/{number}",
                }],
                autodetect: true,
                route: "/widgets/{key}",
                previous_owner: None,
            }])),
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
            schema: GADGETS_SCHEMA,
            module: gadgets_module,
            prefixes: Box::leak(Box::new([PrefixSpec {
                prefix: GD,
                module: gadgets_module,
                entity_type: "gadget",
                children: &[],
                autodetect: false,
                route: "/gadgets/{key}",
                previous_owner: None,
            }])),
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

#[derive(Serialize, JsonSchema)]
pub struct WidgetUpdated {
    pub changes: Value,
}

#[derive(Serialize, JsonSchema)]
pub struct WidgetDeleted {}

fn fixture_events() -> Events {
    Events::builder()
        .module(wrapt_graph::events::module_events())
        .module(ModuleEvents {
            schema: WIDGETS_SCHEMA,
            module: "widgets",
            emitter: Emitter::Module,
            events: vec![
                EventSpec::new(WIDGET_UPDATED).version::<WidgetUpdated>(1),
                EventSpec::new(WIDGET_DELETED).version::<WidgetDeleted>(1),
                EventSpec::new(WIDGET_RESTORED).version::<WidgetDeleted>(1),
            ],
            describer: None,
        })
        .module(ModuleEvents {
            schema: WIDGETS_SCHEMA,
            module: "projects",
            emitter: Emitter::Module,
            events: vec![
                EventSpec::new(PROJECT_MODULE_DISABLED).version::<WidgetDeleted>(1),
                EventSpec::new(PROJECT_MEMBER_REMOVED).version::<WidgetDeleted>(1),
            ],
            describer: None,
        })
        .build()
        .unwrap()
}

/// The fictional users, by name and number (`identity."user"` must hold the ones that write).
const SEEDED: [(&str, u128); 4] = [("alice", 1), ("bob", 2), ("carol", 3), ("dave", 5)];

fn seeded_uuid(n: u128) -> Uuid {
    Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0000 + n)
}

pub fn user_id(name: &str) -> UserId {
    let (_, n) = SEEDED.iter().find(|(s, _)| *s == name).unwrap();
    UserId::from_uuid(seeded_uuid(*n))
}

/// A request context for a fictional user.
pub fn user_ctx(name: &str) -> Ctx {
    let clock: Arc<dyn Clock> = manual_clock();
    let id = user_id(name);
    let principal = Principal::new(id, Role::Member, PrincipalKind::Session);
    Ctx::builder(Actor::User { user_id: id }, principal, clock)
        .build()
        .unwrap()
}

/// A member session principal of a fictional user.
pub fn member(name: &str) -> Principal {
    Principal::new(user_id(name), Role::Member, PrincipalKind::Session)
}

/// A token of `name` who holds `revenue` and `crm.pii` but is scoped to `tasks:read` (the
/// widgets of [`scoped_world`]) and the `dc:` scopes in `classes`.
pub fn narrowed_token(name: &str, classes: &[DataClass]) -> Principal {
    use wrapt_core::principal::{Scope, ScopeLevel, ScopeSet};
    let mut scopes: Vec<Scope> = vec![Scope::Module {
        module: "tasks".parse().unwrap(),
        level: ScopeLevel::Read,
    }];
    scopes.extend(classes.iter().copied().map(Scope::DataClass));
    Principal::new(user_id(name), Role::Member, PrincipalKind::Pat)
        .with_data_classes(
            [DataClass::Revenue, DataClass::CrmPii]
                .into_iter()
                .collect::<DataClassSet>(),
        )
        .with_scopes(scopes.into_iter().collect::<ScopeSet>())
}

/// A token principal that reads one module only (`tasks`: not the fixture modules).
pub fn scoped_token(name: &str) -> Principal {
    use wrapt_core::principal::{Scope, ScopeLevel, ScopeSet};
    let scopes: ScopeSet = [Scope::Module {
        module: "tasks".parse().unwrap(),
        level: ScopeLevel::Read,
    }]
    .into_iter()
    .collect();
    Principal::new(user_id(name), Role::Member, PrincipalKind::Pat).with_scopes(scopes)
}

pub fn restricted(principals: &[Uuid]) -> Acl {
    Acl {
        visibility: Visibility::Restricted,
        principals: principals.to_vec(),
        data_class: None,
    }
}

pub fn snapshot(acl: &Acl) -> AclSnapshot {
    let base = match acl.visibility {
        Visibility::Org => AclSnapshot::org(),
        Visibility::Restricted => AclSnapshot::restricted(acl.principals.clone()),
    };
    AclSnapshot {
        project_id: None,
        also_projects: Vec::new(),
        shared_projects: Vec::new(),
        contacts: Vec::new(),
        data_class: acl.data_class.map(|c| c.as_str().to_owned()),
        ..base
    }
}

/// The migrated database, the fixture graph writing into the outbox of `events`.
pub struct World {
    pub test: TestDb,
    pub graph: Graph,
    pub events: Events,
    pub registry: Arc<RealtimeRegistry>,
}

pub async fn world() -> World {
    world_in(fixture_registry()).await
}

/// A world whose widgets belong to module `tasks` and its gadgets to module `notes`, so that
/// [`scoped_token`] (scope `tasks:read`) reads the widgets and not the gadgets.
pub async fn scoped_world() -> World {
    world_in(fixture_registry_in("tasks", "notes")).await
}

async fn world_in(registry: GraphRegistry) -> World {
    let test = TestDb::new().await.unwrap();
    {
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
    seed_users(&test).await;
    let events = fixture_events();
    let graph = Graph::with_sink(registry, Arc::new(OutboxSink::new(events.clone())));
    graph
        .sync_registry(test.db(), &user_ctx("alice"))
        .await
        .unwrap();
    let registry = Arc::new(
        RealtimeRegistry::new(
            graph.registry(),
            [
                CollectionSpec::new("widgets", WG),
                CollectionSpec::new("gadgets", GD),
            ],
        )
        .unwrap(),
    );
    World {
        test,
        graph,
        events,
        registry,
    }
}

async fn seed_users(test: &TestDb) {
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
        .map(|(n, _)| format!("{n}@wrapt.example"))
        .collect();
    let handles: Vec<String> = SEEDED.iter().map(|(n, _)| format!("@{n}")).collect();
    let names: Vec<String> = SEEDED
        .iter()
        .map(|(n, _)| format!("Fictional {n}"))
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

impl World {
    pub fn db(&self) -> &Db {
        self.test.db()
    }

    pub async fn widgets_tx(&self) -> Tx {
        Tx::begin(self.db(), WIDGETS_SCHEMA, &user_ctx("alice"))
            .await
            .unwrap()
    }

    pub async fn gadgets_tx(&self) -> Tx {
        Tx::begin(self.db(), GADGETS_SCHEMA, &user_ctx("alice"))
            .await
            .unwrap()
    }

    /// Registers an org-visible widget (no event is emitted).
    pub async fn widget(&self, title: &str) -> (Uuid, HumanKey) {
        self.widget_with(title, Acl::org()).await
    }

    pub async fn widget_with(&self, title: &str, acl: Acl) -> (Uuid, HumanKey) {
        let id = Uuid::now_v7();
        let mut tx = self.widgets_tx().await;
        let key = self
            .graph
            .register_entity(
                &mut tx,
                NewEntity {
                    id,
                    prefix: WG,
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

    /// Registers an org-visible widget that carries the class set `classes` (no event).
    pub async fn widget_classes(&self, title: &str, classes: DataClassSet) -> (Uuid, HumanKey) {
        let id = Uuid::now_v7();
        let mut tx = self.widgets_tx().await;
        let key = self
            .graph
            .register_entity_with_classes(
                &mut tx,
                NewEntity {
                    id,
                    prefix: WG,
                    title: title.to_owned(),
                    chip_state: None,
                    acl: Acl {
                        data_class: classes.iter().next(),
                        ..Acl::org()
                    },
                },
                classes,
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        (id, key)
    }

    /// An org-visible `widgets.widget.updated` whose snapshot carries `classes`, not yet
    /// published.
    pub async fn update_classes(
        &self,
        key: &HumanKey,
        id: Uuid,
        version: i64,
        classes: DataClassSet,
    ) {
        self.emit_snapshot(
            WIDGET_UPDATED,
            key,
            id,
            version,
            snapshot(&Acl::org()).with_classes(classes),
            None,
        )
        .await;
    }

    pub async fn gadget_with(&self, title: &str, acl: Acl) -> (Uuid, HumanKey) {
        let id = Uuid::now_v7();
        let mut tx = self.gadgets_tx().await;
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

    pub async fn gadget(&self, title: &str) -> (Uuid, HumanKey) {
        self.gadget_with(title, Acl::org()).await
    }

    /// Commits a `widgets.*` event about `key` with `acl` (not yet published).
    pub async fn emit(
        &self,
        event_type: &'static str,
        key: &HumanKey,
        id: Uuid,
        version: i64,
        acl: &Acl,
    ) {
        self.emit_keyed(event_type, key, id, version, acl, None)
            .await;
    }

    /// As [`emit`](Self::emit), with the `Idempotency-Key` of the request behind the event.
    pub async fn emit_keyed(
        &self,
        event_type: &'static str,
        key: &HumanKey,
        id: Uuid,
        version: i64,
        acl: &Acl,
        client_key: Option<&str>,
    ) {
        self.emit_snapshot(event_type, key, id, version, snapshot(acl), client_key)
            .await;
    }

    /// As [`emit_keyed`](Self::emit_keyed), with the snapshot given as it is.
    pub async fn emit_snapshot(
        &self,
        event_type: &'static str,
        key: &HumanKey,
        id: Uuid,
        version: i64,
        acl: AclSnapshot,
        client_key: Option<&str>,
    ) {
        let subject = Subject {
            reference: key.to_string().parse::<Ref>().unwrap(),
            id,
            version: Some(wrapt_core::Version::try_from(version).unwrap()),
        };
        let draft = if event_type == WIDGET_UPDATED {
            EventDraft::new(
                event_type,
                subject,
                &WidgetUpdated {
                    changes: json!({"title": {"from": "a", "to": "b"}, "note": {"from": 1, "to": 2}}),
                },
                acl,
            )
        } else {
            EventDraft::new(event_type, subject, &WidgetDeleted {}, acl)
        }
        .unwrap();
        let draft = match client_key {
            Some(k) => draft.client_key(k),
            None => draft,
        };
        let mut tx = self.widgets_tx().await;
        self.events.emit(&mut tx, draft).await.unwrap();
        tx.commit().await.unwrap();
    }

    /// Commits a registry event about `project` (subject `projects:<id>`, an org snapshot as the
    /// registry writes it), not yet published.
    pub async fn emit_project_event(&self, event_type: &'static str, project: Uuid) {
        let subject = Subject {
            reference: Ref::External(
                wrapt_core::refs::ExternalRef::new("projects", &project.to_string()).unwrap(),
            ),
            id: project,
            version: None,
        };
        let draft =
            EventDraft::new(event_type, subject, &WidgetDeleted {}, AclSnapshot::org()).unwrap();
        let mut tx = self.widgets_tx().await;
        self.events.emit(&mut tx, draft).await.unwrap();
        tx.commit().await.unwrap();
    }

    /// Commits `n` org-visible `widgets.widget.updated` events in one transaction, each about
    /// another ref (`WG-<first>` to `WG-<first + n - 1>`; no entity is registered), not yet
    /// published.
    pub async fn update_many(&self, first: u64, n: u64) {
        let mut tx = self.widgets_tx().await;
        for i in first..first + n {
            let subject = Subject {
                reference: format!("WG-{i}").parse::<Ref>().unwrap(),
                id: Uuid::now_v7(),
                version: Some(wrapt_core::Version::try_from(2).unwrap()),
            };
            let draft = EventDraft::new(
                WIDGET_UPDATED,
                subject,
                &WidgetUpdated {
                    changes: json!({"title": {"from": "a", "to": "b"}}),
                },
                AclSnapshot::org(),
            )
            .unwrap();
            self.events.emit(&mut tx, draft).await.unwrap();
        }
        tx.commit().await.unwrap();
    }

    /// Writes `n` published org-visible `widgets.widget.updated` rows (about `WG-<first>` to
    /// `WG-<first + n - 1>`) straight into the outbox with consecutive `feed_seq` values, as
    /// the publisher leaves them: for the volume scenarios, where `emit` and `drain` (a
    /// transaction per event) would take seconds.
    pub async fn publish_many(&self, first: u64, n: u64) {
        self.publish_many_with(
            first,
            n,
            &json!({"changes": {"title": {"from": "a", "to": "b"}}}),
            None,
        )
        .await;
    }

    /// As [`publish_many`](Self::publish_many) with events whose `change` frames are about
    /// 3 KiB each (64 long field names): a few hundred of them fill the socket buffers of a
    /// client that does not read, so that the frames after them wait in the server's queue.
    pub async fn publish_ballast(&self, first: u64, n: u64) {
        self.publish_ballast_in(first, n, None).await;
    }

    /// [`publish_ballast`](Self::publish_ballast) with events stamped in `project`, for a client
    /// that only reaches that project.
    pub async fn publish_ballast_in(&self, first: u64, n: u64, project: Option<Uuid>) {
        let changes: serde_json::Map<String, Value> = (0..64)
            .map(|i| {
                (
                    format!("field_{i:02}_{}", "x".repeat(40)),
                    json!({"from": 1, "to": 2}),
                )
            })
            .collect();
        self.publish_many_with(first, n, &json!({ "changes": changes }), project)
            .await;
    }

    async fn publish_many_with(&self, first: u64, n: u64, payload: &Value, project: Option<Uuid>) {
        let actor = json!({"type": "user", "user_id": user_id("alice").to_string()});
        let mut acl = json!({"visibility": "org", "principals": [], "data_class": null});
        if let Some(project) = project {
            acl["project_id"] = json!(project.to_string());
        }
        sqlx::query(
            "INSERT INTO events.outbox (id, occurred_at, type, schema_version, module, actor, \
             subject_ref, subject_id, subject_version, payload, acl, correlation_id, feed_seq, \
             published_at) \
             SELECT gen_random_uuid(), now(), $1, 1, 'widgets', $2, 'WG-' || i, gen_random_uuid(), \
             2, $5, \
             $6::jsonb, \
             gen_random_uuid(), nextval('events.feed_seq'), now() \
             FROM (SELECT i FROM generate_series($3::bigint, $4::bigint) AS i ORDER BY i) AS rows",
        )
        .bind(WIDGET_UPDATED)
        .bind(actor)
        .bind(i64::try_from(first).unwrap())
        .bind(i64::try_from(first + n - 1).unwrap())
        .bind(payload)
        .bind(acl)
        .execute(self.test.admin())
        .await
        .unwrap();
    }

    /// An org-visible `widgets.widget.updated` of `key`, not yet published.
    pub async fn update(&self, key: &HumanKey, id: Uuid, version: i64) {
        self.emit(WIDGET_UPDATED, key, id, version, &Acl::org())
            .await;
    }

    /// Changes the widget's ACL in the graph (emits `graph.entity.acl_changed`, unpublished).
    pub async fn set_acl(&self, id: Uuid, acl: Acl) {
        let mut tx = self.widgets_tx().await;
        self.graph
            .update_entity(
                &mut tx,
                id,
                EntityMetaPatch {
                    acl: Some(acl),
                    ..EntityMetaPatch::default()
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    /// Links `from` to `to` with the fixture kind (emits `graph.link.created`, unpublished).
    pub async fn link(&self, from: Uuid, to: Uuid) {
        let mut tx = self.widgets_tx().await;
        self.graph
            .link(
                &mut tx,
                wrapt_graph::Access::System,
                wrapt_graph::NewLink {
                    from,
                    to,
                    kind: "fx_blocks".into(),
                    source: wrapt_graph::LinkSource::User,
                    anchor: None,
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    /// Removes the link `from` to `to` (emits `graph.link.deleted`, unpublished).
    pub async fn unlink(&self, from: Uuid, to: Uuid) {
        let mut tx = self.widgets_tx().await;
        let removed = self
            .graph
            .unlink(
                &mut tx,
                wrapt_graph::Access::System,
                wrapt_graph::LinkKey {
                    from,
                    to,
                    kind: "fx_blocks".into(),
                    source: wrapt_graph::LinkSource::User,
                    anchor: None,
                },
            )
            .await
            .unwrap();
        assert!(removed, "the link existed");
        tx.commit().await.unwrap();
    }

    /// Deletes the widget in the graph and commits `widgets.widget.deleted` about it (with the
    /// widget's visibility `acl`; unpublished).
    pub async fn delete_widget(&self, key: &HumanKey, id: Uuid, version: i64, acl: &Acl) {
        let mut tx = self.widgets_tx().await;
        self.graph.delete(&mut tx, id).await.unwrap();
        tx.commit().await.unwrap();
        self.emit(WIDGET_DELETED, key, id, version, acl).await;
    }

    /// Restores the widget in the graph and commits `widgets.widget.restored` about it.
    pub async fn restore_widget(&self, key: &HumanKey, id: Uuid, version: i64, acl: &Acl) {
        let mut tx = self.widgets_tx().await;
        self.graph.restore(&mut tx, id).await.unwrap();
        tx.commit().await.unwrap();
        self.emit(WIDGET_RESTORED, key, id, version, acl).await;
    }

    /// Merges `loser` into `winner` (emits `graph.entity.merged`, unpublished).
    pub async fn merge(&self, loser: Uuid, winner: Uuid) {
        let mut tx = self.widgets_tx().await;
        self.graph.merge(&mut tx, loser, winner).await.unwrap();
        tx.commit().await.unwrap();
    }

    /// Publishes every unpublished outbox row (assigning `feed_seq`).
    pub async fn publish(&self) {
        wrapt_testkit::events::drain(&self.events, self.db())
            .await
            .unwrap();
    }

    /// Runs the real publisher until nothing is left to publish, without the consumers that
    /// [`publish`](Self::publish) (`drain`) also runs over every event since the start.
    pub async fn publish_feed(&self) {
        let cx = Ctx::system("realtime.test", Arc::new(wrapt_core::time::SystemClock));
        let publisher = self.events.publisher(self.db().clone(), cx);
        loop {
            let batch = publisher.publish_batch().await.unwrap();
            if batch.published == 0 {
                return;
            }
        }
    }

    /// The published `feed_seq` values, ascending.
    pub async fn feed_seqs(&self) -> Vec<i64> {
        sqlx::query_scalar(
            "SELECT feed_seq FROM events.outbox WHERE feed_seq IS NOT NULL ORDER BY feed_seq",
        )
        .fetch_all(self.test.admin())
        .await
        .unwrap()
    }

    pub async fn head(&self) -> u64 {
        u64::try_from(self.feed_seqs().await.last().copied().unwrap_or(0)).unwrap()
    }

    /// Deletes a published row (retention standing in for a long transaction's event).
    pub async fn delete_row(&self, feed_seq: i64) {
        sqlx::query("DELETE FROM events.outbox WHERE feed_seq = $1")
            .bind(feed_seq)
            .execute(self.test.admin())
            .await
            .unwrap();
    }

    /// Consumes one `feed_seq` value, as a rolled-back publisher batch does.
    pub async fn burn_sequence_value(&self) {
        sqlx::query("SELECT nextval('events.feed_seq')")
            .execute(self.test.admin())
            .await
            .unwrap();
    }
}

/// The hub, tailer and replayer over a [`World`], with a handle to stop them.
pub struct Stack {
    pub world: Arc<World>,
    pub hub: Arc<WsHub>,
    pub tailer: FeedTailer,
    pub replayer: Replayer,
    pub config: RealtimeConfig,
    stop: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

/// A configuration with small timings for the tests.
pub fn test_config() -> RealtimeConfig {
    let mut c = RealtimeConfig::default();
    c.timings.poll_interval = Duration::from_millis(100);
    c
}

impl Stack {
    /// Starts the tailer (with the listener) and waits until it is ready.
    pub async fn start(world: &Arc<World>, config: RealtimeConfig) -> Self {
        Self::start_with(world, config, false).await
    }

    /// As [`start`](Self::start); `polling_only` turns the `FeedListener` off, so the tailer
    /// reads only when it polls or is woken by hand.
    pub async fn start_with(
        world: &Arc<World>,
        config: RealtimeConfig,
        polling_only: bool,
    ) -> Self {
        Self::start_clocked(world, config, polling_only, manual_clock()).await
    }

    /// As [`start_with`](Self::start_with), with the tailer and the replayer reading `clock`.
    pub async fn start_clocked(
        world: &Arc<World>,
        config: RealtimeConfig,
        polling_only: bool,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let hub = Arc::new(WsHub::new(
            Arc::clone(&world.registry),
            config.hub_config(),
            0,
        ));
        let mut tailer = FeedTailer::new(
            world.db().clone(),
            Arc::clone(&hub),
            &config,
            Arc::clone(&clock),
        );
        if polling_only {
            tailer = tailer.polling_only();
        }
        let replayer = Replayer::new(
            world.db().clone(),
            Arc::clone(&hub),
            tailer.ring(),
            &config,
            clock,
        );
        let (stop, mut rx) = watch::channel(false);
        let task = tailer.spawn(async move {
            let _ = rx.wait_for(|v| *v).await;
        });
        tokio::time::timeout(CAP, tailer.wait_ready())
            .await
            .expect("the tailer becomes ready");
        Self {
            world: Arc::clone(world),
            hub,
            tailer,
            replayer,
            config,
            stop,
            task: Some(task),
        }
    }

    /// Waits until the hub's position reaches the world's head.
    pub async fn caught_up(&self) {
        let head = self.world.head().await;
        self.wait_position(head).await;
    }

    pub async fn wait_position(&self, position: u64) {
        eventually(|| async { self.hub.position() >= position }).await;
    }

    /// Stops the tailer and waits for its task.
    pub async fn stop(mut self) {
        let _ = self.stop.send(true);
        if let Some(task) = self.task.take() {
            tokio::time::timeout(CAP, task)
                .await
                .expect("the tailer stops")
                .unwrap();
        }
    }
}

impl Drop for Stack {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

/// Polls `condition` until it holds; panics after [`CAP`].
pub async fn eventually<F, Fut>(mut condition: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let start = tokio::time::Instant::now();
    loop {
        if condition().await {
            return;
        }
        assert!(start.elapsed() < CAP, "the condition did not hold in time");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// One connection of a test: its handle, its subscriptions and the position it registered at.
pub struct Client {
    pub handle: ConnHandle,
    pub subs: Vec<(SubId, Topic)>,
    pub p: u64,
}

impl Client {
    pub fn id(&self) -> ConnId {
        self.handle.id()
    }

    /// The frames queued so far, as compact descriptions.
    pub fn frames(&self) -> Vec<String> {
        self.handle
            .drain()
            .iter()
            .map(|f| describe(&serde_json::from_str(f.text()).unwrap()))
            .collect()
    }
}

impl Stack {
    /// Connects `principal`, registers `subs` (`(id, topic text)`) in holding mode and returns
    /// the client; nothing is replayed or released yet.
    pub fn hello(&self, principal: Principal, subs: &[(&str, &str)]) -> Client {
        let handle = self.hub.connect(Arc::new(principal));
        let subs: Vec<(SubId, Topic)> = subs
            .iter()
            .map(|(id, topic)| ((*id).to_owned(), Topic::parse(topic).unwrap()))
            .collect();
        let p = self.hub.register_hello(handle.id(), subs.clone()).unwrap();
        Client { handle, subs, p }
    }

    /// Replays for `resume` and releases the connection into live mode.
    pub async fn resume(
        &self,
        client: &Client,
        resume: Option<u64>,
    ) -> Result<ReplayOutcome, ReplayError> {
        self.replayer
            .finish_hello(client.id(), &client.subs, client.p, resume)
            .await
    }

    /// `hello` and `resume` in one step.
    pub async fn connect(
        &self,
        principal: Principal,
        subs: &[(&str, &str)],
        resume: Option<u64>,
    ) -> (Client, ReplayOutcome) {
        let client = self.hello(principal, subs);
        let outcome = self.resume(&client, resume).await.unwrap();
        (client, outcome)
    }
}

/// `change:<ref>:<feed_seq>:<subs>`, `resync:<reason>` or `resync:<reason>:<subs>`, else the
/// frame's `t`.
pub fn describe(frame: &Value) -> String {
    let subs = |v: &Value| -> String {
        v.as_array()
            .map(|a| {
                a.iter()
                    .map(|s| s.as_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
                    .join("+")
            })
            .unwrap_or_default()
    };
    match frame["t"].as_str().unwrap() {
        "change" => format!(
            "change:{}:{}:{}",
            frame["ref"].as_str().unwrap(),
            frame["feed_seq"],
            subs(&frame["subs"])
        ),
        "resync" => {
            let reason = frame["reason"].as_str().unwrap();
            if frame.get("subs").is_some_and(|s| !s.is_null()) {
                format!("resync:{reason}:{}", subs(&frame["subs"]))
            } else {
                format!("resync:{reason}")
            }
        }
        other => other.to_owned(),
    }
}

/// The `feed_seq`s of the `change` frames in `frames` (as [`Client::frames`] describes them).
pub fn change_seqs(frames: &[String]) -> Vec<u64> {
    frames
        .iter()
        .filter(|f| f.starts_with("change:"))
        .map(|f| f.split(':').nth(2).unwrap().parse().unwrap())
        .collect()
}

// ---- a real server and a real client ------------------------------------------------------------

pub mod server {
    //! A [`Realtime`] served on `127.0.0.1:0` by `axum::serve`, a scripted authenticator, and a
    //! `tokio-tungstenite` client that builds the upgrade request header by header (T15–T18,
    //! and the end-to-end scenarios).

    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::time::Duration;

    use futures_util::{SinkExt, StreamExt};
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use serde_json::{Value, json};
    use tokio::net::TcpStream;
    use tokio::sync::watch;
    use tokio::task::JoinHandle;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::protocol::Message;
    use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
    use uuid::Uuid;
    use wrapt_core::auth::{
        AuthError, AuthFuture, Authenticated, Authenticator, Authorization, Credentials,
    };
    use wrapt_core::principal::Principal;
    use wrapt_core::time::Clock;
    use wrapt_realtime::{
        Broadcaster, CollectionSpec, LocalBroadcaster, Realtime, RealtimeConfig, WS_PATH,
    };
    use wrapt_testkit::manual_clock;

    use super::{CAP, GD, WG, World, describe, member};

    /// The app origin of [`super::test_config`].
    pub const APP_ORIGIN: &str = "http://localhost:5173";

    /// A caller as the authenticator returns it.
    pub fn authenticated(principal: Principal) -> Authenticated {
        authenticated_fp(principal, "fp-1")
    }

    /// A caller with this access fingerprint (a new one makes a connection re-authorize).
    pub fn authenticated_fp(principal: Principal, fingerprint: &str) -> Authenticated {
        Authenticated {
            principal: Arc::new(principal),
            credential_id: Uuid::now_v7(),
            access_fingerprint: fingerprint.to_owned(),
            csrf_token: None,
        }
    }

    /// What a test changes about the server it starts.
    #[derive(Default)]
    pub struct Options {
        /// The listener's `SO_SNDBUF` (inherited by accepted sockets): a small one makes the
        /// server's writer block as soon as the client stops reading.
        pub send_buffer: Option<u32>,
        /// Another broadcaster than a [`LocalBroadcaster`] (for example a `PgBroadcaster`).
        pub broadcaster: Option<Arc<dyn Broadcaster>>,
        /// Serves `project:<slug>` topics through this resolver.
        pub projects: Option<Arc<dyn wrapt_realtime::ProjectTopics>>,
    }

    /// A bound listener on `127.0.0.1:0`, with the send buffer of `options` if any.
    fn bind(send_buffer: Option<u32>) -> tokio::net::TcpListener {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        if let Some(size) = send_buffer {
            socket.set_send_buffer_size(size).unwrap();
        }
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        socket.listen(128).unwrap()
    }

    /// An authenticator that maps session cookie values and bearer tokens to callers, can be
    /// switched to `Unavailable`, and records what it was asked.
    #[derive(Debug, Default)]
    pub struct ScriptedAuthenticator {
        sessions: Mutex<HashMap<String, Authenticated>>,
        tokens: Mutex<HashMap<String, Authenticated>>,
        unavailable: AtomicBool,
        calls: AtomicUsize,
        last: Mutex<Option<Credentials>>,
    }

    impl ScriptedAuthenticator {
        /// Maps a session cookie value to a caller.
        pub fn set_session(&self, value: &str, who: Authenticated) {
            self.sessions.lock().unwrap().insert(value.to_owned(), who);
        }

        /// Forgets a session cookie value (a revoked session).
        pub fn revoke_session(&self, value: &str) {
            self.sessions.lock().unwrap().remove(value);
        }

        /// Maps a bearer token to a caller.
        pub fn set_token(&self, value: &str, who: Authenticated) {
            self.tokens.lock().unwrap().insert(value.to_owned(), who);
        }

        /// Makes every call answer `Unavailable` (or stop doing so).
        pub fn set_unavailable(&self, unavailable: bool) {
            self.unavailable.store(unavailable, Ordering::SeqCst);
        }

        /// How many times the authenticator was called.
        pub fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        /// The credentials of the most recent call.
        pub fn last_credentials(&self) -> Option<Credentials> {
            self.last.lock().unwrap().clone()
        }

        fn resolve(&self, credentials: &Credentials) -> Result<Authenticated, AuthError> {
            if self.unavailable.load(Ordering::SeqCst) {
                return Err(AuthError::Unavailable);
            }
            if let Some(who) = credentials
                .session
                .as_ref()
                .and_then(|id| self.sessions.lock().unwrap().get(id).cloned())
            {
                return Ok(who);
            }
            match &credentials.authorization {
                Some(Authorization::Bearer(token)) => self
                    .tokens
                    .lock()
                    .unwrap()
                    .get(token)
                    .cloned()
                    .ok_or(AuthError::Unauthenticated),
                _ => Err(AuthError::Unauthenticated),
            }
        }
    }

    impl Authenticator for ScriptedAuthenticator {
        fn authenticate<'a>(&'a self, credentials: &'a Credentials) -> AuthFuture<'a> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.last.lock().unwrap() = Some(credentials.clone());
            let result = self.resolve(credentials);
            Box::pin(async move { result })
        }
    }

    /// An authenticator that knows `sess-<name>` cookies and `pat-<name>` bearer tokens of
    /// the seeded users.
    pub fn scripted_authenticator() -> ScriptedAuthenticator {
        let auth = ScriptedAuthenticator::default();
        for name in ["alice", "bob", "carol", "dave"] {
            auth.set_session(&format!("sess-{name}"), authenticated(member(name)));
            auth.set_token(&format!("pat-{name}"), authenticated(member(name)));
        }
        auth
    }

    /// A [`Realtime`] over a [`World`], served over TCP.
    pub struct Server {
        pub world: Arc<World>,
        pub realtime: Realtime,
        pub auth: Arc<ScriptedAuthenticator>,
        pub broadcaster: Arc<dyn Broadcaster>,
        pub addr: SocketAddr,
        stop: watch::Sender<bool>,
        spawned: Option<JoinHandle<()>>,
        tasks: Vec<JoinHandle<()>>,
    }

    impl Server {
        /// Builds and serves the router without starting the tasks: not ready yet.
        pub async fn build(world: &Arc<World>, config: RealtimeConfig) -> Self {
            Self::build_with(world, config, |listener, router, _| {
                Box::pin(async move {
                    axum::serve(
                        listener,
                        router.into_make_service_with_connect_info::<SocketAddr>(),
                    )
                    .await
                    .unwrap();
                })
            })
            .await
        }

        /// As [`build`](Self::build), serving the router the way `serve` says (for example
        /// inside `wrapt_http::layers::apply`).
        pub async fn build_with(
            world: &Arc<World>,
            config: RealtimeConfig,
            serve: impl FnOnce(
                tokio::net::TcpListener,
                axum::Router,
                Arc<ScriptedAuthenticator>,
            ) -> futures_util::future::BoxFuture<'static, ()>,
        ) -> Self {
            Self::build_full(world, config, Options::default(), serve).await
        }

        /// As [`build_with`](Self::build_with), with `options`.
        pub async fn build_full(
            world: &Arc<World>,
            config: RealtimeConfig,
            options: Options,
            serve: impl FnOnce(
                tokio::net::TcpListener,
                axum::Router,
                Arc<ScriptedAuthenticator>,
            ) -> futures_util::future::BoxFuture<'static, ()>,
        ) -> Self {
            let auth = Arc::new(scripted_authenticator());
            let broadcaster: Arc<dyn Broadcaster> = options
                .broadcaster
                .unwrap_or_else(|| Arc::new(LocalBroadcaster::new(1024)));
            let clock: Arc<dyn Clock> = manual_clock();
            let mut builder = Realtime::builder(config)
                .collection(CollectionSpec::new("widgets", WG))
                .collection(CollectionSpec::new("gadgets", GD));
            if let Some(projects) = options.projects {
                builder = builder.projects(projects);
            }
            let realtime = builder
                .build(
                    world.db().clone(),
                    world.graph.clone(),
                    auth.clone(),
                    Arc::clone(&broadcaster),
                    clock,
                )
                .expect("the realtime handle builds");
            let listener = bind(options.send_buffer);
            let addr = listener.local_addr().unwrap();
            let serve = tokio::spawn(serve(listener, realtime.router(), auth.clone()));
            let (stop, _) = watch::channel(false);
            Self {
                world: Arc::clone(world),
                realtime,
                auth,
                broadcaster,
                addr,
                stop,
                spawned: None,
                tasks: vec![serve],
            }
        }

        /// Starts the tasks and waits until the tailer is ready.
        pub async fn spawn(&mut self) {
            let mut rx = self.stop.subscribe();
            let handle = self.realtime.spawn(async move {
                let _ = rx.wait_for(|v| *v).await;
            });
            self.spawned = Some(handle);
            tokio::time::timeout(CAP, self.realtime.wait_ready())
                .await
                .expect("the tailer becomes ready");
        }

        /// [`build`](Self::build) and [`spawn`](Self::spawn).
        pub async fn start(world: &Arc<World>, config: RealtimeConfig) -> Self {
            Self::start_with(world, config, Options::default()).await
        }

        /// As [`start`](Self::start), with `options`.
        pub async fn start_with(
            world: &Arc<World>,
            config: RealtimeConfig,
            options: Options,
        ) -> Self {
            let mut server = Self::build_full(world, config, options, |listener, router, _| {
                Box::pin(async move {
                    axum::serve(
                        listener,
                        router.into_make_service_with_connect_info::<SocketAddr>(),
                    )
                    .await
                    .unwrap();
                })
            })
            .await;
            server.spawn().await;
            server
        }

        /// As [`start`](Self::start), with a small send buffer: a client that stops reading
        /// (see [`Ws::connect_slow`]) blocks the server's writer after a few kilobytes, so the
        /// frames after that wait in the connection's queue.
        pub async fn start_slow(world: &Arc<World>, config: RealtimeConfig) -> Self {
            Self::start_with(
                world,
                config,
                Options {
                    send_buffer: Some(SMALL_BUFFER),
                    ..Options::default()
                },
            )
            .await
        }

        /// A slow client of `name` with `subs` whose writer is blocked and whose queue holds
        /// more than half of its limit when this returns: the state in which entity frames of
        /// one ref coalesce and later frames wait. The server needs [`stall_config`] and
        /// [`Server::start_slow`]; the ballast is `BALLAST` events about `WG-1000` and up.
        pub async fn stalled(&self, name: &str, subs: &[(&str, &str)]) -> Ws {
            self.stalled_in(name, subs, None).await
        }

        /// [`stalled`](Self::stalled) with the ballast stamped in `project`, for a client that
        /// reaches that project only (an unstamped event is invisible to it).
        pub async fn stalled_in(
            &self,
            name: &str,
            subs: &[(&str, &str)],
            project: Option<Uuid>,
        ) -> Ws {
            let mut ws = self.slow_session(name).await;
            ws.hello(subs, None).await;
            ws.welcome_seq().await;
            self.world.publish_ballast_in(1_000, BALLAST, project).await;
            self.caught_up().await;
            // the writer takes what fits in the socket buffers, then waits
            tokio::time::sleep(Duration::from_millis(100)).await;
            ws
        }

        /// Waits until the hub has dispatched every published event.
        pub async fn caught_up(&self) {
            let head = self.world.head().await;
            super::eventually(|| async { self.realtime.hub().position() >= head }).await;
        }

        /// Publishes every unpublished event (the real publisher, [`World::publish_feed`]) and
        /// waits until the hub has dispatched them.
        pub async fn publish(&self) {
            self.world.publish_feed().await;
            self.caught_up().await;
        }

        /// Stops the tasks and waits for them (a database dropped while the tailer's
        /// connections are open takes a minute to go away, so every test ends with this).
        pub async fn stop(mut self) {
            let _ = self.stop.send(true);
            if let Some(handle) = self.spawned.take() {
                tokio::time::timeout(CAP, handle)
                    .await
                    .expect("the spawned tasks stop")
                    .unwrap();
            }
            for task in &self.tasks {
                task.abort();
            }
        }

        /// Waits for the handle `realtime.spawn` returned to complete.
        pub async fn wait_spawned_done(&mut self) {
            let handle = self.spawned.take().expect("spawned");
            tokio::time::timeout(CAP, handle)
                .await
                .expect("the spawned tasks stop")
                .unwrap();
        }

        /// Ends `realtime.spawn`'s tasks through the shutdown future the server passed.
        pub fn shutdown(&self) {
            let _ = self.stop.send(true);
        }

        /// Connects with an `Origin` and a cookie or bearer token (each optional).
        pub async fn connect(
            &self,
            origin: Option<&str>,
            cookie: Option<&str>,
            bearer: Option<&str>,
        ) -> Result<Ws, tokio_tungstenite::tungstenite::Error> {
            let mut headers = Vec::new();
            if let Some(o) = origin {
                headers.push(("Origin".to_owned(), o.to_owned()));
            }
            if let Some(c) = cookie {
                headers.push((
                    "Cookie".to_owned(),
                    format!("{}={c}", self.realtime.config().session_cookie),
                ));
            }
            if let Some(b) = bearer {
                headers.push(("Authorization".to_owned(), format!("Bearer {b}")));
            }
            Ws::connect(self.addr, &headers).await
        }

        /// A connected session of `name` (cookie and the app origin).
        pub async fn session(&self, name: &str) -> Ws {
            self.connect(Some(APP_ORIGIN), Some(&format!("sess-{name}")), None)
                .await
                .expect("the upgrade succeeds")
        }

        /// As [`session`](Self::session), with a small receive buffer ([`Ws::connect_slow`]).
        pub async fn slow_session(&self, name: &str) -> Ws {
            Ws::connect_slow(
                self.addr,
                &[
                    ("Origin".to_owned(), APP_ORIGIN.to_owned()),
                    (
                        "Cookie".to_owned(),
                        format!("{}=sess-{name}", self.realtime.config().session_cookie),
                    ),
                ],
            )
            .await
            .expect("the upgrade succeeds")
        }

        /// A connected session of `name` that has said `hello` with `subs` (resuming from
        /// `resume`) and read the `welcome` and what the server sent with it: the frames up to
        /// the `pong` of a `ping`, described by [`wire`].
        pub async fn open(
            &self,
            name: &str,
            subs: &[(&str, &str)],
            resume: Option<u64>,
        ) -> (Ws, Vec<String>) {
            let mut ws = self.session(name).await;
            ws.hello(subs, resume).await;
            let frames = ws.sync().await;
            (ws, frames)
        }
    }

    /// The ballast of [`Server::stalled`]: frames of about 3 KiB, enough to fill the socket
    /// buffers and leave more than half of a queue of [`STALL_QUEUE`] frames waiting.
    pub const BALLAST: u64 = 450;
    /// The queue size of [`stall_config`].
    pub const STALL_QUEUE: usize = 500;

    /// A configuration for a stalled client: a queue of [`STALL_QUEUE`] frames that the
    /// ballast fills above half (and bytes enough not to matter).
    pub fn stall_config() -> RealtimeConfig {
        let mut config = super::test_config();
        config.limits.queue_frames = STALL_QUEUE;
        config.limits.queue_bytes = 64 << 20;
        config
    }

    /// The frames that are not ballast, as [`wire`] describes them.
    pub fn after_ballast(frames: &[Value]) -> Vec<String> {
        frames
            .iter()
            .filter(|f| {
                !(f["t"] == "change"
                    && f["ref"].as_str().is_some_and(|r| {
                        r.strip_prefix("WG-")
                            .and_then(|n| n.parse::<u64>().ok())
                            .is_some_and(|n| n >= 1_000)
                    }))
            })
            .map(wire)
            .collect()
    }

    /// The socket buffer size of slow clients and of [`Server::start_slow`].
    pub const SMALL_BUFFER: u32 = 4096;

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.stop.send(true);
            for task in self.tasks.iter().chain(self.spawned.iter()) {
                task.abort();
            }
        }
    }

    /// One client socket.
    pub struct Ws {
        pub stream: WebSocketStream<MaybeTlsStream<TcpStream>>,
        pub response: tokio_tungstenite::tungstenite::http::Response<Option<Vec<u8>>>,
    }

    /// [`describe`], plus `welcome:<feed_seq>`, `error:<sub>:<code>` and
    /// `notify:<sub>:<kind>[:<ref>]`.
    pub fn wire(frame: &Value) -> String {
        match frame["t"].as_str().unwrap() {
            "welcome" => format!("welcome:{}", frame["feed_seq"]),
            "error" => format!(
                "error:{}:{}",
                frame["sub"].as_str().unwrap_or("-"),
                frame["code"].as_str().unwrap()
            ),
            "notify" => {
                let mut text = format!(
                    "notify:{}:{}",
                    frame["sub"].as_str().unwrap(),
                    frame["kind"].as_str().unwrap()
                );
                if let Some(reference) = frame["ref"].as_str() {
                    text.push(':');
                    text.push_str(reference);
                }
                text
            }
            _ => describe(frame),
        }
    }

    /// The `feed_seq` of a `change` description (`change:<ref>:<seq>:<subs>`).
    pub fn seq_of(description: &str) -> u64 {
        description.split(':').nth(2).unwrap().parse().unwrap()
    }

    /// What ended a read.
    #[derive(Debug, PartialEq, Eq)]
    pub enum End {
        /// A close frame with this code and reason.
        Closed(u16, String),
        /// The socket ended with no close frame.
        Gone,
    }

    impl Ws {
        /// Opens `ws://addr/api/v1/ws` with the given headers.
        pub async fn connect(
            addr: SocketAddr,
            headers: &[(String, String)],
        ) -> Result<Self, tokio_tungstenite::tungstenite::Error> {
            let mut request = format!("ws://{addr}{WS_PATH}").into_client_request()?;
            for (name, value) in headers {
                request.headers_mut().append(
                    tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(name.as_bytes())
                        .unwrap(),
                    value.parse().unwrap(),
                );
            }
            let (stream, response) = tokio_tungstenite::connect_async(request).await?;
            Ok(Self { stream, response })
        }

        /// As [`connect`](Self::connect) with a small receive buffer, for a client that will stop
        /// reading while the server keeps writing.
        pub async fn connect_slow(
            addr: SocketAddr,
            headers: &[(String, String)],
        ) -> Result<Self, tokio_tungstenite::tungstenite::Error> {
            let mut request = format!("ws://{addr}{WS_PATH}").into_client_request()?;
            for (name, value) in headers {
                request.headers_mut().append(
                    tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(name.as_bytes())
                        .unwrap(),
                    value.parse().unwrap(),
                );
            }
            let socket = tokio::net::TcpSocket::new_v4().unwrap();
            socket.set_recv_buffer_size(SMALL_BUFFER).unwrap();
            let tcp = socket.connect(addr).await.unwrap();
            let (stream, response) =
                tokio_tungstenite::client_async(request, MaybeTlsStream::Plain(tcp)).await?;
            Ok(Self { stream, response })
        }

        /// Sends a JSON text frame.
        pub async fn send(&mut self, frame: Value) {
            self.send_text(frame.to_string()).await;
        }

        /// Sends a text message as it is.
        pub async fn send_text(&mut self, text: String) {
            self.stream.send(Message::Text(text.into())).await.unwrap();
        }

        /// `hello` with these subscriptions (`(id, topic)`), optionally resuming.
        pub async fn hello(&mut self, subs: &[(&str, &str)], resume: Option<u64>) {
            let subs: Vec<Value> = subs
                .iter()
                .map(|(id, topic)| json!({"id": id, "topic": topic}))
                .collect();
            let mut frame = json!({"t": "hello", "client": "test/1", "subs": subs});
            if let Some(from) = resume {
                frame["resume"] = json!({"feed_seq": from});
            }
            self.send(frame).await;
        }

        /// The next text frame as JSON; `Err(End)` when the socket closes first. Pings and pongs
        /// are skipped.
        pub async fn next_frame(&mut self) -> Result<Value, End> {
            let next = tokio::time::timeout(CAP, async {
                loop {
                    match self.stream.next().await {
                        Some(Ok(Message::Text(text))) => {
                            return Ok(serde_json::from_str(text.as_str()).unwrap());
                        }
                        Some(Ok(Message::Close(frame))) => {
                            return Err(frame.map_or(End::Gone, |f| {
                                End::Closed(u16::from(f.code), f.reason.to_string())
                            }));
                        }
                        Some(Ok(_)) => {}
                        Some(Err(_)) | None => return Err(End::Gone),
                    }
                }
            })
            .await;
            next.expect("a frame or a close arrives in time")
        }

        /// Reads until the socket ends and returns how.
        pub async fn expect_end(&mut self) -> End {
            loop {
                match self.next_frame().await {
                    Ok(_) => {}
                    Err(end) => return end,
                }
            }
        }

        /// `hello` with no subscriptions, then the `welcome` frame.
        pub async fn handshake(&mut self) -> Value {
            self.hello(&[], None).await;
            let welcome = self.next_frame().await.expect("a welcome");
            assert_eq!(welcome["t"], "welcome", "{welcome}");
            welcome
        }

        /// Sends a `ping` and reads until its `pong`: returns the frames before it, described
        /// by [`wire`]. The server answers in order, so everything it had queued for this
        /// connection when it handled the `ping` is among them.
        pub async fn sync(&mut self) -> Vec<String> {
            self.sync_values().await.iter().map(wire).collect()
        }

        /// As [`sync`](Self::sync), the frames themselves.
        pub async fn sync_values(&mut self) -> Vec<Value> {
            self.send(json!({"t": "ping"})).await;
            let mut frames = Vec::new();
            loop {
                let frame = self.next_frame().await.expect("a frame before the pong");
                if frame["t"] == "pong" {
                    return frames;
                }
                frames.push(frame);
            }
        }

        /// Reads the `welcome` that answers a `hello` and returns its `feed_seq`.
        pub async fn welcome_seq(&mut self) -> u64 {
            let welcome = self.next_frame().await.expect("a welcome");
            assert_eq!(welcome["t"], "welcome", "{welcome}");
            welcome["feed_seq"].as_u64().unwrap()
        }

        /// Reads frames until one equals `wanted` (as [`wire`] describes it); returns the
        /// frames before it.
        pub async fn until(&mut self, wanted: &str) -> Vec<String> {
            let mut frames = Vec::new();
            loop {
                let frame = self.next_frame().await.expect("the wanted frame");
                let text = wire(&frame);
                if text == wanted {
                    return frames;
                }
                frames.push(text);
            }
        }

        /// Waits at most `wait` for a frame; `None` when none arrives.
        pub async fn try_frame(&mut self, wait: Duration) -> Option<Value> {
            tokio::time::timeout(wait, self.next_frame())
                .await
                .ok()?
                .ok()
        }
    }
}
