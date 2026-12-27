//! An in-process HTTP app for the files routes: the crate's real `routes`, the standard layer
//! stack and a static authenticator with the fictional callers of the service tests.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Request, header};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::auth::Authenticated;
use wrapt_core::principal::{Principal, PrincipalKind};
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpApp, HttpConfig, HttpContext, layers, openapi, problems};

use super::service::World;
use super::spec::Spec;
use super::{ALICE, BOB, CAROL, DAVE, Entity, GWEN, ROOT, pat, role_of, user};

pub const ORIGIN: &str = "https://wrapt.example";
pub const UPLOADS: &str = "/api/v1/files/uploads";
pub const UPLOAD: &str = "/api/v1/files/uploads/{id}";
pub const REFRESH: &str = "/api/v1/files/uploads/{id}:refresh";
pub const COMPLETE: &str = "/api/v1/files/uploads/{id}:complete";
pub const FILE: &str = "/api/v1/files/{id}";
pub const CONTENT: &str = "/api/v1/files/{id}/content";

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

    pub fn has_header(&self, name: &str) -> bool {
        self.headers.contains_key(name)
    }

    /// The problem `code`, empty for a non-problem body.
    pub fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or("")
    }

    /// The `pointer`s of the problem's field errors.
    pub fn pointers(&self) -> Vec<String> {
        self.body["errors"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|e| e["pointer"].as_str().map(ToOwned::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn authenticated(principal: Principal) -> Authenticated {
    Authenticated {
        principal: Arc::new(principal),
        credential_id: Uuid::now_v7(),
        access_fingerprint: "fp-fictional".to_owned(),
        csrf_token: None,
    }
}

/// The token of a user: `tok-<n>`.
pub fn token(n: u128) -> String {
    format!("tok-{n}")
}

pub struct Api {
    pub app: HttpApp,
    pub spec: Spec,
}

impl Api {
    /// The routes of `world` without the idempotency layer.
    pub fn new(world: &World) -> Self {
        Self::build(world, false)
    }

    /// With the idempotency layer storing outcomes (no replay guard).
    pub fn with_idempotency(world: &World) -> Self {
        Self::build(world, true)
    }

    fn build(world: &World, idempotency: bool) -> Self {
        let parts = wrapt_files::routes(world.deps.clone()).split().unwrap();
        let doc = openapi::finish(parts.openapi);
        let spec = Spec::new(&doc);
        let router = parts
            .router
            .merge(problems::router())
            .merge(openapi::spec_route(doc));
        let mut auth = StaticAuthenticator::new();
        for n in [ALICE, BOB, CAROL, DAVE, GWEN, ROOT] {
            let principal = Principal::new(user(n), role_of(n), PrincipalKind::Pat);
            auth = auth.with_token(token(n), authenticated(principal));
        }
        auth = auth.with_token(
            "tok-1-tasks-read",
            authenticated(pat(ALICE, &["tasks:read"])),
        );
        let clock = world.env.clock.clone();
        let mut cx = HttpContext::new(HttpConfig::new(ORIGIN), Arc::new(auth), clock)
            .panic_on_late_render(true);
        if idempotency {
            cx = cx.with_idempotency(world.env.db().clone(), None);
        }
        let app = layers::apply(router, &parts.routes, Arc::new(cx));
        Self { app, spec }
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

    pub async fn register(&self, token: &str, headers: &[(&str, &str)], body: Value) -> Reply {
        self.call(token, "POST", UPLOADS, UPLOADS, headers, Some(body))
            .await
    }

    pub async fn upload(&self, token: &str, id: &str) -> Reply {
        self.call(token, "GET", UPLOAD, &format!("{UPLOADS}/{id}"), &[], None)
            .await
    }

    pub async fn refresh(
        &self,
        token: &str,
        id: &str,
        headers: &[(&str, &str)],
        body: Value,
    ) -> Reply {
        self.call(
            token,
            "POST",
            REFRESH,
            &format!("{UPLOADS}/{id}:refresh"),
            headers,
            Some(body),
        )
        .await
    }

    pub async fn complete(
        &self,
        token: &str,
        id: &str,
        headers: &[(&str, &str)],
        body: Value,
    ) -> Reply {
        self.call(
            token,
            "POST",
            COMPLETE,
            &format!("{UPLOADS}/{id}:complete"),
            headers,
            Some(body),
        )
        .await
    }

    pub async fn file(&self, token: &str, id: &str) -> Reply {
        self.call(
            token,
            "GET",
            FILE,
            &format!("/api/v1/files/{id}"),
            &[],
            None,
        )
        .await
    }

    pub async fn content(&self, token: &str, id: &str) -> Reply {
        self.call(
            token,
            "GET",
            CONTENT,
            &format!("/api/v1/files/{id}/content"),
            &[],
            None,
        )
        .await
    }

    pub async fn delete(&self, token: &str, id: &str) -> Reply {
        self.call(
            token,
            "DELETE",
            FILE,
            &format!("/api/v1/files/{id}"),
            &[],
            None,
        )
        .await
    }
}

/// A register body for `owner`.
pub fn register_body(owner: &Entity, filename: &str, content_type: &str, size: u64) -> Value {
    json!({
        "filename": filename,
        "content_type": content_type,
        "size": size,
        "purpose": "attachment",
        "owner_ref": owner.reference.to_string(),
    })
}
