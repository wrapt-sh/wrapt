//! Shared test support: a migrated database, fictional users, and owner entities registered in
//! the graph under the real module names `tasks` (the `fx_widgets` schema, prefix `WG`) and
//! `notes` (`fx_gadgets`, prefix `GD`). Module implementations are never used (arch-check forbids a
//! service impl depending on a module impl).

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use sqlx::{AssertSqlSafe, Executor};
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::actor::Actor;
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, PolicyKey, PolicyMode, Principal, PrincipalKind, Role, Scope, ScopeSet,
    WritePolicies,
};
use wrapt_core::refs::{KeyRef, Prefix, Ref, keyseq};
use wrapt_core::time::{Clock, ManualClock};
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{Schema, Tx};
use wrapt_files_api::{
    AttachmentAction, AttachmentPolicies, AttachmentPolicy, Owner, PolicyDenial, Purpose,
    UploadFacts,
};
use wrapt_graph::{Acl, EntityMetaPatch, Graph, GraphRegistry, ModuleGraph, NewEntity, PrefixSpec};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_testkit::TestDb;

pub mod http;
pub mod media;
pub mod service;
pub mod spec;
pub mod sweeper;

pub const TASKS_SCHEMA: Schema = Schema::new("fx_widgets");
pub const NOTES_SCHEMA: Schema = Schema::new("fx_gadgets");
pub const WG: Prefix = Prefix::new("WG");
pub const GD: Prefix = Prefix::new("GD");

/// The owner module of an entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mod {
    Tasks,
    Notes,
}

impl Mod {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Tasks => "tasks",
            Self::Notes => "notes",
        }
    }

    const fn schema(self) -> Schema {
        match self {
            Self::Tasks => TASKS_SCHEMA,
            Self::Notes => NOTES_SCHEMA,
        }
    }

    const fn prefix(self) -> Prefix {
        match self {
            Self::Tasks => WG,
            Self::Notes => GD,
        }
    }
}

/// The fictional users: number, handle, role.
pub const USERS: [(u128, &str, Role); 6] = [
    (1, "alice", Role::Member),
    (2, "bob", Role::Member),
    (3, "carol", Role::Member),
    (4, "dave", Role::Member),
    (5, "gwen", Role::Guest),
    (6, "root", Role::Admin),
];

pub const ALICE: u128 = 1;
pub const BOB: u128 = 2;
pub const CAROL: u128 = 3;
pub const DAVE: u128 = 4;
pub const GWEN: u128 = 5;
pub const ROOT: u128 = 6;

pub fn user(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(
        0x0192_0000_0000_7000_8000_0000_0000_0000 + n,
    ))
}

pub fn role_of(n: u128) -> Role {
    USERS.iter().find(|u| u.0 == n).unwrap().2
}

/// A browser-session principal of user `n` with the user's own role.
pub fn session(n: u128) -> Principal {
    Principal::new(user(n), role_of(n), PrincipalKind::Session)
}

/// A PAT of user `n` with the given scopes (`"tasks:read"`).
pub fn pat(n: u128, scopes: &[&str]) -> Principal {
    let set: ScopeSet = scopes.iter().map(|s| s.parse::<Scope>().unwrap()).collect();
    Principal::new(user(n), role_of(n), PrincipalKind::Pat).with_scopes(set)
}

/// An agent of user `n` whose write policy for every scope is `mode`, granted `scopes`.
pub fn agent(n: u128, scopes: &[&str], mode: PolicyMode, clock: &ManualClock) -> Principal {
    let set: ScopeSet = scopes.iter().map(|s| s.parse::<Scope>().unwrap()).collect();
    let expires = Timestamp::from_jiff(
        clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_hours(24))
            .unwrap(),
    );
    let subject: Ref = "TH-1".parse().unwrap();
    let scope = AgentScope::new(GrantId::new(), subject, expires)
        .with_policies(WritePolicies::new().with(PolicyKey::Any, mode));
    Principal::new(user(n), role_of(n), PrincipalKind::Agent)
        .with_scopes(set)
        .with_agent(scope)
}

pub fn ctx(principal: Principal, clock: Arc<ManualClock>) -> Ctx {
    let actor = Actor::User {
        user_id: principal.user_id,
    };
    let clock: Arc<dyn Clock> = clock;
    Ctx::builder(actor, principal, clock).build().unwrap()
}

/// The fictional owners' graph registrations.
pub fn registry() -> GraphRegistry {
    GraphRegistry::builder()
        .module(ModuleGraph {
            schema: TASKS_SCHEMA,
            module: "tasks",
            prefixes: &[PrefixSpec {
                prefix: WG,
                module: "tasks",
                entity_type: "task",
                children: &[],
                autodetect: true,
                route: "/tasks/{key}",
                previous_owner: None,
            }],
            namespaces: &[],
            link_kinds: &[],
        })
        .module(ModuleGraph {
            schema: NOTES_SCHEMA,
            module: "notes",
            prefixes: &[PrefixSpec {
                prefix: GD,
                module: "notes",
                entity_type: "page",
                children: &[],
                autodetect: true,
                route: "/notes/{key}",
                previous_owner: None,
            }],
            namespaces: &[],
            link_kinds: &[],
        })
        .build()
        .unwrap()
}

/// A registered owner entity.
#[derive(Debug, Clone)]
pub struct Entity {
    pub id: Uuid,
    pub reference: Ref,
    pub module: Mod,
}

/// A migrated database with the graph, the owner key sequences and the seeded users.
pub struct Env {
    pub test: TestDb,
    pub graph: Graph,
    pub clock: Arc<ManualClock>,
}

impl Env {
    pub async fn new() -> Self {
        let test = TestDb::new().await.unwrap();
        create_sequences(&test).await;
        seed_users(&test).await;
        let graph = Graph::new(registry());
        let clock = wrapt_testkit::manual_clock();
        let env = Self { test, graph, clock };
        env.graph
            .sync_registry(env.test.db(), &env.ctx_of(ALICE))
            .await
            .unwrap();
        env
    }

    pub fn db(&self) -> &wrapt_db::Db {
        self.test.db()
    }

    pub fn ctx_of(&self, n: u128) -> Ctx {
        ctx(session(n), self.clock.clone())
    }

    pub fn ctx(&self, principal: Principal) -> Ctx {
        ctx(principal, self.clock.clone())
    }

    /// Registers an owner entity of `module` with `acl`, as alice.
    pub async fn owner(&self, module: Mod, title: &str, acl: Acl) -> Entity {
        let cx = self.ctx_of(ALICE);
        let id = Uuid::now_v7();
        let mut tx = Tx::begin(self.db(), module.schema(), &cx).await.unwrap();
        let key = self
            .graph
            .register_entity(
                &mut tx,
                NewEntity {
                    id,
                    prefix: module.prefix(),
                    title: title.to_owned(),
                    chip_state: None,
                    acl,
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        Entity {
            id,
            reference: Ref::Key(KeyRef {
                key,
                child: None,
                anchor: None,
            }),
            module,
        }
    }

    /// An org-visible owner.
    pub async fn org_owner(&self, module: Mod) -> Entity {
        self.owner(module, "Fictional owner", Acl::org()).await
    }

    /// A restricted owner readable by `members` (user numbers).
    pub async fn restricted_owner(&self, module: Mod, members: &[u128]) -> Entity {
        let acl = Acl {
            visibility: Visibility::Restricted,
            principals: members.iter().map(|n| user(*n).as_uuid()).collect(),
            data_class: None,
        };
        self.owner(module, "Fictional secret", acl).await
    }

    /// Replaces the ACL of an owner entity.
    pub async fn set_acl(&self, e: &Entity, acl: Acl) {
        let cx = self.ctx_of(ALICE);
        let mut tx = Tx::begin(self.db(), e.module.schema(), &cx).await.unwrap();
        self.graph
            .update_entity(
                &mut tx,
                e.id,
                EntityMetaPatch {
                    acl: Some(acl),
                    ..EntityMetaPatch::default()
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    /// deleted to purged.
    pub async fn purge(&self, e: &Entity) {
        let cx = self.ctx_of(ALICE);
        let mut tx = Tx::begin(self.db(), e.module.schema(), &cx).await.unwrap();
        self.graph.purge(&mut tx, e.id).await.unwrap();
        tx.commit().await.unwrap();
    }

    /// Erases an entity (from any live state).
    pub async fn erase(&self, e: &Entity) {
        let cx = self.ctx_of(ALICE);
        let mut tx = Tx::begin(self.db(), e.module.schema(), &cx).await.unwrap();
        self.graph.erase(&mut tx, e.id).await.unwrap();
        tx.commit().await.unwrap();
    }

    /// Restricts an owner entity to `members` (user numbers).
    pub async fn restrict_to(&self, e: &Entity, members: &[u128]) {
        let acl = Acl {
            visibility: Visibility::Restricted,
            principals: members.iter().map(|n| user(*n).as_uuid()).collect(),
            data_class: None,
        };
        self.set_acl(e, acl).await;
    }

    pub async fn archive(&self, e: &Entity) {
        let cx = self.ctx_of(ALICE);
        let mut tx = Tx::begin(self.db(), e.module.schema(), &cx).await.unwrap();
        self.graph.archive(&mut tx, e.id).await.unwrap();
        tx.commit().await.unwrap();
    }

    pub async fn delete(&self, e: &Entity) {
        let cx = self.ctx_of(ALICE);
        let mut tx = Tx::begin(self.db(), e.module.schema(), &cx).await.unwrap();
        self.graph.delete(&mut tx, e.id).await.unwrap();
        tx.commit().await.unwrap();
    }

    pub async fn merge(&self, loser: &Entity, winner: &Entity) {
        let cx = self.ctx_of(ALICE);
        let mut tx = Tx::begin(self.db(), loser.module.schema(), &cx)
            .await
            .unwrap();
        self.graph
            .merge(&mut tx, loser.id, winner.id)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    /// A transaction as the files role, for the owner checks.
    pub async fn files_tx(&self, cx: &Ctx) -> Tx {
        Tx::begin(self.db(), wrapt_files::SCHEMA, cx).await.unwrap()
    }
}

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

async fn seed_users(test: &TestDb) {
    let clock: Arc<dyn Clock> = wrapt_testkit::manual_clock();
    let identity = Identity::new(
        IdentityDeps {
            db: test.db().clone(),
            clock,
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
    let emails: Vec<String> = USERS
        .iter()
        .map(|u| format!("{}@wrapt.example", u.1))
        .collect();
    let handles: Vec<String> = USERS.iter().map(|u| format!("@{}", u.1)).collect();
    let names: Vec<String> = USERS.iter().map(|u| format!("Fictional {}", u.1)).collect();
    let seeds: Vec<SeedUser<'_>> = USERS
        .iter()
        .enumerate()
        .map(|(i, u)| SeedUser {
            id: user(u.0),
            email: &emails[i],
            handle: &handles[i],
            display_name: &names[i],
            role: u.2,
        })
        .collect();
    identity.seed_users(&seeds).await.unwrap();
}

/// A page role in the fictional notes module (PRD-02: NTS-FR-90).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageRole {
    Viewer,
    Commenter,
    Editor,
}

/// PRD-02's 100 MB limit for images and files (NTS-FR-13).
pub const NOTES_LIMIT: u64 = 100 * 1024 * 1024;

/// A test `AttachmentPolicy` for `notes` that models PRD-02: Editor may upload, Viewer and
/// Commenter read only, a page is read-only for agents, and a file is at most 100 MB. A user
/// without a role may do nothing. It records the facts of every upload check.
#[derive(Default)]
pub struct NotesPolicy {
    roles: Mutex<HashMap<Uuid, PageRole>>,
    seen: Mutex<Vec<UploadFacts>>,
    gate: Mutex<Option<Arc<UploadGate>>>,
}

/// A pause inside an allowed upload check: the test learns the check passed and decides when
/// the registration goes on.
#[derive(Default)]
pub struct UploadGate {
    reached: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl UploadGate {
    /// Waits until an upload check has passed and is held.
    pub async fn reached(&self) {
        self.reached.notified().await;
    }

    /// Lets the held check return.
    pub fn release(&self) {
        self.release.notify_one();
    }
}

impl NotesPolicy {
    pub fn with_roles(roles: &[(u128, PageRole)]) -> Arc<Self> {
        let policy = Self::default();
        for (n, role) in roles {
            policy
                .roles
                .lock()
                .unwrap()
                .insert(user(*n).as_uuid(), *role);
        }
        Arc::new(policy)
    }

    pub fn set(&self, n: u128, role: PageRole) {
        self.roles.lock().unwrap().insert(user(n).as_uuid(), role);
    }

    /// Takes a user's role away: every check of theirs is `Forbidden` afterwards.
    pub fn remove(&self, n: u128) {
        self.roles.lock().unwrap().remove(&user(n).as_uuid());
    }

    /// Holds every allowed `Upload` check after it passed, until the gate is released.
    pub fn pause_uploads(&self) -> Arc<UploadGate> {
        let gate = Arc::new(UploadGate::default());
        *self.gate.lock().unwrap() = Some(gate.clone());
        gate
    }

    /// The facts of every `Upload` check so far.
    pub fn upload_checks(&self) -> Vec<UploadFacts> {
        self.seen.lock().unwrap().clone()
    }
}

#[async_trait]
impl AttachmentPolicy for NotesPolicy {
    async fn authorize(
        &self,
        cx: &Ctx,
        _owner: &Owner,
        action: AttachmentAction,
    ) -> Result<(), PolicyDenial> {
        let role = self
            .roles
            .lock()
            .unwrap()
            .get(&cx.principal().user_id.as_uuid())
            .copied()
            .ok_or(PolicyDenial::Forbidden)?;
        match action {
            AttachmentAction::Read => Ok(()),
            AttachmentAction::Delete => {
                if role == PageRole::Editor && cx.principal().agent.is_none() {
                    Ok(())
                } else {
                    Err(PolicyDenial::Forbidden)
                }
            }
            AttachmentAction::Upload(facts) => {
                self.seen.lock().unwrap().push(facts.clone());
                if role != PageRole::Editor || cx.principal().agent.is_some() {
                    return Err(PolicyDenial::Forbidden);
                }
                if facts.size > NOTES_LIMIT {
                    return Err(PolicyDenial::Invalid {
                        pointer: "/size".to_owned(),
                        message: "files and images are at most 100 MB".to_owned(),
                    });
                }
                let gate = self.gate.lock().unwrap().clone();
                if let Some(gate) = gate {
                    gate.reached.notify_one();
                    gate.release.notified().await;
                }
                Ok(())
            }
        }
    }
}

/// The policies of the tests: `notes` with `policy`, `tasks` with the base rules.
pub fn policies(notes: Arc<NotesPolicy>, tasks_base: bool) -> Arc<dyn AttachmentPolicies> {
    let mut map: HashMap<String, Arc<dyn AttachmentPolicy>> = HashMap::new();
    map.insert("notes".to_owned(), notes);
    if tasks_base {
        map.insert(
            "tasks".to_owned(),
            Arc::new(wrapt_files_api::BaseRules) as Arc<dyn AttachmentPolicy>,
        );
    }
    Arc::new(map)
}

pub fn facts(size: u64) -> UploadFacts {
    UploadFacts {
        purpose: Purpose::Attachment,
        size,
        content_type: "application/pdf".to_owned(),
        filename: "report.pdf".to_owned(),
        verified: false,
    }
}
