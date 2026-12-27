//! An in-process HTTP app for the loops routes: the module's real `routes`, the standard layer
//! stack and a static authenticator with fictional callers.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Request, header};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::actor::AgentKind;
use wrapt_core::auth::{Authenticated, SESSION_COOKIE};
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::Clock;
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpApp, HttpConfig, HttpContext, layers, openapi, problems};

use super::spec::Spec;
use super::{Fx, agent, guest, member, user};

pub const ORIGIN: &str = "https://wrapt.example";
pub const LOOPS: &str = "/api/v1/loops";
pub const ONE: &str = "/api/v1/loops/{key}";

/// What the app answered, with the body parsed when there is one.
pub struct Reply {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Value,
}

impl Reply {
    pub fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .unwrap_or_else(|| panic!("no {name} header"))
            .to_str()
            .unwrap()
    }

    /// The problem `code`, empty for a non-problem body.
    pub fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or("")
    }

    /// The module reason of a problem, empty when there is none.
    pub fn reason(&self) -> &str {
        self.body["reason"].as_str().unwrap_or("")
    }
}

fn authenticated(principal: Principal) -> Authenticated {
    let csrf_token =
        (principal.kind == PrincipalKind::Session).then(|| "csrf-fictional-1".to_owned());
    Authenticated {
        principal: Arc::new(principal),
        credential_id: Uuid::now_v7(),
        access_fingerprint: "fp-fictional".to_owned(),
        csrf_token,
    }
}

pub struct Api {
    pub fx: Fx,
    pub app: HttpApp,
    pub spec: Spec,
}

impl Api {
    pub async fn new() -> Self {
        Self::build(false).await
    }

    /// With the idempotency layer storing outcomes and the graph replay guard.
    pub async fn with_idempotency() -> Self {
        Self::build(true).await
    }

    /// With a deployment that lacks some capabilities.
    pub async fn with_caps(caps: wrapt_loops::Capabilities) -> Self {
        Self::build_on(Fx::with_caps(caps).await, false).await
    }

    async fn build(idempotency: bool) -> Self {
        Self::build_on(Fx::new().await, idempotency).await
    }

    async fn build_on(fx: Fx, idempotency: bool) -> Self {
        let parts = wrapt_loops::routes(fx.deps.clone()).split().unwrap();
        let doc = openapi::finish(parts.openapi);
        let spec = Spec::new(&doc);
        let router = parts
            .router
            .merge(problems::router())
            .merge(openapi::spec_route(doc));
        let pat =
            |n: u128| authenticated(Principal::new(user(n), Role::Member, PrincipalKind::Pat));
        let mut admin_session = Principal::new(user(9), Role::Admin, PrincipalKind::Session);
        admin_session.auth_time = Some(fx.clock.now());
        let auth = StaticAuthenticator::new()
            .with_token("tok-ann", pat(1))
            .with_token("tok-bob", pat(2))
            .with_token("tok-agent", authenticated(agent(1, AgentKind::Thread).1))
            .with_token(
                "tok-runagent",
                authenticated(agent(1, AgentKind::LoopRun).1),
            )
            .with_token(
                "tok-admin",
                authenticated(Principal::new(user(9), Role::Admin, PrincipalKind::Pat)),
            )
            .with_token(
                "tok-guest",
                authenticated(Principal::new(user(3), Role::Guest, PrincipalKind::Pat)),
            )
            .with_token(
                "tok-ann-tasks",
                authenticated(
                    Principal::new(user(1), Role::Member, PrincipalKind::Pat)
                        .with_scopes(["tasks:read".parse().unwrap()].into_iter().collect()),
                ),
            )
            .with_session("sess-ann", authenticated(member(1)))
            .with_session("sess-admin", authenticated(admin_session));
        let _ = guest;
        let auth = Arc::new(auth);
        let clock = fx.deps.clock.clone();
        let mut cx =
            HttpContext::new(HttpConfig::new(ORIGIN), auth, clock).panic_on_late_render(true);
        if idempotency {
            cx = cx.with_idempotency(
                fx.test.db().clone(),
                Some(Arc::new(Replay {
                    deps: fx.deps.clone(),
                })),
            );
        }
        let cx = Arc::new(cx);
        let app = layers::apply(router, &parts.routes, cx);
        Self { fx, app, spec }
    }

    /// Sends `req`; a JSON response is validated against the document for `method template`.
    pub async fn run(&self, template: &str, req: Request<Body>) -> Reply {
        let method = req.method().to_string();
        let res = tower::ServiceExt::oneshot(self.app.clone(), req)
            .await
            .unwrap();
        let status = res.status().as_u16();
        let headers = res.headers().clone();
        let bytes = http_body_util::BodyExt::collect(res.into_body())
            .await
            .unwrap()
            .to_bytes();
        let content_type = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let body = if bytes.is_empty() {
            Value::Null
        } else if content_type.starts_with("application/json")
            || content_type.starts_with("application/problem+json")
        {
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            let kind = if content_type.starts_with("application/problem") {
                "application/problem+json"
            } else {
                "application/json"
            };
            self.spec.check(&method, template, status, kind, &body);
            body
        } else {
            Value::String(String::from_utf8_lossy(&bytes).into_owned())
        };
        Reply {
            status,
            headers,
            body,
        }
    }

    pub async fn call(
        &self,
        token: &str,
        method: &str,
        template: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Reply {
        let mut b = Request::builder().method(method).uri(uri);
        b = match token.strip_prefix("sess-") {
            Some(_) => b
                .header(header::COOKIE, format!("{SESSION_COOKIE}={token}"))
                .header("origin", ORIGIN)
                .header("x-csrf-token", "csrf-fictional-1"),
            None => b.header(header::AUTHORIZATION, format!("Bearer {token}")),
        };
        for (name, value) in headers {
            b = b.header(*name, *value);
        }
        let req = match body {
            Some(v) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&v).unwrap())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        self.run(template, req).await
    }

    pub async fn get(&self, token: &str, template: &str, uri: &str) -> Reply {
        self.call(token, "GET", template, uri, &[], None).await
    }

    pub async fn get_with(
        &self,
        token: &str,
        template: &str,
        uri: &str,
        headers: &[(&str, &str)],
    ) -> Reply {
        self.call(token, "GET", template, uri, headers, None).await
    }

    /// `POST` to `template` (the `uri` with its values) with a fresh idempotency key.
    pub async fn post(&self, token: &str, template: &str, uri: &str, body: Value) -> Reply {
        let key = Uuid::now_v7().to_string();
        self.call(
            token,
            "POST",
            template,
            uri,
            &[("idempotency-key", &key)],
            Some(body),
        )
        .await
    }

    /// Creates a loop as `token` from a minimal custom definition and returns the response body
    /// (a detail).
    pub async fn create_as(&self, token: &str, name: &str) -> Value {
        let r = self
            .post(
                token,
                LOOPS,
                LOOPS,
                json!({"name": name, "definition": {"instructions": "Work."}}),
            )
            .await;
        assert_eq!(r.status, 201, "{}", r.body);
        r.body
    }

    pub async fn create_ok(&self, name: &str) -> Value {
        self.create_as("tok-ann", name).await
    }
}

struct Replay {
    deps: wrapt_loops::LoopsDeps,
}
impl wrapt_http::idempotency::ReplayGuard for Replay {
    fn may_replay<'a>(
        &'a self,
        current: &'a Authenticated,
        stored: &'a wrapt_http::idempotency::StoredOutcome,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<bool, wrapt_http::ApiError>> + Send + 'a>,
    > {
        Box::pin(async move {
            let cx = wrapt_core::Ctx::builder(
                current.actor(),
                current.principal.clone(),
                self.deps.clock.clone(),
            )
            .build()
            .unwrap();
            let mut tx = wrapt_db::Tx::begin(&self.deps.db, wrapt_graph::SCHEMA, &cx).await?;
            let visible = self
                .deps
                .graph
                .filter_visible(&mut tx, cx.principal(), &stored.resource_ids)
                .await
                .map_err(|_| wrapt_http::ApiError::from_code(wrapt_core::ErrorCode::Internal))?;
            Ok(visible.len() == stored.resource_ids.len())
        })
    }
}
