//! The shell's router behind the real layer stack, with fixed callers, and a client that
//! validates every JSON response against the router's OpenAPI document.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Request, header};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::auth::Authenticated;
use wrapt_core::id::GrantId;
use wrapt_core::principal::{
    AgentScope, DataClass, PolicyKey, PolicyMode, Principal, PrincipalKind, Role, ScopeSet,
    WritePolicies,
};
use wrapt_core::time::Clock;
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpApp, HttpConfig, HttpContext, layers, openapi, problems};
use wrapt_shell::ShellDeps;

use super::spec::Spec;
use super::{GUEST, principal, user};

const ORIGIN: &str = "https://wrapt.example";

pub struct Api {
    pub app: HttpApp,
    pub spec: Spec,
}

pub struct Reply {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Value,
}

impl Reply {
    pub fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or("")
    }
}

const CSRF: &str = "csrf-fictional";

pub fn who(principal: Principal) -> Authenticated {
    let csrf_token = (principal.kind == PrincipalKind::Session).then(|| CSRF.to_owned());
    Authenticated {
        principal: Arc::new(principal),
        credential_id: Uuid::now_v7(),
        access_fingerprint: "fp-fictional".to_owned(),
        csrf_token,
    }
}

fn scoped(n: u128, kind: PrincipalKind, scopes: &[&str]) -> Principal {
    let scopes: ScopeSet = scopes.iter().map(|s| s.parse().unwrap()).collect();
    Principal::new(user(n), Role::Member, kind).with_scopes(scopes)
}

fn direct() -> WritePolicies {
    WritePolicies::new().with(PolicyKey::Any, PolicyMode::Direct)
}

/// The callers: `u1`..`u9` are users with full rights (as PATs without scopes; `u9` is the
/// guest); `u1-read` has `inbox:read`, `u1-rw` has `inbox:read` and `inbox:write`,
/// `u1-narrow` has `inbox:read|write` and `tasks:read` only, `u1-comments` has only
/// `comments:write`, and `agent1` is an agent of user 1 with `inbox:read|write`.
pub fn authenticator() -> StaticAuthenticator {
    let mut auth = StaticAuthenticator::new();
    for n in 1..=GUEST {
        let mut p = principal(n);
        p.kind = PrincipalKind::Pat;
        auth = auth.with_token(format!("u{n}"), who(p));
    }
    let agent = AgentScope::new(
        GrantId::new(),
        "TH-1".parse().unwrap(),
        "2027-01-01T00:00:00Z".parse().unwrap(),
    );
    auth.with_token(
        "u1-review-no-write",
        who(scoped(1, PrincipalKind::Pat, &["review:write", "crm:read"])),
    )
    .with_token(
        "u1-review-scoped",
        who(scoped(
            1,
            PrincipalKind::Pat,
            &["review:write", "crm:write"],
        )),
    )
    .with_token(
        "u1-review-only",
        who(scoped(
            1,
            PrincipalKind::Pat,
            &["review:read", "inbox:read"],
        )),
    )
    .with_token(
        "u1-review-read",
        who(scoped(1, PrincipalKind::Pat, &["review:read", "crm:write"])),
    )
    .with_token("u1-crm", who(scoped(1, PrincipalKind::Pat, &["crm:write"])))
    .with_token(
        "u1-pii",
        who(super::with_classes(
            Principal::new(user(1), Role::Member, PrincipalKind::Pat),
            &[DataClass::CrmPii],
        )),
    )
    .with_token(
        "agent-review",
        who(
            scoped(1, PrincipalKind::Agent, &["review:write", "crm:write"])
                .with_agent(agent.clone()),
        ),
    )
    .with_token(
        "u2-rev",
        who({
            let mut p = super::with_classes(principal(2), &[DataClass::Revenue]);
            p.kind = PrincipalKind::Pat;
            p
        }),
    )
    .with_token(
        "u1-read",
        who(scoped(1, PrincipalKind::Pat, &["inbox:read"])),
    )
    .with_token(
        "u1-rw",
        who(scoped(
            1,
            PrincipalKind::Pat,
            &["inbox:read", "inbox:write"],
        )),
    )
    .with_token(
        "u1-narrow",
        who(scoped(
            1,
            PrincipalKind::Pat,
            &["inbox:read", "inbox:write", "tasks:read"],
        )),
    )
    .with_token(
        "u1-comments",
        who(scoped(1, PrincipalKind::Pat, &["comments:write"])),
    )
    .with_token(
        "u1-cw",
        who(scoped(
            1,
            PrincipalKind::Pat,
            &["comments:write", "tasks:read"],
        )),
    )
    .with_token(
        "u1-cr",
        who(scoped(
            1,
            PrincipalKind::Pat,
            &["comments:read", "tasks:read"],
        )),
    )
    .with_token(
        "u1-tasks",
        who(scoped(1, PrincipalKind::Pat, &["tasks:read"])),
    )
    .with_token(
        "u1-hr",
        who(scoped(1, PrincipalKind::Pat, &["harness:read"])),
    )
    .with_token(
        "u1-hw",
        who(scoped(1, PrincipalKind::Pat, &["harness:write"])),
    )
    .with_token(
        "u1-session",
        who(Principal::new(
            user(1),
            Role::Member,
            PrincipalKind::Session,
        )),
    )
    .with_token(
        "u2-session",
        who(Principal::new(
            user(2),
            Role::Member,
            PrincipalKind::Session,
        )),
    )
    .with_token(
        "u9-session",
        who(Principal::new(user(9), Role::Guest, PrincipalKind::Session)),
    )
    .with_token(
        "u8-admin",
        who(Principal::new(user(8), Role::Admin, PrincipalKind::Pat)),
    )
    .with_token(
        "agent-c",
        who(
            scoped(1, PrincipalKind::Agent, &["comments:write", "tasks:read"]).with_agent(
                AgentScope::new(
                    GrantId::new(),
                    "TH-1".parse().unwrap(),
                    "2027-01-01T00:00:00Z".parse().unwrap(),
                )
                .with_policies(direct()),
            ),
        ),
    )
    .with_token(
        "agent-c2",
        who(
            scoped(1, PrincipalKind::Agent, &["comments:write", "tasks:read"]).with_agent(
                AgentScope::new(
                    GrantId::new(),
                    "TH-2".parse().unwrap(),
                    "2027-01-01T00:00:00Z".parse().unwrap(),
                )
                .with_policies(direct()),
            ),
        ),
    )
    .with_token(
        "agent-c-review",
        who(
            scoped(1, PrincipalKind::Agent, &["comments:write", "tasks:read"]).with_agent(
                AgentScope::new(
                    GrantId::new(),
                    "TH-1".parse().unwrap(),
                    "2027-01-01T00:00:00Z".parse().unwrap(),
                ),
            ),
        ),
    )
    .with_token(
        "agent-v",
        who(
            scoped(1, PrincipalKind::Agent, &["harness:write"]).with_agent(AgentScope::new(
                GrantId::new(),
                "TH-1".parse().unwrap(),
                "2027-01-01T00:00:00Z".parse().unwrap(),
            )),
        ),
    )
    .with_token(
        "agent1",
        who(
            scoped(1, PrincipalKind::Agent, &["inbox:read", "inbox:write"])
                .with_agent(agent.clone().with_policies(direct())),
        ),
    )
    .with_token(
        "agent1-review",
        who(scoped(1, PrincipalKind::Agent, &["inbox:read", "inbox:write"]).with_agent(agent)),
    )
}

impl Api {
    pub fn new(deps: ShellDeps, clock: Arc<dyn Clock>) -> Self {
        Self::configured(deps, clock, |cx| cx)
    }

    pub fn configured(
        deps: ShellDeps,
        clock: Arc<dyn Clock>,
        configure: impl FnOnce(HttpContext) -> HttpContext,
    ) -> Self {
        Self::built(deps, clock, configure, authenticator())
    }

    /// As [`Api::new`] with extra tokens: `(name, principal)` as PATs of those principals.
    pub fn with_principals(
        deps: ShellDeps,
        clock: Arc<dyn Clock>,
        extra: Vec<(&str, Principal)>,
    ) -> Self {
        let mut auth = authenticator();
        for (name, principal) in extra {
            auth = auth.with_token(name, who(principal));
        }
        Self::built(deps, clock, |cx| cx, auth)
    }

    fn built(
        deps: ShellDeps,
        clock: Arc<dyn Clock>,
        configure: impl FnOnce(HttpContext) -> HttpContext,
        auth: StaticAuthenticator,
    ) -> Self {
        Self::over(wrapt_shell::routes(deps), clock, configure, auth)
    }

    /// The Ask routes (`wrapt_shell::ask_routes`) behind the same layer stack, with `auth`.
    pub fn for_asks(
        deps: wrapt_shell::AskDeps,
        clock: Arc<dyn Clock>,
        auth: StaticAuthenticator,
    ) -> Self {
        Self::over(wrapt_shell::ask_routes(deps), clock, |cx| cx, auth)
    }

    fn over(
        router: wrapt_http::ApiRouter,
        clock: Arc<dyn Clock>,
        configure: impl FnOnce(HttpContext) -> HttpContext,
        auth: StaticAuthenticator,
    ) -> Self {
        let parts = router.split().unwrap();
        let doc = openapi::finish(parts.openapi);
        let spec = Spec::new(&doc);
        let router = parts
            .router
            .merge(problems::router())
            .merge(openapi::spec_route(doc));
        let cx = Arc::new(
            configure(HttpContext::new(
                HttpConfig::new(ORIGIN),
                Arc::new(auth),
                clock,
            ))
            .panic_on_late_render(true),
        );
        let app = layers::apply(router, &parts.routes, cx);
        Self { app, spec }
    }

    /// Sends a bearer-token request; a JSON response is validated against the document for
    /// `method template`.
    pub async fn call(
        &self,
        token: &str,
        method: &str,
        template: &str,
        uri: &str,
        body: Option<Value>,
    ) -> Reply {
        self.call_with(token, method, template, uri, body, "application/json", &[])
            .await
    }

    /// As [`Api::call`], with a body content type and extra request headers.
    #[allow(clippy::too_many_arguments)]
    pub async fn call_with(
        &self,
        token: &str,
        method: &str,
        template: &str,
        uri: &str,
        body: Option<Value>,
        content_type: &str,
        headers: &[(&str, &str)],
    ) -> Reply {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header("x-csrf-token", CSRF)
            .header(header::ORIGIN, ORIGIN);
        for (name, value) in headers {
            b = b.header(*name, *value);
        }
        let req = match body {
            Some(v) => b
                .header(header::CONTENT_TYPE, content_type)
                .body(Body::from(serde_json::to_vec(&v).unwrap())),
            None => b.body(Body::empty()),
        }
        .unwrap();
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
            self.spec.check(method, template, status, kind, &body);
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

    pub async fn list(&self, token: &str, query: &str) -> Reply {
        let uri = if query.is_empty() {
            "/api/v1/inbox/items".to_owned()
        } else {
            format!("/api/v1/inbox/items?{query}")
        };
        self.call(token, "GET", "/api/v1/inbox/items", &uri, None)
            .await
    }

    pub async fn counts(&self, token: &str) -> Reply {
        self.call(
            token,
            "GET",
            "/api/v1/inbox/counts",
            "/api/v1/inbox/counts",
            None,
        )
        .await
    }

    /// An Inbox single-item action, optionally guarded by If-Match and an idempotency key.
    pub async fn act_with(
        &self,
        token: &str,
        id: &str,
        action: &str,
        body: Option<Value>,
        headers: &[(&str, &str)],
    ) -> Reply {
        self.call_with(
            token,
            "POST",
            &format!("/api/v1/inbox/items/{{id}}:{action}"),
            &format!("/api/v1/inbox/items/{id}:{action}"),
            body,
            "application/json",
            headers,
        )
        .await
    }

    /// `action` is `done`, `snooze`, `unread`, `reopen` or `unsnooze`.
    pub async fn act(&self, token: &str, id: &str, action: &str, body: Option<Value>) -> Reply {
        self.call(
            token,
            "POST",
            &format!("/api/v1/inbox/items/{{id}}:{action}"),
            &format!("/api/v1/inbox/items/{id}:{action}"),
            body,
        )
        .await
    }

    pub async fn batch(&self, token: &str, body: Value) -> Reply {
        self.batch_with(token, body, &[]).await
    }

    pub async fn batch_with(&self, token: &str, body: Value, headers: &[(&str, &str)]) -> Reply {
        self.call_with(
            token,
            "POST",
            "/api/v1/inbox/items:batchUpdate",
            "/api/v1/inbox/items:batchUpdate",
            Some(body),
            "application/json",
            headers,
        )
        .await
    }
}

pub fn ids(reply: &Reply) -> Vec<String> {
    reply.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap().to_owned())
        .collect()
}

pub fn titles(reply: &Reply) -> Vec<String> {
    reply.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["title"].as_str().unwrap().to_owned())
        .collect()
}
