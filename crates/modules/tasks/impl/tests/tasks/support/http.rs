//! An in-process HTTP app for the tasks routes: the module's real `routes`, the standard layer
//! stack and a static authenticator with fictional callers.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Request, header};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::auth::Authenticated;
use wrapt_core::principal::{DataClass, DataClassSet, Principal, PrincipalKind, Role};
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpApp, HttpConfig, HttpContext, layers, openapi, problems};

use super::spec::Spec;
use super::{Fx, agent, member, user};

pub const ORIGIN: &str = "https://wrapt.example";
pub const TASKS: &str = "/api/v1/tasks";
pub const ONE: &str = "/api/v1/tasks/{key}";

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
    /// The two fictional projects of the scoped tokens (`alpha`, `beta`).
    pub alpha: Uuid,
    pub beta: Uuid,
}

impl Api {
    pub async fn new() -> Self {
        Self::build(false).await
    }

    /// With the idempotency layer storing outcomes (no replay guard).
    pub async fn with_idempotency() -> Self {
        Self::build(true).await
    }

    async fn build(idempotency: bool) -> Self {
        let fx = Fx::new().await;
        let (alpha, beta) = (
            fx.add_project("alpha", "Alpha").await,
            fx.add_project("beta", "Beta").await,
        );
        let parts = wrapt_tasks::routes(fx.deps.clone()).split().unwrap();
        let doc = openapi::finish(parts.openapi);
        let spec = Spec::new(&doc);
        let router = parts
            .router
            .merge(problems::router())
            .merge(openapi::spec_route(doc));
        let pat =
            |n: u128| authenticated(Principal::new(user(n), Role::Member, PrincipalKind::Pat));
        let auth = StaticAuthenticator::new()
            .with_token("tok-ann", pat(1))
            .with_token("tok-bob", pat(2))
            .with_token("tok-agent", authenticated(agent(1, true).1))
            .with_token(
                "tok-admin",
                authenticated(Principal::new(user(2), Role::Admin, PrincipalKind::Pat)),
            )
            .with_token("tok-review", authenticated(agent(1, false).1))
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
            .with_token(
                "tok-ann-crm",
                authenticated(
                    Principal::new(user(1), Role::Member, PrincipalKind::Pat)
                        .with_data_classes(DataClassSet::from_iter([DataClass::CrmPii])),
                ),
            )
            .with_session("sess-ann", authenticated(member(1)));
        // Isolation on: callers reach exactly their projects (ADR-0112).
        let scoped = |n: u128, role: Role, projects: wrapt_core::principal::ProjectSet| {
            authenticated(Principal::new(user(n), role, PrincipalKind::Pat).with_projects(projects))
        };
        let list = |ids: &[Uuid]| wrapt_core::principal::ProjectSet::list(ids.iter().copied());
        let auth = auth
            .with_token("tok-pa", scoped(1, Role::Member, list(&[alpha])))
            .with_token("tok-pab", scoped(2, Role::Member, list(&[alpha, beta])))
            .with_token("tok-pb", scoped(4, Role::Member, list(&[beta])))
            .with_token(
                "tok-padmin",
                scoped(5, Role::Admin, wrapt_core::principal::ProjectSet::All),
            )
            .with_token(
                "tok-poff",
                authenticated(
                    Principal::new(user(6), Role::Member, PrincipalKind::Pat)
                        .with_projects(list(&[alpha]))
                        .with_modules_off([wrapt_core::principal::ModuleOff {
                            module: "tasks".to_owned(),
                            project: alpha,
                        }]),
                ),
            )
            .with_token(
                "tok-padmin-boff",
                authenticated(
                    Principal::new(user(9), Role::Admin, PrincipalKind::Pat)
                        .with_projects(wrapt_core::principal::ProjectSet::All)
                        .with_modules_off([wrapt_core::principal::ModuleOff {
                            module: "tasks".to_owned(),
                            project: beta,
                        }]),
                ),
            )
            .with_token("tok-aadmin", scoped(7, Role::Admin, list(&[alpha])))
            .with_token(
                "tok-pab-boff",
                authenticated(
                    Principal::new(user(8), Role::Member, PrincipalKind::Pat)
                        .with_projects(list(&[alpha, beta]))
                        .with_modules_off([wrapt_core::principal::ModuleOff {
                            module: "tasks".to_owned(),
                            project: beta,
                        }]),
                ),
            )
            .with_token(
                "tok-agent-a",
                authenticated(agent(1, true).1.with_projects(list(&[alpha]))),
            );
        let auth = auth.with_token(
            "tok-other-module",
            authenticated(
                Principal::new(user(1), Role::Member, PrincipalKind::Pat)
                    .with_scopes(["notes:read".parse().unwrap()].into_iter().collect()),
            ),
        );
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
        Self {
            fx,
            app,
            spec,
            alpha,
            beta,
        }
    }

    /// Sends `req`; a JSON response is validated against the document for `method template`.
    pub async fn run(&self, template: &str, req: Request<Body>) -> Reply {
        let method = req.method().to_string();
        let res = tower::ServiceExt::oneshot(self.app.clone(), req)
            .await
            .unwrap();
        let status = res.status().as_u16();
        let headers = res.headers().clone();
        assert!(
            headers.contains_key("x-request-id"),
            "X-Request-Id on every response ({method} {template} {status})"
        );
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
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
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

    pub async fn list(&self, token: &str, query: &str) -> Reply {
        let uri = if query.is_empty() {
            TASKS.to_owned()
        } else {
            format!("{TASKS}?{query}")
        };
        self.call(token, "GET", TASKS, &uri, &[], None).await
    }

    pub async fn get(&self, token: &str, key: &str) -> Reply {
        self.call(token, "GET", ONE, &format!("{TASKS}/{key}"), &[], None)
            .await
    }

    pub async fn get_with(&self, token: &str, key: &str, headers: &[(&str, &str)]) -> Reply {
        self.call(token, "GET", ONE, &format!("{TASKS}/{key}"), headers, None)
            .await
    }

    pub async fn create(&self, token: &str, body: Value) -> Reply {
        self.create_with(token, &[], body).await
    }

    pub async fn create_with(&self, token: &str, headers: &[(&str, &str)], body: Value) -> Reply {
        self.call(token, "POST", TASKS, TASKS, headers, Some(body))
            .await
    }

    /// Creates a task as Ann and returns its body.
    pub async fn create_ok(&self, title: &str) -> Value {
        let r = self.create("tok-ann", json!({ "title": title })).await;
        assert_eq!(r.status, 201, "{}", r.body);
        r.body
    }

    pub async fn patch(
        &self,
        token: &str,
        key: &str,
        headers: &[(&str, &str)],
        body: Value,
    ) -> Reply {
        self.call(
            token,
            "PATCH",
            ONE,
            &format!("{TASKS}/{key}"),
            headers,
            Some(body),
        )
        .await
    }

    pub async fn delete(&self, token: &str, key: &str, headers: &[(&str, &str)]) -> Reply {
        self.call(
            token,
            "DELETE",
            ONE,
            &format!("{TASKS}/{key}"),
            headers,
            None,
        )
        .await
    }
}

struct Replay {
    deps: wrapt_tasks::TasksDeps,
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
