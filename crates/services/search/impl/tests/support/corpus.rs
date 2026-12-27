//! A searchable corpus: widget entities registered in the real graph (with their ACLs) and
//! indexed from the fixture provider, and the principals the query tests search as.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, DataClass, LimitedEntity, Principal, PrincipalKind, ResourceLimit, Role, Scope,
    ScopeSet,
};
use wrapt_core::refs::{KeyRef, Ref};
use wrapt_core::time::Clock;
use wrapt_db::Tx;
use wrapt_graph::{Acl, EntityMetaPatch, NewEntity};
use wrapt_search::{QueryHooks, Search, SearchDeps};
use wrapt_search_api::{
    DocAcl, SearchDoc, SearchError, SearchGroup, SearchRequest, SearchResults, SearchService,
};
use wrapt_testkit::manual_clock;

use super::widgets::{WG, WIDGETS, WidgetsEnv, alice, alice_ctx, widgets_env_for};
use super::{Fixture, system_cx};

/// The module the fixture entities belong to: a real module name, so scopes apply.
pub const MODULE: &str = "tasks";

pub struct Added {
    pub id: Uuid,
    pub reference: Ref,
}

pub struct World {
    pub w: WidgetsEnv,
    pub search: Search,
}

pub fn bob_id() -> UserId {
    UserId::from_uuid(Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0002))
}

pub fn alice_p() -> Principal {
    Principal::new(alice(), Role::Member, PrincipalKind::Session)
}

pub fn bob() -> Principal {
    Principal::new(bob_id(), Role::Member, PrincipalKind::Session)
}

pub fn guest() -> Principal {
    Principal::new(bob_id(), Role::Guest, PrincipalKind::Session)
}

pub fn scopes(list: &[&str]) -> ScopeSet {
    list.iter().map(|s| s.parse::<Scope>().unwrap()).collect()
}

/// A PAT of Bob with the given scopes.
pub fn pat(list: &[&str]) -> Principal {
    Principal::new(bob_id(), Role::Member, PrincipalKind::Pat).with_scopes(scopes(list))
}

/// An agent acting for Bob with `search:read tasks:read` and a limit to `entities` in `tasks`.
pub fn agent(entities: &[&Added]) -> Principal {
    let limit = ResourceLimit::new(entities.iter().map(|e| LimitedEntity {
        module: MODULE.to_owned(),
        id: e.id,
        reference: e.reference.clone(),
    }));
    let scope = AgentScope::new(
        GrantId::new(),
        "TH-1".parse().unwrap(),
        "2030-01-01T00:00:00Z".parse().unwrap(),
    )
    .with_resource_limit(limit);
    Principal::new(bob_id(), Role::Member, PrincipalKind::Agent)
        .with_scopes(scopes(&["search:read", "tasks:read"]))
        .with_agent(scope)
}

pub fn with_classes(p: Principal, classes: &[DataClass]) -> Principal {
    let mut p = p;
    for class in classes {
        p.data_classes.insert(*class);
    }
    p
}

pub fn cx_for(principal: Principal) -> Ctx {
    let clock: Arc<dyn Clock> = manual_clock();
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

/// A context whose clock reads `at`.
pub fn cx_at(principal: Principal, at: &str) -> Ctx {
    let clock: Arc<dyn Clock> = Arc::new(wrapt_core::time::ManualClock::new(at.parse().unwrap()));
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

pub fn restricted_to(users: &[UserId]) -> Acl {
    Acl {
        visibility: Visibility::Restricted,
        principals: users.iter().map(UserId::as_uuid).collect(),
        data_class: None,
    }
}

pub fn doc_acl(acl: &Acl) -> DocAcl {
    DocAcl {
        visibility: match acl.visibility {
            Visibility::Org => wrapt_search_api::Visibility::Org,
            Visibility::Restricted => wrapt_search_api::Visibility::Restricted,
        },
        principals: acl.principals.clone(),
        data_classes: acl.data_class.into_iter().collect(),
    }
}

pub async fn world() -> World {
    world_with(QueryHooks::default()).await
}

pub async fn world_with(hooks: QueryHooks) -> World {
    world_dir(hooks, None).await
}

/// A world whose search resolves the `project` parameter through `directory`.
pub async fn world_dir(
    hooks: QueryHooks,
    directory: Option<Arc<dyn wrapt_projects_api::ProjectDirectory>>,
) -> World {
    let w = widgets_env_for(MODULE).await;
    let search = Search::new(SearchDeps {
        db: w.db().clone(),
        graph: w.graph.clone(),
        projects: directory,
    })
    .with_hooks(hooks);
    World { w, search }
}

pub fn request(q: &str) -> SearchRequest {
    SearchRequest {
        q: q.to_owned(),
        kinds: None,
        facets: None,
        mode: wrapt_search_api::Mode::Lexical,
        group: wrapt_search_api::Group::None,
        limit: Some(100),
        cursor: None,
        project: None,
    }
}

pub fn refs(results: &SearchResults) -> Vec<String> {
    results
        .groups
        .iter()
        .flat_map(|g| g.items.iter().map(|h| h.reference.clone()))
        .collect()
}

pub fn titles(results: &SearchResults) -> Vec<String> {
    results
        .groups
        .iter()
        .flat_map(|g| g.items.iter().map(|h| h.title.clone()))
        .collect()
}

pub fn group<'a>(results: &'a SearchResults, kind: &str) -> &'a SearchGroup {
    results
        .groups
        .iter()
        .find(|g| g.kind.as_deref() == Some(kind))
        .unwrap_or_else(|| panic!("no group {kind}: {results:?}"))
}

impl World {
    /// An org-visible widget with one `main` document.
    pub async fn add(&self, title: &str) -> Added {
        self.add_as(title, "widget", Acl::org(), |acl| {
            vec![SearchDoc::main(title, acl)]
        })
        .await
    }

    /// A widget of `kind` whose documents `make` builds from the entity's access.
    pub async fn add_as(
        &self,
        title: &str,
        kind: &str,
        acl: Acl,
        make: impl FnOnce(DocAcl) -> Vec<SearchDoc>,
    ) -> Added {
        self.add_as_in(title, kind, acl, None, make).await
    }

    /// An org-visible widget whose graph entity belongs to `project`.
    pub async fn add_in(&self, title: &str, project: Option<Uuid>) -> Added {
        self.add_as_in(title, "widget", Acl::org(), project, |acl| {
            vec![SearchDoc::main(title, acl)]
        })
        .await
    }

    /// [`add_as`](Self::add_as) with the entity's home project.
    pub async fn add_as_in(
        &self,
        title: &str,
        kind: &str,
        acl: Acl,
        project: Option<Uuid>,
        make: impl FnOnce(DocAcl) -> Vec<SearchDoc>,
    ) -> Added {
        let id = Uuid::now_v7();
        let mut tx = Tx::begin(self.w.db(), WIDGETS, &alice_ctx()).await.unwrap();
        let key = self
            .w
            .graph
            .register_entity_in_project(
                &mut tx,
                NewEntity {
                    id,
                    prefix: WG,
                    title: title.to_owned(),
                    chip_state: None,
                    acl: acl.clone(),
                },
                project,
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let reference = Ref::Key(KeyRef {
            key,
            child: None,
            anchor: None,
        });
        self.w.provider.put(
            id,
            Fixture {
                reference: reference.clone(),
                kind: kind.to_owned(),
                version: 1,
                updated_at: "2026-10-20T10:00:00Z".parse().unwrap(),
                docs: make(doc_acl(&acl)),
            },
        );
        self.reindex(id).await;
        Added { id, reference }
    }

    /// Re-indexes one entity from the fixture provider.
    pub async fn reindex(&self, id: Uuid) {
        self.w
            .env
            .indexer
            .index_entity(&system_cx(), self.w.provider.as_ref(), id)
            .await
            .unwrap();
    }

    /// Replaces an entity's documents in the provider (version 2) and re-indexes it; the graph
    /// is not touched.
    pub async fn replace_docs(&self, a: &Added, docs: Vec<SearchDoc>) {
        let mut fixture = self.w.provider.fixture(a.id);
        fixture.version += 1;
        fixture.docs = docs;
        self.w.provider.put(a.id, fixture);
        self.reindex(a.id).await;
    }

    /// Changes the entity's ACL in the graph only: the index still has the old one (lag).
    pub async fn graph_acl(&self, a: &Added, acl: Acl) {
        let mut tx = Tx::begin(self.w.db(), WIDGETS, &alice_ctx()).await.unwrap();
        self.w
            .graph
            .update_entity(
                &mut tx,
                a.id,
                EntityMetaPatch {
                    acl: Some(acl),
                    ..EntityMetaPatch::default()
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    /// Deletes the entity in the graph only: its documents stay indexed.
    pub async fn graph_delete(&self, a: &Added) {
        let mut tx = Tx::begin(self.w.db(), WIDGETS, &alice_ctx()).await.unwrap();
        self.w.graph.delete(&mut tx, a.id).await.unwrap();
        tx.commit().await.unwrap();
    }

    pub async fn query(&self, who: &Principal, req: SearchRequest) -> SearchResults {
        self.try_query(who, req).await.unwrap()
    }

    pub async fn try_query(
        &self,
        who: &Principal,
        req: SearchRequest,
    ) -> Result<SearchResults, SearchError> {
        self.search.query(&cx_for(who.clone()), req).await
    }

    /// The entities of a flat search for `q` as Alice, by reference.
    pub async fn search_refs(&self, q: &str) -> Vec<String> {
        refs(&self.query(&alice_p(), request(q)).await)
    }
}
