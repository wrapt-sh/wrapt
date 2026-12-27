//! The first-run gate layer (ADR-0109 §4): a pending person is refused everywhere except the
//! closed allow-list; everyone else is untouched.

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::collections::BTreeSet;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::{any, get, post};
use support::{
    Wrapt, assert_problem, authenticated_principal, body_json, config, send, user_actor,
    wrapt_with_routes,
};
use wrapt_core::auth::Authenticated;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_http::onboarding_gate::{self, ALLOW_LIST};
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{ActionRoute, RouteTable};

const COOKIE: &str = "__Host-workplace_session=fake-session-pending";
const FREE_COOKIE: &str = "__Host-workplace_session=fake-session-free";
const PAT: &str = "hrn_pat_pending";
const AGENT: &str = "hrn_agt_pending";

fn principal(kind: PrincipalKind, pending: bool) -> Principal {
    Principal::new(user_actor().user_id(), Role::Member, kind).with_onboarding_pending(pending)
}

fn who(kind: PrincipalKind, pending: bool) -> Authenticated {
    authenticated_principal(principal(kind, pending), "fp")
}

/// A router with a handler for every allow-listed route and some routes that are not on it.
fn router() -> (Router, RouteTable) {
    let mut table = RouteTable::new();
    let mut router = Router::new();
    for (method, template) in ALLOW_LIST {
        let handler = match *method {
            "GET" => get(|| async { "ok" }),
            _ => post(|| async { "ok" }),
        };
        // An item action is registered at its internal template, like `ApiRouter` does.
        let path = if let Some((item, action)) = template.rsplit_once("}:") {
            let internal = format!("{item}}}/__wrapt_action__/{action}");
            table.add(ActionRoute {
                public: (*template).to_owned(),
                internal: internal.clone(),
                action: action.to_owned(),
            });
            internal
        } else {
            (*template).to_owned()
        };
        router = router.route(&path, handler);
    }
    // Routes a pending person may not use.
    router = router
        .route("/api/v1/tasks", any(|| async { "ok" }))
        .route("/api/v1/tasks/{id}", any(|| async { "ok" }))
        .route("/api/v1/inbox", get(|| async { "ok" }))
        .route("/api/v1/me/tokens", post(|| async { "ok" }))
        .route("/mcp", post(|| async { "ok" }))
        .route(
            "/auth/cli/authorize",
            get(|| async { "ok" }).post(|| async { "ok" }),
        )
        .route("/api/v1/auth/token", post(|| async { "ok" }))
        .route("/auth/password/sign-in", post(|| async { "ok" }));
    (onboarding_gate::apply(router), table)
}

fn app() -> Wrapt {
    let (router, table) = router();
    let auth = StaticAuthenticator::new()
        .with_session("fake-session-pending", who(PrincipalKind::Session, true))
        .with_session("fake-session-free", who(PrincipalKind::Session, false))
        .with_token(PAT, who(PrincipalKind::Pat, true))
        .with_token(AGENT, who(PrincipalKind::Agent, true))
        .with_token("hrn_pat_free", who(PrincipalKind::Pat, false));
    wrapt_with_routes(router, &table, config(), auth)
}

fn request(method: &str, path: &str, cookie: Option<&str>, bearer: Option<&str>) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(path);
    if let Some(c) = cookie {
        b = b
            .header("cookie", c)
            .header("x-csrf-token", "csrf-fictional-1")
            .header("origin", "https://wrapt.example");
    }
    if let Some(t) = bearer {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    b.body(Body::empty()).unwrap()
}

fn concrete(template: &str) -> String {
    template.replace("{id}", "abc")
}

#[tokio::test]
async fn a_pending_session_is_refused_on_every_method_of_a_route_off_the_list() {
    let h = app();
    for method in ["GET", "POST", "PUT", "PATCH", "DELETE"] {
        for path in ["/api/v1/tasks", "/api/v1/tasks/abc"] {
            let res = send(&h.app, request(method, path, Some(COOKIE), None)).await;
            assert_problem(403, "onboarding_required", &res);
            assert_eq!(
                body_json(res).await["code"],
                "onboarding_required",
                "{method} {path}"
            );
        }
    }
    // A request that matches no route reaches no handler: the stack's own 404 answers it.
    let res = send(
        &h.app,
        request("GET", "/api/v1/nothing-here", Some(COOKIE), None),
    )
    .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_allow_list_is_answered_for_a_pending_session() {
    let h = app();
    for (method, template) in ALLOW_LIST {
        let res = send(
            &h.app,
            request(method, &concrete(template), Some(COOKIE), None),
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK, "{method} {template}");
    }
    // The wrong method on an allow-listed path is not allowed: it is refused (or 405), never run.
    let res = send(&h.app, request("POST", "/api/v1/me", Some(COOKIE), None)).await;
    assert_ne!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn other_callers_and_anonymous_requests_are_untouched() {
    let h = app();
    let free = send(
        &h.app,
        request("GET", "/api/v1/inbox", Some(FREE_COOKIE), None),
    )
    .await;
    assert_eq!(free.status(), StatusCode::OK);
    let pat = send(
        &h.app,
        request("GET", "/api/v1/inbox", None, Some("hrn_pat_free")),
    )
    .await;
    assert_eq!(pat.status(), StatusCode::OK);
    let anonymous = send(&h.app, request("GET", "/api/v1/inbox", None, None)).await;
    assert_eq!(anonymous.status(), StatusCode::OK);
}

#[tokio::test]
async fn tokens_with_the_flag_and_mcp_are_refused() {
    let h = app();
    for token in [PAT, AGENT] {
        let res = send(&h.app, request("GET", "/api/v1/inbox", None, Some(token))).await;
        assert_problem(403, "onboarding_required", &res);
    }
    let mcp = send(&h.app, request("POST", "/mcp", None, Some(PAT))).await;
    assert_problem(403, "onboarding_required", &mcp);
    let mcp = send(&h.app, request("POST", "/mcp", Some(COOKIE), None)).await;
    assert_problem(403, "onboarding_required", &mcp);
    // PAT creation is not on the list either.
    let pat = send(
        &h.app,
        request("POST", "/api/v1/me/tokens", Some(COOKIE), None),
    )
    .await;
    assert_problem(403, "onboarding_required", &pat);
}

#[tokio::test]
async fn the_cli_login_and_the_token_endpoint_are_not_on_the_list() {
    let h = app();
    for (method, path) in [
        ("GET", "/auth/cli/authorize"),
        ("POST", "/auth/cli/authorize"),
        ("POST", "/api/v1/auth/token"),
        // OS6a: only the password step-up is allowed; signing in again is not.
        ("POST", "/auth/password/sign-in"),
    ] {
        let res = send(&h.app, request(method, path, Some(COOKIE), None)).await;
        assert_problem(403, "onboarding_required", &res);
    }
    assert!(
        ALLOW_LIST
            .iter()
            .all(|(_, t)| !t.starts_with("/auth/cli") && *t != "/api/v1/auth/token")
    );
}

#[test]
fn the_allow_list_is_adr_0109_section_4_plus_the_step_up_sign_in_and_the_socket() {
    let expected: BTreeSet<(&str, &str)> = [
        // ADR-0109 §4, first row.
        ("GET", "/api/v1/bootstrap"),
        ("GET", "/api/v1/me"),
        ("GET", "/auth/login"),
        ("GET", "/auth/callback"),
        ("POST", "/auth/logout"),
        ("POST", "/auth/invite/preview"),
        ("POST", "/auth/invite/start"),
        ("GET", "/auth/invite/retry"),
        // Second row.
        ("GET", "/api/v1/onboarding"),
        ("POST", "/api/v1/onboarding:complete"),
        ("POST", "/api/v1/onboarding/steps/{id}:tick"),
        // Third row.
        ("GET", "/api/v1/integrations/catalog"),
        ("GET", "/api/v1/integrations/connections"),
        ("POST", "/api/v1/integrations/connections:connect"),
        ("POST", "/api/v1/integrations/connections/{id}:connect"),
        ("POST", "/api/v1/integrations/connections/{id}:disconnect"),
        ("GET", "/api/v1/integrations/oauth/callback"),
        // Plan additions: the step-up sign-in, and the upgrade whose handshake closes the socket.
        ("GET", "/auth/google"),
        ("GET", "/api/v1/ws"),
        // OS6a (ADR-0120 section 3): the password session's step-up, never credential issuance.
        ("POST", "/auth/password/step-up"),
        // OS6h: the passkey step-up (start and finish), never credential issuance.
        ("POST", "/auth/passkey/step-up/start"),
        ("POST", "/auth/passkey/step-up/finish"),
        // OS6b (ADR-0120 section 3): the generic OIDC provider's start (the step-up) and callback.
        ("GET", "/auth/oidc/{slug}"),
        ("GET", "/auth/oidc/{slug}/callback"),
        // OS6g-5 (option A): the email link, as a step-up only.
        ("POST", "/auth/magic-link/step-up"),
        ("GET", "/auth/magic-link/confirm"),
        ("POST", "/auth/magic-link/confirm"),
    ]
    .into_iter()
    .collect();
    let actual: BTreeSet<(&str, &str)> = ALLOW_LIST.iter().copied().collect();
    assert_eq!(actual, expected);
    assert_eq!(actual.len(), ALLOW_LIST.len(), "no duplicates");
}

#[test]
fn an_internal_action_template_maps_back_to_its_public_one() {
    assert_eq!(
        onboarding_gate::public_template(
            "/api/v1/integrations/connections/{id}/__wrapt_action__/connect"
        ),
        "/api/v1/integrations/connections/{id}:connect"
    );
    assert!(onboarding_gate::is_allowed(
        "POST",
        "/api/v1/integrations/connections/{id}/__wrapt_action__/disconnect"
    ));
    assert!(!onboarding_gate::is_allowed(
        "GET",
        "/api/v1/integrations/connections/{id}:disconnect"
    ));
    assert!(!onboarding_gate::is_allowed("POST", ""));
}
