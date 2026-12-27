//! The admin sign-in provider endpoints through the assembled app (OS6b T5, ADR-0120 sections 3
//! to 5): list, create, get, update with `If-Match`, enable, disable and the write-only secret
//! endpoint; a member learns nothing (`404`), a stale sign-in or a PAT gets `step_up_required`
//! on every change; the secret is in no response, no stored idempotent replay, no audit row and
//! no log line. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use serde_json::{Value, json};
use support::spec::Spec;
use support::{
    MAYA, TOM, TestApp, app_pool, authenticate, body_json, config, grant_platform_roles, header_of,
    http_app, load_fixture_people, send, session_cx, sign_in,
};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_http::HttpApp;
use wrapt_identity::CreatePat;
use wrapt_testkit::TestDb;

const PROVIDERS: &str = "/api/v1/admin/auth-providers";
/// A fictional client secret: it must appear nowhere but the request that sets it.
const SENTINEL: &str = "sentinel-client-secret-ZX81Q";

struct Browser {
    cookie: String,
    csrf: String,
}

async fn browser(t: &TestApp, app: &HttpApp, user: UserId) -> Browser {
    let cookie = sign_in(app, user).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

/// The dev-configured app; `with_key` sets `[identity] provider_secret_key`.
async fn world(with_key: bool) -> (TestApp, HttpApp) {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let key = base64::engine::general_purpose::STANDARD.encode([7_u8; 32]);
    // Password sign-in is on so a provider can be turned off: the last way in stays (OS6g-2).
    let mut settings: Vec<(&str, &str)> = vec![("WRAPT__IDENTITY__PASSWORD__ENABLED", "true")];
    if with_key {
        settings.push(("WRAPT__IDENTITY__PROVIDER_SECRET_KEY", key.as_str()));
    }
    let cfg = config(&test, &settings);
    let clock = wrapt_testkit::manual_clock();
    let dyn_clock: Arc<dyn wrapt_core::time::Clock> = clock.clone();
    let app = Box::pin(build_with(
        cfg,
        ProcessRole::Server,
        Overrides {
            db: Some(app_pool(&test).await),
            clock: Some(dyn_clock),
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    let t = TestApp { test, app, clock };
    load_fixture_people(&t).await;
    let http = http_app(&t);
    (t, http)
}

fn req(
    who: &Browser,
    method: &str,
    path: &str,
    body: Option<&Value>,
    headers: &[(&str, &str)],
) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, &who.cookie)
        .header(header::ORIGIN, support::APP_ORIGIN)
        .header("x-csrf-token", &who.csrf);
    for (name, value) in headers {
        b = b.header(*name, *value);
    }
    match body {
        Some(json) => {
            let bytes = serde_json::to_vec(json).unwrap();
            b.header(header::CONTENT_TYPE, "application/json")
                .header(header::CONTENT_LENGTH, bytes.len())
                .body(Body::from(bytes))
                .unwrap()
        }
        None => b.body(Body::empty()).unwrap(),
    }
}

async fn ok(app: &HttpApp, r: Request<Body>, status: StatusCode) -> (Value, String) {
    let res = send(app, r, None).await;
    let etag = res
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let got = res.status();
    let body = body_json(res).await;
    assert_eq!(got, status, "{body}");
    (body, etag)
}

async fn problem(app: &HttpApp, r: Request<Body>, status: StatusCode, code: &str) -> Value {
    let res = send(app, r, None).await;
    assert_eq!(res.status(), status);
    assert!(header_of(&res, "content-type").starts_with("application/problem+json"));
    let body = body_json(res).await;
    assert_eq!(body["code"], code, "{body}");
    body
}

fn spec(t: &TestApp) -> Spec {
    Spec::new(&wrapt_app::http::document(&t.app).unwrap())
}

fn new_provider(slug: &str) -> Value {
    json!({
        "slug": slug,
        "display_name": "Acme SSO",
        "issuer_url": "http://127.0.0.1:9/realm",
        "client_id": "acme-client",
    })
}

async fn create(app: &HttpApp, who: &Browser, slug: &str) -> Value {
    ok(
        app,
        req(who, "POST", PROVIDERS, Some(&new_provider(slug)), &[]),
        StatusCode::CREATED,
    )
    .await
    .0
}

fn by_slug<'a>(list: &'a Value, slug: &str) -> &'a Value {
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["slug"] == slug)
        .unwrap_or_else(|| panic!("no provider {slug} in {list}"))
}

fn item(id: &str) -> String {
    format!("{PROVIDERS}/{id}")
}

// ------------------------------------------------------------------------------ reads and writes

#[tokio::test]
async fn list_seeds_password_and_create_get_update_enable_disable_round_trip() {
    let (t, app) = world(true).await;
    let doc = spec(&t);
    let maya = browser(&t, &app, MAYA).await;

    let (list, _) = ok(
        &app,
        req(&maya, "GET", PROVIDERS, None, &[]),
        StatusCode::OK,
    )
    .await;
    doc.check("GET", PROVIDERS, 200, "application/json", &list);
    let password = by_slug(&list, "password");
    assert_eq!(password["kind"], "password");
    assert_eq!(password["has_secret"], false);
    assert_eq!(password["credential_source"], "config");
    assert!(password["id"].is_string());

    let (created, etag) = ok(
        &app,
        req(&maya, "POST", PROVIDERS, Some(&new_provider("acme")), &[]),
        StatusCode::CREATED,
    )
    .await;
    doc.check("POST", PROVIDERS, 201, "application/json", &created);
    assert!(!etag.is_empty());
    assert_eq!(created["slug"], "acme");
    assert_eq!(created["kind"], "oidc");
    assert_eq!(created["enabled"], false);
    assert_eq!(created["has_secret"], false);
    assert_eq!(created["credential_source"], "database");
    assert_eq!(created["trusted_for_email"], false);
    assert_eq!(created["scopes"], json!(["openid", "email", "profile"]));
    let id = created["id"].as_str().unwrap().to_owned();

    let (got, got_etag) = ok(
        &app,
        req(&maya, "GET", &item(&id), None, &[]),
        StatusCode::OK,
    )
    .await;
    doc.check(
        "GET",
        "/api/v1/admin/auth-providers/{id}",
        200,
        "application/json",
        &got,
    );
    assert_eq!(got, created);
    assert_eq!(got_etag, etag);

    // Update with the tag read; naming the current issuer is allowed.
    let patch = json!({"display_name": "Acme Login", "trusted_for_email": true,
        "issuer_url": "http://127.0.0.1:9/realm"});
    let (updated, new_etag) = ok(
        &app,
        req(
            &maya,
            "PATCH",
            &item(&id),
            Some(&patch),
            &[("if-match", &etag)],
        ),
        StatusCode::OK,
    )
    .await;
    doc.check(
        "PATCH",
        "/api/v1/admin/auth-providers/{id}",
        200,
        "application/json",
        &updated,
    );
    assert_eq!(updated["display_name"], "Acme Login");
    assert_eq!(updated["trusted_for_email"], true);
    assert_ne!(new_etag, etag);

    // The old tag is stale now.
    problem(
        &app,
        req(
            &maya,
            "PATCH",
            &item(&id),
            Some(&json!({"display_order": 5})),
            &[("if-match", &etag)],
        ),
        StatusCode::PRECONDITION_FAILED,
        "version_conflict",
    )
    .await;

    // Enable, then disable (each idempotent on the state).
    for (action, enabled) in [("enable", true), ("disable", false), ("disable", false)] {
        let (p, _) = ok(
            &app,
            req(
                &maya,
                "POST",
                &format!("{PROVIDERS}/{id}:{action}"),
                None,
                &[],
            ),
            StatusCode::OK,
        )
        .await;
        doc.check(
            "POST",
            &format!("/api/v1/admin/auth-providers/{{id}}:{action}"),
            200,
            "application/json",
            &p,
        );
        assert_eq!(p["enabled"], enabled);
    }

    // An unknown or malformed id is a plain 404.
    for bad in [
        item("018f0000-0000-7000-8000-000000000000"),
        item("not-a-uuid"),
    ] {
        problem(
            &app,
            req(&maya, "GET", &bad, None, &[]),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
    }
}

#[tokio::test]
async fn the_issuer_is_immutable_and_configuration_managed_rows_refuse_credential_edits() {
    let (t, app) = world(true).await;
    let maya = browser(&t, &app, MAYA).await;
    let created = create(&app, &maya, "acme").await;
    let id = created["id"].as_str().unwrap().to_owned();

    let body = problem(
        &app,
        req(
            &maya,
            "PATCH",
            &item(&id),
            Some(&json!({"issuer_url": "http://127.0.0.1:9/other"})),
            &[],
        ),
        StatusCode::CONFLICT,
        "conflict",
    )
    .await;
    assert_eq!(body["reason"], "issuer_immutable", "{body}");

    let (list, _) = ok(
        &app,
        req(&maya, "GET", PROVIDERS, None, &[]),
        StatusCode::OK,
    )
    .await;
    let password_id = by_slug(&list, "password")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // A password row has no client at all.
    problem(
        &app,
        req(
            &maya,
            "PATCH",
            &item(&password_id),
            Some(&json!({"client_id": "x"})),
            &[],
        ),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    )
    .await;
    // Its display name is editable.
    let (p, _) = ok(
        &app,
        req(
            &maya,
            "PATCH",
            &item(&password_id),
            Some(&json!({"display_name": "Email"})),
            &[],
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(p["display_name"], "Email");
    // A secret cannot be set on a configuration-managed row.
    let body = problem(
        &app,
        req(
            &maya,
            "POST",
            &format!("{PROVIDERS}/{password_id}:setSecret"),
            Some(&json!({"secret": SENTINEL})),
            &[],
        ),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    )
    .await;
    assert!(!body.to_string().contains(SENTINEL));
}

#[tokio::test]
async fn bad_input_is_422_and_a_taken_slug_is_409_provider_exists() {
    let (t, app) = world(true).await;
    let maya = browser(&t, &app, MAYA).await;
    for (slug, issuer) in [
        ("Bad Slug", "https://idp.example/realm"),
        ("google", "https://idp.example/realm"),
        ("acme", "http://idp.example/realm"),
        ("acme", "https://user:pw@idp.example/realm"),
        ("acme", "not a url"),
    ] {
        let mut body = new_provider(slug);
        body["issuer_url"] = json!(issuer);
        problem(
            &app,
            req(&maya, "POST", PROVIDERS, Some(&body), &[]),
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_failed",
        )
        .await;
    }
    let mut bad_scopes = new_provider("acme");
    bad_scopes["scopes"] = json!(["email"]);
    problem(
        &app,
        req(&maya, "POST", PROVIDERS, Some(&bad_scopes), &[]),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    )
    .await;
    // An unknown field is refused, not ignored.
    let mut extra = new_provider("acme");
    extra["client_secret"] = json!(SENTINEL);
    let res = send(&app, req(&maya, "POST", PROVIDERS, Some(&extra), &[]), None).await;
    assert!(res.status().is_client_error());
    assert!(!body_json(res).await.to_string().contains(SENTINEL));

    create(&app, &maya, "acme").await;
    let body = problem(
        &app,
        req(&maya, "POST", PROVIDERS, Some(&new_provider("acme")), &[]),
        StatusCode::CONFLICT,
        "conflict",
    )
    .await;
    assert_eq!(body["reason"], "provider_exists", "{body}");
}

#[tokio::test]
async fn create_accepts_the_google_preset_and_keeps_its_rules() {
    let (t, app) = world(true).await;
    let doc = spec(&t);
    let maya = browser(&t, &app, MAYA).await;

    // Without a preset nothing changes: the preset is null.
    let plain = create(&app, &maya, "acme").await;
    assert!(plain["preset"].is_null(), "{plain}");

    // The preset needs the slug `google`.
    let mut wrong = new_provider("acme-google");
    wrong["preset"] = json!("google");
    problem(
        &app,
        req(&maya, "POST", PROVIDERS, Some(&wrong), &[]),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    )
    .await;
    let mut unknown = new_provider("google");
    unknown["preset"] = json!("okta");
    let res = send(
        &app,
        req(&maya, "POST", PROVIDERS, Some(&unknown), &[]),
        None,
    )
    .await;
    assert!(res.status().is_client_error());

    // The Google preset keeps its shape: trusted for email by default, slug google.
    let mut body = new_provider("google");
    body["preset"] = json!("google");
    let (created, _) = ok(
        &app,
        req(&maya, "POST", PROVIDERS, Some(&body), &[]),
        StatusCode::CREATED,
    )
    .await;
    doc.check("POST", PROVIDERS, 201, "application/json", &created);
    assert_eq!(created["slug"], "google");
    assert_eq!(created["preset"], "google", "{created}");
    assert_eq!(created["trusted_for_email"], true);

    // One Google row only.
    let again = problem(
        &app,
        req(&maya, "POST", PROVIDERS, Some(&body), &[]),
        StatusCode::CONFLICT,
        "conflict",
    )
    .await;
    assert_eq!(again["reason"], "provider_exists", "{again}");
}

// ------------------------------------------------------------------------------ authorization

#[tokio::test]
async fn a_member_gets_404_on_every_route() {
    let (t, app) = world(true).await;
    let tom = browser(&t, &app, TOM).await;
    let maya = browser(&t, &app, MAYA).await;
    let id = create(&app, &maya, "acme").await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let secret = json!({"secret": SENTINEL});
    for r in [
        req(&tom, "GET", PROVIDERS, None, &[]),
        req(&tom, "POST", PROVIDERS, Some(&new_provider("other")), &[]),
        req(&tom, "GET", &item(&id), None, &[]),
        req(
            &tom,
            "PATCH",
            &item(&id),
            Some(&json!({"display_name": "X"})),
            &[],
        ),
        req(&tom, "POST", &format!("{PROVIDERS}/{id}:enable"), None, &[]),
        req(
            &tom,
            "POST",
            &format!("{PROVIDERS}/{id}:disable"),
            None,
            &[],
        ),
        req(
            &tom,
            "POST",
            &format!("{PROVIDERS}/{id}:setSecret"),
            Some(&secret),
            &[],
        ),
    ] {
        problem(&app, r, StatusCode::NOT_FOUND, "not_found").await;
    }
}

#[tokio::test]
async fn a_stale_sign_in_gets_step_up_required_on_every_change_but_reads_work() {
    let (t, app) = world(true).await;
    let maya = browser(&t, &app, MAYA).await;
    let id = create(&app, &maya, "acme").await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    t.clock.advance(jiff::SignedDuration::from_secs(16 * 60));

    ok(
        &app,
        req(&maya, "GET", PROVIDERS, None, &[]),
        StatusCode::OK,
    )
    .await;
    ok(
        &app,
        req(&maya, "GET", &item(&id), None, &[]),
        StatusCode::OK,
    )
    .await;
    let secret = json!({"secret": SENTINEL});
    for r in [
        req(&maya, "POST", PROVIDERS, Some(&new_provider("other")), &[]),
        req(
            &maya,
            "PATCH",
            &item(&id),
            Some(&json!({"display_name": "X"})),
            &[],
        ),
        req(
            &maya,
            "POST",
            &format!("{PROVIDERS}/{id}:enable"),
            None,
            &[],
        ),
        req(
            &maya,
            "POST",
            &format!("{PROVIDERS}/{id}:disable"),
            None,
            &[],
        ),
        req(
            &maya,
            "POST",
            &format!("{PROVIDERS}/{id}:setSecret"),
            Some(&secret),
            &[],
        ),
    ] {
        problem(&app, r, StatusCode::FORBIDDEN, "step_up_required").await;
    }
}

#[tokio::test]
async fn an_admin_scoped_personal_access_token_may_read_but_every_change_needs_step_up() {
    let (t, app) = world(true).await;
    let maya = browser(&t, &app, MAYA).await;
    let id = create(&app, &maya, "acme").await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = t
        .app
        .platform
        .identity
        .tokens()
        .create(
            &session_cx(&t, MAYA, Role::Admin, 60),
            CreatePat {
                name: "providers".to_owned(),
                // Without `harness:admin` a token is not an admin's (404, like a member).
                scopes: Some(vec!["harness:admin".parse().unwrap()]),
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token;
    let bearer = |method: &str, path: &str, body: Option<&Value>| {
        let mut b = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        match body {
            Some(json) => {
                let bytes = serde_json::to_vec(json).unwrap();
                b = b
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::CONTENT_LENGTH, bytes.len());
                b.body(Body::from(bytes)).unwrap()
            }
            None => b.body(Body::empty()).unwrap(),
        }
    };
    let res = send(&app, bearer("GET", PROVIDERS, None), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let secret = json!({"secret": SENTINEL});
    for r in [
        bearer("POST", PROVIDERS, Some(&new_provider("other"))),
        bearer("PATCH", &item(&id), Some(&json!({"display_name": "X"}))),
        bearer("POST", &format!("{PROVIDERS}/{id}:enable"), None),
        bearer("POST", &format!("{PROVIDERS}/{id}:disable"), None),
        bearer(
            "POST",
            &format!("{PROVIDERS}/{id}:setSecret"),
            Some(&secret),
        ),
    ] {
        problem(&app, r, StatusCode::FORBIDDEN, "step_up_required").await;
    }
}

// ------------------------------------------------------------------------------ the secret

#[tokio::test]
async fn set_secret_without_a_key_is_503_secret_store_unconfigured() {
    let (t, app) = world(false).await;
    let maya = browser(&t, &app, MAYA).await;
    let id = create(&app, &maya, "acme").await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let body = problem(
        &app,
        req(
            &maya,
            "POST",
            &format!("{PROVIDERS}/{id}:setSecret"),
            Some(&json!({"secret": SENTINEL})),
            &[],
        ),
        StatusCode::SERVICE_UNAVAILABLE,
        "service_unavailable",
    )
    .await;
    assert_eq!(body["reason"], "secret_store_unconfigured", "{body}");
    assert!(!body.to_string().contains(SENTINEL));
}

#[derive(Clone, Default)]
struct LogCapture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogCapture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogCapture {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[tokio::test]
async fn the_secret_is_in_no_response_no_replay_no_audit_row_no_table_and_no_log() {
    let (t, app) = world(true).await;
    let doc = spec(&t);
    let capture = LogCapture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(capture.clone())
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);

    let maya = browser(&t, &app, MAYA).await;
    let mut responses: Vec<String> = Vec::new();
    let created = create(&app, &maya, "acme").await;
    let id = created["id"].as_str().unwrap().to_owned();
    responses.push(created.to_string());

    let path = format!("{PROVIDERS}/{id}:setSecret");
    let body = json!({"secret": SENTINEL});
    let (set, _) = ok(
        &app,
        req(
            &maya,
            "POST",
            &path,
            Some(&body),
            &[("idempotency-key", "secret-key-1")],
        ),
        StatusCode::OK,
    )
    .await;
    doc.check(
        "POST",
        "/api/v1/admin/auth-providers/{id}:setSecret",
        200,
        "application/json",
        &set,
    );
    assert_eq!(set["has_secret"], true);
    responses.push(set.to_string());

    // The stored outcome has the status and no body; a keyed retry is a conflict that never
    // replays the response.
    let stored: Vec<(i64, Value)> =
        sqlx::query_as("SELECT status, response FROM api.idempotency WHERE key = 'secret-key-1'")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].0, 200);
    assert_eq!(stored[0].1["omitted"], true, "{}", stored[0].1);
    let retry = send(
        &app,
        req(
            &maya,
            "POST",
            &path,
            Some(&body),
            &[("idempotency-key", "secret-key-1")],
        ),
        None,
    )
    .await;
    assert_eq!(retry.status(), StatusCode::CONFLICT);
    responses.push(body_json(retry).await.to_string());

    // An empty secret is refused and a refusal never echoes the value.
    let res = send(
        &app,
        req(&maya, "POST", &path, Some(&json!({"secret": "  "})), &[]),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    // Every read shape.
    responses.push(
        ok(
            &app,
            req(&maya, "GET", PROVIDERS, None, &[]),
            StatusCode::OK,
        )
        .await
        .0
        .to_string(),
    );
    responses.push(
        ok(
            &app,
            req(&maya, "GET", &item(&id), None, &[]),
            StatusCode::OK,
        )
        .await
        .0
        .to_string(),
    );
    responses.push(
        ok(
            &app,
            req(
                &maya,
                "POST",
                &format!("{PROVIDERS}/{id}:enable"),
                None,
                &[],
            ),
            StatusCode::OK,
        )
        .await
        .0
        .to_string(),
    );
    ok(
        &app,
        req(
            &maya,
            "PATCH",
            &item(&id),
            Some(&json!({"display_name": "Acme Login"})),
            &[],
        ),
        StatusCode::OK,
    )
    .await;
    ok(
        &app,
        req(
            &maya,
            "POST",
            &format!("{PROVIDERS}/{id}:disable"),
            None,
            &[],
        ),
        StatusCode::OK,
    )
    .await;
    tracing::info!("provider log capture is live");
    drop(guard);

    for body in &responses {
        assert!(
            !body.contains(SENTINEL),
            "a response holds the secret: {body}"
        );
    }
    let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("provider log capture is live"));
    assert!(!logs.contains(SENTINEL), "a log line holds the secret");

    // The secret exists only sealed in its own table: every other row of every schema is free of
    // it, and the sealed bytes are not the plaintext.
    let tables: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_schema::text, table_name::text FROM information_schema.tables \
         WHERE table_schema IN ('api', 'identity', 'events', 'audit') AND table_type = 'BASE TABLE'",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    assert!(
        tables
            .iter()
            .any(|(s, n)| s == "identity" && n == "auth_provider_secret")
    );
    let mut scanned = 0;
    for (schema, table) in tables {
        let rows: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT row_to_json(x)::text FROM {schema}.\"{table}\" x"
        )))
        .fetch_all(t.test.admin())
        .await
        .unwrap();
        for row in rows {
            scanned += 1;
            assert!(
                !row.contains(SENTINEL),
                "{schema}.{table} holds the secret: {row}"
            );
        }
    }
    assert!(scanned > 4);
}

// ------------------------------------------------------------------------------ audit

#[tokio::test]
async fn every_change_writes_an_audit_row_with_field_names_only() {
    let (t, app) = world(true).await;
    let maya = browser(&t, &app, MAYA).await;
    let mut body = new_provider("acme");
    body["client_id"] = json!("client-id-value-5521");
    let (created, _) = ok(
        &app,
        req(&maya, "POST", PROVIDERS, Some(&body), &[]),
        StatusCode::CREATED,
    )
    .await;
    let id = created["id"].as_str().unwrap().to_owned();
    ok(
        &app,
        req(
            &maya,
            "PATCH",
            &item(&id),
            Some(
                &json!({"display_name": "Acme Login Name 9917", "client_id": "client-id-new-3308"}),
            ),
            &[],
        ),
        StatusCode::OK,
    )
    .await;
    ok(
        &app,
        req(
            &maya,
            "POST",
            &format!("{PROVIDERS}/{id}:setSecret"),
            Some(&json!({"secret": SENTINEL})),
            &[],
        ),
        StatusCode::OK,
    )
    .await;
    ok(
        &app,
        req(
            &maya,
            "POST",
            &format!("{PROVIDERS}/{id}:enable"),
            None,
            &[],
        ),
        StatusCode::OK,
    )
    .await;
    ok(
        &app,
        req(
            &maya,
            "POST",
            &format!("{PROVIDERS}/{id}:disable"),
            None,
            &[],
        ),
        StatusCode::OK,
    )
    .await;

    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT action, details FROM audit.entry WHERE action LIKE 'auth_provider.%' \
         ORDER BY occurred_at, id",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    let actions: Vec<&str> = rows.iter().map(|(a, _)| a.as_str()).collect();
    assert_eq!(
        actions,
        [
            "auth_provider.created",
            "auth_provider.updated",
            "auth_provider.updated",
            "auth_provider.enabled",
            "auth_provider.disabled"
        ]
    );
    assert_eq!(rows[1].1["changed"], json!(["display_name", "client_id"]));
    assert_eq!(rows[2].1["changed"], json!(["client_secret"]));
    for (_, details) in &rows {
        assert_eq!(details["slug"], "acme");
        assert_eq!(details["provider_id"], id.as_str());
        let text = details.to_string();
        for value in [
            SENTINEL,
            "client-id-value-5521",
            "client-id-new-3308",
            "Acme Login Name 9917",
            "127.0.0.1",
        ] {
            assert!(!text.contains(value), "audit row holds a value: {text}");
        }
    }
}

#[tokio::test]
async fn enable_disable_and_set_secret_honour_if_match_with_412_on_a_stale_tag() {
    let (t, app) = world(true).await;
    let maya = browser(&t, &app, MAYA).await;
    let created = create(&app, &maya, "acme").await;
    let id = created["id"].as_str().unwrap().to_owned();
    let (_, stale) = ok(
        &app,
        req(&maya, "GET", &item(&id), None, &[]),
        StatusCode::OK,
    )
    .await;

    // A fresh tag works and moves the revision on.
    let (_, fresh) = ok(
        &app,
        req(
            &maya,
            "POST",
            &format!("{PROVIDERS}/{id}:enable"),
            None,
            &[("if-match", &stale)],
        ),
        StatusCode::OK,
    )
    .await;
    assert_ne!(fresh, stale);

    // Every action with the old tag is 412, and changes nothing.
    for (action, body) in [
        ("enable", None),
        ("disable", None),
        ("setSecret", Some(json!({"secret": "first-secret"}))),
    ] {
        problem(
            &app,
            req(
                &maya,
                "POST",
                &format!("{PROVIDERS}/{id}:{action}"),
                body.as_ref(),
                &[("if-match", &stale)],
            ),
            StatusCode::PRECONDITION_FAILED,
            "version_conflict",
        )
        .await;
    }
    let (now, etag) = ok(
        &app,
        req(&maya, "GET", &item(&id), None, &[]),
        StatusCode::OK,
    )
    .await;
    assert_eq!(etag, fresh);
    assert_eq!(now["enabled"], true);
    assert_eq!(now["has_secret"], false);

    // A stale rotation cannot overwrite a newer secret.
    let (_, tag1) = ok(
        &app,
        req(
            &maya,
            "POST",
            &format!("{PROVIDERS}/{id}:setSecret"),
            Some(&json!({"secret": "newer-secret"})),
            &[("if-match", &fresh)],
        ),
        StatusCode::OK,
    )
    .await;
    let sealed = || async {
        sqlx::query_scalar::<_, Vec<u8>>(
            "SELECT ciphertext FROM identity.auth_provider_secret WHERE provider_id = $1::uuid",
        )
        .bind(&id)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
    };
    let before = sealed().await;
    problem(
        &app,
        req(
            &maya,
            "POST",
            &format!("{PROVIDERS}/{id}:setSecret"),
            Some(&json!({"secret": "older-secret"})),
            &[("if-match", &fresh)],
        ),
        StatusCode::PRECONDITION_FAILED,
        "version_conflict",
    )
    .await;
    assert_eq!(sealed().await, before, "the newer secret is kept");
    let (_, after) = ok(
        &app,
        req(&maya, "GET", &item(&id), None, &[]),
        StatusCode::OK,
    )
    .await;
    assert_eq!(after, tag1);
}

// ------------------------------------------------------------------ the provider Test (OS6g-3)

/// A local issuer for the Test: a discovery document and a key set, bent by `mode`.
struct Issuer {
    base: String,
    hits: Arc<std::sync::atomic::AtomicUsize>,
    mode: Arc<std::sync::atomic::AtomicU8>,
    task: tokio::task::JoinHandle<()>,
}

const GOOD: u8 = 0;
const WRONG_ISSUER: u8 = 1;
const STALL: u8 = 2;

impl Drop for Issuer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Issuer {
    async fn start() -> Issuer {
        use std::sync::atomic::Ordering::SeqCst;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mode = Arc::new(std::sync::atomic::AtomicU8::new(GOOD));
        let (b, h, m) = (base.clone(), hits.clone(), mode.clone());
        let app = axum::Router::new()
            .route(
                "/.well-known/openid-configuration",
                axum::routing::get(move || {
                    let (b, h, m) = (b.clone(), h.clone(), m.clone());
                    async move {
                        h.fetch_add(1, SeqCst);
                        let mode = m.load(SeqCst);
                        if mode == STALL {
                            std::future::pending::<()>().await;
                        }
                        let issuer = if mode == WRONG_ISSUER {
                            "https://other-issuer.example".to_owned()
                        } else {
                            b.clone()
                        };
                        let doc = json!({
                            "issuer": issuer,
                            "authorization_endpoint": format!("{b}/authorize"),
                            "token_endpoint": format!("{b}/token"),
                            "jwks_uri": format!("{b}/jwks"),
                            "response_types_supported": ["code"],
                            "subject_types_supported": ["public"],
                            "id_token_signing_alg_values_supported": ["RS256"],
                        });
                        ([(header::CONTENT_TYPE, "application/json")], doc.to_string())
                    }
                }),
            )
            .route(
                "/jwks",
                axum::routing::get(|| async {
                    let keys = json!({"keys": [{
                        "kty": "RSA", "use": "sig", "alg": "RS256", "kid": "k1",
                        "n": "sXchDaQebHnPiGvyDOAT4saGEUetSyo9MKLOoWFsueri23bOdgWp4Dy1WlUzewbgBHod5pcM9H95GQRV3JDXboIRROSBigeC5yjU1hGzHHyXss8UDprecbAYxknTcQkhslANGRUZmdTOQ5qTRsLAt6BTYuyvVRdhS8exSZEy_c4gs_7svlJJQ4H9_NxsiIoLwAEk7-Q3UXERGYw_75IDrGA84-lA_-Ct4eTlXHBIY2EaV7t7LjJaynVJCpkv4LKjTTAumiGUIuQhrNhZLuF_RJLqHpM2kgWFLU7-VTdL1VbC2tejvcI2BlMkEpk1BzBZI0KQB0GaDWFLN-aEAw3vRw",
                        "e": "AQAB"}]});
                    ([(header::CONTENT_TYPE, "application/json")], keys.to_string())
                }),
            );
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Issuer {
            base,
            hits,
            mode,
            task,
        }
    }

    fn set(&self, mode: u8) {
        self.mode.store(mode, std::sync::atomic::Ordering::SeqCst);
    }

    fn hits(&self) -> usize {
        self.hits.load(std::sync::atomic::Ordering::SeqCst)
    }
}

const TEST: &str = "/api/v1/admin/auth-providers:test";

fn checks(body: &Value) -> Vec<String> {
    body["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| match c.get("code") {
            Some(code) => format!("{}:{}:{}", c["id"], c["status"], code),
            None => format!("{}:{}", c["id"], c["status"]),
        })
        .map(|s| s.replace('"', ""))
        .collect()
}

#[tokio::test]
async fn the_test_route_answers_200_with_checks_and_a_failed_item_is_not_an_error_status() {
    let (t, app) = world(true).await;
    let maya = browser(&t, &app, MAYA).await;
    let issuer = Issuer::start().await;

    let (body, _) = ok(
        &app,
        req(
            &maya,
            "POST",
            TEST,
            Some(&json!({"issuer_url": issuer.base, "slug": "acme"})),
            &[],
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["issuer_url"], issuer.base.as_str());
    assert_eq!(
        checks(&body),
        [
            "discovery:pass",
            "issuer:pass",
            "endpoints:pass",
            "jwks:pass"
        ]
    );
    assert!(
        body["redirect_uri"]
            .as_str()
            .unwrap()
            .ends_with("/auth/oidc/acme/callback"),
        "{body}"
    );
    // A draft named `google` shows Google's callback, as a saved Google provider does.
    let (body, _) = ok(
        &app,
        req(
            &maya,
            "POST",
            TEST,
            Some(&json!({"issuer_url": issuer.base, "slug": "google"})),
            &[],
        ),
        StatusCode::OK,
    )
    .await;
    assert!(
        body["redirect_uri"]
            .as_str()
            .unwrap()
            .ends_with("/auth/callback"),
        "{body}"
    );
    // A draft without a slug has no redirect path.
    let (body, _) = ok(
        &app,
        req(
            &maya,
            "POST",
            TEST,
            Some(&json!({"issuer_url": issuer.base})),
            &[],
        ),
        StatusCode::OK,
    )
    .await;
    assert!(body["redirect_uri"].is_null(), "{body}");

    issuer.set(WRONG_ISSUER);
    let (body, _) = ok(
        &app,
        req(
            &maya,
            "POST",
            TEST,
            Some(&json!({"issuer_url": issuer.base})),
            &[],
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(body["ok"], false);
    assert_eq!(
        checks(&body),
        [
            "discovery:pass",
            "issuer:fail:issuer_mismatch",
            "endpoints:pass",
            "jwks:skipped"
        ]
    );
    assert!(
        !body.to_string().contains("other-issuer"),
        "nothing from the issuer is echoed"
    );
}

#[tokio::test]
async fn the_test_route_by_provider_id_never_carries_the_secret() {
    let (t, app) = world(true).await;
    let maya = browser(&t, &app, MAYA).await;
    let issuer = Issuer::start().await;
    let mut new = new_provider("acme");
    new["issuer_url"] = json!(issuer.base);
    let created = ok(
        &app,
        req(&maya, "POST", PROVIDERS, Some(&new), &[]),
        StatusCode::CREATED,
    )
    .await
    .0;
    let id = created["id"].as_str().unwrap().to_owned();
    ok(
        &app,
        req(
            &maya,
            "POST",
            &format!("{PROVIDERS}/{id}:setSecret"),
            Some(&json!({"secret": SENTINEL})),
            &[],
        ),
        StatusCode::OK,
    )
    .await;
    let res = send(
        &app,
        req(&maya, "POST", TEST, Some(&json!({"provider_id": id})), &[]),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    assert_eq!(body["ok"], true, "{body}");
    assert!(!body.to_string().contains(SENTINEL));
    assert!(
        body["redirect_uri"]
            .as_str()
            .unwrap()
            .ends_with("/auth/oidc/acme/callback")
    );
    // The audit row names the provider and the outcome, no issuer URL and no secret.
    let (action, details): (String, Value) = sqlx::query_as(
        "SELECT action, details FROM audit.entry WHERE action = 'auth_provider.tested'",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(action, "auth_provider.tested");
    assert_eq!(details["provider_id"], id.as_str());
    assert_eq!(details["slug"], "acme");
    assert_eq!(details["ok"], true);
    assert_eq!(details["failed"], json!([]));
    let text = details.to_string();
    assert!(
        !text.contains(SENTINEL) && !text.contains("127.0.0.1"),
        "{text}"
    );
}

#[tokio::test]
async fn the_test_route_refuses_bad_input_members_and_stale_sign_ins() {
    let (t, app) = world(true).await;
    let maya = browser(&t, &app, MAYA).await;
    let tom = browser(&t, &app, TOM).await;
    let issuer = Issuer::start().await;
    for body in [
        json!({}),
        json!({"provider_id": "018f0000-0000-7000-8000-000000000000", "issuer_url": issuer.base}),
        json!({"issuer_url": "http://idp.example"}),
        json!({"issuer_url": issuer.base, "slug": "Bad Slug"}),
        json!({"provider_id": "018f0000-0000-7000-8000-000000000000", "slug": "acme"}),
    ] {
        problem(
            &app,
            req(&maya, "POST", TEST, Some(&body), &[]),
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_failed",
        )
        .await;
    }
    // A field the route does not know, such as a client secret, is refused at the door.
    let res = send(
        &app,
        req(
            &maya,
            "POST",
            TEST,
            Some(&json!({"issuer_url": issuer.base, "client_secret": SENTINEL})),
            &[],
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert!(!body_json(res).await.to_string().contains(SENTINEL));
    problem(
        &app,
        req(
            &maya,
            "POST",
            TEST,
            Some(&json!({"provider_id": "018f0000-0000-7000-8000-000000000000"})),
            &[],
        ),
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;
    problem(
        &app,
        req(
            &tom,
            "POST",
            TEST,
            Some(&json!({"issuer_url": issuer.base})),
            &[],
        ),
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;
    assert_eq!(
        issuer.hits(),
        0,
        "nothing was fetched for a refused request"
    );
    t.clock.advance(jiff::SignedDuration::from_secs(16 * 60));
    problem(
        &app,
        req(
            &maya,
            "POST",
            TEST,
            Some(&json!({"issuer_url": issuer.base})),
            &[],
        ),
        StatusCode::FORBIDDEN,
        "step_up_required",
    )
    .await;
    assert_eq!(issuer.hits(), 0);
}

#[tokio::test]
async fn a_keyed_retry_of_the_test_runs_it_again() {
    let (t, app) = world(true).await;
    let maya = browser(&t, &app, MAYA).await;
    let issuer = Issuer::start().await;
    let body = json!({"issuer_url": issuer.base});
    for _ in 0..2 {
        let (got, _) = ok(
            &app,
            req(
                &maya,
                "POST",
                TEST,
                Some(&body),
                &[("idempotency-key", "test-retry-key-1")],
            ),
            StatusCode::OK,
        )
        .await;
        assert_eq!(got["ok"], true);
    }
    assert_eq!(issuer.hits(), 2, "the retry executed, it was not replayed");
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM api.idempotency")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(stored, 0, "nothing is stored for a retry");
}

#[tokio::test]
async fn a_stalled_issuer_is_a_200_with_a_timeout_item_through_the_application_middleware() {
    let (t, app) = world(true).await;
    let maya = browser(&t, &app, MAYA).await;
    let issuer = Issuer::start().await;
    issuer.set(STALL);
    let started = std::time::Instant::now();
    let (body, _) = ok(
        &app,
        req(
            &maya,
            "POST",
            TEST,
            Some(&json!({"issuer_url": issuer.base})),
            &[],
        ),
        StatusCode::OK,
    )
    .await;
    assert!(started.elapsed() < std::time::Duration::from_secs(8));
    assert_eq!(body["ok"], false);
    assert_eq!(
        checks(&body),
        [
            "discovery:fail:timeout",
            "issuer:skipped",
            "endpoints:skipped",
            "jwks:skipped"
        ]
    );
    let failed: Value = sqlx::query_scalar(
        "SELECT details->'failed' FROM audit.entry WHERE action = 'auth_provider.tested'",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(failed, json!(["timeout"]));
}
