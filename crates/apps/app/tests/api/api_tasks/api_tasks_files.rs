//! Task-owned files through the composed app, including real uploads on Garage.
use crate::support::{
    MAYA, TOM, TestApp, authenticate, body_json, build_on, build_with_files, config,
    grant_platform_roles, http_app, load_fixture_people, send, sign_in,
};
use crate::tasks_form::{self, Tasks};
use axum::{
    body::Body,
    http::{Request, header},
};
use serde_json::{Value, json};
use std::sync::Arc;
use wrapt_app::ProcessRole;
use wrapt_core::id::UserId;
use wrapt_files::{FilesConfig, ObjectStore, testing::GarageStore};
use wrapt_http::HttpApp;
struct Browser {
    cookie: String,
    csrf: String,
}
async fn browser(t: &TestApp, app: &HttpApp, user: UserId) -> Browser {
    let cookie = sign_in(app, user).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}
async fn call(
    (t, tasks): (&TestApp, &Tasks),
    app: &HttpApp,
    br: &Browser,
    method: &str,
    path: &str,
    body: Value,
) -> (u16, Value) {
    let bytes = serde_json::to_vec(&body).unwrap();
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, &br.cookie)
        .header(header::ORIGIN, crate::support::APP_ORIGIN)
        .header("x-csrf-token", &br.csrf)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, bytes.len())
        .body(Body::from(bytes))
        .unwrap();
    let response = send(app, request, None).await;
    let status = response.status().as_u16();
    let body = if status == 204 {
        Value::Null
    } else {
        body_json(response).await
    };
    let template = if path.starts_with("/api/v1/admin/settings/") {
        "/api/v1/admin/settings/{key}"
    } else if path.starts_with("/api/v1/tasks/") {
        "/api/v1/tasks/{key}"
    } else if path.starts_with("/api/v1/files/uploads/") && path.ends_with(":complete") {
        "/api/v1/files/uploads/{id}:complete"
    } else if path.starts_with("/api/v1/files/") && path != "/api/v1/files/uploads" {
        "/api/v1/files/{id}"
    } else {
        path
    };
    if !body.is_null() {
        crate::support::spec::Spec::new(&tasks.document(t)).check(
            method,
            template,
            status,
            if status >= 400 {
                "application/problem+json"
            } else {
                "application/json"
            },
            &body,
        );
    }
    (status, body)
}

#[tokio::test]
async fn task_attachments_list_uploaded_files_remove_deleted_files_and_preserve_owner_acl_on_garage()
 {
    let Some(garage) = GarageStore::connect().await else {
        return;
    };
    garage.bucket("files").await;
    let test = tasks_form::database().await;
    grant_platform_roles(&test).await;
    let cfg = config(&test, &[]);
    let store: Arc<dyn ObjectStore> = garage.store.clone();
    let t = build_with_files(test, cfg, Some((store, FilesConfig::new(garage.prefix)))).await;
    a_file_comes_and_goes(t).await;
}
/// As on a server without S3.
#[tokio::test]
async fn task_attachments_work_with_files_in_a_folder() {
    let dir = tempfile::tempdir().unwrap();
    let listen = crate::support::realtime::free_addr();
    let test = tasks_form::database().await;
    grant_platform_roles(&test).await;
    let cfg = config(
        &test,
        &[
            ("WRAPT__FILES__BACKEND", "local"),
            ("WRAPT__FILES__LOCAL__DIR", dir.path().to_str().unwrap()),
            ("WRAPT__FILES__LOCAL__BLOB_LISTEN", &listen.to_string()),
            (
                "WRAPT__FILES__LOCAL__BLOB_ORIGIN",
                &format!("http://{listen}"),
            ),
        ],
    );
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    let platform = &t.app.platform;
    let blob = platform.files.local_blob.clone().unwrap();
    let blobs = wrapt_files::blob_router(
        blob.store,
        platform.clock.clone(),
        Some(platform.files_deps()),
    );
    let listener = tokio::net::TcpListener::bind(listen).await.unwrap();
    let served = tokio::spawn(async move { axum::serve(listener, blobs).await });
    a_file_comes_and_goes(t).await;
    served.abort();
}
async fn a_file_comes_and_goes(t: TestApp) {
    let cx = wrapt_core::Ctx::system("tasks.files.tests", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(&t.app.platform.db, &cx)
        .await
        .unwrap();
    load_fixture_people(&t).await;
    let tasks = Tasks::start(&t).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let tom = browser(&t, &app, TOM).await;
    let (status, task) = call(
        (&t, &tasks),
        &app,
        &maya,
        "POST",
        "/api/v1/tasks",
        json!({"title":"Fictional attachment owner", "visibility":"restricted"}),
    )
    .await;
    assert_eq!(status, 201, "{task}");
    let owner = task["key"].as_str().unwrap();
    let data = b"Fictional task attachment.\n";
    let (status, ticket) = call(
        (&t, &tasks),
        &app,
        &maya,
        "POST",
        "/api/v1/files/uploads",
        json!({
            "filename":"guide.txt", "content_type":"text/plain", "size":data.len(),
            "purpose":"attachment", "owner_ref":owner,
        }),
    )
    .await;
    assert_eq!(status, 201, "{ticket}");
    let id = ticket["upload_id"].as_str().unwrap();
    let _ = rustls::crypto::ring::default_provider().install_default();
    let put = reqwest::Client::new()
        .put(ticket["parts"][0]["url"].as_str().unwrap())
        .body(data.to_vec())
        .send()
        .await
        .unwrap();
    let put_status = put.status();
    assert!(
        put_status.is_success(),
        "{put_status}: {}",
        put.text().await.unwrap()
    );
    let (status, file) = call(
        (&t, &tasks),
        &app,
        &maya,
        "POST",
        &format!("/api/v1/files/uploads/{id}:complete"),
        json!({}),
    )
    .await;
    assert_eq!(status, 200, "{file}");
    let task_path = format!("/api/v1/tasks/{owner}");
    let (status, listed) = call((&t, &tasks), &app, &maya, "GET", &task_path, Value::Null).await;
    assert_eq!(status, 200, "{listed}");
    assert_eq!(
        listed["version"], task["version"],
        "uploads do not change the task version"
    );
    assert_eq!(
        listed["attachments"],
        json!([{
            "id":file["id"], "filename":"guide.txt", "content_type":"text/plain", "size_bytes":data.len(),
            "created_at":file["created_at"], "created_by":MAYA, "created_by_name":"Maya Lind", "agent_ref":null,
            "content_url":format!("/api/v1/files/{id}/content"),
        }])
    );
    let content = format!("/api/v1/files/{id}/content");
    let read = async |br: &Browser| {
        let request = Request::get(&content).header(header::COOKIE, &br.cookie);
        send(&app, request.body(Body::empty()).unwrap(), None).await
    };
    let found = read(&maya).await;
    assert_eq!(found.status(), 302);
    let address = found.headers()[header::LOCATION].to_str().unwrap();
    let got = reqwest::get(address).await.unwrap();
    assert_eq!(got.bytes().await.unwrap().as_ref(), data);
    assert_eq!(read(&tom).await.status(), 404);
    let (status, denied) = call((&t, &tasks), &app, &tom, "GET", &task_path, Value::Null).await;
    assert_eq!(status, 404, "{denied}");
    assert_eq!(denied["code"], "not_found");
    let (status, removed) = call(
        (&t, &tasks),
        &app,
        &maya,
        "DELETE",
        &format!("/api/v1/files/{id}"),
        Value::Null,
    )
    .await;
    assert_eq!(status, 204, "{removed}");
    let (status, listed) = call((&t, &tasks), &app, &maya, "GET", &task_path, Value::Null).await;
    assert_eq!(status, 200, "{listed}");
    assert_eq!(listed["attachments"], json!([]));
    assert_eq!(listed["version"], task["version"]);
}
#[tokio::test]
async fn member_registers_task_upload_unreadable_owner_is_404_and_disabled_tasks_refuse() {
    let test = tasks_form::database().await;
    grant_platform_roles(&test).await;
    let mut cfg = config(&test, &[]);
    let mut files = FilesConfig::new("fictional-tasks-test");
    // The production S3 signer needs only these fictional settings for registration.
    // Bucket creation is off and these tests never send a PUT to the resulting URL.
    files.s3=Some(serde_json::from_value(json!({"endpoint":"https://storage.wrapt.example","region":"fictional","access_key_id":"fictional-access","secret_access_key":"fictional-secret"})).unwrap());
    cfg.files = Some(files);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    let cx = wrapt_core::Ctx::system("tasks.files.tests", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(&t.app.platform.db, &cx)
        .await
        .unwrap();
    load_fixture_people(&t).await;
    let tasks = Tasks::start(&t).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let tom = browser(&t, &app, TOM).await;
    let (status, task) = call(
        (&t, &tasks),
        &app,
        &maya,
        "POST",
        "/api/v1/tasks",
        json!({"title":"Fictional file owner"}),
    )
    .await;
    assert_eq!(status, 201, "{task}");
    assert_eq!(task["key"], "T-1");
    let upload = |owner: &str| json!({"filename":"fictional.png","content_type":"image/png","size":64,"purpose":"attachment","owner_ref":owner});
    let (status, body) = call(
        (&t, &tasks),
        &app,
        &tom,
        "POST",
        "/api/v1/files/uploads",
        upload("T-1"),
    )
    .await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["mode"], "single");
    assert!(body["upload_id"].is_string());
    let spec = crate::support::spec::Spec::new(&tasks.document(&t));
    spec.check(
        "POST",
        "/api/v1/files/uploads",
        201,
        "application/json",
        &body,
    );
    let (status, body) = call(
        (&t, &tasks),
        &app,
        &maya,
        "POST",
        "/api/v1/tasks",
        json!({"title":"Restricted owner","visibility":"restricted"}),
    )
    .await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["key"], "T-2");
    let (status, body) = call(
        (&t, &tasks),
        &app,
        &tom,
        "POST",
        "/api/v1/files/uploads",
        upload("T-2"),
    )
    .await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(body["code"], "not_found");
    let (status, body) = call(
        (&t, &tasks),
        &app,
        &maya,
        "PATCH",
        "/api/v1/admin/settings/tasks.enabled",
        json!({"value":{"all":false}}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    tasks.knows_the_settings(&t).await;
    let (status, body) = call(
        (&t, &tasks),
        &app,
        &tom,
        "POST",
        "/api/v1/files/uploads",
        upload("T-1"),
    )
    .await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["code"], "forbidden");
}
