//! The Threads side of projects after ADR-0112 (PJ5 T3 to T5): thread creation in a platform
//! project, the project filter and ref, the removed `/threads/projects` aliases, the merge
//! window and `GET /threads/repos`.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_threads_api::{ListThreads, ThreadsError};

use crate::support::http::Api;
use crate::support::*;

const PROJECTS: &str = "/api/v1/threads/projects";
const REPOS: &str = "/api/v1/threads/repos";

fn invalid_pointers(e: &ThreadsError) -> Vec<String> {
    match e {
        ThreadsError::Invalid(errors) => errors.iter().map(|f| f.pointer.clone()).collect(),
        other => panic!("expected Invalid, got {other:?}"),
    }
}

async fn thread_repos(fx: &Fx, number: i64) -> Vec<(String, String)> {
    sqlx::query(
        "SELECT r.repo, r.base_branch FROM threads.thread_repo r
         JOIN threads.thread t ON t.id = r.thread_id WHERE t.number = $1 ORDER BY r.repo",
    )
    .bind(number)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get("repo"), r.get("base_branch")))
    .collect()
}

async fn platform_project_of(fx: &Fx, number: i64) -> Option<Uuid> {
    sqlx::query_scalar("SELECT platform_project_id FROM threads.thread WHERE number = $1")
        .bind(number)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn graph_project_of(fx: &Fx, number: i64) -> Option<Uuid> {
    sqlx::query_scalar("SELECT project_id FROM graph.entity WHERE prefix = 'TH' AND number = $1")
        .bind(number)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

// ---- T3: creating a thread in a platform project -----------------------------------------

#[tokio::test]
async fn a_thread_checks_out_every_repo_of_its_project_by_slug_or_id() {
    let fx = Fx::new().await;
    let project = fx
        .pproject("Halcyon", &[("acme/app", "main"), ("acme/docs", "trunk")])
        .await;
    let cx = fx.cx(member(1));
    // By id, then by slug.
    let a = fx
        .service
        .create(&cx, input(json!({"goal": "one", "project": project})))
        .await
        .unwrap();
    let b = fx
        .service
        .create(&cx, input(json!({"goal": "two", "project": "halcyon"})))
        .await
        .unwrap();
    for t in [&a, &b] {
        let n = i64::try_from(
            t.summary
                .key
                .trim_start_matches("TH-")
                .parse::<u64>()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            thread_repos(&fx, n).await,
            [
                ("acme/app".to_owned(), "main".to_owned()),
                ("acme/docs".to_owned(), "trunk".to_owned())
            ]
        );
        assert_eq!(platform_project_of(&fx, n).await, Some(project));
        assert_eq!(graph_project_of(&fx, n).await, Some(project));
        let p = t
            .summary
            .project
            .as_ref()
            .expect("the detail names the project");
        assert_eq!(
            (p.id.as_uuid(), p.slug.as_str(), p.name.as_str()),
            (project, "halcyon", "Halcyon")
        );
        assert_eq!(t.summary.project.as_ref().unwrap().slug, "halcyon");
    }
    // The old project column is gone (PJ8e).
    let old: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns
         WHERE table_schema = 'threads' AND table_name = 'thread' AND column_name = 'project_id'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(old, 0);
    // The created event carries the platform project in its payload and its snapshot.
    let created = fx.events("threads.thread.created").await;
    let payload: Value = created[0].get("payload");
    assert_eq!(payload["project_id"], json!(project));
    let acl: Value = created[0].get("acl");
    assert_eq!(acl["project_id"], json!(project), "{acl}");
}

#[tokio::test]
async fn a_project_with_no_repos_starts_a_thread_with_none() {
    let fx = Fx::new().await;
    let project = fx.pproject("Empty", &[]).await;
    let t = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "x", "project": project})),
        )
        .await
        .unwrap();
    assert!(t.repos.is_empty());
    assert_eq!(thread_repos(&fx, 1).await, []);
}

#[tokio::test]
async fn an_edit_of_the_repo_list_changes_new_threads_only() {
    let fx = Fx::new().await;
    let project = fx.pproject("App", &[("acme/app", "main")]).await;
    let cx = fx.cx(member(1));
    fx.service
        .create(&cx, input(json!({"goal": "before", "project": project})))
        .await
        .unwrap();
    fx.bindings.bind(project, "acme/docs", "main");
    fx.bindings.unbind("acme/app");
    fx.service
        .create(&cx, input(json!({"goal": "after", "project": project})))
        .await
        .unwrap();
    assert_eq!(
        thread_repos(&fx, 1).await,
        [("acme/app".to_owned(), "main".to_owned())]
    );
    assert_eq!(
        thread_repos(&fx, 2).await,
        [("acme/docs".to_owned(), "main".to_owned())]
    );
}

#[tokio::test]
async fn an_archived_project_refuses_new_threads_but_running_ones_continue() {
    let fx = Fx::new().await;
    let project = fx.pproject("Old", &[("acme/app", "main")]).await;
    let cx = fx.cx(member(1));
    let running = fx
        .service
        .create(&cx, input(json!({"goal": "going", "project": project})))
        .await
        .unwrap();
    fx.projects.archive(project);
    let e = fx
        .service
        .create(&cx, input(json!({"goal": "new", "project": project})))
        .await
        .unwrap_err();
    assert_eq!(e, ThreadsError::ProjectArchived);
    // The started thread keeps working: a write on it is not refused by the archive, also with
    // isolation on.
    let scoped = fx.cx(FakeProjects::scoped(member(1), &[project]));
    let patched = fx
        .service
        .update(
            &scoped,
            &running.summary.key,
            wrapt_threads_api::ThreadPatch {
                title: Some("still going".to_owned()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(patched.summary.title, "still going");
    assert_eq!(fx.thread_count().await, 1);
}

#[tokio::test]
async fn a_disabled_module_a_non_member_and_a_missing_project_are_404() {
    let fx = Fx::new().await;
    let a = fx.pproject("Alpha", &[("acme/app", "main")]).await;
    let b = fx.pproject("Beta", &[("acme/docs", "main")]).await;
    let ann_in_a = FakeProjects::scoped(member(1), &[a]);
    // Threads is off in Alpha.
    let off = ann_in_a
        .clone()
        .with_modules_off([wrapt_core::principal::ModuleOff {
            project: a,
            module: "threads".to_owned(),
        }]);
    let e = fx
        .service
        .create(&fx.cx(off), input(json!({"goal": "x", "project": a})))
        .await
        .unwrap_err();
    assert_eq!(e, ThreadsError::ProjectModuleDisabled);
    // Ann is not in Beta: the same 404 as for a project that does not exist.
    for project in [json!(b), json!(Uuid::now_v7()), json!("nowhere")] {
        let e = fx
            .service
            .create(
                &fx.cx(ann_in_a.clone()),
                input(json!({"goal": "x", "project": project})),
            )
            .await
            .unwrap_err();
        assert_eq!(e, ThreadsError::NotFound, "{project}");
    }
    // No project and two projects: required.
    let both = FakeProjects::scoped(member(1), &[a, b]);
    let e = fx
        .service
        .create(&fx.cx(both), start_input("x"))
        .await
        .unwrap_err();
    assert_eq!(e, ThreadsError::ProjectRequired);
    // One project is the default.
    let t = fx
        .service
        .create(&fx.cx(ann_in_a), start_input("x"))
        .await
        .unwrap();
    assert_eq!(t.summary.project.unwrap().slug, "alpha");
    assert_eq!(fx.thread_count().await, 1);
}

#[tokio::test]
async fn a_repo_choice_or_a_group_in_the_body_is_422() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    for (body, pointer) in [
        (
            json!({"goal": "x", "repos": [{"repo": "acme/app"}]}),
            "/repos",
        ),
        (json!({"goal": "x", "repo_group": "web"}), "/repo_group"),
    ] {
        let e = fx.service.create(&cx, input(body)).await.unwrap_err();
        assert_eq!(invalid_pointers(&e), [pointer]);
    }
    assert_eq!(fx.thread_count().await, 0);
}

#[tokio::test]
async fn a_second_projects_thread_is_invisible_to_a_member_of_the_first_when_isolation_is_on() {
    let fx = Fx::new().await;
    let a = fx.pproject("Alpha", &[("acme/app", "main")]).await;
    let b = fx.pproject("Beta", &[("acme/docs", "main")]).await;
    let zoe = FakeProjects::scoped(member(1), &[a]);
    let tom = FakeProjects::scoped(member(2), &[b]);
    let sam = FakeProjects::scoped(member(5), &[a, b]);
    let in_a = fx
        .service
        .create(
            &fx.cx(zoe.clone()),
            input(json!({"goal": "alpha work", "project": a})),
        )
        .await
        .unwrap();
    let in_b = fx
        .service
        .create(
            &fx.cx(tom.clone()),
            input(json!({"goal": "beta work", "project": b})),
        )
        .await
        .unwrap();
    // Reads by key: the other project's thread is not found.
    for (who, key, seen) in [
        (&zoe, &in_a.summary.key, true),
        (&zoe, &in_b.summary.key, false),
        (&tom, &in_a.summary.key, false),
        (&tom, &in_b.summary.key, true),
        (&sam, &in_a.summary.key, true),
        (&sam, &in_b.summary.key, true),
    ] {
        let got = fx.service.get(&fx.cx(who.clone()), key).await;
        assert_eq!(got.is_ok(), seen, "{key}: {got:?}");
    }
    // Lists: `project=` filters, `project=all` is everything the caller can see, and a missing
    // project is required for a caller with two projects.
    let list = |who: &wrapt_core::principal::Principal, project: Option<&str>| {
        let cx = fx.cx(who.clone());
        let project = project.map(str::to_owned);
        let service = fx.service.clone();
        async move {
            service
                .list(
                    &cx,
                    ListThreads {
                        project,
                        ..Default::default()
                    },
                )
                .await
        }
    };
    let titles = |page: wrapt_threads_api::ThreadPage| {
        let mut t: Vec<String> = page.items.into_iter().map(|i| i.title).collect();
        t.sort();
        t
    };
    assert_eq!(titles(list(&zoe, None).await.unwrap()), ["alpha work"]);
    assert_eq!(
        titles(list(&zoe, Some("all")).await.unwrap()),
        ["alpha work"]
    );
    assert_eq!(
        titles(list(&sam, Some("all")).await.unwrap()),
        ["alpha work", "beta work"]
    );
    assert_eq!(
        titles(list(&sam, Some("beta")).await.unwrap()),
        ["beta work"]
    );
    assert_eq!(
        list(&sam, None).await.unwrap_err(),
        ThreadsError::ProjectRequired
    );
    assert_eq!(
        list(&zoe, Some("beta")).await.unwrap_err(),
        ThreadsError::NotFound
    );
    // `project=all` rows carry their project.
    let all = list(&sam, Some("all")).await.unwrap();
    let mut slugs: Vec<String> = all
        .items
        .iter()
        .map(|i| i.project.as_ref().unwrap().slug.clone())
        .collect();
    slugs.sort();
    assert_eq!(slugs, ["alpha", "beta"]);
    // Counts follow the same filter.
    let counts = fx
        .service
        .counts(
            &fx.cx(sam.clone()),
            wrapt_threads_api::CountThreads {
                project: Some("alpha".to_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(counts.open, 1);
    // The snapshot of the events carries the project, so realtime and activity can filter.
    let created = fx.events("threads.thread.created").await;
    let projects: Vec<Value> = created
        .iter()
        .map(|r| r.get::<Value, _>("acl")["project_id"].clone())
        .collect();
    assert!(
        projects.contains(&json!(a)) && projects.contains(&json!(b)),
        "{projects:?}"
    );
}

#[tokio::test]
async fn while_isolation_is_off_the_list_shows_every_thread_with_no_project_asked() {
    let fx = Fx::new().await;
    let p = fx.pproject("Side", &[]).await;
    let cx = fx.cx(member(1));
    fx.start("in the first").await;
    fx.service
        .create(&cx, input(json!({"goal": "in side", "project": p})))
        .await
        .unwrap();
    let all = fx.service.list(&cx, ListThreads::default()).await.unwrap();
    assert_eq!(all.items.len(), 2);
    let first = fx
        .service
        .list(
            &cx,
            ListThreads {
                project: Some("default".to_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(first.items.len(), 1);
    assert_eq!(first.items[0].project.as_ref().unwrap().slug, "default");
    // With isolation on, a thread of a project the caller does not reach is invisible.
    let scoped = fx.cx(FakeProjects::scoped(member(1), &[p]));
    let page = fx
        .service
        .list(
            &scoped,
            ListThreads {
                project: Some("all".to_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
}

/// PJ8e (ADR-0112 "N+2"): the legacy Threads project lookup is gone. With no legacy row nothing
/// changes for a platform slug, id or the default; with a legacy row its id and its name (any case)
/// are `404`, on create and on the list filter, and a platform project is still found.
#[tokio::test]
async fn a_legacy_project_name_or_id_is_not_found_and_platform_projects_still_resolve() {
    let fx = Fx::new().await;
    let halcyon = fx.pproject("Halcyon", &[]).await;
    let cx = fx.cx(member(1));
    // No legacy rows (the owner's app): slug, id, the default and an absent project all work.
    for key in [
        Some(json!("halcyon")),
        Some(json!(halcyon)),
        Some(json!("default")),
        Some(json!(DEFAULT_PROJECT_ID)),
        None,
    ] {
        let mut body = json!({"goal": "x"});
        if let Some(k) = &key {
            body["project"] = k.clone();
        }
        fx.service
            .create(&cx, input(body))
            .await
            .unwrap_or_else(|e| panic!("{key:?}: {e:?}"));
        let filtered = fx
            .service
            .list(
                &cx,
                ListThreads {
                    project: key.as_ref().and_then(|k| k.as_str().map(str::to_owned)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(!filtered.items.is_empty(), "{key:?}");
    }
    // A former Threads project: its id and name no longer name a project.
    let legacy = Uuid::now_v7();
    for key in [json!(legacy), json!("Website"), json!("website")] {
        let e = fx
            .service
            .create(&cx, input(json!({"goal": "x", "project": key})))
            .await
            .unwrap_err();
        assert_eq!(e, ThreadsError::NotFound, "create {key}");
        let e = fx
            .service
            .list(
                &cx,
                ListThreads {
                    project: key.as_str().map(str::to_owned),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(e, ThreadsError::NotFound, "list {key}");
    }
    // A platform project still resolves beside the old keys, and an unknown name stays 404.
    fx.service
        .create(&cx, input(json!({"goal": "y", "project": "halcyon"})))
        .await
        .unwrap();
    let e = fx
        .service
        .create(&cx, input(json!({"goal": "x", "project": "Nothing"})))
        .await
        .unwrap_err();
    assert_eq!(e, ThreadsError::NotFound);
}

// ---- PJ8e: the /threads/projects aliases are gone ------------------------------------------

#[tokio::test]
async fn the_threads_projects_aliases_are_gone_and_leave_no_410_behind() {
    let api = Api::new().await;
    let id = Uuid::now_v7();
    let calls = [
        ("GET", PROJECTS.to_owned(), None),
        (
            "POST",
            PROJECTS.to_owned(),
            Some(json!({"name": "X", "repos": [{"repo": "acme/app"}]})),
        ),
        ("GET", format!("{PROJECTS}/{id}"), None),
        (
            "PATCH",
            format!("{PROJECTS}/{id}"),
            Some(json!({"name": "Y"})),
        ),
        ("POST", format!("{PROJECTS}/{id}:archive"), None),
        ("POST", format!("{PROJECTS}/{id}:restore"), None),
    ];
    for (method, uri, body) in calls {
        // Not through `Api::call`: it checks the reply against the document, which no longer
        // has these operations (asserted below).
        let req = axum::http::Request::builder()
            .method(method)
            .uri(&uri)
            .header(axum::http::header::AUTHORIZATION, "Bearer tok-admin");
        let req = match body {
            Some(v) => req
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(serde_json::to_vec(&v).unwrap())),
            None => req.body(axum::body::Body::empty()),
        }
        .unwrap();
        let res = tower::ServiceExt::oneshot(api.app.clone(), req)
            .await
            .unwrap();
        // The route is gone: what answers is the thread routes' own 404 (or 405 on a verb they
        // do not have), never the old alias or the old 410.
        let status = res.status().as_u16();
        assert!(matches!(status, 404 | 405), "{method} {uri}: {status}");
        assert!(res.headers().get("deprecation").is_none(), "{uri}");
        let bytes = http_body_util::BodyExt::collect(res.into_body())
            .await
            .unwrap()
            .to_bytes();
        assert!(
            !String::from_utf8_lossy(&bytes).contains("projects_moved"),
            "{uri}"
        );
    }
    // And the OpenAPI document no longer has them.
    let paths = api.spec.document()["paths"].as_object().unwrap();
    assert!(
        paths
            .keys()
            .all(|p| !p.starts_with("/api/v1/threads/projects")),
        "{:?}",
        paths.keys().collect::<Vec<_>>()
    );
}

// ---- GET /threads/repos -------------------------------------------------------------------

#[tokio::test]
async fn repo_discovery_is_open_to_the_projects_admins_and_closed_to_plain_members() {
    let api = Api::new().await;
    let p = api.fx.pproject("App", &[("acme/docs", "trunk")]).await;
    api.fx
        .projects
        .member(p, user(1), wrapt_projects_api::ProjectRole::Admin);
    api.fx
        .projects
        .member(p, user(2), wrapt_projects_api::ProjectRole::Member);
    let url = format!("{REPOS}?project=app");
    // Ann administers the project: discovery works and marks what it binds.
    let admin = api.call("tok-ann", "GET", REPOS, &url, &[], None).await;
    assert_eq!(admin.status, 200, "{}", admin.body);
    assert_eq!(admin.body[1]["bound"], true);
    // Bob is a plain member of it: 403.
    let plain = api.call("tok-bob", "GET", REPOS, &url, &[], None).await;
    assert_eq!(plain.status, 403, "{}", plain.body);
    // The project admin of one project gets nothing without naming one.
    let none = api.call("tok-ann", "GET", REPOS, REPOS, &[], None).await;
    assert_eq!(none.status, 403, "{}", none.body);
}

#[tokio::test]
async fn the_repo_picker_keeps_the_allow_list_and_marks_what_a_project_binds() {
    let api = Api::new().await;
    let p = api.fx.pproject("App", &[("acme/docs", "trunk")]).await;
    let all = api.call("tok-admin", "GET", REPOS, REPOS, &[], None).await;
    assert_eq!(all.status, 200, "{}", all.body);
    let names: Vec<&str> = all
        .body
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["repo"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["acme/app", "acme/docs", "acme/infra"]);
    assert!(
        all.body
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["bound"] == false)
    );
    // Discover and bind a repo that was not bound: the marks follow.
    let marked = api
        .call(
            "tok-admin",
            "GET",
            REPOS,
            &format!("{REPOS}?project=app"),
            &[],
            None,
        )
        .await;
    assert_eq!(marked.status, 200, "{}", marked.body);
    let docs = &marked.body[1];
    assert_eq!(
        (
            docs["repo"].as_str(),
            docs["bound"].as_bool(),
            docs["base_branch"].as_str()
        ),
        (Some("acme/docs"), Some(true), Some("trunk"))
    );
    assert_eq!(marked.body[0]["bound"], false);
    api.fx.bindings.bind(p, "acme/infra", "main");
    let again = api
        .call(
            "tok-admin",
            "GET",
            REPOS,
            &format!("{REPOS}?project={p}"),
            &[],
            None,
        )
        .await;
    assert_eq!(again.body[2]["bound"], true);
    // Members cannot use the allow-list, an unknown project is a 404.
    assert_eq!(
        api.call("tok-ann", "GET", REPOS, REPOS, &[], None)
            .await
            .status,
        403
    );
    assert_eq!(
        api.call(
            "tok-admin",
            "GET",
            REPOS,
            &format!("{REPOS}?project=nowhere"),
            &[],
            None
        )
        .await
        .status,
        404
    );
}

#[test]
fn the_unscoped_marker_is_not_a_project_set() {
    // `ProjectSet::Unscoped` is the isolation-off principal the rest of this suite runs with.
    assert!(!member(1).projects.is_scoped());
}

#[tokio::test]
async fn a_thread_detail_serializes_one_project_and_reads_back_from_raw_json() {
    let api = Api::new().await;
    let body = api.create_ok("Show the project once").await;
    let thread: wrapt_threads_api::Thread = serde_json::from_value(body).unwrap();
    assert_eq!(
        thread.summary.project.as_ref().map(|p| p.slug.as_str()),
        Some("default")
    );
    // The wire text, not a `Value` (which would hide a repeated key).
    let raw = serde_json::to_string(&thread).unwrap();
    assert_eq!(raw.matches("\"project\":").count(), 1, "{raw}");
    let back: wrapt_threads_api::Thread = serde_json::from_str(&raw).unwrap();
    assert_eq!(back, thread);
}

// ---- GET /threads/repos/available (OV4h) --------------------------------------------------

const AVAILABLE: &str = "/api/v1/threads/repos/available";

/// The installation covers these; the allow-list (`acme/app`, `acme/docs`, `acme/infra`) adds
/// `acme/docs` and `acme/infra`, which the installation lacks.
fn installation() -> std::sync::Arc<FakeInstallation> {
    FakeInstallation::new(&[
        ("acme/web", true, "main"),
        ("Acme/Billing", true, "trunk"),
        ("acme/app", false, "develop"),
        ("other/tool", false, "main"),
        ("acme/api", true, "main"),
    ])
}

fn rows(body: &Value) -> Vec<&str> {
    body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["repo"].as_str().unwrap())
        .collect()
}

async fn available(api: &Api, token: &str, query: &str) -> crate::support::http::Reply {
    let url = if query.is_empty() {
        AVAILABLE.to_owned()
    } else {
        format!("{AVAILABLE}?{query}")
    };
    api.call(token, "GET", AVAILABLE, &url, &[], None).await
}

#[tokio::test]
async fn the_available_route_pages_the_installation_and_keeps_the_allow_list_entries_it_lacks() {
    let fake = installation();
    let api = Api::with_github(fake.clone()).await;
    // Default limit 50: everything on one page, sorted, allow-list entries merged in.
    let all = available(&api, "tok-admin", "").await;
    assert_eq!(all.status, 200, "{}", all.body);
    assert_eq!(all.body["source"], "github");
    assert_eq!(
        rows(&all.body),
        [
            "acme/api",
            "acme/app",
            "Acme/Billing",
            "acme/docs",
            "acme/infra",
            "acme/web",
            "other/tool"
        ]
    );
    assert_eq!(all.body["next_cursor"], Value::Null);
    let by_name = |name: &str| {
        all.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["repo"] == name)
            .unwrap()
            .clone()
    };
    let api_row = by_name("acme/api");
    assert_eq!(api_row["private"], true);
    assert_eq!(api_row["default_branch"], "main");
    assert_eq!(api_row["connection_id"], json!(fake.connection()));
    assert_eq!(by_name("acme/app")["private"], false);
    assert_eq!(by_name("Acme/Billing")["default_branch"], "trunk");
    // The allow-list entries the installation lacks stay in the picker, without metadata.
    for lacking in ["acme/docs", "acme/infra"] {
        let row = by_name(lacking);
        assert_eq!(row["private"], Value::Null, "{row}");
        assert_eq!(row["default_branch"], Value::Null);
        assert_eq!(row["connection_id"], Value::Null);
    }
    // The first page asks for a refresh; a later one does not.
    assert!(fake.queries.lock().unwrap()[0].refresh);

    // Pages of three, following next_cursor: no row twice, none missed.
    let first = available(&api, "tok-admin", "limit=3").await;
    assert_eq!(rows(&first.body), ["acme/api", "acme/app", "Acme/Billing"]);
    let cursor = first.body["next_cursor"].as_str().unwrap().to_owned();
    let second = available(&api, "tok-admin", &format!("limit=3&cursor={cursor}")).await;
    assert_eq!(second.status, 200, "{}", second.body);
    assert_eq!(rows(&second.body), ["acme/docs", "acme/infra", "acme/web"]);
    let cursor = second.body["next_cursor"].as_str().unwrap().to_owned();
    let third = available(&api, "tok-admin", &format!("limit=3&cursor={cursor}")).await;
    assert_eq!(rows(&third.body), ["other/tool"]);
    assert_eq!(third.body["next_cursor"], Value::Null);
    assert!(
        !fake.queries.lock().unwrap().last().unwrap().refresh,
        "a later page does not refresh"
    );

    // Search is a case-insensitive substring, over installation and allow-list entries alike.
    let q = available(&api, "tok-admin", "q=ACME/D").await;
    assert_eq!(rows(&q.body), ["acme/docs"]);
    let q = available(&api, "tok-admin", "q=BILL").await;
    assert_eq!(rows(&q.body), ["Acme/Billing"]);
    assert!(
        !fake.queries.lock().unwrap().last().unwrap().refresh,
        "a search does not refresh"
    );
}

#[tokio::test]
async fn the_available_route_marks_bound_repos_by_a_case_insensitive_match() {
    let fake = installation();
    let api = Api::with_github(fake.clone()).await;
    // The installation spells it `Acme/Billing`; the binding keeps its own spelling.
    let p = api.fx.pproject("App", &[("acme/billing", "release")]).await;
    let url = format!("project={p}");
    let reply = available(&api, "tok-admin", &url).await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    let bound: Vec<(&str, bool, Option<&str>)> = reply.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["repo"].as_str().unwrap(),
                r["bound"].as_bool().unwrap(),
                r["base_branch"].as_str(),
            )
        })
        .collect();
    assert!(
        bound.contains(&("Acme/Billing", true, Some("release"))),
        "{bound:?}"
    );
    assert_eq!(
        bound.iter().filter(|(_, b, _)| *b).count(),
        1,
        "one repository, one mark: {bound:?}"
    );
    assert_eq!(
        api.fx.bindings.repos().len(),
        1,
        "no second binding appears"
    );
}

#[tokio::test]
async fn the_available_route_is_for_admins_and_the_admins_of_the_project() {
    let api = Api::with_github(installation()).await;
    let p = api.fx.pproject("App", &[]).await;
    api.fx
        .projects
        .member(p, user(1), wrapt_projects_api::ProjectRole::Admin);
    api.fx
        .projects
        .member(p, user(2), wrapt_projects_api::ProjectRole::Member);
    let named = "project=app";
    assert_eq!(available(&api, "tok-admin", "").await.status, 200);
    assert_eq!(available(&api, "tok-admin", named).await.status, 200);
    // Ann administers the project: allowed for it, not without naming one.
    assert_eq!(available(&api, "tok-ann", named).await.status, 200);
    assert_eq!(available(&api, "tok-ann", "").await.status, 403);
    // Bob is a plain member of it, the agent and the guest have no access.
    assert_eq!(available(&api, "tok-bob", named).await.status, 403);
    assert_eq!(available(&api, "tok-agent", named).await.status, 403);
    assert_eq!(available(&api, "tok-agent", "").await.status, 403);
    assert_eq!(available(&api, "tok-guest", named).await.status, 403);
}

#[tokio::test]
async fn a_restricted_admin_token_cannot_discover_by_naming_a_project() {
    // An admin token scoped to `tasks:read` (or only `threads:read`) fails
    // the admin check; naming a project must not let the workspace role in through the back.
    let api = Api::with_github(installation()).await;
    api.fx.pproject("App", &[]).await;
    for token in ["tok-admin-tasks-read", "tok-admin-threads-read"] {
        assert_eq!(
            available(&api, token, "project=app").await.status,
            403,
            "{token}"
        );
        assert_eq!(available(&api, token, "").await.status, 403, "{token}");
    }
    assert_eq!(
        available(&api, "tok-admin", "project=app").await.status,
        200
    );
}

#[tokio::test]
async fn the_available_route_rejects_a_bad_limit_or_cursor_and_a_cursor_of_another_search() {
    let api = Api::with_github(installation()).await;
    for query in ["limit=0", "limit=201", "limit=abc", "cursor=not-a-cursor"] {
        let reply = available(&api, "tok-admin", query).await;
        assert_eq!(reply.status, 400, "{query}: {}", reply.body);
        assert_eq!(reply.code(), "invalid_query", "{query}");
    }
    assert_eq!(
        available(&api, "tok-admin", "limit=200").await.status,
        200,
        "200 is the largest page"
    );
    // A cursor belongs to the search it was issued for.
    let page = available(&api, "tok-admin", "limit=2&q=acme").await;
    let cursor = page.body["next_cursor"].as_str().unwrap().to_owned();
    let other = available(
        &api,
        "tok-admin",
        &format!("limit=2&q=other&cursor={cursor}"),
    )
    .await;
    assert_eq!(other.status, 400, "{}", other.body);
    assert_eq!(other.code(), "cursor_mismatch");
    let same = available(
        &api,
        "tok-admin",
        &format!("limit=2&q=acme&cursor={cursor}"),
    )
    .await;
    assert_eq!(same.status, 200, "{}", same.body);
}

#[tokio::test]
async fn without_a_connection_the_available_route_lists_the_allow_list_and_the_old_route_is_unchanged()
 {
    let api = Api::new().await;
    let all = available(&api, "tok-admin", "").await;
    assert_eq!(all.status, 200, "{}", all.body);
    assert_eq!(all.body["source"], "allow_list");
    assert_eq!(rows(&all.body), ["acme/app", "acme/docs", "acme/infra"]);
    assert!(all.body["items"].as_array().unwrap().iter().all(|r| {
        r["private"].is_null() && r["default_branch"].is_null() && r["connection_id"].is_null()
    }));
    // Paged and searched in memory.
    let page = available(&api, "tok-admin", "limit=2").await;
    assert_eq!(rows(&page.body), ["acme/app", "acme/docs"]);
    let cursor = page.body["next_cursor"].as_str().unwrap().to_owned();
    let rest = available(&api, "tok-admin", &format!("limit=2&cursor={cursor}")).await;
    assert_eq!(rows(&rest.body), ["acme/infra"]);
    assert_eq!(rest.body["next_cursor"], Value::Null);
    assert_eq!(
        rows(&available(&api, "tok-admin", "q=INFRA").await.body),
        ["acme/infra"]
    );

    // The old route is exactly what it was: a bare array in configuration order.
    let old = api.call("tok-admin", "GET", REPOS, REPOS, &[], None).await;
    assert_eq!(
        old.body,
        json!([
            {"repo": "acme/app", "bound": false, "base_branch": null},
            {"repo": "acme/docs", "bound": false, "base_branch": null},
            {"repo": "acme/infra", "bound": false, "base_branch": null},
        ])
    );
}

#[tokio::test]
async fn the_old_repo_route_ignores_the_installation() {
    let api = Api::with_github(installation()).await;
    let old = api.call("tok-admin", "GET", REPOS, REPOS, &[], None).await;
    let names: Vec<&str> = old
        .body
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["repo"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["acme/app", "acme/docs", "acme/infra"]);
}

// ---- The allow-list check accepts what the installation covers (OV4h) ----------------------

async fn thread_in(fx: &Fx, project: Uuid) -> Result<(), ThreadsError> {
    fx.service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "x", "project": project})),
        )
        .await
        .map(|_| ())
}

#[tokio::test]
async fn a_project_bound_to_an_installation_only_repo_starts_a_thread_until_it_is_dropped() {
    let fake = installation();
    let fx = Fx::with_github(fake.clone()).await;
    // `acme/web` is not on the allow-list; the installation covers it.
    assert!(!fx.deps.repos.iter().any(|r| r == "acme/web"));
    let project = fx
        .pproject("Web", &[("acme/web", "main"), ("ACME/billing", "main")])
        .await;
    thread_in(&fx, project).await.unwrap();
    assert_eq!(
        thread_repos(&fx, 1).await,
        [
            ("ACME/billing".to_owned(), "main".to_owned()),
            ("acme/web".to_owned(), "main".to_owned())
        ]
    );
    // The installation stops covering it: refused like a removed allow-list entry.
    fake.drop_repo("acme/web");
    let error = thread_in(&fx, project).await.unwrap_err();
    assert_eq!(invalid_pointers(&error), ["/project"]);
    assert!(
        format!("{error:?}").contains("no longer allowed"),
        "{error:?}"
    );
    // An allow-list entry needs no installation.
    let docs = fx.pproject("Docs", &[("acme/docs", "main")]).await;
    thread_in(&fx, docs).await.unwrap();
}

#[tokio::test]
async fn the_allow_check_asks_the_installation_once_per_request() {
    let fake = installation();
    let fx = Fx::with_github(fake.clone()).await;
    let project = fx
        .pproject(
            "Many",
            &[
                ("acme/web", "main"),
                ("acme/api", "main"),
                ("other/tool", "main"),
            ],
        )
        .await;
    thread_in(&fx, project).await.unwrap();
    assert_eq!(
        fake.covers_calls.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[tokio::test]
async fn without_a_connection_an_unlisted_repo_is_still_refused() {
    let fx = Fx::new().await;
    let project = fx.pproject("Web", &[("acme/web", "main")]).await;
    let error = thread_in(&fx, project).await.unwrap_err();
    assert_eq!(invalid_pointers(&error), ["/project"]);
}

#[tokio::test]
async fn a_loop_machine_spec_and_a_pr_link_refuse_a_repo_only_the_installation_covers() {
    use wrapt_threads::{LoopRunError, create_loop_run};
    // Discovery widens what an admin may bind to a project, never what a loop author or a
    // thread participant may name: `acme/web` is covered but nobody added it.
    let fx = Fx::with_github(installation()).await;
    let mut spec = crate::loop_runs::spec(crate::loop_runs::RUN);
    spec.machine = json!({"repos": [{"repo": "acme/web", "base_branch": "main"}]});
    let refused = create_loop_run(&fx.deps, &fx.system_cx(), spec)
        .await
        .unwrap_err();
    assert!(matches!(refused, LoopRunError::Rejected(_)), "{refused:?}");
    let key = fx.start("work").await.summary.key;
    let link = wrapt_threads_api::LinkPr {
        repo: "acme/web".to_owned(),
        number: 7,
        url: "https://github.example/acme/web/pull/7".to_owned(),
        head_branch: None,
    };
    let error = fx
        .service
        .link_pr(&fx.cx(member(1)), &key, link)
        .await
        .unwrap_err();
    assert_eq!(invalid_pointers(&error), ["/repo"]);
    fx.close().await;
}
