//! Recent items on the server ("visits", plan home-launchpad E8, HL1): `POST /api/v1/me/visits`
//! records that the caller opened an entity, `GET /api/v1/me/visits` lists the caller's newest
//! first. The ref and its project come from the graph, a person keeps her newest 200, only people
//! (sessions and personal tokens; never guests, agents or plugins) may call, and the visits are the
//! person's own records for erasure and export. Every JSON response is validated against the
//! router's OpenAPI document.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::http::{Api, Reply};
use support::{Fx, principal, user};
use uuid::Uuid;
use wrapt_core::principal::{Principal, PrincipalKind, ProjectSet, Role, ScopeSet};
use wrapt_privacy_api::{
    EraseAction, EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};
use wrapt_shell::ShellPrivacy;

const VISITS: &str = "/api/v1/me/visits";

async fn setup() -> (Fx, Api) {
    let fx = Fx::comments().await;
    let api = Api::new(fx.deps.clone(), fx.clock.clone());
    (fx, api)
}

/// An org-visible entity `PQ-<number>`, in `project` when given.
async fn keyed(fx: &Fx, number: i64, project: Option<Uuid>) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility, \
         state, project_id) VALUES ($1, 'PQ', $2, 'tasks', 'thing', 'Keyed', 'org', 'active', $3)",
    )
    .bind(id)
    .bind(number)
    .bind(project)
    .execute(fx.test.admin())
    .await
    .unwrap();
    id
}

async fn visit(api: &Api, token: &str, reference: &str) -> Reply {
    api.call(
        token,
        "POST",
        VISITS,
        VISITS,
        Some(json!({ "ref": reference })),
    )
    .await
}

async fn list(api: &Api, token: &str, query: &str) -> Reply {
    let uri = if query.is_empty() {
        VISITS.to_owned()
    } else {
        format!("{VISITS}?{query}")
    };
    api.call(token, "GET", VISITS, &uri, None).await
}

fn refs(r: &Reply) -> Vec<String> {
    r.body["items"]
        .as_array()
        .unwrap_or_else(|| panic!("no items in {:?}", r.body))
        .iter()
        .map(|v| v["ref"].as_str().unwrap().to_owned())
        .collect()
}

/// A project in the fake directory and in `projects.project` (the graph's foreign key).
async fn project(fx: &Fx, slug: &str) -> Uuid {
    let id = fx.projects.add(slug, slug);
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
        .bind(id)
        .bind(slug)
        .execute(fx.test.admin())
        .await
        .unwrap();
    id
}

/// Moves the clock on, so each visit has its own time.
fn tick(fx: &Fx) {
    fx.clock.advance(jiff::SignedDuration::from_secs(1));
}

async fn stored(fx: &Fx, n: u128) -> Vec<(String, Option<Uuid>)> {
    sqlx::query_as(
        "SELECT ref, project_id FROM shell.visit WHERE user_id = $1 ORDER BY visited_at DESC, ref",
    )
    .bind(user(n).as_uuid())
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn the_document_names_the_operations() {
    let (_fx, api) = setup().await;
    let ids = api.spec.operation_ids();
    for id in ["visits_create", "visits_list"] {
        assert!(ids.contains(&id.to_owned()), "{id} in {ids:?}");
    }
}

#[tokio::test]
async fn an_upsert_moves_a_ref_to_the_top() {
    let (fx, api) = setup().await;
    for n in 1..=3 {
        keyed(&fx, n, None).await;
    }
    for r in ["PQ-1", "PQ-2", "PQ-3"] {
        tick(&fx);
        let reply = visit(&api, "u1-session", r).await;
        assert_eq!(reply.status, 204, "{r}: {:?}", reply.body);
        assert_eq!(reply.body, Value::Null);
    }
    let r = list(&api, "u1-session", "project=all").await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(refs(&r), ["PQ-3", "PQ-2", "PQ-1"]);
    assert!(r.body["items"][0]["visited_at"].is_string());

    // Opening PQ-1 again (in lower case, with an anchor) moves its one row to the top.
    tick(&fx);
    assert_eq!(visit(&api, "u1-session", "pq-1#b7f3").await.status, 204);
    let r = list(&api, "u1-session", "project=all").await;
    assert_eq!(refs(&r), ["PQ-1", "PQ-3", "PQ-2"]);
    assert_eq!(stored(&fx, 1).await.len(), 3, "an upsert, not a second row");

    // `limit` takes the newest.
    assert_eq!(
        refs(&list(&api, "u1-session", "project=all&limit=2").await),
        ["PQ-1", "PQ-3"]
    );
}

#[tokio::test]
async fn a_child_ref_is_kept_whole() {
    let (fx, api) = setup().await;
    let parent = keyed(&fx, 3, None).await;
    sqlx::query(
        "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility, \
         state, parent_id, child_kind, child_number) \
         VALUES ($1, 'PQ', NULL, 'tasks', 'thing', 'Run', 'org', 'active', $2, 'run', 42)",
    )
    .bind(Uuid::now_v7())
    .bind(parent)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let reply = visit(&api, "u1-session", "PQ-3/run-42").await;
    assert_eq!(reply.status, 204, "{:?}", reply.body);
    assert_eq!(
        refs(&list(&api, "u1-session", "project=all").await),
        ["PQ-3/run-42"]
    );
}

#[tokio::test]
async fn the_201st_visit_trims_the_oldest() {
    let (fx, api) = setup().await;
    for n in 1..=201 {
        keyed(&fx, n, None).await;
    }
    // 200 earlier visits, PQ-1 the oldest, then the 201st through the API.
    sqlx::query(
        "INSERT INTO shell.visit (user_id, ref, visited_at) \
         SELECT $1, 'PQ-' || n, $2::timestamptz - make_interval(secs => 201 - n) \
         FROM generate_series(1, 200) n",
    )
    .bind(user(1).as_uuid())
    .bind(fx.now())
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(stored(&fx, 1).await.len(), 200);
    tick(&fx);
    let reply = visit(&api, "u1-session", "PQ-201").await;
    assert_eq!(reply.status, 204, "{:?}", reply.body);
    let rows = stored(&fx, 1).await;
    assert_eq!(rows.len(), 200);
    assert_eq!(rows.first().unwrap().0, "PQ-201");
    assert_eq!(rows.last().unwrap().0, "PQ-2");
    assert!(
        !rows.iter().any(|(r, _)| r == "PQ-1"),
        "the oldest visit went"
    );
    // Another person's visits are not trimmed by hers.
    keyed(&fx, 500, None).await;
    assert_eq!(visit(&api, "u2-session", "PQ-500").await.status, 204);
    assert_eq!(stored(&fx, 2).await.len(), 1);
    assert_eq!(stored(&fx, 1).await.len(), 200);
}

#[tokio::test]
async fn a_malformed_or_external_ref_is_422_and_one_the_person_cannot_see_is_404() {
    let (fx, api) = setup().await;
    keyed(&fx, 1, None).await;
    let hidden = keyed(&fx, 2, None).await;
    sqlx::query(
        "UPDATE graph.entity SET visibility = 'restricted', acl_principals = $2 WHERE id = $1",
    )
    .bind(hidden)
    .bind(vec![user(3).as_uuid()])
    .execute(fx.test.admin())
    .await
    .unwrap();
    let gone = keyed(&fx, 3, None).await;
    sqlx::query("UPDATE graph.entity SET state = 'deleted' WHERE id = $1")
        .bind(gone)
        .execute(fx.test.admin())
        .await
        .unwrap();

    for bad in [
        "",
        "not a ref",
        "T-",
        "PQ-1/run",
        "tx:fictional-thing",
        "stripe:cus_1",
    ] {
        let r = visit(&api, "u1-session", bad).await;
        assert_eq!(r.status, 422, "{bad:?}: {:?}", r.body);
        assert_eq!(r.code(), "validation_failed", "{bad:?}");
        assert_eq!(r.body["errors"][0]["pointer"], "/ref", "{bad:?}");
    }
    // Unknown, not visible to her, or deleted: the same 404, and nothing is stored.
    for missing in ["PQ-99", "PQ-2", "PQ-3"] {
        let r = visit(&api, "u1-session", missing).await;
        assert_eq!(r.status, 404, "{missing}: {:?}", r.body);
        assert_eq!(r.code(), "not_found");
    }
    assert!(stored(&fx, 1).await.is_empty());
    // The person in the ACL may record it.
    let api3 = Api::with_principals(
        fx.deps.clone(),
        fx.clock.clone(),
        vec![("u3-session", principal(3))],
    );
    assert_eq!(visit(&api3, "u3-session", "PQ-2").await.status, 204);
    // A body with any other member is refused (ADR-0004: unknown fields).
    let r = api
        .call(
            "u1-session",
            "POST",
            VISITS,
            VISITS,
            Some(json!({ "ref": "PQ-1", "visited_at": "2020-01-01T00:00:00Z" })),
        )
        .await;
    assert!(r.status == 400 || r.status == 422, "{:?}", r.body);
}

#[tokio::test]
async fn the_project_comes_from_the_entity_not_the_request() {
    let (fx, api) = setup().await;
    let halcyon = project(&fx, "halcyon").await;
    let borealis = project(&fx, "borealis").await;
    keyed(&fx, 1, Some(halcyon)).await;
    // The request cannot name a project: the body has only `ref`.
    let r = api
        .call(
            "u1-session",
            "POST",
            VISITS,
            VISITS,
            Some(json!({ "ref": "PQ-1", "project": "borealis" })),
        )
        .await;
    assert!(r.status == 400 || r.status == 422, "{:?}", r.body);
    let r = api
        .call(
            "u1-session",
            "POST",
            VISITS,
            &format!("{VISITS}?project=borealis"),
            Some(json!({ "ref": "PQ-1" })),
        )
        .await;
    assert_eq!(r.status, 204, "{:?}", r.body);
    assert_eq!(
        stored(&fx, 1).await,
        vec![("PQ-1".to_owned(), Some(halcyon))]
    );
    assert_ne!(halcyon, borealis);

    // The entity moves: the next visit records its new project.
    sqlx::query("UPDATE graph.entity SET project_id = $1 WHERE prefix = 'PQ' AND number = 1")
        .bind(borealis)
        .execute(fx.test.admin())
        .await
        .unwrap();
    tick(&fx);
    assert_eq!(visit(&api, "u1-session", "PQ-1").await.status, 204);
    assert_eq!(
        stored(&fx, 1).await,
        vec![("PQ-1".to_owned(), Some(borealis))]
    );
}

#[tokio::test]
async fn project_filters_and_all_lists_every_project_the_person_reaches() {
    let fx = Fx::comments().await;
    let halcyon = project(&fx, "halcyon").await;
    let borealis = project(&fx, "borealis").await;
    let left = project(&fx, "cirrus").await;
    keyed(&fx, 1, Some(halcyon)).await;
    keyed(&fx, 2, Some(borealis)).await;
    keyed(&fx, 3, None).await;
    keyed(&fx, 4, Some(left)).await;
    let session = |projects: ProjectSet| {
        Principal::new(user(1), Role::Member, PrincipalKind::Session).with_projects(projects)
    };
    let api = Api::with_principals(
        fx.deps.clone(),
        fx.clock.clone(),
        vec![
            (
                "u1-all-three",
                session(ProjectSet::list([halcyon, borealis, left])),
            ),
            ("u1-two", session(ProjectSet::list([halcyon, borealis]))),
        ],
    );
    for r in ["PQ-1", "PQ-2", "PQ-4"] {
        tick(&fx);
        let reply = visit(&api, "u1-all-three", r).await;
        assert_eq!(reply.status, 204, "{r}: {:?}", reply.body);
    }
    // With isolation off (an unscoped session) an entity with no project is recorded without one.
    tick(&fx);
    assert_eq!(visit(&api, "u1-session", "PQ-3").await.status, 204);
    // With isolation on, an entity of a per-project module that has no project is not visible.
    assert_eq!(visit(&api, "u1-two", "PQ-3").await.status, 404);

    // One project: its visits only.
    let r = list(&api, "u1-two", "project=halcyon").await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(refs(&r), ["PQ-1"]);
    assert_eq!(
        refs(&list(&api, "u1-two", &format!("project={borealis}")).await),
        ["PQ-2"]
    );
    // All: every project she still reaches, and visits without a project; she left Cirrus, so
    // PQ-4 is not listed.
    assert_eq!(
        refs(&list(&api, "u1-two", "project=all").await),
        ["PQ-3", "PQ-2", "PQ-1"]
    );
    assert_eq!(
        refs(&list(&api, "u1-all-three", "project=all").await),
        ["PQ-3", "PQ-4", "PQ-2", "PQ-1"]
    );
    // A project she does not reach, or that does not exist, is 404.
    assert_eq!(list(&api, "u1-two", "project=cirrus").await.status, 404);
    assert_eq!(list(&api, "u1-two", "project=nowhere").await.status, 404);
    // With isolation off nobody is scoped: the parameter narrows nothing (as the other lists).
    assert_eq!(
        refs(&list(&api, "u1-session", "project=halcyon").await),
        ["PQ-3", "PQ-4", "PQ-2", "PQ-1"]
    );
}

#[tokio::test]
async fn the_list_parameters_are_checked() {
    let (_fx, api) = setup().await;
    for bad in [
        "limit=0",
        "limit=51",
        "limit=ten",
        "limit=5&limit=6",
        "sort=asc",
        "prefix=",
        "prefix=n",
        "prefix=N-1",
        "prefix=%25",
        "prefix=ABCDE",
        "prefix=N&prefix=T",
    ] {
        let r = list(&api, "u1-session", bad).await;
        assert_eq!(r.status, 400, "{bad}: {:?}", r.body);
        assert_eq!(r.code(), "invalid_query", "{bad}");
    }
    let r = list(&api, "u1-session", "limit=50").await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(refs(&r), Vec::<String>::new());
}

/// `prefix` narrows to one kind before `limit` counts, so pages opened before many other items are
/// still found, and it opens nothing: the list stays the caller's own.
#[tokio::test]
async fn a_prefix_lists_one_kind_and_the_limit_counts_after_it() {
    let (fx, api) = setup().await;
    let put = async |n: u128, reference: &str, at: i64| {
        sqlx::query(
            "INSERT INTO shell.visit (user_id, ref, visited_at) \
             VALUES ($1, $2, '2026-10-01T00:00:00Z'::timestamptz + make_interval(secs => $3))",
        )
        .bind(user(n).as_uuid())
        .bind(reference)
        .bind(f64::from(i32::try_from(at).unwrap()))
        .execute(fx.test.admin())
        .await
        .unwrap();
    };
    for (i, r) in ["N-1", "N-2/comment-4", "N-3"].into_iter().enumerate() {
        put(1, r, i64::try_from(i).unwrap()).await;
    }
    // Sixty newer visits of other kinds, one of them with a prefix that starts alike.
    for i in 0..59 {
        put(1, &format!("T-{}", i + 1), 100 + i).await;
    }
    put(1, "NX-7", 500).await;
    put(2, "N-9", 600).await;

    assert!(
        !refs(&list(&api, "u1-session", "project=all&limit=50").await)
            .iter()
            .any(|r| r.starts_with("N-")),
        "without the prefix the newest 50 hold no page"
    );
    let r = list(&api, "u1-session", "project=all&prefix=N&limit=50").await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(refs(&r), ["N-3", "N-2/comment-4", "N-1"]);
    assert_eq!(
        refs(&list(&api, "u1-session", "project=all&prefix=N&limit=2").await),
        ["N-3", "N-2/comment-4"]
    );
    assert!(refs(&list(&api, "u1-session", "project=all&prefix=C").await).is_empty());
    for t in ["u9-session", "agent-v"] {
        let r = list(&api, t, "project=all&prefix=N").await;
        assert_eq!(r.status, 403, "{t}: {:?}", r.body);
    }
}

#[tokio::test]
async fn guests_agents_and_plugins_are_403_and_personal_tokens_pass() {
    let fx = Fx::comments().await;
    keyed(&fx, 1, None).await;
    let token = |scopes: &[&str]| {
        let scopes: ScopeSet = scopes.iter().map(|s| s.parse().unwrap()).collect();
        Principal::new(user(1), Role::Member, PrincipalKind::Pat).with_scopes(scopes)
    };
    let api = Api::with_principals(
        fx.deps.clone(),
        fx.clock.clone(),
        vec![
            ("u9-guest-pat", {
                let mut p = principal(9);
                p.kind = PrincipalKind::Pat;
                p
            }),
            (
                "plugin-hw",
                token(&["harness:read", "harness:write", "tasks:read"]).with_plugin("fx-plugin"),
            ),
            // A token reads an entity only through its module's scope (ADR-0009).
            ("u1-hw-tasks", token(&["harness:write", "tasks:read"])),
            ("u1-hr-tasks", token(&["harness:read", "tasks:read"])),
        ],
    );

    // A guest, by session or token; an agent (even with harness:write); a plugin token.
    for t in ["u9-session", "u9-guest-pat", "agent-v", "plugin-hw"] {
        let r = visit(&api, t, "PQ-1").await;
        assert_eq!(r.status, 403, "POST as {t}: {:?}", r.body);
        assert_eq!(r.code(), "forbidden", "{t}");
        let r = list(&api, t, "project=all").await;
        assert_eq!(r.status, 403, "GET as {t}: {:?}", r.body);
    }
    // A token needs harness:write to record and harness:read (or write) to list.
    assert_eq!(visit(&api, "u1-hr-tasks", "PQ-1").await.status, 403);
    assert_eq!(visit(&api, "u1-tasks", "PQ-1").await.status, 403);
    assert_eq!(list(&api, "u1-tasks", "project=all").await.status, 403);
    // Without the entity's module scope the token cannot read it: the same 404 as unknown.
    assert_eq!(visit(&api, "u1-hw", "PQ-1").await.status, 404);
    assert_eq!(visit(&api, "u1-hw-tasks", "PQ-1").await.status, 204);
    let r = list(&api, "u1-hr", "project=all").await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(refs(&r), ["PQ-1"]);
    assert_eq!(list(&api, "u1-hw", "project=all").await.status, 200);
    // A token without scopes (full rights) and a session pass.
    assert_eq!(visit(&api, "u1", "PQ-1").await.status, 204);
    assert_eq!(list(&api, "u1-session", "project=all").await.status, 200);
    assert!(stored(&fx, 9).await.is_empty(), "nothing for the guest");
}

#[tokio::test]
async fn another_persons_visits_are_never_returned() {
    let (fx, api) = setup().await;
    keyed(&fx, 1, None).await;
    keyed(&fx, 2, None).await;
    assert_eq!(visit(&api, "u1-session", "PQ-1").await.status, 204);
    tick(&fx);
    assert_eq!(visit(&api, "u2-session", "PQ-2").await.status, 204);
    assert_eq!(
        refs(&list(&api, "u1-session", "project=all").await),
        ["PQ-1"]
    );
    assert_eq!(
        refs(&list(&api, "u2-session", "project=all").await),
        ["PQ-2"]
    );
    // An admin sees only her own too.
    assert!(refs(&list(&api, "u8-admin", "project=all").await).is_empty());
}

fn subject(n: u128) -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids = vec![user(n).as_uuid()];
    s.emails = vec!["rowan.vale@wrapt.example".to_owned()];
    s.names = vec!["Rowan Vale".to_owned()];
    s.normalized()
}

fn pcx(fx: &Fx) -> PrivacyCtx {
    PrivacyCtx::system("shell", fx.deps.clock.clone(), LegalHolds::empty(), None)
}

async fn two_people_visit(fx: &Fx, api: &Api) {
    keyed(fx, 1, None).await;
    keyed(fx, 2, None).await;
    assert_eq!(visit(api, "u2-session", "PQ-1").await.status, 204);
    tick(fx);
    assert_eq!(visit(api, "u2-session", "PQ-2").await.status, 204);
    assert_eq!(visit(api, "u1-session", "PQ-1").await.status, 204);
}

fn deleted(report: &wrapt_privacy_api::EraseReport) -> u64 {
    report
        .entries
        .iter()
        .find(|e| e.store == "shell.visit" && e.action == EraseAction::Deleted)
        .map_or(0, |e| e.count)
}

#[tokio::test]
async fn erasure_deletes_the_visits_in_both_modes() {
    for mode in [EraseMode::Delete, EraseMode::Pseudonymize] {
        let (fx, api) = setup().await;
        two_people_visit(&fx, &api).await;
        let h = ShellPrivacy::new(fx.deps.clone());
        let report = h.erase(&pcx(&fx), &subject(2), mode).await.unwrap();
        assert!(stored(&fx, 2).await.is_empty(), "{mode:?}");
        assert_eq!(deleted(&report), 2, "{mode:?}: {report:?}");
        assert_eq!(stored(&fx, 1).await.len(), 1, "another person's stay");
    }
}

#[tokio::test]
async fn find_and_export_include_the_visits() {
    let (fx, api) = setup().await;
    two_people_visit(&fx, &api).await;
    let h = ShellPrivacy::new(fx.deps.clone());
    let found = h.find(&pcx(&fx), &subject(2)).await.unwrap();
    let count = found
        .iter()
        .find(|f| f.store == "shell.visit" && f.relation == "owner")
        .map_or(0, |f| f.count);
    assert_eq!(count, 2, "{found:?}");

    let bundle = h.export(&pcx(&fx), &subject(2)).await.unwrap();
    let rows = bundle
        .sections
        .iter()
        .find(|s| s.store == "shell.visit")
        .map(|s| s.rows.clone())
        .unwrap_or_default();
    let exported: Vec<&str> = rows
        .iter()
        .map(|r| r.data["ref"].as_str().unwrap())
        .collect();
    assert_eq!(exported, ["PQ-2", "PQ-1"], "newest first");
    assert!(rows.iter().all(|r| r.data["visited_at"].is_string()));
    assert!(rows.iter().all(|r| r.acl.is_none()), "a personal record");
}
