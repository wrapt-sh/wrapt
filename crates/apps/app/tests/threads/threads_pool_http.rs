//! Threads pool HTTP contract (AG6d G1c): the credential `POST` answers what its OpenAPI operation
//! declares on the first call and on an idempotent replay (ADR-0004), and the thread detail carries
//! `queue_reason`. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::net::SocketAddr;

use base64::Engine as _;
use serde_json::{Value, json};
use support::realtime::{app, free_addr, login_as, serving};
use support::{APP_ORIGIN, MAYA, Raw, TestApp, raw};

use std::time::Duration;

const REPO: &str = "acme/widgets";
const SECRET: &str = "sk-ant-oat01-fictional-secret-POOL0001";

async fn enable(t: &TestApp) {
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
    // The control plane's announce (OS4b): threads need an enabled runner profile.
    sqlx::query("WITH b AS (INSERT INTO threads.runner_binding (profile, account) VALUES ('default', 'control-plane') ON CONFLICT DO NOTHING), p AS (INSERT INTO threads.runner_profile (name, kind, enabled, implicit, backend_identity) VALUES ('default', 'k8s', true, true, 'k8s:test/default') ON CONFLICT DO NOTHING) INSERT INTO threads.runner_lease (profile, owner_id, epoch, fenced, expires_at, renewed_at) VALUES ('default', 'legacy:control-plane', 1, false, now() + interval '10 years', now()) ON CONFLICT DO NOTHING")
        .execute(t.test.admin())
        .await
        .unwrap();
}

async fn post(
    addr: SocketAddr,
    session: &(String, String),
    path: &str,
    key: &str,
    body: &Value,
) -> Raw {
    let headers = [
        ("Cookie", session.0.as_str()),
        ("Origin", APP_ORIGIN),
        ("x-csrf-token", session.1.as_str()),
        ("Idempotency-Key", key),
        ("Content-Type", "application/json"),
    ];
    raw(addr, "POST", path, &headers, &body.to_string()).await
}

async fn get(addr: SocketAddr, session: &(String, String), path: &str) -> Raw {
    raw(addr, "GET", path, &[("Cookie", session.0.as_str())], "").await
}

/// The statuses the generated document declares for an operation.
fn declared_statuses(doc: &Value, path: &str, method: &str) -> Vec<String> {
    doc["paths"][path][method]["responses"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_credential_post_answers_what_the_openapi_declares_and_a_replay_is_the_adr_409() {
    let listen = free_addr();
    let seat_key =
        base64::engine::general_purpose::STANDARD.encode(b"fictional-pool-seat-key-32-byte!");
    let t = app(&[
        ("WRAPT__SERVER__LISTEN", &listen.to_string()),
        ("WRAPT__THREADS__SEAT_KEY", &seat_key),
        ("WRAPT__THREADS__REPOS", REPO),
    ])
    .await;
    enable(&t).await;
    let maya = login_as(&t, MAYA).await;

    Box::pin(serving(&t, listen, false, Duration::from_secs(2), |_| async {
        let res = post(
            listen,
            &maya,
            "/api/v1/threads/pool/buckets",
            "pool-bucket-1",
            &json!({"label": "claude-org-seat", "provider": "anthropic", "sharing": "pooled", "plan": "Claude Max"}),
        )
        .await;
        assert_eq!(res.status, 201, "{}", res.body);
        let id = res.json()["id"].as_str().unwrap().to_owned();
        let path = format!("/api/v1/threads/pool/buckets/{id}/credential");
        let body = json!({"credential_type": "claude_oauth_token", "secret": SECRET});

        let doc = serde_json::to_value(wrapt_app::http::document(&t.app).unwrap()).unwrap();
        let declared = declared_statuses(
            &doc,
            "/api/v1/threads/pool/buckets/{id}/credential",
            "post",
        );
        assert!(declared.contains(&"200".to_owned()), "{declared:?}");

        let first = post(listen, &maya, &path, "pool-credential-1", &body).await;
        assert_eq!(first.status, 200, "first call: {}", first.body);
        assert_eq!(first.json()["id"], id.as_str());
        assert!(!first.body.contains("fictional-secret"), "write-only");
        assert!(first.header("etag").is_some(), "{:?}", first.headers);

        // The body is never kept (OmitStoredBody): a replay is ADR-0004's 409 with the
        // completed status, and the operation declares it.
        let replay = post(listen, &maya, &path, "pool-credential-1", &body).await;
        assert_eq!(replay.status, 409, "replay: {}", replay.body);
        assert_eq!(replay.json()["completed_status"], 200, "{}", replay.body);
        assert!(!replay.body.contains("fictional-secret"));
        assert!(declared.contains(&"409".to_owned()), "{declared:?}");

        // A new key rotates the credential and answers like the first call.
        let rotated = post(listen, &maya, &path, "pool-credential-2", &body).await;
        assert_eq!(rotated.status, 200, "rotate: {}", rotated.body);
        assert_eq!(rotated.json()["id"], id.as_str());

        // The only bucket is pooled and nobody accepted pooled seats: a new thread queues and its
        // detail says why; `queue_reason` is in the REST JSON (null once not queued, see the
        // module tests).
        let bound = post(
            listen,
            &maya,
            "/api/v1/projects/default/resources",
            "pool-project-1",
            &json!({"kind": "github_repo", "external_id": REPO,
                    "config": {"base_branch": "main"}}),
        )
        .await;
        assert_eq!(bound.status, 201, "{}", bound.body);
        let project = "default".to_owned();
        let created = post(
            listen,
            &maya,
            "/api/v1/threads",
            "pool-thread-1",
            &json!({"goal": "Draft the pilot notes", "project": project}),
        )
        .await;
        assert_eq!(created.status, 201, "{}", created.body);
        let thread = created.json();
        assert_eq!(thread["status"], "queued", "{thread}");
        assert_eq!(thread["queue_reason"], "pooled_acceptance_required");
        let key = thread["key"].as_str().unwrap();
        let got = get(listen, &maya, &format!("/api/v1/threads/{key}")).await;
        assert_eq!(got.status, 200, "{}", got.body);
        assert_eq!(got.json()["queue_reason"], "pooled_acceptance_required");
    }))
    .await;
}
