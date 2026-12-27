//! Only a signed-in person's session may send; a person lists only their own rows.

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::actor::AgentKind;
use wrapt_core::auth::{
    AuthError, AuthFuture, Authenticated, Authenticator, Authorization, Credentials,
};
use wrapt_core::principal::{
    AgentScope, PolicyKey, PolicyMode, Principal, PrincipalKind, Role, WritePolicies,
};
use wrapt_http::{HttpApp, HttpContext, layers};

use crate::api_outreach::client::{MESSAGES, body, world};
use crate::support::{TOM, send};

struct Tokens(HashMap<String, Authenticated>);

impl Authenticator for Tokens {
    fn authenticate<'a>(&'a self, credentials: &'a Credentials) -> AuthFuture<'a> {
        let result = match &credentials.authorization {
            Some(Authorization::Bearer(token)) => {
                self.0.get(token).cloned().ok_or(AuthError::Unauthenticated)
            }
            _ => Err(AuthError::Unauthenticated),
        };
        Box::pin(async move { result })
    }
}

fn authenticated(p: Principal) -> Authenticated {
    Authenticated {
        principal: Arc::new(p),
        credential_id: Uuid::now_v7(),
        access_fingerprint: "fp-fictional".to_owned(),
        csrf_token: None,
    }
}

fn scoped(mut p: Principal, scopes: &[&str]) -> Principal {
    p.scopes = Some(scopes.iter().map(|s| s.parse().unwrap()).collect());
    p
}

fn app(w: &crate::api_outreach::client::World) -> HttpApp {
    let agent = Principal::new(TOM, Role::Member, PrincipalKind::Agent).with_agent(
        AgentScope::new(
            Uuid::now_v7().into(),
            "TH-1".parse().unwrap(),
            "2030-01-01T00:00:00Z".parse().unwrap(),
        )
        .with_policies(WritePolicies::new().with(PolicyKey::Any, PolicyMode::Direct)),
    );
    let _ = AgentKind::Thread;
    let tokens = Tokens(HashMap::from([
        (
            "pat".to_owned(),
            authenticated(scoped(
                Principal::new(TOM, Role::Member, PrincipalKind::Pat),
                &["outreach:read", "outreach:write"],
            )),
        ),
        (
            "agent".to_owned(),
            authenticated(scoped(agent, &["outreach:read", "outreach:write"])),
        ),
        (
            "service".to_owned(),
            authenticated(scoped(
                Principal::new(TOM, Role::Member, PrincipalKind::ServiceAccount),
                &["outreach:read", "outreach:write"],
            )),
        ),
    ]));
    let readiness = wrapt_app::http::Readiness::new();
    readiness.set_ready();
    let parts = wrapt_app::http::api_router(&w.api.t.app, &readiness)
        .split()
        .unwrap();
    let platform = &w.api.t.app.platform;
    let context = HttpContext::new(
        platform.http.clone(),
        Arc::new(tokens),
        platform.clock.clone(),
    )
    .with_idempotency(platform.db.clone(), None);
    layers::apply(parts.router, &parts.routes, Arc::new(context))
}

async fn call(
    app: &HttpApp,
    token: &str,
    method: &str,
    uri: &str,
    body: Option<&Value>,
) -> (u16, Value) {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("idempotency-key", Uuid::now_v7().to_string());
    let request = match body {
        Some(json) => {
            let bytes = serde_json::to_vec(json).unwrap();
            b = b
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::CONTENT_LENGTH, bytes.len());
            b.body(Body::from(bytes)).unwrap()
        }
        None => b.body(Body::empty()).unwrap(),
    };
    let response = send(app, request, None).await;
    let status = response.status().as_u16();
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn a_token_an_agent_a_service_account_and_a_guest_may_not_send() {
    let w = world().await;
    let app = app(&w);
    for token in ["pat", "agent", "service"] {
        let (status, value) = call(&app, token, "POST", MESSAGES, Some(&body())).await;
        assert_eq!(status, 403, "{token}: {value}");
        assert_eq!(value["code"], "forbidden", "{token}");
        assert_eq!(value["reason"], "principal_not_allowed", "{token}: {value}");
    }
    assert!(w.fake.sent_messages().is_empty());
    assert_eq!(w.rows().await, 0);
}

#[tokio::test]
async fn a_guest_session_may_not_send_or_list() {
    let w = world().await;
    let guest = wrapt_core::id::UserId::from_uuid(Uuid::from_u128(
        0x0192_f000_0000_7000_8000_0000_0000_e004,
    ));
    w.api
        .t
        .app
        .platform
        .identity
        .seed_users(&[wrapt_identity::SeedUser {
            id: guest,
            email: "gus@wrapt.example",
            handle: "@gus",
            display_name: "Gus Fictional",
            role: Role::Guest,
        }])
        .await
        .unwrap();
    let started = w
        .api
        .t
        .app
        .platform
        .identity
        .start_session(wrapt_identity::StartSession::new(
            guest,
            wrapt_identity::SignInMethod::Dev,
        ))
        .await
        .unwrap();
    let cookie = started.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = crate::support::authenticate(&w.api.t, &cookie)
        .await
        .csrf_token
        .unwrap();
    let session = crate::support::integrations::Session { cookie, csrf };
    let sent = w
        .send(&session, &crate::api_outreach::client::key(), &body())
        .await;
    assert_eq!(sent.status, 403, "{}", sent.show());
    assert_eq!(sent.reason(), "principal_not_allowed");
    let list = w.get(&session, MESSAGES, MESSAGES).await;
    assert_eq!(list.status, 403, "{}", list.show());
    assert!(w.fake.sent_messages().is_empty());
}

#[tokio::test]
async fn an_agent_never_reads_the_sent_list() {
    let w = world().await;
    let app = app(&w);
    let (status, value) = call(&app, "agent", "GET", MESSAGES, None).await;
    assert_eq!(status, 403, "{value}");
    // A token that holds `outreach:read` lists its owner's rows.
    let (status, value) = call(&app, "pat", "GET", MESSAGES, None).await;
    assert_eq!(status, 200, "{value}");
    assert_eq!(json!(value["items"]), json!([]));
}
