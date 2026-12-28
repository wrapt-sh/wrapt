//! The Directory's routes behind the platform's layers, with callers of every kind.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::auth::Authenticated;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::ManualClock;
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{ApiRouter, HttpApp, HttpConfig, HttpContext, layers};

use super::Fx;

/// The administrator's own session.
pub const ADMIN: &str = "admin";
/// Everybody who may not touch the creation sources.
pub const REFUSED: [&str; 5] = ["member", "pat", "service", "agent", "plugin"];

pub fn app(fx: &Fx, routes: ApiRouter, clock: Arc<ManualClock>) -> HttpApp {
    let parts = routes.split().unwrap();
    let user = UserId::from_uuid(fx.user);
    let who = |principal: Principal| Authenticated {
        principal: Arc::new(principal),
        credential_id: Uuid::now_v7(),
        access_fingerprint: "fp-fictional".to_owned(),
        csrf_token: Some("csrf-fictional".to_owned()),
    };
    let mut plugin = Principal::new(user, Role::Admin, PrincipalKind::Session);
    plugin.plugin_id = Some("alpha".to_owned());
    let auth = [
        (ADMIN, Role::Admin, PrincipalKind::Session),
        ("member", Role::Member, PrincipalKind::Session),
        ("pat", Role::Admin, PrincipalKind::Pat),
        ("service", Role::Admin, PrincipalKind::ServiceAccount),
        ("agent", Role::Admin, PrincipalKind::Agent),
    ]
    .into_iter()
    .fold(StaticAuthenticator::new(), |auth, (name, role, kind)| {
        auth.with_token(name, who(Principal::new(user, role, kind)))
    })
    .with_token("plugin", who(plugin))
    .with_token(
        "other-admin",
        who(Principal::new(
            UserId::from_uuid(fx.other_admin),
            Role::Admin,
            PrincipalKind::Session,
        )),
    );
    let cx = HttpContext::new(
        HttpConfig::new("https://wrapt.example"),
        Arc::new(auth),
        clock,
    );
    layers::apply(parts.router, &parts.routes, Arc::new(cx))
}

pub async fn send(
    app: &HttpApp,
    who: &str,
    method: &str,
    path: &str,
    if_match: Option<&str>,
    body: Option<Value>,
) -> (u16, Value, Option<String>) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {who}"))
        .header(header::ORIGIN, "https://wrapt.example")
        .header("x-csrf-token", "csrf-fictional");
    if let Some(tag) = if_match {
        request = request.header(header::IF_MATCH, tag);
    }
    let body = match body {
        Some(value) => {
            let kind = if method == "PATCH" {
                "application/merge-patch+json"
            } else {
                "application/json"
            };
            request = request.header(header::CONTENT_TYPE, kind);
            Body::from(serde_json::to_vec(&value).unwrap())
        }
        None => Body::empty(),
    };
    let response = tower::ServiceExt::oneshot(app.clone(), request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let tag = response
        .headers()
        .get(header::ETAG)
        .map(|v| v.to_str().unwrap().to_owned());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body, tag)
}
