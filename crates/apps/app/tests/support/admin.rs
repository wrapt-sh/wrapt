//! OpenAPI-validated admin requests shared by the System endpoint tests.
use super::settings::SettingsApi;
use axum::body::Body;
use axum::http::{Request, header};
use serde_json::Value;

pub async fn check(
    api: &SettingsApi,
    request: Request<Body>,
    template: &str,
    status: u16,
) -> Value {
    let method = request.method().to_string();
    let res = super::send(&api.app, request, None).await;
    let got = res.status().as_u16();
    let content = super::header_of(&res, "content-type")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body = super::body_json(res).await;
    assert_eq!(got, status, "{method} {template}: {body}");
    api.spec.check(&method, template, status, &content, &body);
    body
}
pub fn post(api: &SettingsApi, path: &str, body: Option<Value>) -> Request<Body> {
    let mut req = api.maya.request("POST", path, body);
    req.headers_mut()
        .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    req
}
pub async fn audit_count(api: &SettingsApi, action: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE action=$1")
        .bind(action)
        .fetch_one(api.t.test.admin())
        .await
        .unwrap()
}
pub fn advance(api: &SettingsApi) {
    api.t
        .clock
        .advance(jiff::SignedDuration::from_secs(16 * 60));
}

pub async fn sync_jobs(api: &SettingsApi) {
    let cx = wrapt_core::Ctx::system("admin.test", api.t.clock.clone());
    api.t
        .app
        .jobs
        .sync(&api.t.app.platform.db, &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
}
pub async fn maintenance(api: &SettingsApi) {
    let cx = super::session_cx(&api.t, super::MAYA, wrapt_core::principal::Role::Admin, 0);
    api.t
        .app
        .platform
        .settings
        .update(
            &cx,
            "system.maintenance",
            wrapt_settings::SettingPatch::Merge(serde_json::json!({"read_only":true})),
            None,
        )
        .await
        .unwrap();
}
struct Agent;
impl wrapt_core::auth::Authenticator for Agent {
    fn authenticate<'a>(
        &'a self,
        _: &'a wrapt_core::auth::Credentials,
    ) -> wrapt_core::auth::AuthFuture<'a> {
        Box::pin(async {
            Ok(wrapt_core::auth::Authenticated {
                principal: std::sync::Arc::new(wrapt_core::principal::Principal::new(
                    super::MAYA,
                    wrapt_core::principal::Role::Admin,
                    wrapt_core::principal::PrincipalKind::Agent,
                )),
                credential_id: uuid::Uuid::from_u128(999),
                access_fingerprint: "system-admin-test".into(),
                csrf_token: None,
            })
        })
    }
}
pub async fn agents_refused(api: &SettingsApi, routes: &[(&str, &str, &str, Option<Value>)]) {
    let parts = wrapt_app::http::api_router(&api.t.app, &wrapt_app::http::Readiness::new())
        .split()
        .unwrap();
    let app = wrapt_http::layers::apply(
        parts.router,
        &parts.routes,
        std::sync::Arc::new(wrapt_http::HttpContext::new(
            api.t.app.platform.http.clone(),
            std::sync::Arc::new(Agent),
            api.t.clock.clone(),
        )),
    );
    for (method, path, template, body) in routes {
        let mut builder = Request::builder()
            .method(*method)
            .uri(*path)
            .header(header::AUTHORIZATION, "Bearer fictional-admin-test");
        let request = if let Some(body) = body {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            builder
                .body(Body::from(serde_json::to_vec(body).unwrap()))
                .unwrap()
        } else {
            builder.body(Body::empty()).unwrap()
        };
        let res = super::send(&app, request, None).await;
        let status = res.status().as_u16();
        let value = super::body_json(res).await;
        assert_eq!(status, 403, "{method} {path}: {value}");
        assert_eq!(value["code"], "forbidden");
        api.spec
            .check(method, template, status, "application/problem+json", &value);
    }
}
