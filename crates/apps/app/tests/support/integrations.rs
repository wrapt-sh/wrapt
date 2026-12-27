//! Fixtures of the integrations tests (SV3 G5): a master key and a GitHub App key generated at
//! run time (never committed), a mock GitHub, signed deliveries and an HTTP client with sessions
//! whose responses are checked against the live OpenAPI document.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use aws_lc_rs::encoding::AsDer;
use aws_lc_rs::rsa::{KeyPair, KeySize};
use axum::body::Body;
use axum::http::{Request, header};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};
use wrapt_core::id::UserId;
use wrapt_http::HttpApp;

use super::spec::Spec;
use super::{MAYA, TOM, TestApp, authenticate, body_json, header_of, http_app, send, sign_in};

pub const APP_ID: &str = "424242";
pub const INSTALLATION: &str = "9001";
pub const WEBHOOK_SECRET: &str = "whsec-example-secret";
pub const INSTALL_TOKEN: &str = "ghs_installation_token_example";

/// A random 32-byte master key, as base64 (`openssl rand -base64 32`).
pub fn master_key() -> String {
    let mut bytes = [0u8; 32];
    aws_lc_rs::rand::fill(&mut bytes).expect("random bytes");
    STANDARD.encode(bytes)
}

fn pem(label: &str, der: &[u8]) -> String {
    let b64 = STANDARD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

/// A 2048-bit RSA key written as PKCS#8 PEM in a temporary directory.
pub struct AppKey {
    _dir: tempfile::TempDir,
    pub path: String,
}

impl AppKey {
    pub fn generate() -> Self {
        let pair = KeyPair::generate(KeySize::Rsa2048).expect("generate an RSA key");
        let der = pair.as_der().expect("pkcs8");
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("app.pem");
        std::fs::write(&file, pem("PRIVATE KEY", der.as_ref())).unwrap();
        Self {
            path: file.display().to_string(),
            _dir: dir,
        }
    }
}

/// A mock GitHub that knows the installation `INSTALLATION` with one repository,
/// `acme-example/api` (id 11), and the pull request 7 of it.
pub struct Github {
    pub server: MockServer,
    pub key: AppKey,
}

pub fn pull_request(number: u64, updated_at: &str) -> Value {
    json!({
        "number": number,
        "html_url": format!("https://github.example/acme-example/api/pull/{number}"),
        "title": format!("Add widget {number}"),
        "body": "Closes T-1",
        "state": "open",
        "draft": false,
        "merged": false,
        "merged_at": null,
        "closed_at": null,
        "head": {"ref": "feature-x", "sha": "abc123"},
        "base": {"ref": "main"},
        "user": {"login": "maya-example"},
        "updated_at": updated_at,
    })
}

impl Github {
    pub async fn start() -> Self {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/app/installations/{INSTALLATION}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": 9001,
                "account": {"login": "acme-example", "type": "Organization"},
                "suspended_at": null,
                "permissions": {"contents": "read", "metadata": "read", "pull_requests": "read"},
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!(
                "/app/installations/{INSTALLATION}/access_tokens"
            )))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "token": INSTALL_TOKEN,
                "expires_at": "2026-10-20T14:00:00Z",
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/installation/repositories"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "total_count": 1,
                "repositories": [
                    {"id": 11, "full_name": "acme-example/api", "private": true, "default_branch": "main"}
                ],
            })))
            .mount(&server)
            .await;
        // The backfill that connecting enqueues finds nothing.
        Mock::given(method("GET"))
            .and(path_regex(r"^/repos/acme-example/api/(pulls|branches)$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/repos/acme-example/api/pulls/7"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(pull_request(7, "2026-10-20T13:00:00Z")),
            )
            .mount(&server)
            .await;
        Self {
            server,
            key: AppKey::generate(),
        }
    }

    /// The `WRAPT__INTEGRATIONS__*` settings that configure this GitHub App, a master key and
    /// the installation to connect at startup.
    pub fn settings(&self, master_key: &str) -> Vec<(String, String)> {
        let pair = |k: &str, v: &str| (k.to_owned(), v.to_owned());
        vec![
            pair("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", master_key),
            pair("WRAPT__INTEGRATIONS__GITHUB__APP_ID", APP_ID),
            pair(
                "WRAPT__INTEGRATIONS__GITHUB__PRIVATE_KEY_PATH",
                &self.key.path,
            ),
            pair("WRAPT__INTEGRATIONS__GITHUB__INSTALLATION_ID", INSTALLATION),
            pair(
                "WRAPT__INTEGRATIONS__GITHUB__WEBHOOK_SECRET",
                WEBHOOK_SECRET,
            ),
            pair(
                "WRAPT__INTEGRATIONS__GITHUB__API_BASE_URL",
                &self.server.uri(),
            ),
        ]
    }
}

/// `pairs` as the borrowed slice the configuration helpers take.
pub fn borrowed(pairs: &[(String, String)]) -> Vec<(&str, &str)> {
    pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect()
}

/// GitHub's `X-Hub-Signature-256` for `body`.
pub fn sign(secret: &str, body: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body.as_bytes());
    let mut out = String::from("sha256=");
    for byte in mac.finalize().into_bytes() {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// A browser session: the cookie and the CSRF token.
pub struct Session {
    pub cookie: String,
    pub csrf: String,
}

/// The composed app behind its HTTP application, with Maya (admin) and Tom (member) signed in.
pub struct Api {
    pub t: TestApp,
    pub app: HttpApp,
    pub spec: Spec,
    pub maya: Session,
    pub tom: Session,
}

pub async fn session(t: &TestApp, app: &HttpApp, user: UserId) -> Session {
    let cookie = sign_in(app, user).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Session { cookie, csrf }
}

impl Api {
    /// A server-role app with `settings`, its jobs and registry synced and the dev users seeded.
    pub async fn new(settings: &[(&str, &str)]) -> Self {
        Self::from_app(super::realtime::app(settings).await).await
    }

    /// As [`new`](Self::new) with the `expensive` rate class (`GET /search`) raised, for a test
    /// that searches many times in a row.
    pub async fn new_relaxed(settings: &[(&str, &str)]) -> Self {
        Self::from_app(super::realtime::app_relaxed(settings).await).await
    }

    /// As [`new`](Self::new) with an in-memory object store behind Files.
    pub async fn new_with_files(settings: &[(&str, &str)]) -> Self {
        Self::from_app(super::realtime::app_with_memory_files(settings).await).await
    }

    /// As [`new`](Self::new) with the join port of laptop servers (OV4d2) set to `join_port`.
    pub async fn new_with_join_port(settings: &[(&str, &str)], join_port: u16) -> Self {
        Self::from_app(super::realtime::app_with_join_port(settings, join_port).await).await
    }

    pub async fn from_app(t: TestApp) -> Self {
        let app = http_app(&t);
        let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
        let maya = session(&t, &app, MAYA).await;
        let tom = session(&t, &app, TOM).await;
        Self {
            t,
            app,
            spec,
            maya,
            tom,
        }
    }

    /// Sends a request as `who` (`None`: nobody). Returns the status, the content type and the
    /// body.
    pub async fn call(
        &self,
        who: Option<&Session>,
        verb: &str,
        uri: &str,
        body: Option<&Value>,
    ) -> (u16, String, Value) {
        let mut b = Request::builder().method(verb).uri(uri);
        if let Some(who) = who {
            b = b.header(header::COOKIE, &who.cookie);
            if verb != "GET" {
                b = b
                    .header(header::ORIGIN, super::APP_ORIGIN)
                    .header("x-csrf-token", &who.csrf);
            }
        }
        if verb != "GET" {
            b = b.header("Idempotency-Key", uuid::Uuid::now_v7().to_string());
        }
        let req = match body {
            Some(json) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json.to_string()))
                .unwrap(),
            None => b.body(Body::empty()).unwrap(),
        };
        let res = send(&self.app, req, None).await;
        let status = res.status().as_u16();
        let content = header_of(&res, "content-type")
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        (status, content, body_json(res).await)
    }

    /// As [`call`](Self::call) with extra request headers, also returning the response headers.
    pub async fn call_with(
        &self,
        who: Option<&Session>,
        verb: &str,
        uri: &str,
        body: Option<&Value>,
        headers: &[(&str, &str)],
    ) -> (u16, Value, axum::http::HeaderMap) {
        let mut b = Request::builder().method(verb).uri(uri);
        if let Some(who) = who {
            b = b.header(header::COOKIE, &who.cookie);
            if verb != "GET" {
                b = b
                    .header(header::ORIGIN, super::APP_ORIGIN)
                    .header("x-csrf-token", &who.csrf);
            }
        }
        let mut has_key = false;
        for (name, value) in headers {
            has_key |= name.eq_ignore_ascii_case("idempotency-key");
            b = b.header(*name, *value);
        }
        if verb != "GET" && !has_key {
            b = b.header("Idempotency-Key", uuid::Uuid::now_v7().to_string());
        }
        let req = match body {
            Some(json) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json.to_string()))
                .unwrap(),
            None => b.body(Body::empty()).unwrap(),
        };
        let res = send(&self.app, req, None).await;
        let status = res.status().as_u16();
        let headers = res.headers().clone();
        (status, body_json(res).await, headers)
    }

    /// As [`call`](Self::call), asserting the status and validating the body against the
    /// operation `verb` `template` of the live OpenAPI document.
    pub async fn check(
        &self,
        who: Option<&Session>,
        verb: &str,
        template: &str,
        uri: &str,
        body: Option<&Value>,
        status: u16,
    ) -> Value {
        let (got, content, value) = self.call(who, verb, uri, body).await;
        assert_eq!(got, status, "{verb} {uri}: {value}");
        self.spec.check(verb, template, status, &content, &value);
        value
    }
}
