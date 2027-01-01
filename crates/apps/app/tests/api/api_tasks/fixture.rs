//! Shared composed Tasks fixture; a worker and a twelve-connection application pool.
use crate::support::{self, MAYA, TOM, TestApp};
use crate::tasks_form::{self, Tasks};
use axum::{
    body::Body,
    http::{Request, header},
};
use serde_json::Value;
use std::sync::Arc;
use wrapt_app::ProcessRole;
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, id::UserId, principal::Role};
use wrapt_http::HttpApp;
use wrapt_tasks_api::TasksService;

pub(super) struct Browser {
    pub(super) cookie: String,
    pub(super) csrf: String,
}
pub(super) struct World {
    pub t: TestApp,
    pub tasks: Tasks,
    pub app: HttpApp,
    pub maya: Browser,
    pub tom: Browser,
    spec: support::spec::Spec,
}
impl World {
    pub async fn new() -> Self {
        let test = tasks_form::database().await;
        support::grant_platform_roles(&test).await;
        let cfg = support::config(&test, &[]);
        let t = support::build_on(test, cfg, ProcessRole::Worker, vec![]).await;
        let cx = Ctx::system("tasks.composed.tests", t.clock.clone());
        t.app
            .platform
            .graph
            .sync_registry(&t.app.platform.db, &cx)
            .await
            .unwrap();
        // The shell's email consumer enqueues `shell.deliver` for assignments and mentions,
        // which needs the queue rows the startup reconcile writes.
        t.app
            .jobs
            .sync(&t.app.platform.db, &cx, wrapt_jobs::Generation(1))
            .await
            .unwrap();
        support::load_fixture_people(&t).await;
        let tasks = Tasks::start(&t).await;
        let app = support::http_app(&t);
        let maya = Self::browser(&t, MAYA).await;
        let tom = Self::browser(&t, TOM).await;
        let spec = support::spec::Spec::new(&tasks.document(&t));
        Self {
            t,
            tasks,
            app,
            maya,
            tom,
            spec,
        }
    }
    async fn browser(t: &TestApp, user: UserId) -> Browser {
        let mut start = wrapt_identity::StartSession::new(user, wrapt_identity::SignInMethod::Dev);
        start.auth_time = Some(t.clock.now());
        let session = t.app.platform.identity.start_session(start).await.unwrap();
        let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
        let csrf = support::authenticate(t, &cookie).await.csrf_token.unwrap();
        Browser { cookie, csrf }
    }
    pub fn service(&self) -> Arc<dyn TasksService> {
        self.tasks.service(&self.t)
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
        self.tasks.drain(&self.t).await;
    }
    pub async fn replay(&self, consumer: &str) {
        self.tasks.replay(&self.t, consumer).await;
    }
    pub async fn call(
        &self,
        who: &Browser,
        method: &str,
        template: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::COOKIE, &who.cookie);
        if method != "GET" {
            b = b
                .header(header::ORIGIN, support::APP_ORIGIN)
                .header("x-csrf-token", &who.csrf);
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
        let kind = response
            .headers()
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
        (status, body)
    }
    pub async fn create(&self, body: Value) -> Value {
        let (status, body) = self
            .call(
                &self.maya,
                "POST",
                "/api/v1/tasks",
                "/api/v1/tasks",
                Some(body),
            )
            .await;
        assert_eq!(status, 201, "{body}");
        body
    }
    pub async fn search(&self, who: &Browser, q: &str) -> Value {
        let (status, body) = self
            .call(
                who,
                "GET",
                "/api/v1/search",
                &format!("/api/v1/search?q={q}&kinds=task"),
                None,
            )
            .await;
        assert_eq!(status, 200, "{body}");
        body
    }
}
pub(super) fn refs(body: &Value) -> Vec<&str> {
    body["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["items"].as_array().unwrap())
        .map(|v| v["ref"].as_str().unwrap())
        .collect()
}
