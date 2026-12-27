//! The hooks listener and the integrations wiring through the composed app (SV3 G5, D8, D11,
//! D19): a signed GitHub delivery reaches the outbox, duplicates and bad signatures are answered
//! as the contract says, the configured connection is ensured at startup, and a connection that
//! needs re-authentication raises (and `connected` resolves) an Inbox item for each admin.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use serde_json::{Value, json};
use sqlx::Row as _;
use support::integrations::{Api, Github, WEBHOOK_SECRET, borrowed, master_key, sign};
use support::realtime::{free_addr, serving_app};
use support::{MAYA, TOM, TestApp, raw};
use wrapt_integrations_api::dto::{ConnectionId, Status};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const OUTBOX_PR: &str = "integrations.github_pull_request.synced";

async fn drain(t: &TestApp) {
    drain_until_idle(
        &t.app.jobs,
        t.test.db(),
        DrainOptions::new().with_clock(t.clock.clone()),
    )
    .await
    .unwrap();
    let report = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db())
        .await
        .unwrap();
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    assert!(report.blocked.is_empty(), "{report:?}");
}

/// The GitHub connection's id and webhook token, once startup has ensured it.
async fn github_connection(t: &TestApp) -> (uuid::Uuid, String) {
    for _ in 0..200 {
        let row = sqlx::query(
            "SELECT id, webhook_token FROM integrations.connection \
             WHERE provider = 'github' AND status = 'active'",
        )
        .fetch_optional(t.test.admin())
        .await
        .unwrap();
        if let Some(row) = row {
            return (row.get("id"), row.get("webhook_token"));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the configured GitHub connection was never ensured");
}

fn pull_request_event() -> String {
    json!({
        "action": "opened",
        "number": 7,
        "pull_request": {"number": 7, "title": "STALE TITLE FROM THE PAYLOAD"},
        "repository": {"id": 11, "full_name": "acme-example/api"},
        "installation": {"id": 9001},
        "sender": {"login": "tom-example"},
    })
    .to_string()
}

async fn deliver(
    hooks: std::net::SocketAddr,
    token: &str,
    delivery: &str,
    signature: &str,
    body: &str,
) -> support::Raw {
    raw(
        hooks,
        "POST",
        &format!("/v1/github/{token}"),
        &[
            ("Content-Type", "application/json"),
            ("X-GitHub-Event", "pull_request"),
            ("X-GitHub-Delivery", delivery),
            ("X-Hub-Signature-256", signature),
        ],
        body,
    )
    .await
}

#[tokio::test]
async fn a_signed_delivery_reaches_the_outbox_and_the_hooks_listener_answers_by_contract() {
    let github = Github::start().await;
    let (listen, hooks) = (free_addr(), free_addr());
    let mut settings = github.settings(&master_key());
    settings.push(("WRAPT__SERVER__LISTEN".to_owned(), listen.to_string()));
    settings.push(("WRAPT__SERVER__HOOKS_LISTEN".to_owned(), hooks.to_string()));
    let t = support::realtime::app(&borrowed(&settings)).await;
    let body = pull_request_event();
    let good = sign(WEBHOOK_SECRET, &body);

    let mut answers = Vec::new();
    serving_app(
        &t.app,
        listen,
        false,
        Duration::from_millis(50),
        |_| async {
            // `ensure_configured` runs as a server extension task: the GitHub connection of the
            // configuration appears without anyone calling it.
            let (_, token) = github_connection(&t).await;
            answers.push(deliver(hooks, &token, "dlv-1", &good, &body).await);
            // The same delivery again: stored once, answered 200.
            answers.push(deliver(hooks, &token, "dlv-1", &good, &body).await);
            // A signature of another secret.
            let forged = sign("another-secret", &body);
            answers.push(deliver(hooks, &token, "dlv-2", &forged, &body).await);
            // An unknown endpoint token.
            answers.push(deliver(hooks, "no-such-token", "dlv-3", &good, &body).await);
            // The hooks listener serves nothing else: not the API, not the health route.
            answers.push(raw(hooks, "GET", "/api/v1/integrations/catalog", &[], "").await);
        },
    )
    .await;
    let statuses: Vec<u16> = answers.iter().map(|a| a.status).collect();
    assert_eq!(statuses, [202, 200, 401, 404, 404], "{answers:?}");
    assert!(
        !answers[2].body.contains("another-secret"),
        "a refusal never echoes a secret"
    );

    // Only the first delivery was stored; processing it re-fetches the pull request and emits
    // the event with the ADR-0035 fields.
    let stored: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM integrations.webhook_delivery WHERE dedupe_key LIKE 'dlv-%'",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(stored, 1);
    drain(&t).await;
    let payloads: Vec<Value> =
        sqlx::query_scalar("SELECT payload FROM events.outbox WHERE type = $1 ORDER BY id")
            .bind(OUTBOX_PR)
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    assert_eq!(payloads.len(), 1, "{payloads:?}");
    let pr = &payloads[0];
    let (connection_id, _) = github_connection(&t).await;
    assert_eq!(pr["connection_id"], connection_id.to_string());
    assert_eq!(pr["installation_id"], 9001);
    assert_eq!(pr["repository"]["id"], 11);
    assert_eq!(pr["repository"]["full_name"], "acme-example/api");
    assert_eq!(pr["repository"]["default_branch"], "main");
    assert_eq!(pr["repository"]["private"], true);
    assert_eq!(pr["number"], 7);
    assert_eq!(pr["url"], "https://github.example/acme-example/api/pull/7");
    assert_eq!(
        pr["title"], "Add widget 7",
        "the provider is the truth, not the payload"
    );
    assert_eq!(pr["body"], "Closes T-1");
    assert_eq!(pr["body_truncated"], false);
    assert_eq!(pr["state"], "open");
    assert_eq!(pr["draft"], false);
    assert_eq!(pr["merged"], false);
    assert_eq!(pr["head_ref"], "feature-x");
    assert_eq!(pr["head_sha"], "abc123");
    assert_eq!(pr["base_ref"], "main");
    assert_eq!(pr["author_login"], "maya-example");
    assert_eq!(pr["action"], "opened");
    assert_eq!(pr["origin"], "webhook");
    assert_eq!(pr["delivery_id"], "dlv-1");
    assert_eq!(pr["sender_login"], "tom-example");
    assert!(pr["updated_at"].is_string());
}

#[tokio::test]
async fn ensure_configured_creates_the_github_connection_from_config() {
    let github = Github::start().await;
    let settings = github.settings(&master_key());
    let api = Api::new(&borrowed(&settings)).await;
    let platform = &api.t.app.platform;
    let cx = wrapt_core::Ctx::system("test", api.t.clock.clone());

    let report = platform.integrations.ensure_configured(&cx).await.unwrap();
    assert_eq!(report.connected, ["github"], "{report:?}");
    let row = sqlx::query(
        "SELECT external_account_id, display_name, status, scope_kind, webhook_token \
         FROM integrations.connection WHERE provider = 'github'",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("external_account_id"), "9001");
    assert_eq!(row.get::<String, _>("display_name"), "acme-example");
    assert_eq!(row.get::<String, _>("status"), "active");
    assert_eq!(row.get::<String, _>("scope_kind"), "org");
    assert!(row.get::<Option<String>, _>("webhook_token").is_some());

    // Again: nothing to do, still one connection.
    let again = platform.integrations.ensure_configured(&cx).await.unwrap();
    assert!(
        again.connected.is_empty() && again.reconnected.is_empty(),
        "{again:?}"
    );
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM integrations.connection")
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1);

    // The connection is on the status API, and the pull request read works against GitHub.
    let list = api
        .check(
            Some(&api.maya),
            "GET",
            "/api/v1/integrations/connections",
            "/api/v1/integrations/connections",
            None,
            200,
        )
        .await;
    assert_eq!(list[0]["provider"], "github");
    assert!(
        list[0]["webhook_path"]
            .as_str()
            .unwrap()
            .starts_with("/v1/github/")
    );
    drain(&api.t).await;
    let pr = platform
        .github_api()
        .pull_request(&cx, "acme-example/api", 7)
        .await
        .unwrap()
        .expect("the pull request exists");
    assert_eq!(pr.number, 7);
    assert_eq!(pr.title, "Add widget 7");
}

async fn items(t: &TestApp, user: wrapt_core::id::UserId) -> Vec<(String, Option<String>, String)> {
    sqlx::query_as(
        "SELECT state, resolved_reason, title FROM shell.inbox_item \
         WHERE recipient_id = $1 AND type_id = 'harness.connection_reauth' ORDER BY created_at",
    )
    .bind(user.as_uuid())
    .fetch_all(t.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn the_reauth_event_raises_an_inbox_item_for_each_admin_and_connected_resolves_it() {
    let github = Github::start().await;
    let settings = github.settings(&master_key());
    let api = Api::new(&borrowed(&settings)).await;
    let t = &api.t;
    // Two admins: Maya and, from now on, Tom.
    sqlx::query("UPDATE identity.\"user\" SET role = 'admin' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(t.test.admin())
        .await
        .unwrap();
    let cx = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .platform
        .integrations
        .ensure_configured(&cx)
        .await
        .unwrap();
    drain(t).await;
    let id: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM integrations.connection WHERE provider = 'github'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();

    // The App key is rejected: the connection needs a person.
    t.app
        .platform
        .integrations
        .set_status(
            &cx,
            ConnectionId::from_uuid(id),
            Status::NeedsReauth,
            Some("app_key_rejected"),
        )
        .await
        .unwrap();
    drain(t).await;
    for user in [MAYA, TOM] {
        let mine = items(t, user).await;
        assert_eq!(mine.len(), 1, "{user}: {mine:?}");
        assert_eq!(mine[0].0, "open");
        assert_eq!(mine[0].2, "GitHub needs to be reconnected");
    }

    // An admin reconnects it: `connected` resolves both items.
    let (status, _, body) = api
        .call(
            Some(&api.maya),
            "POST",
            &format!("/api/v1/integrations/connections/{id}:connect"),
            Some(&json!({})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "active");
    drain(t).await;
    for user in [MAYA, TOM] {
        let mine = items(t, user).await;
        assert_eq!(mine.len(), 1, "{user}: {mine:?}");
        assert_eq!(mine[0].0, "resolved", "{mine:?}");
        assert_eq!(
            mine[0].1.as_deref(),
            Some("integrations.connection.connected")
        );
    }
}
