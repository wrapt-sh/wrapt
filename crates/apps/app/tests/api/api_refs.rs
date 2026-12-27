//! The refs endpoints through the assembled HTTP app (plan KR10a D15): batch and single
//! resolution, the links page with its cursor, every JSON body validated against the generated
//! OpenAPI document. Entities, links, merges, deletions and ACLs are made with the graph
//! library, as its own tests do. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;
use support::spec::Spec;
use support::{
    GADGETS, GD, MAYA, TOM, TestApp, WG, WIDGETS, app_with, body_json, gadgets, header_of,
    http_app, load_fixture_people, send, session_cx, sign_in, widgets,
};
use uuid::Uuid;
use wrapt_core::principal::{DataClass, Role};
use wrapt_db::Tx;
use wrapt_graph::{Access, Acl, LinkSource, NewChild, NewEntity, NewLink, Visibility};
use wrapt_http::HttpApp;

/// The app with both fixture modules, their key sequences and the registry synced, the
/// development users seeded and the HTTP app assembled.
async fn setup() -> (TestApp, HttpApp) {
    let t = app_with(vec![widgets(), gadgets()]).await;
    support::create_fixture_sequences(&t.test).await;
    let cx = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    load_fixture_people(&t).await;
    let app = http_app(&t);
    (t, app)
}

fn spec(t: &TestApp) -> Spec {
    Spec::new(&wrapt_app::http::document(&t.app).unwrap())
}

fn restricted_to(principals: &[Uuid], data_class: Option<DataClass>) -> Acl {
    Acl {
        visibility: Visibility::Restricted,
        principals: principals.to_vec(),
        data_class,
    }
}

fn gated(class: DataClass) -> Acl {
    Acl {
        data_class: Some(class),
        ..Acl::org()
    }
}

async fn register(t: &TestApp, prefix: wrapt_core::refs::Prefix, title: &str, acl: Acl) -> Uuid {
    let schema = if prefix == WG { WIDGETS } else { GADGETS };
    let cx = session_cx(t, MAYA, Role::Admin, 0);
    let mut tx = Tx::begin(t.test.db(), schema, &cx).await.unwrap();
    let id = Uuid::now_v7();
    t.app
        .platform
        .graph
        .register_entity(
            &mut tx,
            NewEntity {
                id,
                prefix,
                title: title.to_owned(),
                chip_state: Some("open".to_owned()),
                acl,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    id
}

async fn widget(t: &TestApp, title: &str) -> Uuid {
    register(t, WG, title, Acl::org()).await
}

async fn gadget(t: &TestApp, title: &str) -> Uuid {
    register(t, GD, title, Acl::org()).await
}

async fn link(t: &TestApp, from: Uuid, to: Uuid, kind: &str) {
    let cx = session_cx(t, MAYA, Role::Admin, 0);
    let mut tx = Tx::begin(t.test.db(), WIDGETS, &cx).await.unwrap();
    let created = t
        .app
        .platform
        .graph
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
    assert!(created);
    tx.commit().await.unwrap();
}

async fn in_widgets<F, Fut>(t: &TestApp, f: F)
where
    F: FnOnce(wrapt_graph::Graph, Tx) -> Fut,
    Fut: std::future::Future<Output = Tx>,
{
    let cx = session_cx(t, MAYA, Role::Admin, 0);
    let tx = Tx::begin(t.test.db(), WIDGETS, &cx).await.unwrap();
    let tx = f(t.app.platform.graph.clone(), tx).await;
    tx.commit().await.unwrap();
}

async fn delete(t: &TestApp, id: Uuid) {
    in_widgets(t, |g, mut tx| async move {
        g.delete(&mut tx, id).await.unwrap();
        tx
    })
    .await;
}

async fn merge(t: &TestApp, loser: Uuid, winner: Uuid) {
    in_widgets(t, |g, mut tx| async move {
        g.merge(&mut tx, loser, winner).await.unwrap();
        tx
    })
    .await;
}

fn request(path: &str, cookie: &str) -> Request<Body> {
    Request::builder()
        .uri(path)
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap()
}

/// `GET path` as the cookie's user; expects `status` and, for 200, validates the body against
/// the document operation `template`.
async fn ok(t: &TestApp, app: &HttpApp, cookie: &str, path: &str, template: &str) -> Value {
    let res = send(app, request(path, cookie), None).await;
    assert_eq!(res.status(), StatusCode::OK, "{path}");
    let body = body_json(res).await;
    spec(t).check("GET", template, 200, "application/json", &body);
    body
}

async fn problem(app: &HttpApp, cookie: &str, path: &str, status: StatusCode, code: &str) -> Value {
    let res = send(app, request(path, cookie), None).await;
    assert_eq!(res.status(), status, "{path}");
    assert!(header_of(&res, "content-type").starts_with("application/problem+json"));
    let body = body_json(res).await;
    assert_eq!(body["code"], code, "{body}");
    body
}

const RESOLVE: &str = "/api/v1/refs:resolve";
const ONE: &str = "/api/v1/refs/{ref}";
const LINKS: &str = "/api/v1/refs/{ref}/links";

// ------------------------------------------------------------------------------ resolve

#[tokio::test]
async fn a_batch_resolves_in_request_order_with_every_state() {
    let (t, app) = setup().await;
    let active = widget(&t, "Sprocket").await; // WG-1
    register(&t, WG, "Payroll", gated(DataClass::CrmPii)).await; // WG-2: restricted for Tom
    let trash = widget(&t, "Trash").await; // WG-3
    let loser = widget(&t, "Old").await; // WG-4
    let winner = widget(&t, "New").await; // WG-5
    register(&t, WG, "Secret", restricted_to(&[MAYA.as_uuid()], None)).await; // WG-6
    delete(&t, trash).await;
    merge(&t, loser, winner).await;
    let tom = sign_in(&app, TOM).await;

    let body = ok(
        &t,
        &app,
        &tom,
        &format!("{RESOLVE}?refs=WG-1,WG-2,WG-3,WG-4,WG-6,ZZ-9,WG-99,wg-5"),
        RESOLVE,
    )
    .await;
    let items = body["items"].as_array().unwrap();
    let states: Vec<&str> = items.iter().map(|i| i["state"].as_str().unwrap()).collect();
    assert_eq!(
        states,
        [
            "active",
            "restricted",
            "deleted",
            "merged",
            "unavailable",
            "unavailable",
            "unavailable",
            "active"
        ]
    );

    let first = &items[0];
    assert_eq!(first["ref"], "WG-1");
    assert_eq!(first["canonical_ref"], "WG-1");
    assert_eq!(first["id"], active.to_string());
    assert_eq!(first["module"], "widgets");
    assert_eq!(first["entity_type"], "widget");
    assert_eq!(first["title"], "Sprocket");
    assert_eq!(first["chip_state"], "open");
    assert_eq!(first["url"], "/widgets/WG-1");
    assert!(first.get("redirected_from").is_none(), "{first}");

    // restricted: module and type, no title
    let restricted = &items[1];
    assert_eq!(restricted["module"], "widgets");
    assert!(restricted["title"].is_null() && restricted["url"].is_null());
    // deleted: a bare key
    assert!(items[2]["title"].is_null());
    assert_eq!(items[2]["canonical_ref"], "WG-3");
    // merged: the survivor, with the ask in redirected_from
    assert_eq!(items[3]["ref"], "WG-4");
    assert_eq!(items[3]["canonical_ref"], "WG-5");
    assert_eq!(items[3]["redirected_from"], "WG-4");
    assert_eq!(items[3]["url"], "/widgets/WG-5");
    // unavailable (unknown prefix, unknown number, outside the ACL) look alike, and nullable
    // members are present as null
    for i in [4, 5, 6] {
        let item = &items[i];
        assert_eq!(item["canonical_ref"], item["ref"], "{item}");
        for member in ["id", "module", "entity_type", "title", "chip_state", "url"] {
            assert!(item[member].is_null(), "{member} of {item}");
        }
        assert!(item.get("redirected_from").is_none());
    }
    assert_eq!(items[4]["ref"], "WG-6");
    // input is case-insensitive
    assert_eq!(items[7]["ref"], "WG-5");
}

#[tokio::test]
async fn a_malformed_ref_is_invalid_query_naming_its_position() {
    let (_t, app) = setup().await;
    let cookie = sign_in(&app, MAYA).await;
    let body = problem(
        &app,
        &cookie,
        &format!("{RESOLVE}?refs=WG-1,not%20a%20ref,WG-2"),
        StatusCode::BAD_REQUEST,
        "invalid_query",
    )
    .await;
    assert_eq!(body["errors"][0]["pointer"], "/refs/1", "{body}");
    assert!(body["detail"].as_str().unwrap().contains('2'), "{body}");
}

#[tokio::test]
async fn the_batch_takes_one_to_a_hundred_refs() {
    let (_t, app) = setup().await;
    let cookie = sign_in(&app, MAYA).await;
    for path in [
        RESOLVE.to_owned(),
        format!("{RESOLVE}?refs="),
        format!("{RESOLVE}?refs=WG-1&refs=WG-2"),
        format!("{RESOLVE}?refs=WG-1&other=1"),
    ] {
        problem(
            &app,
            &cookie,
            &path,
            StatusCode::BAD_REQUEST,
            "invalid_query",
        )
        .await;
    }
    let hundred: Vec<String> = (1..=100).map(|n| format!("WG-{n}")).collect();
    let res = send(
        &app,
        request(&format!("{RESOLVE}?refs={}", hundred.join(",")), &cookie),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let more: Vec<String> = (1..=101).map(|n| format!("WG-{n}")).collect();
    problem(
        &app,
        &cookie,
        &format!("{RESOLVE}?refs={}", more.join(",")),
        StatusCode::BAD_REQUEST,
        "invalid_query",
    )
    .await;
}

#[tokio::test]
async fn the_refs_need_a_signed_in_caller() {
    let (_t, app) = setup().await;
    for path in [
        format!("{RESOLVE}?refs=WG-1"),
        "/api/v1/refs/WG-1".to_owned(),
        "/api/v1/refs/WG-1/links".to_owned(),
    ] {
        let res = send(
            &app,
            Request::builder().uri(&path).body(Body::empty()).unwrap(),
            None,
        )
        .await;
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
}

// ------------------------------------------------------------------------------ one ref

#[tokio::test]
async fn a_single_ref_resolves_and_the_anchor_is_ignored_for_identity() {
    let (t, app) = setup().await;
    let id = widget(&t, "Sprocket").await;
    let tom = sign_in(&app, TOM).await;

    let plain = ok(&t, &app, &tom, "/api/v1/refs/WG-1", ONE).await;
    assert_eq!(plain["state"], "active");
    assert_eq!(plain["id"], id.to_string());
    for anchored in ["WG-1@01:40", "WG-1%2301ab"] {
        let body = ok(&t, &app, &tom, &format!("/api/v1/refs/{anchored}"), ONE).await;
        assert_eq!(body["id"], id.to_string(), "{anchored}");
        assert_eq!(body["canonical_ref"], "WG-1", "{anchored}");
        assert_eq!(body["ref"], "WG-1", "{anchored}");
    }
}

#[tokio::test]
async fn a_child_ref_arrives_percent_encoded() {
    let (t, app) = setup().await;
    let parent = widget(&t, "Sprocket").await;
    let child = Uuid::now_v7();
    in_widgets(&t, |g, mut tx| async move {
        g.register_child(
            &mut tx,
            NewChild {
                id: child,
                parent,
                kind: "part".to_owned(),
                title: "Cog".to_owned(),
                chip_state: None,
                acl: Acl::org(),
            },
        )
        .await
        .unwrap();
        tx
    })
    .await;
    let tom = sign_in(&app, TOM).await;
    let body = ok(&t, &app, &tom, "/api/v1/refs/WG-1%2Fpart-1", ONE).await;
    assert_eq!(body["id"], child.to_string());
    assert_eq!(body["canonical_ref"], "WG-1/part-1");
    assert_eq!(body["url"], "/widgets/WG-1/parts/1");
}

#[tokio::test]
async fn an_unknown_or_invisible_ref_is_200_unavailable_never_404() {
    let (t, app) = setup().await;
    register(&t, WG, "Secret", restricted_to(&[MAYA.as_uuid()], None)).await;
    let tom = sign_in(&app, TOM).await;
    for path in ["WG-1", "WG-404", "ZZ-1", "gx:nobody"] {
        let body = ok(&t, &app, &tom, &format!("/api/v1/refs/{path}"), ONE).await;
        assert_eq!(body["state"], "unavailable", "{path}");
        assert!(body["id"].is_null() && body["title"].is_null(), "{body}");
    }
    problem(
        &app,
        &tom,
        "/api/v1/refs/not%20a%20ref",
        StatusCode::BAD_REQUEST,
        "invalid_query",
    )
    .await;
}

// ------------------------------------------------------------------------------ links

/// WG-1 is the target: it blocks WG-2 and WG-3, is attached to WG-4, is about GD-1, and WG-5 is
/// about it.
async fn linked(t: &TestApp) -> Uuid {
    let target = widget(t, "Target").await;
    let w2 = widget(t, "Second").await;
    let w3 = widget(t, "Third").await;
    let w4 = widget(t, "Fourth").await;
    let w5 = widget(t, "Fifth").await;
    let g1 = gadget(t, "Dial").await;
    link(t, target, w2, "fx_blocks").await;
    link(t, target, w3, "fx_blocks").await;
    link(t, target, w4, "attached").await;
    link(t, target, g1, "about").await;
    link(t, w5, target, "about").await;
    target
}

fn item_count(page: &Value) -> usize {
    page["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["items"].as_array().unwrap().len())
        .sum()
}

#[tokio::test]
async fn links_are_grouped_by_kind_and_entity_type() {
    let (t, app) = setup().await;
    linked(&t).await;
    let tom = sign_in(&app, TOM).await;
    let page = ok(&t, &app, &tom, "/api/v1/refs/WG-1/links", LINKS).await;
    assert!(page["next_cursor"].is_null());
    assert_eq!(item_count(&page), 5);
    let groups = page["groups"].as_array().unwrap();
    let mut seen = Vec::new();
    for g in groups {
        let key = (
            g["kind"].as_str().unwrap().to_owned(),
            g["entity_type"].as_str().unwrap().to_owned(),
        );
        assert!(!seen.contains(&key), "a group repeats: {key:?}");
        for item in g["items"].as_array().unwrap() {
            assert_eq!(item["kind"], key.0);
            assert_eq!(item["other"]["entity_type"], key.1);
        }
        seen.push(key);
    }
    for expected in [
        ("fx_blocks", "widget"),
        ("attached", "widget"),
        ("about", "gadget"),
        ("about", "widget"),
    ] {
        assert!(
            seen.contains(&(expected.0.to_owned(), expected.1.to_owned())),
            "{expected:?} in {seen:?}"
        );
    }

    let blocks = groups.iter().find(|g| g["kind"] == "fx_blocks").unwrap();
    let item = &blocks["items"][0];
    assert_eq!(item["direction"], "out");
    assert_eq!(item["source"], "user");
    assert!(item["anchor"].is_null());
    assert!(item["created_at"].is_string());
    assert_eq!(item["other"]["module"], "widgets");
    assert!(item["other"]["title"].is_string());
    assert!(item["other"]["ref"].as_str().unwrap().starts_with("WG-"));
    let incoming = groups
        .iter()
        .find(|g| g["kind"] == "about" && g["entity_type"] == "widget")
        .unwrap();
    assert_eq!(incoming["items"][0]["direction"], "in");
}

#[tokio::test]
async fn the_filters_narrow_the_page() {
    let (t, app) = setup().await;
    linked(&t).await;
    let tom = sign_in(&app, TOM).await;
    let count = |q: &'static str| {
        let (t, app, tom) = (&t, &app, tom.clone());
        async move {
            let page = ok(t, app, &tom, &format!("/api/v1/refs/WG-1/links?{q}"), LINKS).await;
            item_count(&page)
        }
    };
    assert_eq!(count("direction=out").await, 4);
    assert_eq!(count("direction=in").await, 1);
    assert_eq!(count("direction=both").await, 5);
    assert_eq!(count("kind=fx_blocks").await, 2);
    assert_eq!(count("prefix=GD").await, 1);
    problem(
        &app,
        &tom,
        "/api/v1/refs/WG-1/links?direction=sideways",
        StatusCode::BAD_REQUEST,
        "invalid_query",
    )
    .await;
    for bad in [
        "limit=0",
        "limit=201",
        "limit=x",
        "prefix=lower%20case",
        "nope=1",
    ] {
        problem(
            &app,
            &tom,
            &format!("/api/v1/refs/WG-1/links?{bad}"),
            StatusCode::BAD_REQUEST,
            "invalid_query",
        )
        .await;
    }
}

#[tokio::test]
async fn the_cursor_continues_the_first_page() {
    let (t, app) = setup().await;
    linked(&t).await;
    let tom = sign_in(&app, TOM).await;
    let mut seen = Vec::new();
    let mut path = "/api/v1/refs/WG-1/links?limit=2".to_owned();
    let mut pages = 0;
    loop {
        let page = ok(&t, &app, &tom, &path, LINKS).await;
        pages += 1;
        for g in page["groups"].as_array().unwrap() {
            for item in g["items"].as_array().unwrap() {
                seen.push(item["link_id"].as_str().unwrap().to_owned());
            }
        }
        match page["next_cursor"].as_str() {
            Some(cursor) => {
                assert_eq!(item_count(&page), 2);
                path = format!("/api/v1/refs/WG-1/links?limit=2&cursor={cursor}");
            }
            None => break,
        }
    }
    assert_eq!(pages, 3);
    assert_eq!(seen.len(), 5);
    let mut unique = seen.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 5, "no item twice: {seen:?}");
}

#[tokio::test]
async fn a_cursor_that_does_not_decode_is_invalid_query() {
    let (t, app) = setup().await;
    linked(&t).await;
    let tom = sign_in(&app, TOM).await;
    let not_json = URL_SAFE_NO_PAD.encode(b"hello");
    let wrong_shape = URL_SAFE_NO_PAD.encode(br#"{"t": 1}"#);
    for cursor in ["!!!", "", &not_json, &wrong_shape] {
        problem(
            &app,
            &tom,
            &format!("/api/v1/refs/WG-1/links?cursor={cursor}"),
            StatusCode::BAD_REQUEST,
            "invalid_query",
        )
        .await;
    }
}

#[tokio::test]
async fn a_cursor_of_another_query_is_cursor_mismatch_and_limit_may_change() {
    let (t, app) = setup().await;
    linked(&t).await;
    let maya = sign_in(&app, MAYA).await;
    let base = "/api/v1/refs/WG-1/links";
    let page = ok(
        &t,
        &app,
        &maya,
        &format!("{base}?direction=out&limit=2"),
        LINKS,
    )
    .await;
    let cursor = page["next_cursor"].as_str().unwrap().to_owned();

    // the same query continues, with any limit
    let again = ok(
        &t,
        &app,
        &maya,
        &format!("{base}?direction=out&limit=3&cursor={cursor}"),
        LINKS,
    )
    .await;
    assert_eq!(item_count(&again), 2);

    for other in [
        format!("{base}?direction=in&limit=2&cursor={cursor}"),
        format!("{base}?direction=both&limit=2&cursor={cursor}"),
        format!("{base}?direction=out&kind=fx_blocks&cursor={cursor}"),
        format!("{base}?direction=out&prefix=WG&cursor={cursor}"),
        format!("{base}?direction=out&include_inactive=true&cursor={cursor}"),
        format!("/api/v1/refs/WG-2/links?direction=out&cursor={cursor}"),
    ] {
        problem(
            &app,
            &maya,
            &other,
            StatusCode::BAD_REQUEST,
            "cursor_mismatch",
        )
        .await;
    }
    // the same entity asked by its alias form (an anchor) is another source ref
    problem(
        &app,
        &maya,
        &format!("/api/v1/refs/WG-1@01:40/links?direction=out&cursor={cursor}"),
        StatusCode::BAD_REQUEST,
        "cursor_mismatch",
    )
    .await;
}

#[tokio::test]
async fn include_inactive_is_for_admins() {
    let (t, app) = setup().await;
    let target = linked(&t).await;
    let tom = sign_in(&app, TOM).await;
    let maya = sign_in(&app, MAYA).await;
    problem(
        &app,
        &tom,
        "/api/v1/refs/WG-1/links?include_inactive=true",
        StatusCode::FORBIDDEN,
        "forbidden",
    )
    .await;
    let page = ok(
        &t,
        &app,
        &maya,
        "/api/v1/refs/WG-1/links?include_inactive=true",
        LINKS,
    )
    .await;
    assert_eq!(item_count(&page), 5);

    // a deleted entity has links only for an admin who asks for the inactive
    delete(&t, target).await;
    problem(
        &app,
        &maya,
        "/api/v1/refs/WG-1/links",
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;
    ok(
        &t,
        &app,
        &maya,
        "/api/v1/refs/WG-1/links?include_inactive=true",
        LINKS,
    )
    .await;
}

#[tokio::test]
async fn the_links_of_an_invisible_ref_are_404() {
    let (t, app) = setup().await;
    widget(&t, "Open").await; // WG-1
    register(&t, WG, "Secret", restricted_to(&[MAYA.as_uuid()], None)).await; // WG-2
    register(&t, WG, "Payroll", gated(DataClass::CrmPii)).await; // WG-3
    let tom = sign_in(&app, TOM).await;
    ok(&t, &app, &tom, "/api/v1/refs/WG-1/links", LINKS).await;
    for r in ["WG-2", "WG-3", "WG-99", "ZZ-1"] {
        problem(
            &app,
            &tom,
            &format!("/api/v1/refs/{r}/links"),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
    }
}

// ------------------------------------------------------------------------------ projects

/// Isolation on, two projects (`halcyon`, `borealis`), Tom a member of `halcyon` only; WG-1 is in
/// `halcyon`, WG-2 in `borealis`, WG-3 has no project. Returns the project ids.
async fn two_projects(t: &TestApp) -> (Uuid, Uuid) {
    use wrapt_projects_api::{NewProject, ProjectRole, ProjectsService};
    let platform = &t.app.platform;
    let system = wrapt_core::Ctx::system("test", t.clock.clone());
    platform
        .settings
        .write_guarded(
            &system,
            wrapt_settings::GuardedWrite::for_key("projects.isolation").unwrap(),
            serde_json::json!(true),
        )
        .await
        .unwrap();
    let admin = session_cx(t, MAYA, Role::Admin, 0);
    let mut ids = Vec::new();
    for (slug, name) in [("halcyon", "Halcyon"), ("borealis", "Borealis")] {
        let project = platform
            .projects
            .create(
                &admin,
                NewProject {
                    slug: slug.to_owned(),
                    name: name.to_owned(),
                    description: String::new(),
                    currency: None,
                },
            )
            .await
            .unwrap();
        ids.push(project.id);
    }
    platform
        .projects
        .add_member(&admin, ids[0], TOM, ProjectRole::Member)
        .await
        .unwrap();
    for (title, project) in [
        ("In A", Some(ids[0])),
        ("In B", Some(ids[1])),
        ("Loose", None),
    ] {
        let id = widget(t, title).await;
        sqlx::query("UPDATE graph.entity SET project_id = $2 WHERE id = $1")
            .bind(id)
            .bind(project.map(|p| p.as_uuid()))
            .execute(t.test.admin())
            .await
            .unwrap();
    }
    platform.identity.evict_cached_all();
    (ids[0].as_uuid(), ids[1].as_uuid())
}

#[tokio::test]
async fn a_resolved_ref_names_its_project_to_members_only() {
    let (t, app) = setup().await;
    let (a, _b) = two_projects(&t).await;
    let tom = sign_in(&app, TOM).await;
    let maya = sign_in(&app, MAYA).await;

    // a member of halcyon: WG-1 names it; the other project's entity is as good as absent
    let one = ok(&t, &app, &tom, "/api/v1/refs/WG-1", ONE).await;
    assert_eq!(one["state"], "active");
    assert_eq!(
        one["project"],
        serde_json::json!({"id": a, "slug": "halcyon", "name": "Halcyon"})
    );
    let other = ok(&t, &app, &tom, "/api/v1/refs/WG-2", ONE).await;
    assert_eq!(other["state"], "unavailable", "{other}");
    assert!(other["title"].is_null() && other["url"].is_null() && other["id"].is_null());
    assert!(other.get("project").is_none(), "{other}");

    // the batch answers the same, in request order
    let batch = ok(
        &t,
        &app,
        &tom,
        &format!("{RESOLVE}?refs=WG-1,WG-2,WG-3"),
        "/api/v1/refs:resolve",
    )
    .await;
    let items = batch["items"].as_array().unwrap();
    assert_eq!(items[0]["project"]["slug"], "halcyon");
    assert_eq!(items[1]["state"], "unavailable");
    assert!(items[1]["title"].is_null() && items[1]["url"].is_null());
    assert!(items[1].get("project").is_none());
    // an entity with no project names none (and, while isolation is on, is not shown at all)
    assert!(items[2].get("project").is_none(), "{}", items[2]);

    // a workspace admin reaches every project
    let batch = ok(
        &t,
        &app,
        &maya,
        &format!("{RESOLVE}?refs=WG-1,WG-2"),
        "/api/v1/refs:resolve",
    )
    .await;
    assert_eq!(batch["items"][0]["project"]["slug"], "halcyon");
    assert_eq!(batch["items"][1]["project"]["slug"], "borealis");
    assert_eq!(batch["items"][1]["title"], "In B");
}

#[tokio::test]
async fn a_resolved_ref_lists_the_shared_projects_the_caller_is_in() {
    let (t, app) = setup().await;
    let (_a, b) = two_projects(&t).await;
    let tom = sign_in(&app, TOM).await;
    let maya = sign_in(&app, MAYA).await;
    // WG-1 (halcyon) is shared with borealis (the graph array is Meetings' to write; a fixture
    // writes it directly here to test the resolver's answer).
    sqlx::query(
        "UPDATE graph.entity SET shared_project_ids = ARRAY[$1::uuid] WHERE title = 'In A'",
    )
    .bind(b)
    .execute(t.test.admin())
    .await
    .unwrap();
    // an admin reaches borealis: the answer lists it, the home project stays in `project`
    let one = ok(&t, &app, &maya, "/api/v1/refs/WG-1", ONE).await;
    assert_eq!(one["project"]["slug"], "halcyon");
    assert_eq!(one["shared_projects"][0]["slug"], "borealis", "{one}");
    let batch = ok(
        &t,
        &app,
        &maya,
        &format!("{RESOLVE}?refs=WG-1,WG-3"),
        "/api/v1/refs:resolve",
    )
    .await;
    assert_eq!(batch["items"][0]["shared_projects"][0]["slug"], "borealis");
    // a member of halcyon only is not told about a project they are not in
    let one = ok(&t, &app, &tom, "/api/v1/refs/WG-1", ONE).await;
    assert_eq!(one["project"]["slug"], "halcyon");
    assert!(one.get("shared_projects").is_none(), "{one}");
}

#[tokio::test]
async fn a_non_member_gets_no_project_and_no_title() {
    let (t, app) = setup().await;
    let _ = two_projects(&t).await;
    // Tom is not in borealis: nothing of WG-2 reaches him, and its links are a 404.
    let tom = sign_in(&app, TOM).await;
    let body = ok(&t, &app, &tom, "/api/v1/refs/WG-2", ONE).await;
    assert_eq!(body["state"], "unavailable");
    assert!(!body.to_string().contains("borealis") && !body.to_string().contains("In B"));
    problem(
        &app,
        &tom,
        "/api/v1/refs/WG-2/links",
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;
}

#[tokio::test]
async fn with_isolation_off_the_ref_names_the_project_it_has() {
    let (t, app) = setup().await;
    let id = widget(&t, "In Default").await;
    sqlx::query("UPDATE graph.entity SET project_id = $2 WHERE id = $1")
        .bind(id)
        .bind(wrapt_projects_api::DEFAULT_PROJECT_ID)
        .execute(t.test.admin())
        .await
        .unwrap();
    widget(&t, "No project").await;
    let tom = sign_in(&app, TOM).await;
    let first = ok(&t, &app, &tom, "/api/v1/refs/WG-1", ONE).await;
    assert_eq!(first["project"]["slug"], "default");
    let second = ok(&t, &app, &tom, "/api/v1/refs/WG-2", ONE).await;
    assert_eq!(second["state"], "active");
    assert!(
        second.get("project").is_none(),
        "a null project is omitted, not invented"
    );
}

/// The batch looks the distinct projects up once, not once per reference: 25
/// references of one project cost the statements of one.
#[tokio::test]
async fn the_batch_resolves_projects_in_one_lookup() {
    let (t, app) = setup().await;
    let (a, _b) = two_projects(&t).await;
    let tom = sign_in(&app, TOM).await;
    let mut keys = vec!["WG-1".to_owned()];
    for n in 4..=27 {
        let id = widget(&t, &format!("Many {n}")).await;
        sqlx::query("UPDATE graph.entity SET project_id = $2 WHERE id = $1")
            .bind(id)
            .bind(a)
            .execute(t.test.admin())
            .await
            .unwrap();
        keys.push(format!("WG-{n}"));
    }
    t.app.platform.identity.evict_cached_all();
    let run = |refs: String| {
        let (t, app, tom) = (&t, &app, &tom);
        async move {
            let capture = wrapt_testkit::statements::capture();
            let body = ok(t, app, tom, &format!("{RESOLVE}?refs={refs}"), RESOLVE).await;
            (body, capture.finish())
        }
    };
    run(keys[0].clone()).await; // warm the pool and caches
    let (one, one_log) = run(keys[0].clone()).await;
    let (many, many_log) = run(keys.join(",")).await;
    assert_eq!(one["items"].as_array().unwrap().len(), 1);
    let items = many["items"].as_array().unwrap();
    assert_eq!(items.len(), 25);
    assert!(items.iter().all(|i| i["project"]["slug"] == "halcyon"));
    assert_eq!(one_log.len(), many_log.len(), "{many_log:#?}");
}
