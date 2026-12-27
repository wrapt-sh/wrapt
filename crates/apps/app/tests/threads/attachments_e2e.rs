//! Files on thread messages through the composed app (threads-composer TC6): the cookie path from
//! registering an upload to the guest's download, for a follow-up message and for a new thread's
//! held first message, and who may fetch the bytes on the internal sandbox route. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use base64::Engine as _;
use serde_json::{Value, json};
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, body_json, build_on_with_db_and_store, config,
    grant_platform_roles, http_app, load_fixture_people, send,
};
use wrapt_app::ProcessRole;
use wrapt_core::Ctx;
use wrapt_core::principal::Scope;
use wrapt_files::store::memory::MemoryStore;
use wrapt_http::HttpApp;
use wrapt_identity::CreateServiceAccount;
use wrapt_testkit::TestDb;

const SANDBOX_LISTEN: &str = "127.0.0.1:18097";
const BUCKET: &str = "hns-test-files";

struct World {
    t: TestApp,
    store: Arc<MemoryStore>,
    public: HttpApp,
    sandbox: HttpApp,
    control_plane: String,
}

async fn world() -> World {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let seat_key =
        base64::engine::general_purpose::STANDARD.encode(b"fictional-e2e-seat-key-32-bytes!");
    let cfg = config(
        &test,
        &[
            ("WRAPT__SERVER__SANDBOX_LISTEN", SANDBOX_LISTEN),
            ("WRAPT__THREADS__CONTROL_PLANE_ACCOUNTS", "control-plane"),
            ("WRAPT__THREADS__SEAT_KEY", &seat_key),
        ],
    );
    let db = support::app_pool(&test).await;
    let store = Arc::new(MemoryStore::new());
    let t = build_on_with_db_and_store(
        test,
        cfg,
        ProcessRole::Server,
        vec![],
        db,
        Arc::clone(&store),
    )
    .await;
    let cx = Ctx::system("test", t.clock.clone());
    t.app
        .jobs
        .sync(t.test.db(), &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    load_fixture_people(&t).await;
    for key in ["threads.enabled", "tasks.enabled"] {
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ($1, $2, 1, $3, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value")
            .bind(key)
            .bind(json!({"all": true, "groups": [], "users": [], "percentage": 0}))
            .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
            .execute(t.test.admin())
            .await
            .unwrap();
    }
    t.app.platform.settings.load().await.unwrap();
    sqlx::query(
        "WITH b AS (INSERT INTO threads.runner_binding (profile, account) VALUES ('default', 'control-plane') ON CONFLICT DO NOTHING), p AS (INSERT INTO threads.runner_profile (name, kind, enabled, implicit, backend_identity) VALUES ('default', 'k8s', true, true, 'k8s:test/default') ON CONFLICT DO NOTHING) INSERT INTO threads.runner_lease (profile, owner_id, epoch, fenced, expires_at, renewed_at) VALUES ('default', 'legacy:control-plane', 1, false, now() + interval '10 years', now()) ON CONFLICT DO NOTHING",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    let control_plane = service_token(&t, "control-plane").await;
    let public = http_app(&t);
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    World {
        t,
        store,
        public,
        sandbox,
        control_plane,
    }
}

async fn service_token(t: &TestApp, name: &str) -> String {
    t.app
        .platform
        .identity
        .service_accounts()
        .create(
            &Ctx::system("test", t.clock.clone()),
            CreateServiceAccount {
                name: name.to_owned(),
                scopes: vec!["sandbox:admin".parse::<Scope>().unwrap()],
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token
}

/// A signed-in person: the cookie and CSRF token.
struct Person {
    cookie: String,
    csrf: String,
}

async fn person(w: &World, user: wrapt_core::id::UserId) -> Person {
    let (cookie, csrf) = support::realtime::login_as(&w.t, user).await;
    Person { cookie, csrf }
}

async fn call(w: &World, who: &Person, method: &str, path: &str, body: Value) -> (u16, Value) {
    let bytes = serde_json::to_vec(&body).unwrap();
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, &who.cookie)
        .header(header::ORIGIN, APP_ORIGIN)
        .header("x-csrf-token", &who.csrf)
        .header("idempotency-key", uuid::Uuid::now_v7().to_string())
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, bytes.len())
        .body(Body::from(bytes))
        .unwrap();
    let response = send(&w.public, request, None).await;
    let status = response.status().as_u16();
    let body = if status == 204 {
        Value::Null
    } else {
        body_json(response).await
    };
    (status, body)
}

/// A request on the sandbox listener with a bearer token and, optionally, the sandbox header.
async fn sandbox_call(
    w: &World,
    method: &str,
    path: &str,
    token: &str,
    sandbox: Option<&str>,
    body: Option<Value>,
) -> axum::http::Response<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    if let Some(sandbox) = sandbox {
        b = b.header("x-wrapt-sandbox", sandbox);
    }
    if method == "POST" {
        b = b.header("idempotency-key", uuid::Uuid::now_v7().to_string());
    }
    let request = match body {
        Some(v) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    send(&w.sandbox, request, None).await
}

/// Registers, uploads and completes a file owned by `owner` (a thread key); returns its id.
async fn upload(w: &World, who: &Person, owner: &str, name: &str, data: &[u8]) -> String {
    let (status, ticket) = call(
        w,
        who,
        "POST",
        "/api/v1/files/uploads",
        json!({
            "filename": name, "content_type": "text/plain", "size": data.len(),
            "purpose": "attachment", "owner_ref": owner,
        }),
    )
    .await;
    assert_eq!(status, 201, "{ticket}");
    assert_eq!(ticket["mode"], "single", "{ticket}");
    let id = ticket["upload_id"].as_str().unwrap().to_owned();
    let url = ticket["parts"][0]["url"].as_str().unwrap();
    let rest = url.strip_prefix("memory://").expect("the memory store");
    let (path, _) = rest.split_once('?').unwrap_or((rest, ""));
    let (bucket, key) = path.split_once('/').unwrap();
    assert_eq!(bucket, BUCKET);
    w.store.put_object(bucket, key, data.to_vec());
    let (status, done) = call(
        w,
        who,
        "POST",
        &format!("/api/v1/files/uploads/{id}:complete"),
        json!({}),
    )
    .await;
    assert_eq!(status, 200, "{done}");
    assert_eq!(done["status"], "ready", "{done}");
    id
}

/// The `send` command of the thread's driver queue after `after`, as JSON.
async fn send_command(w: &World, sandbox: &str, after: u64) -> Value {
    let res = sandbox_call(
        w,
        "GET",
        &format!(
            "/api/internal/sandbox/{sandbox}/driver-commands?generation=1&after={after}&wait=3s"
        ),
        &w.control_plane,
        None,
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    let body = body_json(res).await;
    body["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["kind"] == "send")
        .unwrap_or_else(|| panic!("no send command in {body}"))
        .clone()
}

fn state(generation: u64, transition: &str, attempt: u64, state: &str, machine: bool) -> Value {
    let mut v = json!({
        "generation": generation, "transition": transition, "attempt": attempt, "state": state,
    });
    if machine {
        v["machine"] = json!({
            "id": "vm-th-1", "address": "10.20.0.7", "image": "wrapt-thread:stable",
            "capabilities": ["attachments_v1"],
        });
    }
    v
}

/// Brings thread `th-n` (generation 1) to idle, its machine announcing `attachments_v1`.
async fn bring_up(w: &World, sandbox: &str) {
    let reports = [
        state(1, "claim", 1, "claiming", false),
        {
            let mut v = state(1, "attach", 1, "attaching", false);
            v["workspace_ref"] = json!("vol-th-1");
            v
        },
        state(1, "attach", 1, "booting", true),
    ];
    for r in reports {
        let res = sandbox_call(
            w,
            "POST",
            &format!("/api/internal/sandbox/{sandbox}/state"),
            &w.control_plane,
            None,
            Some(r),
        )
        .await;
        assert_eq!(res.status(), 200, "{}", body_json(res).await);
    }
    let steps = json!({"generation": 1, "steps": [
        {"key": "start_vm", "state": "done"}, {"key": "attach_workspace", "state": "done"},
        {"key": "fetch_repos", "state": "done"}, {"key": "run_repo_setup", "state": "done"},
        {"key": "start_agent", "state": "done"},
    ]});
    let res = sandbox_call(
        w,
        "POST",
        &format!("/api/internal/sandbox/{sandbox}/steps"),
        &w.control_plane,
        None,
        Some(steps),
    )
    .await;
    assert_eq!(res.status(), 200, "{}", body_json(res).await);
    let res = sandbox_call(
        w,
        "POST",
        &format!("/api/internal/sandbox/{sandbox}/state"),
        &w.control_plane,
        None,
        Some(state(1, "attach", 2, "ready", true)),
    )
    .await;
    assert_eq!(res.status(), 200, "{}", body_json(res).await);
}

/// The agent token the control plane delivers for sandbox `sandbox` (generation 1).
async fn guest_token(w: &World, sandbox: &str) -> String {
    let res = sandbox_call(
        w,
        "GET",
        &format!("/api/internal/sandbox/{sandbox}/credentials?generation=1"),
        &w.control_plane,
        None,
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    body_json(res).await["agent"]["token"]
        .as_str()
        .unwrap()
        .to_owned()
}

struct Fetched {
    status: u16,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

/// `GET /api/internal/sandbox/{sandbox}/files/{file}` as `token`, naming `header_sandbox`.
async fn fetch(
    w: &World,
    sandbox: &str,
    file: &str,
    token: &str,
    header_sandbox: Option<&str>,
) -> Fetched {
    let res = sandbox_call(
        w,
        "GET",
        &format!("/api/internal/sandbox/{sandbox}/files/{file}"),
        token,
        header_sandbox,
        None,
    )
    .await;
    let status = res.status().as_u16();
    let headers = res.headers().clone();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    Fetched {
        status,
        headers,
        body,
    }
}

#[tokio::test]
async fn files_travel_from_the_cookie_upload_to_the_guest_and_only_its_own_guest_may_fetch_them() {
    let w = world().await;
    let maya = person(&w, MAYA).await;
    let tom = person(&w, TOM).await;

    // A seat for Tom's threads.
    let (status, bucket) = call(
        &w,
        &maya,
        "POST",
        "/api/v1/threads/pool/buckets",
        json!({"label": "claude-seat-tom", "provider": "anthropic", "sharing": "personal",
               "holder_id": TOM.to_string(), "plan": "Claude Max"}),
    )
    .await;
    assert_eq!(status, 201, "{bucket}");
    let (status, set) = call(
        &w,
        &maya,
        "POST",
        &format!(
            "/api/v1/threads/pool/buckets/{}/credential",
            bucket["id"].as_str().unwrap()
        ),
        json!({"credential_type": "claude_oauth_token", "secret": "sk-ant-oat01-fictional-secret-TC600001"}),
    )
    .await;
    assert_eq!(status, 200, "{set}");

    // ------------------------------------------------------------ a follow-up message
    let (status, created) = call(
        &w,
        &tom,
        "POST",
        "/api/v1/threads",
        json!({"message": "Look at the notes", "project": "default"}),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    assert_eq!(created["key"], "TH-1");
    bring_up(&w, "th-1").await;
    // The first message went out as the first input; take it off the queue.
    let first = send_command(&w, "th-1", 0).await;
    let after = first["seq"].as_u64().unwrap();
    assert!(first.get("attachments").is_none(), "{first}");

    let notes = b"Fictional meeting notes for the follow-up.\n";
    let file = upload(&w, &tom, "TH-1", "notes.txt", notes).await;
    let unposted = upload(&w, &tom, "TH-1", "draft.txt", b"never posted\n").await;
    let (status, posted) = call(
        &w,
        &tom,
        "POST",
        "/api/v1/threads/TH-1/messages",
        json!({"text": "Please read these", "attachments": [file]}),
    )
    .await;
    assert_eq!(status, 201, "{posted}");
    let follow_up = send_command(&w, "th-1", after).await;
    assert_eq!(
        follow_up["attachments"],
        json!([{"name": "notes.txt", "file_id": file}]),
        "{follow_up}"
    );

    // The thread's own guest downloads the exact bytes.
    let guest = guest_token(&w, "th-1").await;
    let got = fetch(&w, "th-1", &file, &guest, Some("th-1")).await;
    assert_eq!(got.status, 200);
    assert_eq!(got.body, notes);
    let (_, meta) = call(&w, &tom, "GET", &format!("/api/v1/files/{file}"), json!({})).await;
    assert_eq!(
        got.headers.get("content-type").unwrap().to_str().unwrap(),
        meta["content_type"].as_str().unwrap()
    );
    assert_eq!(
        got.headers.get("content-length").unwrap().to_str().unwrap(),
        notes.len().to_string()
    );
    assert_eq!(got.headers.get("cache-control").unwrap(), "no-store");
    assert_eq!(
        got.headers.get("x-content-type-options").unwrap(),
        "nosniff"
    );

    // A file the thread's messages do not name (uploaded, never posted): 404.
    let got = fetch(&w, "th-1", &unposted, &guest, Some("th-1")).await;
    assert_eq!(got.status, 404);
    // An unknown file, and a malformed id: 404.
    let got = fetch(
        &w,
        "th-1",
        &uuid::Uuid::now_v7().to_string(),
        &guest,
        Some("th-1"),
    )
    .await;
    assert_eq!(got.status, 404);
    let got = fetch(&w, "th-1", "not-a-uuid", &guest, Some("th-1")).await;
    assert_eq!(got.status, 404);

    // The control-plane service account is not a guest: 403.
    let got = fetch(&w, "th-1", &file, &w.control_plane, None).await;
    assert_eq!(got.status, 403);
    // A person's cookie never reaches the sandbox listener: 401.
    let request = Request::builder()
        .method("GET")
        .uri(format!("/api/internal/sandbox/th-1/files/{file}"))
        .header(header::COOKIE, &tom.cookie)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&w.sandbox, request, None).await.status(), 401);
    // Nor does the public listener serve the route.
    let request = Request::builder()
        .method("GET")
        .uri(format!("/api/internal/sandbox/th-1/files/{file}"))
        .header(header::AUTHORIZATION, format!("Bearer {guest}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&w.public, request, None).await.status(), 404);

    // ------------------------------------------------- a new thread's held first message
    let (status, created) = call(
        &w,
        &tom,
        "POST",
        "/api/v1/threads",
        json!({"message": "Start from these files", "project": "default",
               "hold_first_input": true}),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    assert_eq!(created["key"], "TH-2", "{created}");
    let held = upload(&w, &tom, "TH-2", "brief.txt", b"The brief, fictional.\n").await;
    let (status, released) = call(
        &w,
        &tom,
        "POST",
        "/api/v1/threads/TH-2/first-input",
        json!({"attachments": [held]}),
    )
    .await;
    assert_eq!(status, 200, "{released}");
    bring_up(&w, "th-2").await;
    let first = send_command(&w, "th-2", 0).await;
    assert_eq!(
        first["attachments"],
        json!([{"name": "brief.txt", "file_id": held}]),
        "{first}"
    );
    let guest2 = guest_token(&w, "th-2").await;
    let got = fetch(&w, "th-2", &held, &guest2, Some("th-2")).await;
    assert_eq!(got.status, 200);
    assert_eq!(got.body, b"The brief, fictional.\n");
    // Another thread's file through this thread's own guest: 404; its guest on the other
    // thread's route: 403.
    let got = fetch(&w, "th-2", &file, &guest2, Some("th-2")).await;
    assert_eq!(got.status, 404);
    let got = fetch(&w, "th-1", &held, &guest2, Some("th-2")).await;
    assert_eq!(got.status, 403);
    let got = fetch(&w, "th-1", &held, &guest, Some("th-1")).await;
    assert_eq!(got.status, 404);
}
