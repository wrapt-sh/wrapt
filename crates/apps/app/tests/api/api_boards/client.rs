//! Browser sessions against the assembled app, with responses checked against the generated
//! OpenAPI document.

use axum::body::Body;
use axum::http::{HeaderMap, Request, header};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_http::HttpApp;
use wrapt_identity::{SeedUser, SignInMethod, StartSession};

use crate::support::spec::Spec;
use crate::support::{
    APP_ORIGIN, MAYA, TOM, TestApp, app_with, authenticate, http_app, load_fixture_people, send,
};

/// A fictional member, in addition to Maya (admin) and Tom (member).
pub const ANN: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_f000_0000_7000_8000_0000_0000_e003));
/// A fictional guest.
pub const GUS: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_f000_0000_7000_8000_0000_0000_e004));

pub const BOARDS: &str = "/api/v1/boards";

pub struct Browser {
    pub cookie: String,
    pub csrf: String,
}

/// What the app answered.
pub struct Reply {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Value,
}

impl Reply {
    pub fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or("")
    }

    pub fn header(&self, name: &str) -> &str {
        self.headers.get(name).unwrap().to_str().unwrap()
    }

    pub fn show(&self) -> String {
        format!("{} {}", self.status, self.body)
    }
}

pub struct Api {
    pub t: TestApp,
    pub app: HttpApp,
    pub spec: Spec,
    pub maya: Browser,
    pub tom: Browser,
    pub ann: Browser,
    pub gus: Browser,
}

/// The collaboration leader of the app under test, running until [`Collab::stop`].
pub struct Collab {
    token: tokio_util::sync::CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl Collab {
    pub async fn stop(self) {
        self.token.cancel();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(20), self.task).await;
    }
}

impl Api {
    /// Runs the server extensions' tasks (the collaboration leaders) and waits until Boards'
    /// runtime leads.
    pub async fn start_collab(&self) -> Collab {
        let tasks: Vec<_> = self
            .t
            .app
            .server_extensions()
            .into_iter()
            .flat_map(|extension| extension.tasks)
            .collect();
        let token = tokio_util::sync::CancellationToken::new();
        let task = {
            let token = token.clone();
            tokio::spawn(async move {
                let _ = wrapt_app::supervise::supervise(
                    token,
                    std::time::Duration::from_secs(10),
                    tasks,
                )
                .await;
            })
        };
        for _ in 0..200 {
            let led: Option<i64> =
                sqlx::query_scalar("SELECT epoch FROM boards.collab_leader WHERE id = 1")
                    .fetch_optional(self.t.test.admin())
                    .await
                    .unwrap();
            if led.is_some() {
                return Collab { token, task };
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("the boards collaboration runtime never led");
    }

    pub async fn new() -> Self {
        let t = app_with(vec![]).await;
        load_fixture_people(&t).await;
        t.app
            .platform
            .identity
            .seed_users(&[
                SeedUser {
                    id: ANN,
                    email: "ann@wrapt.example",
                    handle: "@ann",
                    display_name: "Ann Fictional",
                    role: wrapt_core::principal::Role::Member,
                },
                SeedUser {
                    id: GUS,
                    email: "gus@wrapt.example",
                    handle: "@gus",
                    display_name: "Gus Fictional",
                    role: wrapt_core::principal::Role::Guest,
                },
            ])
            .await
            .unwrap();
        // Boards are graph entities: the prefixes must be in the database, as a server's startup
        // leaves them.
        let system = wrapt_core::Ctx::system("boards.api_tests", t.app.platform.clock.clone());
        t.app
            .platform
            .graph
            .sync_registry(t.test.db(), &system)
            .await
            .unwrap();
        let app = http_app(&t);
        let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
        t.app
            .jobs
            .sync(t.test.db(), &system, wrapt_jobs::Generation(1))
            .await
            .unwrap();
        let maya = login(&t, MAYA).await;
        let tom = login(&t, TOM).await;
        let ann = login(&t, ANN).await;
        let gus = login(&t, GUS).await;
        Self {
            t,
            app,
            spec,
            maya,
            tom,
            ann,
            gus,
        }
    }

    /// Sends the request and checks the JSON answer against the document at `template`.
    pub async fn call(
        &self,
        who: &Browser,
        method: &str,
        template: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Reply {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::COOKIE, &who.cookie);
        if method != "GET" {
            builder = builder
                .header(header::ORIGIN, APP_ORIGIN)
                .header("x-csrf-token", &who.csrf);
        }
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let request = match body {
            Some(json) => {
                let bytes = serde_json::to_vec(&json).unwrap();
                builder
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::CONTENT_LENGTH, bytes.len())
                    .body(Body::from(bytes))
                    .unwrap()
            }
            None => builder.body(Body::empty()).unwrap(),
        };
        let response = send(&self.app, request, None).await;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let content_type = headers
            .get(header::CONTENT_TYPE)
            .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_owned());
        let bytes = http_body_util::BodyExt::collect(response.into_body())
            .await
            .unwrap()
            .to_bytes();
        let is_json = content_type.as_deref().is_some_and(|t| t.ends_with("json"));
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        if let (Some(content_type), false, true) = (content_type, body.is_null(), is_json) {
            self.spec
                .check(method, template, status, &content_type, &body);
        }
        Reply {
            status,
            headers,
            body,
        }
    }

    /// Creates a board as `who`.
    pub async fn create(&self, who: &Browser, body: Value) -> Reply {
        self.call(who, "POST", BOARDS, BOARDS, &[], Some(body))
            .await
    }

    /// The path of a board and its template for `suffix` (`""`, `"/members"`, `":archive"`).
    pub fn path(key: &str, suffix: &str) -> (String, String) {
        let template = if suffix.starts_with("/members/") {
            "/members/{principal}"
        } else {
            suffix
        };
        (
            format!("/api/v1/boards/{key}{suffix}"),
            format!("/api/v1/boards/{{key}}{template}"),
        )
    }

    pub async fn get(&self, who: &Browser, key: &str, suffix: &str) -> Reply {
        let (uri, template) = Self::path(key, suffix);
        self.call(who, "GET", &template, &uri, &[], None).await
    }

    pub async fn send(
        &self,
        who: &Browser,
        method: &str,
        key: &str,
        suffix: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Reply {
        let (uri, template) = Self::path(key, suffix);
        self.call(who, method, &template, &uri, headers, body).await
    }

    /// Turns the `boards.enabled` gate on or off for everyone and reloads the settings.
    pub async fn gate(&self, on: bool) {
        let value = serde_json::json!({"all": on, "groups": [], "users": [], "percentage": 0});
        sqlx::query(
            "INSERT INTO settings.value (key, value, version, updated_by, updated_at)
             VALUES ('boards.enabled', $1, 1, $2, $3)
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value,
                version = settings.value.version + 1",
        )
        .bind(value)
        .bind(serde_json::json!({"type": "user", "user_id": MAYA}))
        .bind(self.t.app.platform.clock.now())
        .execute(self.t.test.admin())
        .await
        .unwrap();
        self.t.app.platform.settings.load().await.unwrap();
    }
}

/// Starts a session for `user` through identity and reads its CSRF token the way the SPA gets it.
async fn login(t: &TestApp, user: UserId) -> Browser {
    let session = t
        .app
        .platform
        .identity
        .start_session(StartSession::new(user, SignInMethod::Dev))
        .await
        .unwrap();
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}
