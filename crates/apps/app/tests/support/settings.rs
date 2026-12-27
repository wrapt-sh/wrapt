//! Sessions and schema-checked responses for the runtime settings API tests.

use axum::body::Body;
use axum::http::{HeaderMap, Request, header};
use serde_json::Value;
use wrapt_core::id::UserId;
use wrapt_http::HttpApp;

use super::spec::Spec;
use super::{
    MAYA, TOM, TestApp, app_with, authenticate, body_json, header_of, http_app,
    load_fixture_people, send, sign_in,
};

pub const LIST: &str = "/api/v1/admin/settings";
pub const ITEM: &str = "/api/v1/admin/settings/{key}";
pub const GATE: &str = "/api/v1/admin/settings/tasks.enabled";
pub const MAINTENANCE: &str = "/api/v1/admin/settings/system.maintenance";
pub const RELEASE: &str = "/api/v1/admin/settings/system.release";
pub const BOOTSTRAP: &str = "/api/v1/bootstrap";

pub struct Browser {
    pub cookie: String,
    csrf: String,
}

impl Browser {
    pub async fn login(t: &TestApp, app: &HttpApp, user: UserId) -> Self {
        let cookie = sign_in(app, user).await;
        let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
        Self { cookie, csrf }
    }

    pub fn request(&self, method: &str, path: &str, body: Option<Value>) -> Request<Body> {
        let builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::COOKIE, &self.cookie)
            .header(header::ORIGIN, super::APP_ORIGIN)
            .header("x-csrf-token", &self.csrf);
        match body {
            Some(body) => builder
                .header(header::CONTENT_TYPE, "application/merge-patch+json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
            None => builder.body(Body::empty()).unwrap(),
        }
    }
}

pub fn with_header(mut request: Request<Body>, name: &'static str, value: &str) -> Request<Body> {
    request.headers_mut().insert(name, value.parse().unwrap());
    request
}

pub struct SettingsApi {
    pub t: TestApp,
    pub app: HttpApp,
    pub spec: Spec,
    pub maya: Browser,
    pub tom: Browser,
}

impl SettingsApi {
    pub async fn new() -> Self {
        Self::on(app_with(vec![]).await).await
    }

    /// The same people on an app the test built itself.
    pub async fn on(t: TestApp) -> Self {
        load_fixture_people(&t).await;
        let app = http_app(&t);
        let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
        let maya = Browser::login(&t, &app, MAYA).await;
        let tom = Browser::login(&t, &app, TOM).await;
        Self {
            t,
            app,
            spec,
            maya,
            tom,
        }
    }

    /// Checks every JSON response against the live document, and 304's declared empty body.
    pub async fn check(&self, request: Request<Body>, status: u16) -> (Value, HeaderMap) {
        let method = request.method().to_string();
        let path = request.uri().path().to_owned();
        let template = if path.starts_with(&format!("{LIST}/")) {
            ITEM
        } else {
            &path
        };
        let response = send(&self.app, request, None).await;
        assert_eq!(
            response.status().as_u16(),
            status,
            "{method} {path}: {:?}",
            response.headers()
        );
        assert_eq!(header_of(&response, "cache-control"), "no-store");
        let headers = response.headers().clone();
        if status == 304 {
            assert!(self.spec.document()["paths"][template][method.to_ascii_lowercase()]["responses"]["304"].is_object());
            assert!(super::body_text(response).await.is_empty());
            return (Value::Null, headers);
        }
        let content_type = header_of(&response, "content-type")
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let body = body_json(response).await;
        self.spec
            .check(&method, template, status, &content_type, &body);
        (body, headers)
    }

    pub async fn problem(&self, request: Request<Body>, status: u16, code: &str) -> Value {
        let (body, _) = self.check(request, status).await;
        assert_eq!(body["code"], code, "{body}");
        body
    }
}
