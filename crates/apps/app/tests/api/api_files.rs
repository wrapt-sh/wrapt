//! The files service through the assembled HTTP app (plan task 11): the adapter mounts the
//! routes, a browser session attaches a file to a task over REST (register, PUT to the
//! presigned URL on Garage, complete, metadata, `302`), the owner's visibility decides what
//! other users see, and a missing or unreachable store leaves the app serving with files
//! answering `503`. Every JSON success body is checked against the server's OpenAPI document.
//! Needs `WRAPT_TEST_DATABASE_URL`; the store tests need `WRAPT_TEST_S3_*` (they skip
//! without, and fail in CI).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::time::Instant;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use support::realtime::free_addr;
use support::spec::Spec;
use support::{
    MAYA, TOM, TestApp, app_with, authenticate, build_with_files, config, grant_platform_roles,
    http_app, load_fixture_people, send, sign_in,
};
use wrapt_core::id::UserId;
use wrapt_files::testing::GarageStore;
use wrapt_files::{FilesConfig, ObjectStore};
use wrapt_http::HttpApp;
use wrapt_testkit::TestDb;

struct Browser {
    cookie: String,
    csrf: String,
}

/// A 150-byte PNG-looking body (the signature is enough for the content sniffer).
fn png(len: usize) -> Vec<u8> {
    let mut data = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    data.resize(len, 0);
    data
}

fn client() -> reqwest::Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::new()
}

async fn browser(t: &TestApp, app: &HttpApp, user: UserId) -> Browser {
    let cookie = sign_in(app, user).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

fn request(method: &str, path: &str, br: &Browser, body: Option<&Value>) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, &br.cookie);
    if method != "GET" {
        b = b
            .header(header::ORIGIN, support::APP_ORIGIN)
            .header("x-csrf-token", &br.csrf);
    }
    match body {
        Some(json) => {
            let bytes = serde_json::to_vec(json).unwrap();
            b.header(header::CONTENT_TYPE, "application/json")
                .header(header::CONTENT_LENGTH, bytes.len())
                .body(Body::from(bytes))
                .unwrap()
        }
        None => b.body(Body::empty()).unwrap(),
    }
}

struct Reply {
    status: StatusCode,
    location: Option<String>,
    body: Value,
}

async fn call(
    app: &HttpApp,
    br: &Browser,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Reply {
    let res = send(app, request(method, path, br, body), None).await;
    let status = res.status();
    let location = res
        .headers()
        .get(header::LOCATION)
        .map(|v| v.to_str().unwrap().to_owned());
    let bytes = http_body_util::BodyExt::collect(res.into_body())
        .await
        .unwrap()
        .to_bytes();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    Reply {
        status,
        location,
        body,
    }
}

/// An app on a fresh database with the injected files setup, `T-1` created by Maya, and Maya
/// and Tom signed in.
struct World {
    t: TestApp,
    app: HttpApp,
    spec: Spec,
    maya: Browser,
    tom: Browser,
}

async fn world_with(
    settings: &[(&str, &str)],
    files: Option<(Arc<dyn ObjectStore>, FilesConfig)>,
) -> World {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, settings);
    let t = build_with_files(test, cfg, files).await;
    let cx = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    load_fixture_people(&t).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let tom = browser(&t, &app, TOM).await;
    let created = call(
        &app,
        &maya,
        "POST",
        "/api/v1/tasks",
        Some(&json!({"title": "Task with files"})),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["key"], "T-1");
    let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    World {
        t,
        app,
        spec,
        maya,
        tom,
    }
}

/// A world over Garage with a random bucket prefix; `None` when the store variables are unset.
async fn garage_world() -> Option<World> {
    let garage = GarageStore::connect().await?;
    garage.bucket("files").await;
    let store: Arc<dyn ObjectStore> = garage.store.clone();
    Some(world_with(&[], Some((store, FilesConfig::new(garage.prefix.clone())))).await)
}

fn register_body(name: &str, data: &[u8]) -> Value {
    json!({
        "filename": name, "content_type": "image/png", "size": data.len(),
        "purpose": "attachment", "owner_ref": "T-1",
    })
}

const UPLOADS: &str = "/api/v1/files/uploads";

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_file_is_attached_downloaded_and_removed_over_rest_on_garage() {
    let Some(w) = garage_world().await else {
        return;
    };
    let data = png(150);

    let r = call(
        &w.app,
        &w.maya,
        "POST",
        UPLOADS,
        Some(&register_body("logo.png", &data)),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    w.spec
        .check("POST", UPLOADS, 201, "application/json", &r.body);
    let id = r.body["upload_id"].as_str().unwrap().to_owned();
    assert_eq!(r.location.as_deref(), Some(&*format!("{UPLOADS}/{id}")));
    assert_eq!(r.body["mode"], "single");

    let put = client()
        .put(r.body["parts"][0]["url"].as_str().unwrap())
        .body(data.clone())
        .send()
        .await
        .unwrap();
    let put_status = put.status();
    assert!(
        put_status.is_success(),
        "{put_status}: {}",
        put.text().await.unwrap()
    );

    let done = call(
        &w.app,
        &w.maya,
        "POST",
        &format!("{UPLOADS}/{id}:complete"),
        Some(&json!({})),
    )
    .await;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);
    w.spec.check(
        "POST",
        "/api/v1/files/uploads/{id}:complete",
        200,
        "application/json",
        &done.body,
    );
    assert_eq!(done.body["status"], "ready");
    assert_eq!(done.body["owner_ref"], "T-1");
    assert_eq!(done.body["content_type"], "image/png");
    assert_eq!(done.body["size_bytes"], 150);

    // Tom sees an org-visible task's file; the metadata matches the completion.
    for br in [&w.maya, &w.tom] {
        let meta = call(&w.app, br, "GET", &format!("/api/v1/files/{id}"), None).await;
        assert_eq!(meta.status, StatusCode::OK, "{}", meta.body);
        w.spec.check(
            "GET",
            "/api/v1/files/{id}",
            200,
            "application/json",
            &meta.body,
        );
        assert_eq!(meta.body, done.body);
    }

    // The content is a 302 to a presigned URL that serves the bytes.
    let redirect = call(
        &w.app,
        &w.maya,
        "GET",
        &format!("/api/v1/files/{id}/content"),
        None,
    )
    .await;
    assert_eq!(redirect.status, StatusCode::FOUND);
    let location = redirect.location.expect("a Location");
    let got = client().get(&location).send().await.unwrap();
    assert!(got.status().is_success(), "{}", got.status());
    assert_eq!(got.bytes().await.unwrap().as_ref(), data.as_slice());

    // Removing it makes it unreadable.
    let removed = call(
        &w.app,
        &w.maya,
        "DELETE",
        &format!("/api/v1/files/{id}"),
        None,
    )
    .await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
    let gone = call(&w.app, &w.maya, "GET", &format!("/api/v1/files/{id}"), None).await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND, "{}", gone.body);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_restricted_task_hides_its_files_from_other_users() {
    let Some(w) = garage_world().await else {
        return;
    };
    let data = png(64);
    let r = call(
        &w.app,
        &w.maya,
        "POST",
        UPLOADS,
        Some(&register_body("secret.png", &data)),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    let id = r.body["upload_id"].as_str().unwrap().to_owned();
    client()
        .put(r.body["parts"][0]["url"].as_str().unwrap())
        .body(data)
        .send()
        .await
        .unwrap();
    let done = call(
        &w.app,
        &w.maya,
        "POST",
        &format!("{UPLOADS}/{id}:complete"),
        Some(&json!({})),
    )
    .await;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);

    // Restricted to Maya alone (an administrator is not exempt from the ACL).
    sqlx::query(
        "UPDATE graph.entity SET visibility = 'restricted', acl_principals = ARRAY[$1::uuid] \
         WHERE prefix = 'T' AND number = 1",
    )
    .bind(MAYA.as_uuid())
    .execute(w.t.test.admin())
    .await
    .unwrap();

    let meta = call(&w.app, &w.tom, "GET", &format!("/api/v1/files/{id}"), None).await;
    assert_eq!(meta.status, StatusCode::NOT_FOUND, "{}", meta.body);
    let content = call(
        &w.app,
        &w.tom,
        "GET",
        &format!("/api/v1/files/{id}/content"),
        None,
    )
    .await;
    assert_eq!(content.status, StatusCode::NOT_FOUND, "{}", content.body);
    let register = call(
        &w.app,
        &w.tom,
        "POST",
        UPLOADS,
        Some(&register_body("x.png", &png(10))),
    )
    .await;
    assert_eq!(register.status, StatusCode::NOT_FOUND, "{}", register.body);
    // Maya still sees it.
    let meta = call(&w.app, &w.maya, "GET", &format!("/api/v1/files/{id}"), None).await;
    assert_eq!(meta.status, StatusCode::OK, "{}", meta.body);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn without_a_store_section_files_answer_503_and_the_rest_keeps_serving() {
    let t = app_with(vec![]).await;
    let cx = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    load_fixture_people(&t).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let created = call(
        &app,
        &maya,
        "POST",
        "/api/v1/tasks",
        Some(&json!({"title": "No store"})),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);

    let r = call(
        &app,
        &maya,
        "POST",
        UPLOADS,
        Some(&register_body("a.png", &png(10))),
    )
    .await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.body);
    assert_eq!(r.body["code"], "service_unavailable");
    let meta = call(
        &app,
        &maya,
        "GET",
        "/api/v1/files/01900000-0000-7000-8000-000000000001",
        None,
    )
    .await;
    assert_eq!(
        meta.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        meta.body
    );
    // Other modules are unaffected.
    let list = call(&app, &maya, "GET", "/api/v1/tasks", None).await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.body);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn an_unreachable_store_at_startup_leaves_the_app_serving_and_files_unavailable() {
    // A closed local port: bucket creation (development) fails, the app builds anyway.
    let port = free_addr().port();
    let endpoint = format!("http://127.0.0.1:{port}");
    let settings = [
        ("WRAPT__FILES__S3__ENDPOINT", endpoint.as_str()),
        ("WRAPT__FILES__S3__REGION", "garage"),
        ("WRAPT__FILES__S3__FORCE_PATH_STYLE", "true"),
        ("WRAPT__FILES__S3__ACCESS_KEY_ID", "GK0unreachable"),
        ("WRAPT__FILES__S3__SECRET_ACCESS_KEY", "unreachable-secret"),
    ];
    let started = Instant::now();
    let w = world_with(&settings, None).await;
    assert!(
        started.elapsed() < std::time::Duration::from_secs(60),
        "the startup attempt is bounded"
    );
    assert!(
        !w.t.app.platform.files.store.is_available(),
        "the failed bucket check replaces the store with the unavailable one"
    );
    let r = call(
        &w.app,
        &w.maya,
        "POST",
        UPLOADS,
        Some(&register_body("a.png", &png(10))),
    )
    .await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.body);
    let list = call(&w.app, &w.maya, "GET", "/api/v1/tasks", None).await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.body);
}

#[tokio::test]
async fn the_document_lists_the_files_operations_under_the_files_tag() {
    let t = app_with(vec![]).await;
    let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    let ids = spec.operation_ids();
    for id in [
        "files_create_upload",
        "files_get_upload",
        "files_refresh_upload",
        "files_complete_upload",
        "files_get",
        "files_delete",
        "files_get_content",
    ] {
        assert!(ids.iter().any(|i| i == id), "{id} in {ids:?}");
    }
}

/// A world on the local-disk backend with `create_buckets = false`: its blob router is served on
/// an ephemeral port the configuration names as the blob origin.
struct LocalWorld {
    w: World,
    dir: tempfile::TempDir,
    origin: String,
}

async fn local_world() -> LocalWorld {
    let dir = tempfile::tempdir().unwrap();
    let addr = free_addr();
    let listen = addr.to_string();
    let origin = format!("http://{addr}");
    let dir_text = dir.path().to_str().unwrap().to_owned();
    let settings = [
        ("WRAPT__FILES__BACKEND", "local"),
        ("WRAPT__FILES__CREATE_BUCKETS", "false"),
        ("WRAPT__FILES__LOCAL__DIR", dir_text.as_str()),
        ("WRAPT__FILES__LOCAL__BLOB_LISTEN", listen.as_str()),
        ("WRAPT__FILES__LOCAL__BLOB_ORIGIN", origin.as_str()),
        ("WRAPT__AI__ANTHROPIC__API_KEY", "fictional-test-key"),
        ("WRAPT__FILES__LIMITS__SINGLE_MAX", "1000"),
        ("WRAPT__FILES__LIMITS__PART_SIZE", "5242880"),
    ];
    let w = world_with(&settings, None).await;
    let blob =
        w.t.app
            .platform
            .files
            .local_blob
            .clone()
            .expect("the local backend builds a blob listener");
    assert_eq!(blob.listen, addr);
    let router = wrapt_files::blob_router(
        blob.store.clone(),
        w.t.app.platform.clock.clone(),
        Some(w.t.app.platform.files_deps()),
    );
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    LocalWorld { w, dir, origin }
}

async fn complete(w: &World, id: &str, body: &Value) -> Reply {
    call(
        &w.app,
        &w.maya,
        "POST",
        &format!("{UPLOADS}/{id}:complete"),
        Some(body),
    )
    .await
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_file_is_uploaded_and_downloaded_through_the_blob_listener_on_the_local_backend() {
    // Keep the directory guard alive: `..` would drop the temp dir at once.
    let LocalWorld {
        w,
        origin,
        dir: _dir,
    } = Box::pin(local_world()).await;
    let c = client();

    // Single upload.
    let data = png(150);
    let r = call(
        &w.app,
        &w.maya,
        "POST",
        UPLOADS,
        Some(&register_body("logo.png", &data)),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    assert_eq!(r.body["mode"], "single");
    let url = r.body["parts"][0]["url"].as_str().unwrap();
    assert!(url.starts_with(&format!("{origin}/b/")), "{url}");
    let id = r.body["upload_id"].as_str().unwrap().to_owned();
    let put = c.put(url).body(data.clone()).send().await.unwrap();
    assert!(put.status().is_success(), "{}", put.status());
    let done = complete(&w, &id, &json!({})).await;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);
    assert_eq!(done.body["status"], "ready");

    // The download URL works without the session cookie, on the blob origin.
    let redirect = call(
        &w.app,
        &w.maya,
        "GET",
        &format!("/api/v1/files/{id}/content"),
        None,
    )
    .await;
    assert_eq!(redirect.status, StatusCode::FOUND);
    let location = redirect.location.expect("a Location");
    assert!(location.starts_with(&format!("{origin}/b/")), "{location}");
    let got = c.get(&location).send().await.unwrap();
    assert!(got.status().is_success(), "{}", got.status());
    assert_eq!(
        got.headers()[header::CONTENT_TYPE].to_str().unwrap(),
        "image/png"
    );
    assert!(got.headers().get(header::SET_COOKIE).is_none());
    assert_eq!(got.bytes().await.unwrap().as_ref(), data.as_slice());

    // Multipart upload: two parts, the last one short.
    let mut big = png(5 * 1024 * 1024);
    big.extend_from_slice(&[7_u8; 100]);
    let r = call(
        &w.app,
        &w.maya,
        "POST",
        UPLOADS,
        Some(&register_body("big.png", &big)),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.body);
    assert_eq!(r.body["mode"], "multipart");
    let id = r.body["upload_id"].as_str().unwrap().to_owned();
    let part_size = usize::try_from(r.body["part_size"].as_u64().unwrap()).unwrap();
    let mut parts = Vec::new();
    for part in r.body["parts"].as_array().unwrap() {
        let n = usize::try_from(part["n"].as_u64().unwrap()).unwrap();
        let from = (n - 1) * part_size;
        let to = (from + part_size).min(big.len());
        let put = c
            .put(part["url"].as_str().unwrap())
            .body(big[from..to].to_vec())
            .send()
            .await
            .unwrap();
        assert!(put.status().is_success(), "{}", put.status());
        let etag = put.headers()[header::ETAG].to_str().unwrap().to_owned();
        parts.push(json!({"n": n, "etag": etag}));
    }
    assert_eq!(parts.len(), 2);
    let done = complete(&w, &id, &json!({"parts": parts})).await;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);
    assert_eq!(done.body["size_bytes"], big.len());
    let redirect = call(
        &w.app,
        &w.maya,
        "GET",
        &format!("/api/v1/files/{id}/content"),
        None,
    )
    .await;
    let got = c.get(redirect.location.unwrap()).send().await.unwrap();
    assert!(got.status().is_success(), "{}", got.status());
    assert_eq!(got.bytes().await.unwrap().as_ref(), big.as_slice());
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_app_origin_serves_no_blobs_and_no_media_route_on_the_local_backend() {
    // Keep the directory guard alive: `..` would drop the temp dir at once.
    let LocalWorld {
        w,
        origin,
        dir: _dir,
    } = Box::pin(local_world()).await;
    for path in [
        "/b/harness-dev-files/x/y",
        "/api/v1/media/g/x/y",
        "/api/v1/media/g/x/y/z.m3u8",
    ] {
        let res = send(&w.app, support::get_with(path, &w.maya.cookie), None).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{path}");
    }
    // The same media route lives on the blob origin: a bogus token is refused there, not 404.
    let res = client()
        .get(format!("{origin}/api/v1/media/g/bogus/index.m3u8"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn buckets_of_the_other_adapters_exist_with_their_expiry_without_create_buckets() {
    let LocalWorld { w, dir, .. } = Box::pin(local_world()).await;
    let store = w.t.app.platform.files.store.clone();
    assert!(store.is_available());
    let blob = w.t.app.platform.files.local_blob.clone().unwrap();
    let prefix = &w.t.app.platform.files.config.bucket_prefix;
    // The files buckets are made at start whatever `create_buckets` says.
    let files = blob
        .store
        .bucket_meta(&format!("{prefix}-files"))
        .await
        .unwrap()
        .expect("the files bucket has its bucket.json");
    assert_eq!(files.abort_incomplete_after_days, Some(7));
    assert!(
        dir.path()
            .join(format!("{prefix}-files/bucket.json"))
            .exists()
    );
    // The AI log bucket keeps its 30-day expiry (OS3c M1).
    let logs = blob
        .store
        .bucket_meta(&format!("{prefix}-llm-logs"))
        .await
        .unwrap()
        .expect("the AI log bucket is provisioned");
    assert_eq!(logs.expire_after_days, Some(30));
}
