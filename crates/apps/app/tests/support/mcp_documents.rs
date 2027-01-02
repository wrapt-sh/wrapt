//! Fictional fixtures shared by the Notes and Comments gateway tests.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use crate::support::{self, MAYA, TOM, TestApp, body_json, mcp, send};
use axum::{
    body::Body,
    http::{Request, header},
};
use serde_json::{Value, json};
use wrapt_app::ProcessRole;
use wrapt_core::{
    Ctx,
    principal::{ResourceLimit, Role},
};
use wrapt_http::{HttpApp, ratelimit::RateQuota};
use wrapt_testkit::TestDb;

pub const HOST: &str = "localhost:5173";
pub const SANDBOX_HOST: &str = "localhost:8081";
pub const BUDGET: usize = 24_000;

pub struct World {
    pub t: TestApp,
    pub app: HttpApp,
    pub sandbox: HttpApp,
    pub token: String,
}

impl World {
    pub async fn new() -> Self {
        Self::role(ProcessRole::Server).await
    }

    pub async fn role(role: ProcessRole) -> Self {
        Self::on(TestDb::new().await.unwrap(), role).await
    }

    pub async fn on(test: TestDb, role: ProcessRole) -> Self {
        support::grant_platform_roles(&test).await;
        let mut cfg = support::config(
            &test,
            &[("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:8081")],
        );
        cfg.http.rate_limits.token = RateQuota::new(1000, 1, 1000);
        cfg.http.rate_limits.agent = RateQuota::new(1000, 1, 1000);
        cfg.http.rate_limits.agent_write = RateQuota::new(1000, 1, 1000);
        cfg.http.rate_limits.expensive = RateQuota::new(1000, 1, 1000);
        let t = support::build_on(
            test,
            cfg,
            role,
            // The real Threads module (AG6a) registers the TH prefix and module.
            vec![],
        )
        .await;
        support::load_fixture_people(&t).await;
        let cx = Ctx::system("mcp.documents.tests", t.clock.clone());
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
        sqlx::query("INSERT INTO graph.entity (id,prefix,number,module,entity_type,title,visibility) VALUES ($1,'TH',1,'threads','thread','Fictional research thread','org')")
            .bind(uuid::Uuid::now_v7()).execute(t.test.admin()).await.unwrap();
        let app = support::http_app(&t);
        let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
        let token = mcp::pat(&t, MAYA).await;
        Self {
            t,
            app,
            sandbox,
            token,
        }
    }

    pub async fn rest_as(
        &self,
        token: &str,
        method: &str,
        path: &str,
        body: Option<Value>,
        headers: &[(&str, &str)],
    ) -> (u16, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let request = if let Some(body) = body {
            request
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap()
        } else {
            request.body(Body::empty()).unwrap()
        };
        let response = send(&self.app, request, None).await;
        let status = response.status().as_u16();
        let value = if status == 204 {
            Value::Null
        } else {
            body_json(response).await
        };
        (status, value)
    }

    pub async fn rest(&self, method: &str, path: &str, body: Option<Value>) -> Value {
        let (status, value) = self.rest_as(&self.token, method, path, body, &[]).await;
        assert!((200..300).contains(&status), "{path}: {status} {value}");
        value
    }

    pub async fn space(&self) -> String {
        self.rest(
            "POST",
            "/api/v1/notes/spaces",
            Some(json!({"name":"Fictional product", "kind":"workspace"})),
        )
        .await["id"]
            .as_str()
            .unwrap()
            .into()
    }

    pub async fn page(&self, space: &str, title: &str, text: &str, parent: Option<&str>) -> Value {
        self.rest(
            "POST",
            "/api/v1/notes",
            Some(json!({"space_id":space,"title":title,"markdown":text,"parent":parent})),
        )
        .await
    }

    pub async fn task(&self) -> Value {
        self.rest(
            "POST",
            "/api/v1/tasks",
            Some(json!({"title":"Fictional launch", "mode":"create"})),
        )
        .await
    }

    pub async fn call(&self, name: &str, args: Value) -> Value {
        let response = send(
            &self.app,
            mcp::call(HOST, Some(&self.token), name, args),
            None,
        )
        .await;
        assert_eq!(response.status(), 200);
        body_json(response).await
    }

    pub async fn agent(
        &self,
        name: &str,
        toolsets: &[&str],
        scopes: &[&str],
        policy: &str,
        resource_limit: Option<ResourceLimit>,
    ) -> mcp::AgentCreds {
        mcp::agent_with(
            &self.t,
            TOM,
            name,
            mcp::AgentProfile {
                toolsets,
                scopes,
                data_classes: &[],
                resource_limit,
                policies: if policy == "direct_above" {
                    json!({"*":{"mode":policy,"min_confidence":0.5}})
                } else {
                    json!({"*":{"mode":policy}})
                },
            },
        )
        .await
    }

    pub async fn agent_request(
        &self,
        a: &mcp::AgentCreds,
        method: &str,
        name: Option<&str>,
        params: Value,
    ) -> Value {
        let response = send(
            &self.sandbox,
            mcp::request(
                SANDBOX_HOST,
                Some(&a.token),
                Some(&a.sandbox),
                method,
                name,
                params,
            ),
            None,
        )
        .await;
        assert_eq!(response.status(), 200);
        body_json(response).await
    }

    pub async fn agent_call(&self, a: &mcp::AgentCreds, name: &str, args: Value) -> Value {
        self.agent_request(
            a,
            "tools/call",
            Some(name),
            json!({"name":name,"arguments":args}),
        )
        .await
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

    pub fn cx(&self) -> Ctx {
        support::session_cx(&self.t, MAYA, Role::Admin, 60)
    }
}

pub fn error_code(body: &Value) -> String {
    assert_eq!(body["result"]["isError"], true, "{body}");
    let error: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    error["code"].as_str().unwrap().into()
}

pub fn chars(value: &Value) -> usize {
    serde_json::to_string(value).unwrap().chars().count()
}
