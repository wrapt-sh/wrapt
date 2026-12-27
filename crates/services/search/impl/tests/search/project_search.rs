//! Search in projects (ADR-0112 "Search", PJ1b T3): the indexer copies the entity's project, the
//! predicate and the `project` parameter filter by it, and the sync job copies and checks it.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use async_trait::async_trait;
use sqlx::{query, query_scalar};
use support::corpus::{World, bob, bob_id, pat, refs, request, scopes, world_dir};
use support::system_cx;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_core::id::GrantId;
use wrapt_core::principal::{AgentScope, Principal, PrincipalKind, ProjectSet, Role};
use wrapt_core::{Timestamp, Version};
use wrapt_projects_api::{
    DEFAULT_PROJECT_ID, Project, ProjectDirectory, ProjectId, ProjectStatus, ProjectsError,
    ResolvedProject,
};
use wrapt_search::ProjectSync;
use wrapt_search_api::{DocAcl, SearchDoc, SearchError, SearchRequest};

const HALCYON: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_0a01);
const MERIDIAN: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_0a02);

fn project(id: Uuid, slug: &str) -> Project {
    let t = Timestamp::from_microsecond(1_700_000_000_000_000).unwrap();
    Project {
        id: ProjectId::from_uuid(id),
        slug: slug.to_owned(),
        name: slug.to_owned(),
        description: String::new(),
        currency: "USD".to_owned(),
        status: ProjectStatus::Active,
        archived_at: None,
        version: Version::INITIAL,
        created_at: t,
        updated_at: t,
    }
}

struct Dir(Vec<Project>);

#[async_trait]
impl ProjectDirectory for Dir {
    async fn find(&self, key: &str) -> Result<Option<ResolvedProject>, ProjectsError> {
        Ok(self
            .0
            .iter()
            .find(|p| p.slug == key || p.id.as_uuid().to_string() == key)
            .map(|p| ResolvedProject {
                project: p.clone(),
                renamed_from: None,
            }))
    }
}

async fn projects_world() -> World {
    let dir = Dir(vec![
        project(DEFAULT_PROJECT_ID, "default"),
        project(HALCYON, "halcyon"),
        project(MERIDIAN, "meridian"),
    ]);
    let w = world_dir(Default::default(), Some(Arc::new(dir))).await;
    // the graph keeps a foreign key to the registry's rows
    for (id, slug) in [(HALCYON, "halcyon"), (MERIDIAN, "meridian")] {
        query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
            .bind(id)
            .bind(slug)
            .execute(w.w.env.pool())
            .await
            .unwrap();
    }
    w
}

fn member_of(ids: &[Uuid]) -> Principal {
    bob().with_projects(ProjectSet::List(ids.to_vec()))
}

fn admin() -> Principal {
    Principal::new(bob_id(), Role::Admin, PrincipalKind::Session).with_projects(ProjectSet::All)
}

fn token_for(project: Uuid) -> Principal {
    pat(&["search:read", "tasks:read"]).with_projects(ProjectSet::List(vec![project]))
}

fn bound_agent(project: Uuid) -> Principal {
    let scope = AgentScope::new(
        GrantId::new(),
        "TH-1".parse().unwrap(),
        "2030-01-01T00:00:00Z".parse().unwrap(),
    );
    Principal::new(bob_id(), Role::Member, PrincipalKind::Agent)
        .with_scopes(scopes(&["search:read", "tasks:read"]))
        .with_agent(scope)
        .with_projects(ProjectSet::List(vec![project]))
}

fn in_project(q: &str, project: &str) -> SearchRequest {
    SearchRequest {
        project: Some(project.to_owned()),
        ..request(q)
    }
}

async fn doc_projects(w: &World, entity: Uuid) -> Vec<Option<Uuid>> {
    query_scalar("SELECT project_id FROM search.document WHERE entity_id = $1")
        .bind(entity)
        .fetch_all(w.w.env.pool())
        .await
        .unwrap()
}

struct Two {
    w: World,
    a: support::corpus::Added,
    b: support::corpus::Added,
}

async fn two_projects() -> Two {
    let w = projects_world().await;
    let a = w.add_in("Pelican halcyon plan", Some(HALCYON)).await;
    let b = w.add_in("Pelican meridian plan", Some(MERIDIAN)).await;
    Two { w, a, b }
}

// ------------------------------------------------------------------------------- indexing

#[tokio::test]
async fn indexing_copies_the_entitys_project_and_keeps_null_null() {
    let t = two_projects().await;
    let none = t.w.add_in("Pelican loose", None).await;
    assert_eq!(doc_projects(&t.w, t.a.id).await, [Some(HALCYON)]);
    assert_eq!(doc_projects(&t.w, t.b.id).await, [Some(MERIDIAN)]);
    assert_eq!(doc_projects(&t.w, none.id).await, [None]);
}

#[tokio::test]
async fn a_reindex_of_an_unchanged_set_repairs_the_copy() {
    let t = two_projects().await;
    query("UPDATE search.document SET project_id = NULL WHERE entity_id = $1")
        .bind(t.a.id)
        .execute(t.w.w.env.pool())
        .await
        .unwrap();
    t.w.reindex(t.a.id).await;
    assert_eq!(doc_projects(&t.w, t.a.id).await, [Some(HALCYON)]);
}

// ------------------------------------------------------------------------------- isolation on

#[tokio::test]
async fn with_isolation_on_each_principal_sees_only_its_projects_rows() {
    let t = two_projects().await;
    let (a, b) = (t.a.reference.to_string(), t.b.reference.to_string());
    let q = || request("pelican");

    let member_a = t.w.query(&member_of(&[HALCYON]), q()).await;
    assert_eq!(refs(&member_a), vec![a.clone()]);
    let member_b = t.w.query(&member_of(&[MERIDIAN]), q()).await;
    assert_eq!(refs(&member_b), vec![b.clone()]);
    let neither = t.w.query(&member_of(&[]), q()).await;
    assert!(refs(&neither).is_empty(), "{neither:?}");

    let both = t.w.query(&admin(), q()).await;
    let mut got = refs(&both);
    got.sort();
    let mut want = vec![a.clone(), b.clone()];
    want.sort();
    assert_eq!(got, want);

    let token = t.w.query(&token_for(HALCYON), q()).await;
    assert_eq!(refs(&token), vec![a.clone()]);
    let agent = t.w.query(&bound_agent(MERIDIAN), q()).await;
    assert_eq!(refs(&agent), [b]);
}

#[tokio::test]
async fn a_row_with_no_project_is_hidden_from_a_per_project_module_when_isolation_is_on() {
    let t = two_projects().await;
    t.w.add_in("Pelican loose", None).await;
    let seen = t.w.query(&member_of(&[HALCYON]), request("pelican")).await;
    assert_eq!(refs(&seen), [t.a.reference.to_string()]);
}

// ------------------------------------------------------------------------------- the parameter

#[tokio::test]
async fn project_narrows_all_and_absent_do_not() {
    let t = two_projects().await;
    let (a, b) = (t.a.reference.to_string(), t.b.reference.to_string());
    let who = admin();

    assert_eq!(
        refs(&t.w.query(&who, in_project("pelican", "halcyon")).await),
        vec![a.clone()]
    );
    assert_eq!(
        refs(
            &t.w.query(&who, in_project("pelican", &MERIDIAN.to_string()))
                .await
        ),
        vec![b.clone()],
        "by id"
    );
    for param in ["all", " ", ""] {
        let seen = t.w.query(&who, in_project("pelican", param)).await;
        assert_eq!(refs(&seen).len(), 2, "param `{param}`");
    }
    let absent = t.w.query(&who, request("pelican")).await;
    assert_eq!(refs(&absent).len(), 2);
    // `all` never widens what the caller sees
    let seen =
        t.w.query(&member_of(&[HALCYON]), in_project("pelican", "all"))
            .await;
    assert_eq!(refs(&seen), [a]);
}

#[tokio::test]
async fn an_unknown_or_invisible_project_is_not_found_alike() {
    let t = two_projects().await;
    let member = member_of(&[HALCYON]);
    for param in ["nowhere", "meridian", &MERIDIAN.to_string()] {
        let err =
            t.w.try_query(&member, in_project("pelican", param))
                .await
                .unwrap_err();
        assert_eq!(err, SearchError::ProjectNotFound, "param `{param}`");
    }
    // a token for another project may not name this one either
    let err =
        t.w.try_query(&token_for(HALCYON), in_project("pelican", "meridian"))
            .await
            .unwrap_err();
    assert_eq!(err, SearchError::ProjectNotFound);
}

#[tokio::test]
async fn a_project_cursor_belongs_to_that_project_query() {
    let t = two_projects().await;
    let who = admin();
    let page = |project: &str| SearchRequest {
        limit: Some(1),
        ..in_project("pelican", project)
    };
    let first = t.w.query(&who, page("all")).await;
    let cursor = first.next_cursor.clone().expect("two hits, one per page");
    let err =
        t.w.try_query(
            &who,
            SearchRequest {
                cursor: Some(cursor),
                ..page("halcyon")
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err, SearchError::CursorMismatch);
}

#[tokio::test]
async fn an_exact_reference_ignores_the_project_parameter() {
    let t = two_projects().await;
    let key = t.b.reference.to_string();
    // B's key, searched "in halcyon": the exact lookup still finds it (the visibility predicate
    // alone decides), while a word query of its title does not.
    let by_key = t.w.query(&admin(), in_project(&key, "halcyon")).await;
    assert!(refs(&by_key).contains(&key), "{by_key:?}");
    let by_word = t.w.query(&admin(), in_project("meridian", "halcyon")).await;
    assert!(!refs(&by_word).contains(&key), "{by_word:?}");
    // and never beyond what the caller reaches
    let hidden =
        t.w.query(&member_of(&[HALCYON]), in_project(&key, "halcyon"))
            .await;
    assert!(!refs(&hidden).contains(&key));
}

// ------------------------------------------------------------------------------- isolation off

#[tokio::test]
async fn while_isolation_is_off_a_null_project_counts_as_default() {
    let t = two_projects().await;
    let loose = t.w.add_in("Pelican loose", None).await;
    let who = bob(); // Unscoped
    let loose_ref = loose.reference.to_string();

    // no parameter and `all`: no filter at all
    assert_eq!(refs(&t.w.query(&who, request("pelican")).await).len(), 3);
    assert_eq!(
        refs(&t.w.query(&who, in_project("pelican", "all")).await).len(),
        3
    );
    // Default: the rows with no project
    assert_eq!(
        refs(&t.w.query(&who, in_project("pelican", "default")).await),
        [loose_ref]
    );
    // a named project: its rows only
    assert_eq!(
        refs(&t.w.query(&who, in_project("pelican", "halcyon")).await),
        [t.a.reference.to_string()]
    );
}

// ------------------------------------------------------------------------------- the sync job

async fn clear_copies(w: &World) {
    query("UPDATE search.document SET project_id = NULL")
        .execute(w.w.env.pool())
        .await
        .unwrap();
}

fn sync_of(w: &World) -> ProjectSync {
    ProjectSync::new(w.w.db().clone(), w.w.graph.clone())
}

#[tokio::test]
async fn the_sync_copies_from_the_graph_idempotently_and_resumes() {
    let t = two_projects().await;
    clear_copies(&t.w).await;
    let sync = sync_of(&t.w);
    let cx = system_cx();
    assert_eq!(sync.mismatches(&cx).await.unwrap(), 2);

    // resumable: a batch after the first entity id leaves that entity alone
    let mut ids = [t.a.id, t.b.id];
    ids.sort();
    let batch = sync.sync_batch(&cx, Some(ids[0])).await.unwrap();
    assert_eq!(
        (batch.entities, batch.documents, batch.last),
        (1, 1, Some(ids[1]))
    );
    assert_eq!(sync.mismatches(&cx).await.unwrap(), 1);

    let (report, resume) = sync
        .sync(&cx, None, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!((report.entities, report.updated, resume), (2, 1, None));
    assert_eq!(doc_projects(&t.w, t.a.id).await, [Some(HALCYON)]);
    assert_eq!(doc_projects(&t.w, t.b.id).await, [Some(MERIDIAN)]);

    // idempotent: nothing left to write
    let (again, _) = sync
        .sync(&cx, None, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!((again.entities, again.updated), (2, 0));
    assert_eq!(sync.mismatches(&cx).await.unwrap(), 0);
}

#[tokio::test]
async fn a_search_copy_made_before_the_graph_migration_is_counted() {
    let t = two_projects().await;
    // the entity is indexed while the graph still has no project for it ...
    let late = t.w.add_in("Pelican late", None).await;
    let sync = sync_of(&t.w);
    let cx = system_cx();
    assert_eq!(sync.mismatches(&cx).await.unwrap(), 0);
    // ... then the module's graph backfill assigns one
    query("UPDATE graph.entity SET project_id = $2 WHERE id = $1")
        .bind(late.id)
        .bind(HALCYON)
        .execute(t.w.w.env.pool())
        .await
        .unwrap();
    assert_eq!(sync.mismatches(&cx).await.unwrap(), 1);
    // and the other way: a copy that names a project the graph does not
    query("UPDATE search.document SET project_id = $2 WHERE entity_id = $1")
        .bind(t.a.id)
        .bind(MERIDIAN)
        .execute(t.w.w.env.pool())
        .await
        .unwrap();
    assert_eq!(sync.mismatches(&cx).await.unwrap(), 2);
    sync.sync(&cx, None, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(sync.mismatches(&cx).await.unwrap(), 0);
}

#[tokio::test]
async fn a_cancelled_sync_reports_where_to_resume() {
    let t = two_projects().await;
    clear_copies(&t.w).await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    let (report, resume) = sync_of(&t.w)
        .sync(&system_cx(), None, &cancel)
        .await
        .unwrap();
    assert_eq!((report.updated, resume), (0, None));
}

// ------------------------------------------------------------------------------- shared (PJ4S)

fn member_with_meetings_off_in(ids: &[Uuid], off_in: Uuid) -> Principal {
    member_of(ids).with_modules_off([wrapt_core::principal::ModuleOff {
        module: "meetings".to_owned(),
        project: off_in,
    }])
}

async fn set_doc_shared(w: &World, entity: Uuid, module: &str, shared: &[Uuid]) {
    query("UPDATE search.document SET module = $2, shared_project_ids = $3 WHERE entity_id = $1")
        .bind(entity)
        .bind(module)
        .bind(shared)
        .execute(w.w.env.pool())
        .await
        .unwrap();
    // the graph row is what a live read checks: same module and list
    query("UPDATE graph.entity SET module = $2, shared_project_ids = $3 WHERE id = $1")
        .bind(entity)
        .bind(module)
        .bind(shared)
        .execute(w.w.env.pool())
        .await
        .unwrap();
}

struct Shared {
    w: World,
    /// a meeting at home in Halcyon, shared with Meridian
    meeting: String,
    meeting_id: Uuid,
    /// a meeting at home in Halcyon, not shared
    private: String,
    /// another module's document, home Halcyon, with a (stray) shared list
    task: String,
}

async fn shared_world() -> Shared {
    let w = projects_world().await;
    let meeting = w.add_in("Pelican weekly sync", Some(HALCYON)).await;
    let private = w.add_in("Pelican private sync", Some(HALCYON)).await;
    let task = w.add_in("Pelican task", Some(HALCYON)).await;
    set_doc_shared(&w, meeting.id, "meetings", &[MERIDIAN]).await;
    set_doc_shared(&w, private.id, "meetings", &[]).await;
    set_doc_shared(&w, task.id, "tasks", &[MERIDIAN]).await;
    Shared {
        meeting: meeting.reference.to_string(),
        meeting_id: meeting.id,
        private: private.reference.to_string(),
        task: task.reference.to_string(),
        w,
    }
}

#[tokio::test]
async fn a_shared_meeting_is_found_by_the_target_member_the_home_member_and_not_by_others() {
    let s = shared_world().await;
    let q = || request("pelican");
    let b = refs(&s.w.query(&member_of(&[MERIDIAN]), q()).await);
    assert_eq!(b, vec![s.meeting.clone()], "target: the shared one only");
    let a = refs(&s.w.query(&member_of(&[HALCYON]), q()).await);
    assert!(a.contains(&s.meeting) && a.contains(&s.private) && a.contains(&s.task));
    let neither = s.w.query(&member_of(&[DEFAULT_PROJECT_ID]), q()).await;
    assert!(refs(&neither).is_empty(), "{neither:?}");
    // another module's row is never shared, whatever its list says
    assert!(!b.contains(&s.task));
    // unshared: gone at once
    set_doc_shared(&s.w, s.meeting_id, "meetings", &[]).await;
    let b = s.w.query(&member_of(&[MERIDIAN]), q()).await;
    assert!(refs(&b).is_empty(), "{b:?}");
}

#[tokio::test]
async fn the_project_parameter_admits_documents_shared_with_the_named_project() {
    let s = shared_world().await;
    let both = member_of(&[HALCYON, MERIDIAN]);
    let in_meridian = refs(&s.w.query(&both, in_project("pelican", "meridian")).await);
    assert_eq!(in_meridian, vec![s.meeting.clone()]);
    let mut in_halcyon = refs(&s.w.query(&both, in_project("pelican", "halcyon")).await);
    in_halcyon.sort();
    let mut want = vec![s.meeting.clone(), s.private.clone(), s.task.clone()];
    want.sort();
    assert_eq!(in_halcyon, want);
    // all: every project, once each
    assert_eq!(
        refs(&s.w.query(&both, in_project("pelican", "all")).await).len(),
        3
    );
    // a target-only member names the target; naming the home is not found
    let target_only = member_of(&[MERIDIAN]);
    assert_eq!(
        refs(
            &s.w.query(&target_only, in_project("pelican", "meridian"))
                .await
        ),
        vec![s.meeting.clone()]
    );
    assert_eq!(
        s.w.try_query(&target_only, in_project("pelican", "halcyon"))
            .await
            .unwrap_err(),
        SearchError::ProjectNotFound
    );
    // a workspace admin naming the target
    assert_eq!(
        refs(&s.w.query(&admin(), in_project("pelican", "meridian")).await),
        vec![s.meeting.clone()]
    );
}

#[tokio::test]
async fn meetings_off_in_the_target_hides_the_shared_meeting_there_for_a_member_of_both() {
    let s = shared_world().await;
    let who = member_with_meetings_off_in(&[HALCYON, MERIDIAN], MERIDIAN);
    // everywhere: still found through its home project
    assert!(refs(&s.w.query(&who, request("pelican")).await).contains(&s.meeting));
    // named Meridian: not there (Meetings is off in it)
    let in_meridian = s.w.query(&who, in_project("pelican", "meridian")).await;
    assert!(refs(&in_meridian).is_empty(), "{in_meridian:?}");
    // named Halcyon: found
    assert!(refs(&s.w.query(&who, in_project("pelican", "halcyon")).await).contains(&s.meeting));
    // a member of the target alone sees nothing at all
    let only_b = member_with_meetings_off_in(&[MERIDIAN], MERIDIAN);
    assert!(refs(&s.w.query(&only_b, request("pelican")).await).is_empty());
}

/// Meetings off in the home project hides the meeting from a search scoped to it, even
/// for a caller who also reaches it through the target where Meetings is on.
#[tokio::test]
async fn meetings_off_in_the_home_project_hides_the_meeting_from_a_search_scoped_to_it() {
    let s = shared_world().await;
    let who = member_with_meetings_off_in(&[HALCYON, MERIDIAN], HALCYON);
    let in_halcyon = s.w.query(&who, in_project("pelican", "halcyon")).await;
    assert!(
        !refs(&in_halcyon).contains(&s.meeting),
        "scoped to the project that switched Meetings off: {in_halcyon:?}"
    );
    // The other modules of the home project stay.
    assert!(refs(&in_halcyon).contains(&s.task));
    // Scoped to the target, where Meetings is on, it is found.
    let in_meridian = s.w.query(&who, in_project("pelican", "meridian")).await;
    assert_eq!(refs(&in_meridian), vec![s.meeting.clone()]);
}

#[tokio::test]
async fn while_isolation_is_off_the_shared_list_changes_nothing() {
    let s = shared_world().await;
    // Unscoped sees every row once, with or without a project parameter
    assert_eq!(refs(&s.w.query(&bob(), request("pelican")).await).len(), 3);
    assert_eq!(
        refs(&s.w.query(&bob(), in_project("pelican", "meridian")).await).len(),
        0
    );
}

#[tokio::test]
async fn the_indexer_and_the_sync_copy_the_shared_list_from_the_graph() {
    let t = two_projects().await;
    let docs = |w: &World, id: Uuid| {
        let pool = w.w.env.pool().clone();
        async move {
            query_scalar::<_, Vec<Uuid>>(
                "SELECT shared_project_ids FROM search.document WHERE entity_id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    // N-1: a document inserted without the column reads `{}`
    assert!(docs(&t.w, t.a.id).await.is_empty());
    query("UPDATE graph.entity SET shared_project_ids = $2 WHERE id = $1")
        .bind(t.a.id)
        .bind([MERIDIAN])
        .execute(t.w.w.env.pool())
        .await
        .unwrap();
    // the sync counts and repairs the drift
    let sync = sync_of(&t.w);
    let cx = system_cx();
    assert_eq!(sync.mismatches(&cx).await.unwrap(), 1);
    sync.sync(&cx, None, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(docs(&t.w, t.a.id).await, vec![MERIDIAN]);
    assert_eq!(sync.mismatches(&cx).await.unwrap(), 0);
    // a re-index of an unchanged set follows the graph on its own
    query("UPDATE graph.entity SET shared_project_ids = '{}' WHERE id = $1")
        .bind(t.a.id)
        .execute(t.w.w.env.pool())
        .await
        .unwrap();
    t.w.reindex(t.a.id).await;
    assert!(docs(&t.w, t.a.id).await.is_empty());
    // a changed set is inserted with the list
    query("UPDATE graph.entity SET shared_project_ids = $2 WHERE id = $1")
        .bind(t.a.id)
        .bind([MERIDIAN])
        .execute(t.w.w.env.pool())
        .await
        .unwrap();
    t.w.replace_docs(
        &t.a,
        vec![SearchDoc::main("Pelican halcyon plan v2", DocAcl::org())],
    )
    .await;
    assert_eq!(docs(&t.w, t.a.id).await, vec![MERIDIAN]);
}

// ------------------------------------------------------------------------------- company facet

fn with_company(q: &str, facet: &str) -> SearchRequest {
    SearchRequest {
        facets: Some(
            serde_json::from_value(serde_json::json!({
                "and": [{"field": facet, "op": "eq", "value": true}]
            }))
            .unwrap(),
        ),
        ..request(q)
    }
}

async fn set_company_facet(w: &World, entity: Uuid) {
    query("UPDATE search.document SET facets = facets || '{\"company_c_7\": true}'::jsonb WHERE entity_id = $1")
        .bind(entity)
        .execute(w.w.env.pool())
        .await
        .unwrap();
}

/// A second meeting at home in Halcyon, also shared with Meridian, with the company facet.
async fn company_world() -> (Shared, String) {
    let s = shared_world().await;
    let second = s.w.add_in("Pelican second sync", Some(HALCYON)).await;
    set_doc_shared(&s.w, second.id, "meetings", &[MERIDIAN]).await;
    set_company_facet(&s.w, s.meeting_id).await;
    set_company_facet(&s.w, second.id).await;
    let second = second.reference.to_string();
    (s, second)
}

#[tokio::test]
async fn a_company_facet_finds_nothing_for_a_share_only_reader() {
    let (s, _second) = company_world().await;
    let target = member_of(&[MERIDIAN]);
    let found =
        s.w.query(&target, with_company("pelican", "company_c_7"))
            .await;
    assert!(refs(&found).is_empty(), "{found:?}");
    assert!(found.next_cursor.is_none() && !found.truncated);
    // two matches and a page of one: still nothing, and no cursor to follow
    let paged = SearchRequest {
        limit: Some(1),
        ..with_company("pelican", "company_c_7")
    };
    let found = s.w.query(&target, paged).await;
    assert!(refs(&found).is_empty(), "{found:?}");
    assert!(found.next_cursor.is_none() && !found.truncated);
    assert!(found.groups.iter().all(|g| g.next_cursor.is_none()));
    // the same text without the facet still finds the shared meetings
    let plain = refs(&s.w.query(&target, request("pelican")).await);
    assert!(plain.contains(&s.meeting) && plain.len() == 2, "{plain:?}");
}

#[tokio::test]
async fn a_company_facet_still_works_for_the_home_reader_and_unscoped_and_all() {
    let (s, second) = company_world().await;
    let mut want = vec![s.meeting.clone(), second.clone()];
    want.sort();
    for who in [
        member_of(&[HALCYON]),
        member_of(&[HALCYON, MERIDIAN]),
        admin(),
        bob(),
    ] {
        let mut got = refs(
            &s.w.query(&who, with_company("pelican", "company_c_7"))
                .await,
        );
        got.sort();
        assert_eq!(got, want, "{who:?}");
    }
    // the home reader pages through both
    let page = SearchRequest {
        limit: Some(1),
        ..with_company("pelican", "company_c_7")
    };
    let first = s.w.query(&member_of(&[HALCYON]), page).await;
    assert_eq!(refs(&first).len(), 1);
    assert!(first.next_cursor.is_some());
}

#[tokio::test]
async fn a_company_facet_treats_meetings_off_in_the_home_as_share_only() {
    let (s, _second) = company_world().await;
    let who = member_with_meetings_off_in(&[HALCYON, MERIDIAN], HALCYON);
    let found =
        s.w.query(&who, with_company("pelican", "company_c_7"))
            .await;
    assert!(refs(&found).is_empty(), "{found:?}");
    assert!(found.next_cursor.is_none() && !found.truncated);
}

#[tokio::test]
async fn a_non_company_facet_is_not_restricted_for_a_share_only_reader() {
    let (s, _second) = company_world().await;
    query("UPDATE search.document SET facets = facets || '{\"series_x\": true}'::jsonb")
        .execute(s.w.w.env.pool())
        .await
        .unwrap();
    let found =
        s.w.query(&member_of(&[MERIDIAN]), with_company("pelican", "series_x"))
            .await;
    assert_eq!(refs(&found).len(), 2, "{found:?}");
}
