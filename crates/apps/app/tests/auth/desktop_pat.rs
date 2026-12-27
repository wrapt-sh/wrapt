//! The read-only PAT a desktop sign-in hands the shell (OS3g, ADR-0009 amendment 2026-11-21,
//! ADR-0116), through the assembled app over TCP: the PAT made by the real `/auth/desktop/*`
//! flow lists a task-backed inbox notification, is refused a write and a token creation, and
//! completes the realtime handshake with a bearer token and no `Origin`. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::net::SocketAddr;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use support::realtime::{Ws, app, free_addr, login_as, serving};
use support::{APP_ORIGIN, MAYA, Raw, TOM, raw};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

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

#[tokio::test]
async fn the_desktop_pat_reads_a_task_notification_and_nothing_else() {
    let listen = free_addr();
    let t = app(&[("WRAPT__SERVER__LISTEN", &listen.to_string())]).await;
    let (maya_cookie, maya_csrf) = login_as(&t, MAYA).await;
    let (tom_cookie, tom_csrf) = login_as(&t, TOM).await;
    // The worker's consumers turn the mention into an inbox item.
    serving(&t, listen, true, Duration::from_secs(2), |_| async {
        let r = post_json(
            listen,
            "/api/v1/tasks",
            &maya_cookie,
            &maya_csrf,
            &json!({"title": "Quarterly plan"}),
        )
        .await;
        assert_eq!(r.status, 201, "{}", r.body);
        let task_key = r.json()["key"].as_str().unwrap().to_owned();
        let r = post_json(
            listen,
            "/api/v1/comments",
            &maya_cookie,
            &maya_csrf,
            &json!({"subject": task_key, "body_md": "Look at this, @tom"}),
        )
        .await;
        assert_eq!(r.status, 201, "{}", r.body);

        let pat = desktop_pat(listen, &tom_cookie, &tom_csrf).await;
        assert!(pat.starts_with("hrn_pat_"), "{pat}");
        let auth = bearer(&pat);

        // The PAT lists the real, task-backed notification (bounded wait for the worker).
        let mut item = None;
        for _ in 0..100 {
            let r = raw(
                listen,
                "GET",
                "/api/v1/inbox/items",
                &[("Authorization", &auth)],
                "",
            )
            .await;
            assert_eq!(r.status, 200, "{}", r.body);
            let list = r.json();
            if let Some(first) = list["items"].as_array().and_then(|i| i.first()) {
                item = Some(first.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let item = item.expect("the task notification reaches the PAT's inbox");
        assert_eq!(item["type_id"], "comments.mention", "{item}");
        assert_eq!(item["subject_ref"], task_key.as_str(), "{item}");

        // A write is refused: no task is created.
        let r = raw(
            listen,
            "POST",
            "/api/v1/tasks",
            &[
                ("Authorization", &auth),
                ("Content-Type", "application/json"),
            ],
            &json!({"title": "From a desktop PAT"}).to_string(),
        )
        .await;
        assert_eq!(r.status, 403, "{}", r.body);
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.task WHERE title = $1")
            .bind("From a desktop PAT")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
        assert_eq!(count, 0);

        // A token cannot be created with it (a PAT never passes the step-up check).
        let r = raw(
            listen,
            "POST",
            "/api/v1/me/tokens",
            &[
                ("Authorization", &auth),
                ("Content-Type", "application/json"),
            ],
            &json!({"name": "escalation"}).to_string(),
        )
        .await;
        assert!(
            r.status == 401 || r.status == 403,
            "{} {}",
            r.status,
            r.body
        );
        let tokens: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.pat WHERE name = $1")
            .bind("escalation")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
        assert_eq!(tokens, 0);

        // The background socket: bearer token, no Origin.
        let mut request = format!("ws://{listen}/api/v1/ws")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .append("Authorization", auth.parse().unwrap());
        let (stream, response) = tokio_tungstenite::connect_async(request)
            .await
            .expect("the handshake completes");
        assert_eq!(response.status().as_u16(), 101);
        let mut ws = Ws { stream };
        let welcome = ws.hello(&[("s1", "user:me")]).await;
        assert_eq!(welcome["t"], "welcome", "{welcome}");
    })
    .await;
}
