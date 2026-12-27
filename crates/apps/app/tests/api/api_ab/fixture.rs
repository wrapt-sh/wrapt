//! Shared composed CRM fixture: the real application, a worker and two signed-in browsers.
use crate::support::{self, MAYA, TOM, TestApp};
use axum::{
    body::Body,
    http::{Request, header},
};
use serde_json::Value;
use wrapt_app::ProcessRole;
use wrapt_core::{Ctx, id::UserId, principal::Role};
use wrapt_http::HttpApp;
use wrapt_testkit::TestDb;

pub(crate) struct Browser {
    pub(super) cookie: String,
    csrf: String,
}

/// What the app answered.
pub(super) struct Reply {
    pub(super) status: u16,
    pub(super) body: Value,
    headers: axum::http::HeaderMap,
}

impl Reply {
    pub(super) fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

pub(super) struct World {
    pub t: TestApp,
    pub app: HttpApp,
    pub maya: Browser,
    pub tom: Browser,
    spec: support::spec::Spec,
}

impl World {
    /// Validates a JSON response against the OpenAPI document for `method template`.
    pub(super) fn check(&self, method: &str, template: &str, status: u16, body: &Value) {
        self.spec
            .check(method, template, status, "application/json", body);
    }

    pub async fn new() -> Self {
        let test = TestDb::new().await.unwrap();
        support::grant_platform_roles(&test).await;
        let cfg = support::config(&test, &[]);
        let t = support::build_on(test, cfg, ProcessRole::Worker, vec![]).await;
        let cx = Ctx::system("ab.composed.tests", t.clock.clone());
        t.app
            .platform
            .graph
            .sync_registry(&t.app.platform.db, &cx)
            .await
            .unwrap();
        t.app
            .jobs
            .sync(&t.app.platform.db, &cx, wrapt_jobs::Generation(1))
            .await
            .unwrap();
        support::load_fixture_people(&t).await;
        let app = support::http_app(&t);
        let maya = Self::browser(&t, MAYA).await;
        let tom = Self::browser(&t, TOM).await;
        let spec = support::spec::Spec::new(&wrapt_app::http::document(&t.app).unwrap());
        Self {
            t,
            app,
            maya,
            tom,
            spec,
        }
    }

    async fn browser(t: &TestApp, user: UserId) -> Browser {
        use wrapt_core::time::Clock;
        let mut start = wrapt_identity::StartSession::new(user, wrapt_identity::SignInMethod::Dev);
        start.auth_time = Some(t.clock.now());
        let session = t.app.platform.identity.start_session(start).await.unwrap();
        let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
        let csrf = support::authenticate(t, &cookie).await.csrf_token.unwrap();
        Browser { cookie, csrf }
    }

    pub fn cx(&self, user: UserId) -> Ctx {
        support::session_cx(
            &self.t,
            user,
            if user == MAYA {
                Role::Admin
            } else {
                Role::Member
            },
            60,
        )
    }

    pub async fn drain(&self) {
        let report =
            wrapt_testkit::events::drain(&self.t.app.platform.events, &self.t.app.platform.db)
                .await
                .unwrap();
        assert!(
            report.blocked.is_empty() && report.parked.values().all(|n| *n == 0),
            "{report:?}"
        );
    }

    /// Sends a request with extra headers; the JSON response is validated against the OpenAPI
    /// document for `method template`.
    pub async fn send(
        &self,
        who: &Browser,
        method: &str,
        template: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Reply {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::COOKIE, &who.cookie);
        if method != "GET" {
            b = b
                .header(header::ORIGIN, support::APP_ORIGIN)
                .header("x-csrf-token", &who.csrf);
        }
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let request = match body {
            Some(value) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&value).unwrap())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        let response = support::send(&self.app, request, None).await;
        let status = response.status().as_u16();
        let response_headers = response.headers().clone();
        let kind = response_headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let bytes = http_body_util::BodyExt::collect(response.into_body())
            .await
            .unwrap()
            .to_bytes();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        if !body.is_null() {
            self.spec.check(method, template, status, &kind, &body);
        }
        Reply {
            status,
            body,
            headers: response_headers,
        }
    }

    pub async fn call(
        &self,
        who: &Browser,
        method: &str,
        template: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let r = self.send(who, method, template, uri, &[], body).await;
        (r.status, r.body)
    }
}

impl World {
    /// `GET uri` as `who`; `template` is the route for response validation.
    pub async fn get(&self, who: &Browser, template: &str, uri: &str) -> (u16, Value) {
        self.call(who, "GET", template, uri, None).await
    }

    /// Creates a task as Maya through Tasks and returns it.
    pub async fn task(&self, body: Value) -> Value {
        let (s, b) = self
            .call(
                &self.maya,
                "POST",
                "/api/v1/tasks",
                "/api/v1/tasks",
                Some(body),
            )
            .await;
        assert_eq!(s, 201, "{b}");
        b
    }
}
