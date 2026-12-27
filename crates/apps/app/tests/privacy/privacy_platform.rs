//! An erasure request over REST reaches the platform stores (SV7 G4): identity, audit, events,
//! graph, jobs and `api.idempotency`, with the identity resolver completing the subject at verify
//! and the derived stores running after the source stores. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::privacy::PrivacyApi;
use support::{body_json, send};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_identity::SeedUser;

const EMAIL: &str = "rowan.vale@wrapt.example";
const REQUESTS: &str = "/api/v1/admin/privacy/requests";

async fn post(p: &PrivacyApi, path: &str, body: Option<Value>) -> Value {
    let response = send(&p.api.app, p.api.maya.request("POST", path, body), None).await;
    let status = response.status().as_u16();
    let value = body_json(response).await;
    assert_eq!(status, 200, "{path}: {value}");
    value
}

async fn get(p: &PrivacyApi, path: &str) -> Value {
    let response = send(&p.api.app, p.api.maya.request("GET", path, None), None).await;
    let status = response.status().as_u16();
    let value = body_json(response).await;
    assert_eq!(status, 200, "{path}: {value}");
    value
}

#[tokio::test]
async fn an_erasure_reaches_every_platform_store() {
    let p = PrivacyApi::new().await;
    let admin = p.t().test.admin();
    let rowan = UserId::new();
    p.t()
        .app
        .platform
        .identity
        .seed_users(&[SeedUser {
            id: rowan,
            email: EMAIL,
            handle: "@rowan",
            display_name: "Rowan Vale",
            role: Role::Member,
        }])
        .await
        .unwrap();
    let rowan_id = rowan.as_uuid();

    // Identity: a session with an IP address.
    sqlx::query(
        "INSERT INTO identity.session (id, id_hash, user_id, created_at, last_seen_at, idle_expires_at,
             expires_at, csrf_secret, ip, user_agent, sign_in_method)
         VALUES ($1, $2, $3, now(), now(), now() + interval '1 day', now() + interval '1 day',
             '\\x01', '203.0.113.7', 'Fictional/1.0', 'dev')",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7().as_bytes().to_vec())
    .bind(rowan_id)
    .execute(admin)
    .await
    .unwrap();
    // Identity: a subject linked at an OIDC provider (OS6b).
    let provider = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO identity.auth_provider (id, slug, kind, display_name, issuer_url, client_id, created_at, updated_at)
         VALUES ($1, 'acme', 'oidc', 'Acme', 'https://idp.example', 'client-1', now(), now())",
    )
    .bind(provider)
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO identity.user_identity (provider_id, subject, user_id, created_at)
         VALUES ($1, 'rowan-subject', $2, now())",
    )
    .bind(provider)
    .bind(rowan_id)
    .execute(admin)
    .await
    .unwrap();
    // Audit: an entry with an IP.
    sqlx::query(
        "INSERT INTO audit.entry (id, occurred_at, category, action, actor, actor_user_id, outcome, ip, user_agent)
         VALUES ($1, now(), 'security', 'sign_in', '{}', $2, 'success', '203.0.113.7', 'Fictional/1.0')",
    )
    .bind(Uuid::now_v7())
    .bind(rowan_id)
    .execute(admin)
    .await
    .unwrap();
    // Events: an activity row naming them in its summary.
    sqlx::query(
        "INSERT INTO events.activity (id, event_id, occurred_at, subject_id, subject_ref, actor, actor_user_id,
             kind, data, summary, visibility, acl_principals)
         VALUES ($1, $2, now(), $2, 'T-1', '{}', $3, 'tasks.task.updated', '{}',
             'Rowan Vale moved T-1 to Done', 'org', '{}')",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .bind(support::MAYA.as_uuid())
    .execute(admin)
    .await
    .unwrap();
    // Graph: a title naming them.
    sqlx::query(
        "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility)
         VALUES ($1, 'fx:rowan', 'fx', 'thing', 'Notes from Rowan Vale', 'org')",
    )
    .bind(Uuid::now_v7())
    .execute(admin)
    .await
    .unwrap();
    // Jobs: a pending job with their email, on a paused queue so the drain leaves it alone.
    sqlx::query(
        "INSERT INTO jobs.queue (name, max_concurrency, paused, updated_at)
         VALUES ('fx_hold', 1, true, now())",
    )
    .execute(admin)
    .await
    .unwrap();
    let queue = "fx_hold";
    let job = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO jobs.job (id, queue, kind, args, state, run_at, actor, correlation_id, created_at, updated_at)
         VALUES ($1, $2, 'fx.never', $3, 'available', $4, '{}', $1, $4, $4)",
    )
    .bind(job)
    .bind(queue)
    .bind(json!({"to": EMAIL, "keep": 7}))
    .bind(wrapt_core::time::Clock::now(&*p.t().clock))
    .execute(admin)
    .await
    .unwrap();
    // api: a stored response naming them.
    sqlx::query(
        "INSERT INTO api.idempotency (principal_id, key, method, path, request_hash, state, attempt,
             access_fingerprint, status, response, created_at, updated_at, expires_at)
         VALUES ($1, 'rowan-key', 'POST', '/api/v1/things', '\\x01', 'completed', $1, 'fp', 200,
             $2, now(), now(), now() + interval '1 day')",
    )
    .bind(Uuid::now_v7())
    .bind(json!({"headers": {}, "body": {"owner": EMAIL}, "omitted": false}))
    .execute(admin)
    .await
    .unwrap();

    // The admin gives the email only; the resolver adds the user id, name and handle at verify.
    let made = post(
        &p,
        REQUESTS,
        Some(json!({
            "request_type": "erasure",
            "erase_mode": "pseudonymize",
            "subject_kind": "staff",
            "identifiers": {"emails": [EMAIL]},
        })),
    )
    .await;
    let id = made["id"].as_str().unwrap().to_owned();
    let verified = post(&p, &format!("{REQUESTS}/{id}:verify"), None).await;
    let ids = &verified["identifiers"];
    assert_eq!(ids["user_ids"], json!([rowan_id]), "{verified}");
    assert_eq!(ids["names"], json!(["Rowan Vale"]));
    assert_eq!(ids["handles"], json!(["@rowan"]));
    p.drain().await;

    let done = get(&p, &format!("{REQUESTS}/{id}")).await;
    assert_eq!(done["request"]["status"], "completed", "{done}");

    // Identity: pseudonymized, deactivated, network data gone.
    let (email, name, handle, status): (String, String, String, String) = sqlx::query_as(
        "SELECT email, display_name, handle, status FROM identity.\"user\" WHERE id = $1",
    )
    .bind(rowan_id)
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(email, format!("erased+{rowan_id}@erased.invalid"));
    assert_eq!(
        (name.as_str(), status.as_str()),
        ("Former member", "deactivated")
    );
    assert!(handle.starts_with("@erased-"));
    let ip: Option<String> =
        sqlx::query_scalar("SELECT host(ip) FROM identity.session WHERE user_id = $1")
            .bind(rowan_id)
            .fetch_one(admin)
            .await
            .unwrap();
    assert!(ip.is_none());
    let linked: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.user_identity")
        .fetch_one(admin)
        .await
        .unwrap();
    assert_eq!(linked, 0, "the OIDC subject link is erased with the person");
    // Audit: the row stays, the IP and agent are gone.
    let (ip, agent): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT host(ip), user_agent FROM audit.entry WHERE actor_user_id = $1 AND action = 'sign_in'",
    )
    .bind(rowan_id)
    .fetch_one(admin)
    .await
    .unwrap();
    assert!(ip.is_none() && agent.is_none());
    // Events, graph, jobs, api.
    let summary: String =
        sqlx::query_scalar("SELECT summary FROM events.activity WHERE kind = 'tasks.task.updated'")
            .fetch_one(admin)
            .await
            .unwrap();
    assert_eq!(summary, "[erased] moved T-1 to Done");
    let title: String =
        sqlx::query_scalar("SELECT title FROM graph.entity WHERE external_key = 'fx:rowan'")
            .fetch_one(admin)
            .await
            .unwrap();
    assert_eq!(title, "Notes from [erased]");
    let (state, args): (String, Value) =
        sqlx::query_as("SELECT state, args FROM jobs.job WHERE id = $1")
            .bind(job)
            .fetch_one(admin)
            .await
            .unwrap();
    assert_eq!(state, "available");
    assert_eq!(args, json!({"to": "[erased]", "keep": 7}));
    let keys: i64 =
        sqlx::query_scalar("SELECT count(*) FROM api.idempotency WHERE key = 'rowan-key'")
            .fetch_one(admin)
            .await
            .unwrap();
    assert_eq!(keys, 0);

    // Every platform handler ran, and the derived ones after the source ones.
    let tasks: Vec<(String, i32, String)> = sqlx::query_as(
        "SELECT module, phase, status FROM privacy.request_task WHERE request_id = $1 ORDER BY module",
    )
    .bind(id.parse::<Uuid>().unwrap())
    .fetch_all(admin)
    .await
    .unwrap();
    for (module, phase) in [
        ("identity", 1),
        ("audit", 1),
        ("events", 2),
        ("graph", 2),
        ("jobs", 2),
        ("api", 2),
    ] {
        let task = tasks
            .iter()
            .find(|t| t.0 == module)
            .unwrap_or_else(|| panic!("{module}"));
        assert_eq!((task.1, task.2.as_str()), (phase, "done"), "{module}");
    }
    let ordered: bool = sqlx::query_scalar(
        "SELECT (SELECT max(finished_at) FROM privacy.request_task WHERE request_id = $1 AND phase = 1)
             <= (SELECT min(started_at) FROM privacy.request_task WHERE request_id = $1 AND phase = 2)",
    )
    .bind(id.parse::<Uuid>().unwrap())
    .fetch_one(admin)
    .await
    .unwrap();
    assert!(ordered);
}
