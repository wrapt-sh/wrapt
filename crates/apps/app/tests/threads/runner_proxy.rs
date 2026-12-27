//! OV4g-P: the sandbox listener behind a proxy. A request that came through the proxy (the key
//! header, or a configured non-loopback peer) is keyed on the forwarded client on exactly the
//! three runner paths, so runners behind one proxy do not share a pairing limit; a direct caller
//! keeps its own peer bucket whatever it forwards; every other path of a proven request is the
//! 404 problem. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, header};
use serde_json::json;
use sha2::{Digest, Sha256};
use support::{TestApp, body_json, build_on, config, grant_platform_roles, send};
use uuid::Uuid;
use wrapt_http::HttpApp;
use wrapt_runner_pairing::{MachineKey, Metadata, PairingToken, canonical_json, sign_claim};
use wrapt_testkit::TestDb;

const SANDBOX_LISTEN: &str = "127.0.0.1:18084";
const KEY: &str = "proxy-key-fictional-0002";
const PROXY: &str = "172.18.0.5";
const OTHER: &str = "172.18.0.9";
const LINK: &str = "/api/internal/runner-link/v1";
const CLAIM: &str = "/api/internal/runner-pairing/v1/claim";

fn sha256_hex(text: &str) -> String {
    use std::fmt::Write as _;
    Sha256::digest(text.as_bytes())
        .iter()
        .fold(String::new(), |mut out, b| {
            write!(out, "{b:02x}").unwrap();
            out
        })
}

async fn app_with(settings: &[(&str, &str)]) -> (TestApp, HttpApp) {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let mut all = vec![("WRAPT__SERVER__SANDBOX_LISTEN", SANDBOX_LISTEN)];
    all.extend_from_slice(settings);
    let cfg = config(&test, &all);
    let t = build_on(test, cfg, wrapt_app::ProcessRole::Server, vec![]).await;
    sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('threads.enabled', $1, 1, $2, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value")
        .bind(json!({"all": true, "groups": [], "users": [], "percentage": 0}))
        .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app.platform.settings.load().await.unwrap();
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    (t, sandbox)
}

/// A sandbox app whose proxy is proven by the key.
async fn keyed_app() -> (TestApp, HttpApp) {
    let hash = sha256_hex(KEY);
    app_with(&[("WRAPT__THREADS__PAIRING__PROXY_KEY_SHA256", hash.as_str())]).await
}

fn with_peer(mut req: Request<Body>, peer: &str) -> Request<Body> {
    let addr: SocketAddr = format!("{peer}:40000").parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(addr));
    req
}

fn headers(
    mut b: axum::http::request::Builder,
    key: Option<&str>,
    xff: Option<&str>,
) -> axum::http::request::Builder {
    if let Some(key) = key {
        b = b.header("x-wrapt-proxy-key", key);
    }
    if let Some(xff) = xff {
        b = b.header("x-forwarded-for", xff);
    }
    b
}

/// A link request without the upgrade: it spends the source's limit and answers at once.
async fn link(app: &HttpApp, peer: &str, key: Option<&str>, xff: Option<&str>) -> u16 {
    let req = headers(Request::builder().uri(LINK), key, xff)
        .body(Body::empty())
        .unwrap();
    send(app, with_peer(req, peer), None)
        .await
        .status()
        .as_u16()
}

fn metadata() -> Metadata {
    Metadata {
        hostname: "proxy-1.example".to_owned(),
        kind: "docker".to_owned(),
        backend_identity: "docker:3b1f6a52-fictional".to_owned(),
        capabilities: json!({"docker_in_thread": "unprivileged", "isolation": "container"}),
        docker_host: "unix:///var/run/docker.sock".to_owned(),
        k8s: None,
        link: None,
    }
}

fn claim_request(
    t: &TestApp,
    token: &PairingToken,
    peer: &str,
    key: Option<&str>,
    xff: Option<&str>,
) -> Request<Body> {
    use wrapt_core::time::Clock as _;
    let machine = MachineKey::generate().unwrap();
    let now = t.clock.now().as_jiff().as_second();
    let body = sign_claim(&machine, token, &canonical_json(&metadata()), now);
    let req = headers(
        Request::builder()
            .method("POST")
            .uri(CLAIM)
            .header(header::CONTENT_TYPE, "application/json"),
        key,
        xff,
    )
    .body(Body::from(serde_json::to_vec(&body).unwrap()))
    .unwrap();
    with_peer(req, peer)
}

/// A claim of a token nobody issued: `401` once the limits let it through.
async fn unknown_claim(
    t: &TestApp,
    app: &HttpApp,
    peer: &str,
    key: Option<&str>,
    xff: Option<&str>,
) -> u16 {
    let token = PairingToken::generate().unwrap();
    send(app, claim_request(t, &token, peer, key, xff), None)
        .await
        .status()
        .as_u16()
}

async fn issue_token(t: &TestApp) -> PairingToken {
    let token = PairingToken::generate().unwrap();
    sqlx::query("INSERT INTO threads.runner_pairing_token (id, token_hash, adopt, created_at, created_by, expires_at) VALUES ($1, $2, false, now(), $3, now() + interval '1 hour')")
        .bind(Uuid::now_v7())
        .bind(token.hash().to_vec())
        .bind(wrapt_identity::SYSTEM_USER_ID)
        .execute(t.test.admin())
        .await
        .unwrap();
    token
}

#[tokio::test]
async fn runners_behind_one_proxy_do_not_share_a_link_or_claim_bucket() {
    let (t, app) = keyed_app().await;
    for n in 1..=30 {
        let status = link(&app, PROXY, Some(KEY), Some("198.51.100.1")).await;
        assert_ne!(status, 429, "link request {n} of runner A");
    }
    assert_eq!(
        link(&app, PROXY, Some(KEY), Some("198.51.100.1")).await,
        429
    );
    assert_ne!(
        link(&app, PROXY, Some(KEY), Some("198.51.100.2")).await,
        429,
        "runner B through the same proxy has its own bucket"
    );

    for n in 1..=10 {
        let status = unknown_claim(&t, &app, PROXY, Some(KEY), Some("198.51.100.1")).await;
        assert_eq!(status, 401, "claim {n} of runner A");
    }
    assert_eq!(
        unknown_claim(&t, &app, PROXY, Some(KEY), Some("198.51.100.1")).await,
        429
    );
    assert_eq!(
        unknown_claim(&t, &app, PROXY, Some(KEY), Some("198.51.100.2")).await,
        401,
        "runner B's first claim is not limited"
    );
}

#[tokio::test]
async fn a_direct_caller_forging_addresses_is_limited_by_its_own_peer() {
    let (_t, app) = keyed_app().await;
    for n in 1..=30 {
        let forged = format!("203.0.113.{n}");
        assert_ne!(link(&app, OTHER, None, Some(&forged)).await, 429, "{n}");
    }
    assert_eq!(
        link(&app, OTHER, None, Some("203.0.113.200")).await,
        429,
        "the 31st request from one direct peer is limited whatever it forwards"
    );

    // Runner A exhausts its bucket through the proxy; a direct caller that forges A's address
    // does not spend it and is not refused for it.
    for _ in 0..30 {
        link(&app, PROXY, Some(KEY), Some("198.51.100.1")).await;
    }
    assert_eq!(
        link(&app, PROXY, Some(KEY), Some("198.51.100.1")).await,
        429
    );
    assert_ne!(
        link(&app, "172.18.0.10", None, Some("198.51.100.1")).await,
        429,
        "a direct caller forging A's address keeps its own bucket"
    );
    assert_eq!(
        link(&app, PROXY, Some(KEY), Some("198.51.100.1")).await,
        429,
        "and A's bucket is still the one A spent"
    );
}

#[tokio::test]
async fn a_claim_records_the_forwarded_address_through_the_proxy_and_the_peer_when_direct() {
    let (t, app) = keyed_app().await;
    let proxied = issue_token(&t).await;
    let res = send(
        &app,
        claim_request(&t, &proxied, PROXY, Some(KEY), Some("198.51.100.1")),
        None,
    )
    .await;
    assert_eq!(res.status(), 200, "{}", support::body_text(res).await);
    let direct = issue_token(&t).await;
    let res = send(
        &app,
        claim_request(&t, &direct, OTHER, None, Some("198.51.100.99")),
        None,
    )
    .await;
    assert_eq!(res.status(), 200, "{}", support::body_text(res).await);
    let mut addresses: Vec<String> =
        sqlx::query_scalar("SELECT address FROM threads.runner_pairing ORDER BY created_at")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    addresses.sort();
    assert_eq!(addresses, [OTHER.to_owned(), "198.51.100.1".to_owned()]);
}

#[tokio::test]
async fn a_proven_request_on_another_path_is_the_404_problem_and_an_unproven_one_answers_as_today()
{
    let (_t, app) = keyed_app().await;
    for (method, path) in [("POST", "/mcp"), ("GET", "/api/internal/sandbox/commands")] {
        let proven = headers(
            Request::builder().method(method).uri(path),
            Some(KEY),
            Some("198.51.100.1"),
        )
        .body(Body::empty())
        .unwrap();
        let res = send(&app, with_peer(proven, PROXY), None).await;
        assert_eq!(res.status(), 404, "{path}");
        assert_eq!(
            res.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/problem+json",
            "{path}"
        );
        assert_eq!(
            res.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        assert!(res.headers().contains_key("x-content-type-options"));
        let request_id = res.headers().get("x-request-id").unwrap().clone();
        let body = body_json(res).await;
        assert_eq!(body["code"], "not_found", "{path}");
        assert_eq!(body["request_id"], request_id.to_str().unwrap(), "{path}");

        let unproven = Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap();
        let res = send(&app, with_peer(unproven, OTHER), None).await;
        assert_eq!(res.status(), 401, "{path}: as today without proof");
    }
}

#[tokio::test]
async fn configured_proxy_peers_without_a_key_count_only_the_named_non_loopback_address() {
    let (_t, app) = app_with(&[("WRAPT__THREADS__PAIRING__PROXY_PEERS", "172.18.0.5/32")]).await;
    for n in 1..=30 {
        assert_ne!(
            link(&app, PROXY, None, Some("198.51.100.1")).await,
            429,
            "{n}"
        );
    }
    assert_eq!(link(&app, PROXY, None, Some("198.51.100.1")).await, 429);
    assert_ne!(
        link(&app, PROXY, None, Some("198.51.100.2")).await,
        429,
        "the forwarded address from the named peer is the bucket"
    );
    for (peer, what) in [
        (OTHER, "an address of the same subnet that is not named"),
        ("127.0.0.1", "loopback"),
    ] {
        assert_ne!(
            link(&app, peer, None, Some("198.51.100.1")).await,
            429,
            "{what} forwarding the exhausted address keeps its own bucket"
        );
    }
}

#[tokio::test]
async fn without_the_settings_forwarded_addresses_are_ignored() {
    let (_t, app) = app_with(&[]).await;
    for n in 1..=30 {
        let forged = format!("198.51.100.{n}");
        assert_ne!(
            link(&app, PROXY, Some(KEY), Some(&forged)).await,
            429,
            "{n}"
        );
    }
    assert_eq!(
        link(&app, PROXY, Some(KEY), Some("198.51.100.250")).await,
        429,
        "the peer is the bucket, whatever is forwarded or keyed"
    );
}
