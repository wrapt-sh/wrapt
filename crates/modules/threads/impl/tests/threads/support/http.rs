//! An in-process HTTP app for the threads routes: the module's real `routes`, the standard layer
//! stack and a static authenticator with fictional callers.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Request, header};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::auth::Authenticated;
use wrapt_core::principal::{DataClass, DataClassSet, Principal, PrincipalKind, Role};
use wrapt_http::ratelimit::RateQuota;
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpApp, HttpConfig, HttpContext, layers, openapi, problems};

use super::spec::Spec;
use super::{Fx, agent, member, user};

pub const ORIGIN: &str = "https://wrapt.example";
pub const THREADS: &str = "/api/v1/threads";
pub const ONE: &str = "/api/v1/threads/{key}";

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
    /// The Threads `reason` extension, empty when absent.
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

/// Ann as a token that holds both revenue and crm.pii but is scoped to `threads:read` and the
/// `dc:` scopes of `classes` (ADR-0009: held classes intersected with the token's).
pub fn narrow_pat(classes: &[DataClass]) -> Principal {
    let mut scopes: Vec<wrapt_core::principal::Scope> = vec!["threads:read".parse().unwrap()];
    scopes.extend(classes.iter().map(|c| {
        format!("dc:{c}")
            .parse::<wrapt_core::principal::Scope>()
            .unwrap()
    }));
    Principal::new(user(1), Role::Member, PrincipalKind::Pat)
        .with_data_classes(DataClassSet::from_iter([
            DataClass::Revenue,
            DataClass::CrmPii,
        ]))
        .with_scopes(scopes.into_iter().collect())
}

pub struct Api {
    pub fx: Fx,
    pub app: HttpApp,
    pub spec: Spec,
}

impl Api {
    pub async fn new() -> Self {
        Self::build(false, false, Fx::new().await).await
    }

    /// As [`new`](Self::new) with the per-principal rate limits raised, for a test that creates
    /// a full commands page of threads over HTTP in a row.
    pub async fn new_relaxed() -> Self {
        Self::build(false, true, Fx::new().await).await
    }

    /// Over a fixture the test prepared (its `deps` changed, say).
    pub async fn over(fx: Fx) -> Self {
        Self::build(false, false, fx).await
    }

    /// Over a fixture the test prepared, with the idempotency layer storing outcomes.
    pub async fn over_with_idempotency(fx: Fx) -> Self {
        Self::build(true, false, fx).await
    }

    /// With this GitHub access (OV4h).
    pub async fn with_github(
        github: std::sync::Arc<dyn wrapt_integrations_api::GithubRepoAccess>,
    ) -> Self {
        Self::build(false, false, Fx::with_github(github).await).await
    }

    /// With the idempotency layer storing outcomes.
    pub async fn with_idempotency() -> Self {
        Self::build(true, false, Fx::new().await).await
    }

    /// Over the real seat pool (seat key set).
    pub async fn pooled(idempotency: bool) -> Self {
        Self::build(idempotency, false, Fx::with_pool().await).await
    }

    /// Over the real seat pool without `[threads] seat_key`.
    pub async fn pooled_without_key() -> Self {
        Self::build(false, false, Fx::with_pool_without_key().await).await
    }

    async fn build(idempotency: bool, relaxed: bool, fx: Fx) -> Self {
        let parts = wrapt_threads::routes(fx.deps.clone()).split().unwrap();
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
            .with_token("tok-agent", authenticated(agent(1).1))
            .with_token(
                "tok-admin",
                authenticated(Principal::new(user(4), Role::Admin, PrincipalKind::Pat)),
            )
            .with_token(
                "tok-guest",
                authenticated(Principal::new(user(3), Role::Guest, PrincipalKind::Pat)),
            )
            .with_token(
                "tok-ann-threads-read",
                authenticated(
                    Principal::new(user(1), Role::Member, PrincipalKind::Pat)
                        .with_scopes(["threads:read".parse().unwrap()].into_iter().collect()),
                ),
            )
            .with_token(
                "tok-ann-tasks-read",
                authenticated(
                    Principal::new(user(1), Role::Member, PrincipalKind::Pat)
                        .with_scopes(["tasks:read".parse().unwrap()].into_iter().collect()),
                ),
            )
            .with_token(
                "tok-admin-tasks-read",
                authenticated(
                    Principal::new(user(4), Role::Admin, PrincipalKind::Pat)
                        .with_scopes(["tasks:read".parse().unwrap()].into_iter().collect()),
                ),
            )
            .with_token(
                "tok-admin-threads-read",
                authenticated(
                    Principal::new(user(4), Role::Admin, PrincipalKind::Pat)
                        .with_scopes(["threads:read".parse().unwrap()].into_iter().collect()),
                ),
            )
            .with_token(
                "tok-admin-threads-write",
                authenticated(
                    Principal::new(user(4), Role::Admin, PrincipalKind::Pat)
                        .with_scopes(["threads:write".parse().unwrap()].into_iter().collect()),
                ),
            )
            .with_token(
                "tok-ann-revenue",
                authenticated(
                    Principal::new(user(1), Role::Member, PrincipalKind::Pat)
                        .with_data_classes(DataClassSet::from_iter([DataClass::Revenue])),
                ),
            )
            .with_token(
                "tok-ann-both",
                authenticated(
                    Principal::new(user(1), Role::Member, PrincipalKind::Pat).with_data_classes(
                        DataClassSet::from_iter([DataClass::Revenue, DataClass::CrmPii]),
                    ),
                ),
            )
            .with_token(
                "tok-ann-narrow",
                authenticated(narrow_pat(&[DataClass::Revenue])),
            )
            .with_token(
                "tok-ann-wide",
                authenticated(narrow_pat(&[DataClass::Revenue, DataClass::CrmPii])),
            )
            .with_session("sess-ann", authenticated(member(1)))
            // Dana with a sign-in from just now: the step-up routes need a session.
            .with_session(
                "sess-admin",
                authenticated(
                    Principal::new(user(4), Role::Admin, PrincipalKind::Session)
                        .with_auth_time(fx.now()),
                ),
            )
            // A second administrator (fictional user 5) with a sign-in from just now.
            .with_session(
                "sess-admin-2",
                authenticated(
                    Principal::new(user(5), Role::Admin, PrincipalKind::Session)
                        .with_auth_time(fx.now()),
                ),
            )
            // Dana without a recent sign-in: step-up routes refuse her.
            .with_session(
                "sess-admin-old",
                authenticated(Principal::new(user(4), Role::Admin, PrincipalKind::Session)),
            )
            .with_session("sess-bob", authenticated(member(2)));
        let auth = Arc::new(auth);
        let clock = fx.deps.clock.clone();
        let mut config = HttpConfig::new(ORIGIN);
        if relaxed {
            let quota = RateQuota::new(100_000, 1, 100_000);
            config.rate_limits.session = quota;
            config.rate_limits.token = quota;
        }
        let mut cx = HttpContext::new(config, auth, clock).panic_on_late_render(true);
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

    /// As [`call`](Self::call) with a session cookie (`sess-admin`, `sess-bob`, ...), the CSRF
    /// token and the origin an unsafe method needs.
    pub async fn call_as_session(
        &self,
        session: &str,
        method: &str,
        template: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Reply {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(
                header::COOKIE,
                format!("{}={session}", wrapt_core::auth::SESSION_COOKIE),
            )
            .header(header::ORIGIN, ORIGIN)
            .header("x-csrf-token", "csrf-fictional-1");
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
            THREADS.to_owned()
        } else {
            format!("{THREADS}?{query}")
        };
        self.call(token, "GET", THREADS, &uri, &[], None).await
    }

    pub async fn get(&self, token: &str, key: &str) -> Reply {
        self.call(token, "GET", ONE, &format!("{THREADS}/{key}"), &[], None)
            .await
    }

    pub async fn create(&self, token: &str, headers: &[(&str, &str)], body: Value) -> Reply {
        self.call(token, "POST", THREADS, THREADS, headers, Some(body))
            .await
    }

    /// Starts a thread as Ann and returns its body.
    pub async fn create_ok(&self, goal: &str) -> Value {
        let r = self.create("tok-ann", &[], json!({ "goal": goal })).await;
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
            &format!("{THREADS}/{key}"),
            headers,
            Some(body),
        )
        .await
    }

    /// `POST /threads/{key}:{verb}` with an optional body.
    pub async fn act(
        &self,
        token: &str,
        key: &str,
        verb: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Reply {
        let template = format!("{THREADS}/{{key}}:{verb}");
        self.call(
            token,
            "POST",
            &template,
            &format!("{THREADS}/{key}:{verb}"),
            headers,
            body,
        )
        .await
    }
}

struct Replay {
    deps: wrapt_threads::ThreadsDeps,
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
