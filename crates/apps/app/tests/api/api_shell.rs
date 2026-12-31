//! The shell through the assembled app (SV8a T4, plan D13, D16): composition in both roles, the
//! mention-to-Inbox flow over HTTP with the worker's consumers, bootstrap `preferences`, and the
//! replay guard on comment writes. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use support::{
    MAYA, TOM, TestApp, app_pool, app_with, authenticate, body_json, build_on, config, http_app,
    load_fixture_people, send, sign_in,
};
use wrapt_app::ProcessRole;
use wrapt_core::id::UserId;
use wrapt_http::HttpApp;
use wrapt_testkit::TestDb;

struct Browser {
    cookie: String,
    csrf: String,
}

async fn setup() -> (TestApp, HttpApp, Browser, Browser) {
    let t = app_with(vec![]).await;
    let cx = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    // The shell's email consumer enqueues `shell.deliver` for a mention, which needs the queue
    // rows the startup reconcile writes.
    t.app
        .jobs
        .sync(t.test.db(), &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    load_fixture_people(&t).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let tom = browser(&t, &app, TOM).await;
    (t, app, maya, tom)
}

async fn browser(t: &TestApp, app: &HttpApp, user: UserId) -> Browser {
    let cookie = sign_in(app, user).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

fn request(
    method: &str,
    path: &str,
    br: &Browser,
    content_type: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, &br.cookie);
    if method != "GET" {
        b = b
            .header(header::ORIGIN, support::APP_ORIGIN)
            .header("x-csrf-token", &br.csrf);
    }
    for (name, value) in headers {
        b = b.header(*name, *value);
    }
    match body {
        Some(json) => {
            let bytes = serde_json::to_vec(json).unwrap();
            b.header(header::CONTENT_TYPE, content_type)
                .header(header::CONTENT_LENGTH, bytes.len())
                .body(Body::from(bytes))
                .unwrap()
        }
        None => b.body(Body::empty()).unwrap(),
    }
}

async fn call(
    app: &HttpApp,
    br: &Browser,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> (StatusCode, Value) {
    let ct = if method == "PATCH" {
        "application/merge-patch+json"
    } else {
        "application/json"
    };
    let res = send(app, request(method, path, br, ct, &[], body), None).await;
    let status = res.status();
    let bytes = http_body_util::BodyExt::collect(res.into_body())
        .await
        .unwrap()
        .to_bytes();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, json)
}

async fn drain(t: &TestApp) -> wrapt_testkit::events::DrainReport {
    wrapt_testkit::events::drain(&t.app.platform.events, t.test.db())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_shell_composes_in_both_roles_and_the_startup_checks_pass_on_a_migrated_database() {
    let test = TestDb::empty().await.unwrap();
    let cfg = config(&test, &[]);
    let server = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    wrapt_app::migrate::run(&server.app, Some(1)).await.unwrap();
    server.app.startup_checks(None).await.unwrap();
    assert!(server.app.module_ids().contains(&"shell"));

    // The worker role on the same migrated database: the same registrations, no listener.
    let cfg = config(&server.test, &[]);
    let worker = wrapt_app::build_with(
        cfg,
        ProcessRole::Worker,
        wrapt_app::Overrides {
            db: Some(app_pool(&server.test).await),
            ..wrapt_app::Overrides::default()
        },
    )
    .await
    .unwrap();
    assert!(worker.module_ids().contains(&"shell"));
    worker.startup_checks(None).await.unwrap();
    for consumer in [
        "inbox.items",
        "shell.notify",
        "shell.email",
        "comments.merged",
        "review.acl",
    ] {
        assert!(
            worker.platform.events.consumer_names().contains(&consumer),
            "{consumer}"
        );
    }
}

#[tokio::test]
async fn the_composed_review_api_lists_no_proposals_and_refuses_an_unregistered_kind() {
    let (t, app, maya, _tom) = setup().await;
    let spec = support::spec::Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    let (status, list) = call(&app, &maya, "GET", "/api/v1/review/proposals", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["items"], json!([]));
    assert_eq!(list["next_cursor"], Value::Null);
    spec.check(
        "GET",
        "/api/v1/review/proposals",
        200,
        "application/json",
        &list,
    );

    let (status, problem) = call(
        &app,
        &maya,
        "POST",
        "/api/v1/review/proposals",
        Some(&json!({
            "kind": "notes.unregistered",
            "payload": {},
            "idempotency_key": "review-smoke-1"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
    assert_eq!(problem["code"], "validation_failed", "{problem}");
    spec.check(
        "POST",
        "/api/v1/review/proposals",
        422,
        "application/problem+json",
        &problem,
    );
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_mention_on_a_task_reaches_the_inbox_and_can_be_marked_done() {
    let (t, app, maya, tom) = setup().await;
    let (status, created) = call(
        &app,
        &maya,
        "POST",
        "/api/v1/tasks",
        Some(&json!({"title": "Discuss me"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["key"], "T-1");

    let (status, comment) = call(
        &app,
        &maya,
        "POST",
        "/api/v1/comments",
        Some(&json!({"subject": "T-1", "body_md": "Please look, @tom"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{comment}");

    // before the worker runs, the Inbox is empty
    let (status, before) = call(&app, &tom, "GET", "/api/v1/inbox/items", None).await;
    assert_eq!(status, StatusCode::OK, "{before}");
    assert_eq!(before["items"], json!([]));

    let report = drain(&t).await;
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    assert!(report.blocked.is_empty(), "{report:?}");

    let (status, list) = call(&app, &tom, "GET", "/api/v1/inbox/items", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let items = list["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{list}");
    assert_eq!(items[0]["type_id"], "comments.mention");
    assert_eq!(items[0]["state"], "open");
    // the author is not notified about their own mention
    let (_, own) = call(&app, &maya, "GET", "/api/v1/inbox/items", None).await;
    assert_eq!(own["items"], json!([]));

    let id = items[0]["id"].as_str().unwrap();
    let (status, done) = call(
        &app,
        &tom,
        "POST",
        &format!("/api/v1/inbox/items/{id}:done"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["state"], "done");
    let (_, counts) = call(&app, &tom, "GET", "/api/v1/inbox/counts", None).await;
    assert_eq!(counts["needs_action"], 0, "{counts}");
}

#[tokio::test]
async fn bootstrap_carries_the_preferences_defaults_and_then_the_patched_ones() {
    let (_t, app, maya, _tom) = setup().await;
    let (status, boot) = call(&app, &maya, "GET", "/api/v1/bootstrap", None).await;
    assert_eq!(status, StatusCode::OK, "{boot}");
    assert_eq!(boot["preferences"]["theme"], "system");
    assert_eq!(boot["preferences"]["version"], 1);

    let (status, patched) = call(
        &app,
        &maya,
        "PATCH",
        "/api/v1/me/preferences",
        Some(&json!({"theme": "dark", "single_key_shortcuts": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{patched}");

    let (_, boot) = call(&app, &maya, "GET", "/api/v1/bootstrap", None).await;
    assert_eq!(boot["preferences"]["theme"], "dark");
    assert_eq!(boot["preferences"]["single_key_shortcuts"], false);
    assert_eq!(boot["preferences"]["version"], 2);
    // another user keeps the defaults
    let (_, other) = {
        let app2 = &app;
        let tom = browser(&_t, app2, TOM).await;
        call(app2, &tom, "GET", "/api/v1/bootstrap", None).await
    };
    assert_eq!(other["preferences"]["theme"], "system");
}

async fn create_comment(
    app: &HttpApp,
    br: &Browser,
    key: &str,
    body: &str,
) -> axum::http::Response<Body> {
    let payload = json!({"subject": "T-1", "body_md": body});
    send(
        app,
        request(
            "POST",
            "/api/v1/comments",
            br,
            "application/json",
            &[("idempotency-key", key)],
            Some(&payload),
        ),
        None,
    )
    .await
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_comment_replay_is_served_while_the_caller_can_read_the_subject_and_refused_after() {
    let (t, app, maya, tom) = setup().await;
    let (status, created) = call(
        &app,
        &maya,
        "POST",
        "/api/v1/tasks",
        Some(&json!({"title": "Open subject"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");

    let first = create_comment(
        &app,
        &tom,
        "comment-replay-1",
        "A remark nobody else may read",
    )
    .await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let first_body = body_json(first).await;

    let again = create_comment(
        &app,
        &tom,
        "comment-replay-1",
        "A remark nobody else may read",
    )
    .await;
    assert_eq!(again.status(), StatusCode::CREATED);
    assert_eq!(
        again
            .headers()
            .get("idempotent-replayed")
            .map(|v| v.to_str().unwrap()),
        Some("true")
    );
    assert_eq!(body_json(again).await, first_body);

    // The subject becomes restricted to Maya alone: Tom cannot read it any more.
    sqlx::query("UPDATE tasks.task SET visibility = 'restricted', acl_principals = $1")
        .bind([MAYA.as_uuid()].to_vec())
        .execute(t.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE graph.entity SET visibility = 'restricted', acl_principals = $1 WHERE id = $2",
    )
    .bind([MAYA.as_uuid()].to_vec())
    .bind(
        created["id"]
            .as_str()
            .unwrap()
            .parse::<uuid::Uuid>()
            .unwrap(),
    )
    .execute(t.test.admin())
    .await
    .unwrap();

    let refused = create_comment(
        &app,
        &tom,
        "comment-replay-1",
        "A remark nobody else may read",
    )
    .await;
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    let bytes = http_body_util::BodyExt::collect(refused.into_body())
        .await
        .unwrap()
        .to_bytes();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["code"], "conflict", "{text}");
    assert_eq!(body["completed_status"], 201, "{text}");
    assert!(
        !text.contains("nobody else"),
        "the body leaked the comment: {text}"
    );
}

/// Maya posts a task and mentions Tom in a comment; after the worker runs, Tom has one item
/// about the task. Returns the task's id and the item's id.
async fn tom_has_an_item(
    t: &TestApp,
    app: &HttpApp,
    maya: &Browser,
    tom: &Browser,
) -> (String, String) {
    let (status, task) = call(
        app,
        maya,
        "POST",
        "/api/v1/tasks",
        Some(&json!({"title": "Quarterly plan"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{task}");
    let (status, comment) = call(
        app,
        maya,
        "POST",
        "/api/v1/comments",
        Some(&json!({"subject": "T-1", "body_md": "Look at this, @tom"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{comment}");
    drain(t).await;
    let (_, list) = call(app, tom, "GET", "/api/v1/inbox/items", None).await;
    let id = list["items"][0]["id"].as_str().unwrap().to_owned();
    (task["id"].as_str().unwrap().to_owned(), id)
}

async fn restrict_to_maya(t: &TestApp, task: &str) {
    sqlx::query("UPDATE tasks.task SET visibility = 'restricted', acl_principals = $1")
        .bind([MAYA.as_uuid()].to_vec())
        .execute(t.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE graph.entity SET visibility = 'restricted', acl_principals = $1 WHERE id = $2",
    )
    .bind([MAYA.as_uuid()].to_vec())
    .bind(task.parse::<uuid::Uuid>().unwrap())
    .execute(t.test.admin())
    .await
    .unwrap();
}

async fn keyed(
    app: &HttpApp,
    br: &Browser,
    path: &str,
    key: &str,
    body: Option<&Value>,
) -> (StatusCode, bool, Value) {
    let res = send(
        app,
        request(
            "POST",
            path,
            br,
            "application/json",
            &[("idempotency-key", key)],
            body,
        ),
        None,
    )
    .await;
    let status = res.status();
    let replayed = res.headers().contains_key("idempotent-replayed");
    (status, replayed, body_json(res).await)
}

/// The retry of an Inbox mutation returns the first response while the caller can read the
/// item's subject, and is refused, with no content, once she cannot.
async fn assert_replays_then_refuses(path: &str, body: fn(&str) -> Option<Value>, which: &str) {
    let (t, app, maya, tom) = setup().await;
    let (task, id) = tom_has_an_item(&t, &app, &maya, &tom).await;
    let path = path.replace("{id}", &id);
    let body = body(&id);
    let key = format!("inbox-{which}-1");
    let (status, replayed, first) = keyed(&app, &tom, &path, &key, body.as_ref()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert!(!replayed);

    let (status, replayed, again) = keyed(&app, &tom, &path, &key, body.as_ref()).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert!(replayed, "the retry is a replay");
    assert_eq!(again, first);

    restrict_to_maya(&t, &task).await;
    let (status, _, refused) = keyed(&app, &tom, &path, &key, body.as_ref()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], "conflict", "{refused}");
    assert_eq!(refused["completed_status"], 200, "{refused}");
    // the problem names the request path (which holds the id); nothing else may name the item
    let mut doc = refused.clone();
    doc.as_object_mut().unwrap().remove("instance");
    let text = doc.to_string();
    assert!(
        !text.contains(&id) && !text.contains("Quarterly") && refused.get("items").is_none(),
        "the refusal carried content: {text}"
    );
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_done_retry_replays_while_the_subject_is_readable_and_is_refused_after() {
    Box::pin(assert_replays_then_refuses(
        "/api/v1/inbox/items/{id}:done",
        |_| None,
        "done",
    ))
    .await;
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_batch_update_retry_replays_while_the_subjects_are_readable_and_is_refused_after() {
    Box::pin(assert_replays_then_refuses(
        "/api/v1/inbox/items:batchUpdate",
        |id| Some(json!({"ids": [id], "action": "seen"})),
        "batch",
    ))
    .await;
}
