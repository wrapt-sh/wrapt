//! Public JWKS and the gateway-account-only ticket API (ADR-0009, AG4 G2).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::{
    MAYA, TOM, TestApp, body_json, build_on, config, grant_platform_roles, header_of, http_app,
    load_fixture_people, send, sign_in,
};
use uuid::Uuid;
use wrapt_app::{ProcessRole, http};
use wrapt_core::Ctx;
use wrapt_identity::{CreateServiceAccount, CreatedServiceAccount};
use wrapt_testkit::TestDb;

const LISTENER: (&str, &str) = ("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:18081");
const AUDIENCE: &str = "test-gateway";

async fn account(t: &TestApp, name: &str, scope: &str) -> CreatedServiceAccount {
    t.app
        .platform
        .identity
        .service_accounts()
        .create(
            &Ctx::system("ticket-test", t.clock.clone()),
            CreateServiceAccount {
                name: name.to_owned(),
                scopes: vec![scope.parse().unwrap()],
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
}

struct Accounts {
    gateway: CreatedServiceAccount,
    egress: CreatedServiceAccount,
    weak: CreatedServiceAccount,
}

#[derive(Clone, Copy)]
enum Gate {
    Listed,
    Empty,
    TokenId,
}

async fn fixture(gate: Gate) -> (TestApp, Accounts) {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, &[LISTENER]);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    let accounts = Accounts {
        gateway: account(&t, "console-gateway", "sandbox:admin").await,
        egress: account(&t, "egress-tier", "sandbox:admin").await,
        weak: account(&t, "weak-gateway", "tasks:read").await,
    };
    let mut cfg = config(&t.test, &[LISTENER]);
    cfg.console.gateway_accounts = match gate {
        Gate::Listed => vec![accounts.gateway.id, accounts.weak.id],
        Gate::Empty => vec![],
        Gate::TokenId => vec![accounts.gateway.token_id],
    };
    let t = build_on(t.test, cfg, ProcessRole::Server, vec![]).await;
    (t, accounts)
}

fn request(method: &str, path: &str, token: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(path);
    if method == "POST" {
        builder = builder.header("idempotency-key", Uuid::now_v7().to_string());
    }
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    builder.body(Body::empty()).unwrap()
}

fn with_cookie(mut request: Request<Body>, cookie: &str) -> Request<Body> {
    request
        .headers_mut()
        .insert(header::COOKIE, cookie.parse().unwrap());
    request
}

async fn issue(t: &TestApp, ttl: u64) -> wrapt_identity::IssuedTicket {
    t.app
        .platform
        .identity
        .tickets()
        .issue(
            &Ctx::system("ticket-test", t.clock.clone()),
            AUDIENCE,
            TOM,
            json!({"channel": "work"}),
            Duration::from_secs(ttl),
        )
        .await
        .unwrap()
}

fn consume_path(jti: Uuid) -> String {
    format!("/api/internal/tickets/{jti}:consume")
}

#[tokio::test]
async fn jwks_is_public_cached_documented_and_identical_on_the_gateway_route() {
    let (t, accounts) = Box::pin(fixture(Gate::Listed)).await;
    let public = http_app(&t);
    let res = send(&public, request("GET", "/api/v1/auth/jwks", None), None).await;
    assert_eq!(res.status(), 200);
    assert_eq!(header_of(&res, "cache-control"), "public, max-age=300");
    let document = body_json(res).await;
    let keys = document["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0]["kty"], "OKP");
    assert_eq!(keys[0]["crv"], "Ed25519");
    assert_eq!(keys[0]["alg"], "EdDSA");
    assert_eq!(keys[0]["use"], "sig");
    assert_eq!(keys[0]["x"].as_str().unwrap().len(), 43);
    assert_eq!(keys[0]["kid"].as_str().unwrap().len(), 16);
    let sandbox = http::sandbox_app(&t.app).unwrap();
    let res = send(
        &sandbox,
        request(
            "GET",
            "/api/internal/tickets/jwks",
            Some(&accounts.gateway.token),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    assert_eq!(header_of(&res, "cache-control"), "public, max-age=300");
    assert_eq!(body_json(res).await, document);
    let spec = serde_json::to_value(http::document(&t.app).unwrap()).unwrap();
    let operation = &spec["paths"]["/api/v1/auth/jwks"]["get"];
    assert_eq!(operation["operationId"], "auth_jwks");
    assert_eq!(operation["security"], json!([{}]));
    assert!(spec["paths"].get("/api/internal/tickets/jwks").is_none());
    // Internal routes have no public mount, even with a valid session.
    let cookie = sign_in(&public, MAYA).await;
    let pat = support::mcp::pat(&t, TOM).await;
    for (method, path) in [
        ("GET", "/api/internal/tickets/jwks".to_owned()),
        ("POST", consume_path(Uuid::now_v7())),
    ] {
        let req = if method == "GET" {
            with_cookie(request(method, &path, None), &cookie)
        } else {
            request(method, &path, Some(&pat))
        };
        let res = send(&public, req, None).await;
        assert_eq!(res.status(), 404, "{method} {path}");
    }
}

#[tokio::test]
async fn internal_tickets_consume_once_with_problem_codes_for_replay_expiry_and_unknown() {
    let (t, accounts) = Box::pin(fixture(Gate::Listed)).await;
    let sandbox = http::sandbox_app(&t.app).unwrap();
    let ticket = issue(&t, 60).await;
    let path = consume_path(ticket.jti);
    let res = send(
        &sandbox,
        request("POST", &path, Some(&accounts.gateway.token)),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    assert_eq!(
        body_json(res).await,
        json!({"audience": AUDIENCE, "subject": TOM})
    );
    let expired = issue(&t, 1).await;
    t.clock.advance(jiff::SignedDuration::from_secs(1));
    for (path, status, code) in [
        (path, 409, "ticket_used"),
        (consume_path(expired.jti), 410, "ticket_expired"),
        (consume_path(Uuid::now_v7()), 404, "not_found"),
        (
            "/api/internal/tickets/invalid:consume".to_owned(),
            404,
            "not_found",
        ),
        (
            format!("/api/internal/tickets/{}:other", ticket.jti),
            404,
            "not_found",
        ),
    ] {
        let res = send(
            &sandbox,
            request("POST", &path, Some(&accounts.gateway.token)),
            None,
        )
        .await;
        assert_eq!(res.status(), status, "{path}");
        assert_eq!(header_of(&res, "content-type"), "application/problem+json");
        let body = body_json(res).await;
        assert_eq!(body["status"], status);
        assert_eq!(body["code"], code);
        assert_eq!(body["type"], format!("/problems/{code}"));
        assert_eq!(body["instance"], path);
        assert!(body["request_id"].is_string());
    }
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT action, details FROM audit.entry WHERE action LIKE 'ticket.%' ORDER BY occurred_at, action",
    ).fetch_all(t.test.admin()).await.unwrap();
    assert_eq!(rows.iter().filter(|r| r.0 == "ticket.issued").count(), 2);
    assert_eq!(rows.iter().filter(|r| r.0 == "ticket.consumed").count(), 1);
    assert!(
        !serde_json::to_string(&rows)
            .unwrap()
            .contains(&ticket.ticket)
    );
    assert!(!serde_json::to_string(&rows).unwrap().contains("channel"));
}

#[tokio::test]
async fn internal_ticket_routes_require_listed_account_and_sandbox_admin_and_refuse_human_credentials()
 {
    let (t, accounts) = Box::pin(fixture(Gate::Listed)).await;
    let public = http_app(&t);
    let cookie = sign_in(&public, MAYA).await;
    let pat = support::mcp::pat(&t, TOM).await;
    let sandbox = http::sandbox_app(&t.app).unwrap();
    let ticket = issue(&t, 60).await;
    let path = consume_path(ticket.jti);
    for (method, path) in [
        ("GET", "/api/internal/tickets/jwks"),
        ("POST", path.as_str()),
    ] {
        for token in [&accounts.egress.token, &accounts.weak.token] {
            let res = send(&sandbox, request(method, path, Some(token)), None).await;
            assert_eq!(res.status(), 403, "{method} {path}");
        }
        for token in [None, Some(pat.as_str())] {
            let res = send(&sandbox, request(method, path, token), None).await;
            assert_eq!(res.status(), 401, "{method} {path}");
        }
        let res = send(
            &sandbox,
            with_cookie(request(method, path, None), &cookie),
            None,
        )
        .await;
        assert!(
            matches!(res.status().as_u16(), 401 | 403),
            "{method} {path}"
        );
    }
    // Denied calls did not burn the ticket.
    let res = send(
        &sandbox,
        request("POST", &path, Some(&accounts.gateway.token)),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
}

#[tokio::test]
async fn internal_tickets_default_empty_gate_and_token_id_instead_of_account_id_both_deny() {
    for gate in [Gate::Empty, Gate::TokenId] {
        let (t, accounts) = Box::pin(fixture(gate)).await;
        let sandbox = http::sandbox_app(&t.app).unwrap();
        for (method, path) in [
            ("GET", "/api/internal/tickets/jwks".to_owned()),
            ("POST", consume_path(Uuid::now_v7())),
        ] {
            let res = send(
                &sandbox,
                request(method, &path, Some(&accounts.gateway.token)),
                None,
            )
            .await;
            assert_eq!(res.status(), 403, "{method} {path}");
        }
    }
}
