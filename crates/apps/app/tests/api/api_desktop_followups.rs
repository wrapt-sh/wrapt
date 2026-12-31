//! The desktop follow-ups (OS3i-2, ADR-0116): the per-item notification title route
//! `GET /api/v1/inbox/items/{id}/notification` (the push title setting applied and the data class
//! redacted on the server, under the caller's own principal) and `POST /api/v1/me/tokens:revokeCurrent`
//! (a PAT revokes itself). The desktop PAT still cannot touch push config or subscriptions. Real
//! app over TCP; needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::net::SocketAddr;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use support::realtime::{app, free_addr, login_as, serving};
use support::{APP_ORIGIN, MAYA, Raw, TOM, TestApp, raw, session_cx};
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_identity::CreatePat;

const REDIRECT: &str = "http://127.0.0.1:43111/cb";
const STATE: &str = "state-0123456789_abcdef-XYZ";

fn s256(text: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(text.as_bytes()))
}

async fn post_json(addr: SocketAddr, path: &str, cookie: &str, csrf: &str, body: &Value) -> Raw {
    raw(
        addr,
        "POST",
        path,
        &[
            ("Cookie", cookie),
            ("Origin", APP_ORIGIN),
            ("X-CSRF-Token", csrf),
            ("Content-Type", "application/json"),
        ],
        &body.to_string(),
    )
    .await
}

/// Signs Tom in at the system browser, approves the desktop login and redeems the code.
async fn desktop_pat(addr: SocketAddr, cookie: &str, csrf: &str) -> String {
    let verifier = format!("verifier-0001-{}", "v".repeat(40));
    let binding = format!("binding-0001-{}", "b".repeat(40));
    let consent = json!({
        "state": STATE,
        "redirect_uri": REDIRECT,
        "code_challenge": s256(&verifier),
        "binding_hash": s256(&binding),
        "decision": "allow",
    });
    let r = post_json(addr, "/auth/desktop/authorize", cookie, csrf, &consent).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let redirect = r.json()["redirect"].as_str().unwrap().to_owned();
    let code = url::Url::parse(&redirect)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .into_owned();
    let form = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("code_verifier", verifier.as_str()),
            ("redirect_uri", REDIRECT),
        ])
        .finish();
    let r = raw(
        addr,
        "POST",
        "/auth/desktop/token",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        &form,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let body = r.json();
    assert!(body["ticket"].is_string(), "{body}");
    body["access_token"].as_str().expect("a PAT").to_owned()
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

/// A bearer GET.
async fn get(addr: SocketAddr, token: &str, path: &str) -> Raw {
    raw(addr, "GET", path, &[("Authorization", &bearer(token))], "").await
}

/// A bearer request with a JSON body (or none).
async fn send_as(addr: SocketAddr, token: &str, method: &str, path: &str, body: &str) -> Raw {
    let key = Uuid::now_v7().to_string();
    let auth = bearer(token);
    let ct = if method == "PATCH" {
        "application/merge-patch+json"
    } else {
        "application/json"
    };
    raw(
        addr,
        method,
        path,
        &[
            ("Authorization", &auth),
            ("Idempotency-Key", &key),
            ("Content-Type", ct),
        ],
        body,
    )
    .await
}

/// A personal token of Tom with exactly these scopes.
async fn scoped_pat(t: &TestApp, name: &str, scopes: &[&str]) -> String {
    t.app
        .platform
        .identity
        .tokens()
        .create(
            &session_cx(t, TOM, Role::Member, 60),
            CreatePat {
                name: name.to_owned(),
                scopes: Some(scopes.iter().map(|s| s.parse().unwrap()).collect()),
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token
}

/// Maya creates a task; returns its graph entity id and key.
async fn task(
    t: &TestApp,
    addr: SocketAddr,
    maya: &(String, String),
    title: &str,
) -> (Uuid, String) {
    let r = post_json(
        addr,
        "/api/v1/tasks",
        &maya.0,
        &maya.1,
        &json!({"title": title}),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let key = r.json()["key"].as_str().unwrap().to_owned();
    let id: Uuid = sqlx::query_scalar("SELECT id FROM graph.entity WHERE title = $1")
        .bind(title)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    (id, key)
}

const ITEM_TITLE: &str = "Churn of Fictional Corp is spiking";

/// An inbox item of `recipient` about `subject`.
async fn item(
    t: &TestApp,
    recipient: wrapt_core::id::UserId,
    subject: Option<(Uuid, &str)>,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO shell.inbox_item (id, recipient_id, type_id, class, severity, subject_id, \
         subject_ref, actor, title, primary_action, lifecycle) \
         VALUES ($1, $2, 'tasks.suggested', 'action_item', 'info', $3, $4, '{\"type\":\"user\"}', $5, \
         'open', 'event')",
    )
    .bind(id)
    .bind(recipient.as_uuid())
    .bind(subject.map(|s| s.0))
    .bind(subject.map(|s| s.1))
    .bind(ITEM_TITLE)
    .execute(t.test.admin())
    .await
    .unwrap();
    id
}

/// Tom chooses the push title setting in the web app (the only place a person can).
async fn set_title_setting(addr: SocketAddr, tom: &(String, String), value: &str) {
    let r = raw(
        addr,
        "PATCH",
        "/api/v1/me/push-config",
        &[
            ("Cookie", &tom.0),
            ("Origin", APP_ORIGIN),
            ("X-CSRF-Token", &tom.1),
            ("Idempotency-Key", &Uuid::now_v7().to_string()),
            ("Content-Type", "application/merge-patch+json"),
        ],
        &json!({"title": value}).to_string(),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
}

fn path(id: Uuid) -> String {
    format!("/api/v1/inbox/items/{id}/notification")
}

// ------------------------------------------------------------------------------ T2: the title

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_title_follows_the_setting_and_redacts_a_data_class_subject() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let maya = login_as(&t, MAYA).await;
    let tom = login_as(&t, TOM).await;
    serving(&t, listen, false, Duration::from_secs(2), |_| async {
        let (plain_id, plain_key) = task(&t, listen, &maya, "Quarterly plan").await;
        let plain = item(&t, TOM, Some((plain_id, &plain_key))).await;
        let pat = desktop_pat(listen, &tom.0, &tom.1).await;

        // (a) the default setting is generic
        let r = get(listen, &pat, &path(plain)).await;
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(r.json(), json!({"title": "Wrapt"}));

        // (b) `item` shows the item's own title
        set_title_setting(listen, &tom, "item").await;
        let r = get(listen, &pat, &path(plain)).await;
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(r.json(), json!({"title": ITEM_TITLE}));

        // an item without a subject has nothing to redact
        let bare = item(&t, TOM, None).await;
        assert_eq!(get(listen, &pat, &path(bare)).await.json()["title"], ITEM_TITLE);

        // (c) a primary data class hides the title, for a token that may read the class
        let (secret_id, secret_key) = task(&t, listen, &maya, "Revenue forecast").await;
        sqlx::query("UPDATE graph.entity SET data_class = 'revenue' WHERE id = $1")
            .bind(secret_id)
            .execute(t.test.admin())
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO identity.\"grant\" (id, principal_kind, principal_id, data_class, reason, granted_by, granted_at) \
             VALUES ($1, 'user', $2, 'revenue', 'fictional test grant', $2, now())",
        )
        .bind(Uuid::now_v7())
        .bind(TOM.as_uuid())
        .execute(t.test.admin())
        .await
        .unwrap();
        t.app.platform.identity.evict_cached_user(TOM);
        let secret = item(&t, TOM, Some((secret_id, &secret_key))).await;
        let wide = scoped_pat(&t, "wide", &["inbox:read", "tasks:read", "dc:revenue"]).await;
        let r = get(listen, &wide, &path(secret)).await;
        assert_eq!(r.status, 200, "{}", r.body);
        let title = r.json()["title"].as_str().unwrap().to_owned();
        assert!(title.starts_with("An item in "), "{title}");
        assert!(!r.body.contains("Fictional"), "{}", r.body);
        // the desktop PAT holds no data class, so it never reads that subject at all
        assert_eq!(get(listen, &pat, &path(secret)).await.status, 404);

        // (e2) a subject whose primary class is null but whose class set is populated
        let (multi_id, multi_key) = task(&t, listen, &maya, "Pipeline notes").await;
        sqlx::query("UPDATE graph.entity SET data_classes = ARRAY['revenue'] WHERE id = $1")
            .bind(multi_id)
            .execute(t.test.admin())
            .await
            .unwrap();
        let multi = item(&t, TOM, Some((multi_id, &multi_key))).await;
        let r = get(listen, &wide, &path(multi)).await;
        assert_eq!(r.status, 200, "{}", r.body);
        assert!(r.json()["title"].as_str().unwrap().starts_with("An item in "), "{}", r.body);
        assert!(!r.body.contains("Fictional"), "{}", r.body);
        assert_eq!(get(listen, &pat, &path(multi)).await.status, 404);
    })
    .await;
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_title_route_checks_ownership_readability_and_both_scope_gates() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let maya = login_as(&t, MAYA).await;
    let tom = login_as(&t, TOM).await;
    serving(&t, listen, false, Duration::from_secs(2), |_| async {
        let (id, key) = task(&t, listen, &maya, "Quarterly plan").await;
        let mine = item(&t, TOM, Some((id, &key))).await;
        let pat = desktop_pat(listen, &tom.0, &tom.1).await;
        assert_eq!(get(listen, &pat, &path(mine)).await.status, 200);

        // (d) another person's item, a missing one and a malformed id are 404
        let theirs = item(&t, MAYA, Some((id, &key))).await;
        assert_eq!(get(listen, &pat, &path(theirs)).await.status, 404);
        assert_eq!(get(listen, &pat, &path(Uuid::now_v7())).await.status, 404);
        assert_eq!(
            get(listen, &pat, "/api/v1/inbox/items/not-an-id/notification")
                .await
                .status,
            404
        );
        // an item whose subject the caller cannot read
        sqlx::query(
            "UPDATE graph.entity SET visibility = 'restricted', acl_principals = $2 WHERE id = $1",
        )
        .bind(id)
        .bind(vec![MAYA.as_uuid()])
        .execute(t.test.admin())
        .await
        .unwrap();
        t.app.platform.identity.evict_cached_user(TOM);
        assert_eq!(get(listen, &pat, &path(mine)).await.status, 404);
        sqlx::query(
            "UPDATE graph.entity SET visibility = 'org', acl_principals = '{}' WHERE id = $1",
        )
        .bind(id)
        .execute(t.test.admin())
        .await
        .unwrap();

        // (e) the Inbox gate and the subject gate are independent, on the same readable item
        let inbox_only = scoped_pat(&t, "inbox only", &["inbox:read"]).await;
        let tasks_only = scoped_pat(&t, "tasks only", &["tasks:read"]).await;
        assert_eq!(get(listen, &inbox_only, &path(mine)).await.status, 404);
        assert_eq!(get(listen, &tasks_only, &path(mine)).await.status, 403);
        let both = scoped_pat(&t, "both", &["inbox:read", "tasks:read"]).await;
        assert_eq!(get(listen, &both, &path(mine)).await.status, 200);

        // no credentials
        assert_eq!(raw(listen, "GET", &path(mine), &[], "").await.status, 401);
    })
    .await;
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn an_agent_token_is_refused_the_title_route() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let maya = login_as(&t, MAYA).await;
    serving(&t, listen, false, Duration::from_secs(2), |_| async {
        let (id, key) = task(&t, listen, &maya, "Quarterly plan").await;
        let mine = item(&t, TOM, Some((id, &key))).await;
        let agent = support::mcp::agent(&t, TOM, "sbx-1").await;
        let r = raw(
            listen,
            "GET",
            &path(mine),
            &[
                ("Authorization", &bearer(&agent.token)),
                ("x-workplace-sandbox", "sbx-1"),
            ],
            "",
        )
        .await;
        // Agent tokens never authenticate on the public listener (sandbox listener only); the
        // service refuses an agent principal as well (defence in depth).
        assert_eq!(r.status, 401, "{}", r.body);
    })
    .await;
}

// ------------------------------------------------------------------------------ the PAT stays out of push

#[tokio::test]
async fn the_desktop_pat_is_still_refused_push_config_and_subscriptions() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let tom = login_as(&t, TOM).await;
    serving(&t, listen, false, Duration::from_secs(2), |_| async {
        let pat = desktop_pat(listen, &tom.0, &tom.1).await;
        let sub = json!({
            "endpoint": "https://push.example/send/abc",
            "p256dh": URL_SAFE_NO_PAD.encode([4u8; 65]),
            "auth": URL_SAFE_NO_PAD.encode([9u8; 16]),
            "user_agent": "Desktop",
            "vapid_public_key": "x",
        });
        for (method, path, body) in [
            ("GET", "/api/v1/me/push-config", String::new()),
            (
                "PATCH",
                "/api/v1/me/push-config",
                json!({"title": "item"}).to_string(),
            ),
            ("POST", "/api/v1/me/push-subscriptions", sub.to_string()),
            (
                "POST",
                "/api/v1/me/push-subscriptions:remove",
                json!({"endpoint": "https://push.example/send/abc"}).to_string(),
            ),
        ] {
            let r = send_as(listen, &pat, method, path, &body).await;
            assert_eq!(r.status, 403, "{method} {path}: {}", r.body);
        }
        let keys: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.push_subscription")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
        assert_eq!(keys, 0);
    })
    .await;
}

// ------------------------------------------------------------------------------ T3: self-revoke

const REVOKE: &str = "/api/v1/me/tokens:revokeCurrent";

#[tokio::test]
async fn a_pat_revokes_itself_and_nothing_else() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let tom = login_as(&t, TOM).await;
    serving(&t, listen, false, Duration::from_secs(2), |_| async {
        let pat = desktop_pat(listen, &tom.0, &tom.1).await;
        let other = scoped_pat(&t, "another", &["inbox:read"]).await;
        assert_eq!(get(listen, &pat, "/api/v1/inbox/counts").await.status, 200);

        // a session is refused and stays valid (it signs out through /auth/logout)
        let r = post_json(listen, REVOKE, &tom.0, &tom.1, &json!({})).await;
        assert_eq!(r.status, 403, "{}", r.body);
        let r = raw(listen, "GET", "/api/v1/me", &[("Cookie", &tom.0)], "").await;
        assert_eq!(r.status, 200, "{}", r.body);

        // the read-only desktop PAT revokes itself without a step-up
        let r = send_as(listen, &pat, "POST", REVOKE, "").await;
        assert_eq!(r.status, 204, "{}", r.body);
        let revoked: Vec<(String, bool)> = sqlx::query_as(
            "SELECT name, revoked_at IS NOT NULL FROM identity.pat WHERE user_id = $1 ORDER BY name",
        )
        .bind(TOM.as_uuid())
        .fetch_all(t.test.admin())
        .await
        .unwrap();
        assert!(revoked.contains(&("Wrapt Desktop".to_owned(), true)), "{revoked:?}");
        assert!(revoked.contains(&("another".to_owned(), false)), "{revoked:?}");

        // the token is dead; another token of the same user is not
        assert_eq!(get(listen, &pat, "/api/v1/inbox/counts").await.status, 401);
        assert_eq!(send_as(listen, &pat, "POST", REVOKE, "").await.status, 401);
        assert_eq!(get(listen, &other, "/api/v1/inbox/counts").await.status, 200);

        // audited as a revocation, with its reason
        let mut reasons: Vec<Value> = vec![];
        for _ in 0..50 {
            t.app.flush_audit().await;
            reasons = sqlx::query_scalar("SELECT details FROM audit.entry WHERE action = 'token.revoked'")
                .fetch_all(t.test.admin())
                .await
                .unwrap();
            if !reasons.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(reasons.len(), 1, "{reasons:?}");
        assert_eq!(reasons[0]["reason"], "self_revoked");
    })
    .await;
}

#[tokio::test]
async fn an_agent_token_is_refused_self_revoke() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    serving(&t, listen, false, Duration::from_secs(2), |_| async {
        let agent = support::mcp::agent(&t, TOM, "sbx-1").await;
        let r = raw(
            listen,
            "POST",
            REVOKE,
            &[
                ("Authorization", &bearer(&agent.token)),
                ("x-workplace-sandbox", "sbx-1"),
                ("Idempotency-Key", &Uuid::now_v7().to_string()),
            ],
            "",
        )
        .await;
        // Agent tokens never authenticate on the public listener; identity also refuses a
        // non-PAT principal with 403 (a session is covered above).
        assert_eq!(r.status, 401, "{}", r.body);
    })
    .await;
}
