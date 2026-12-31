//! The platform's own API through the assembled HTTP app (plan KR10a D14): bootstrap, `me`,
//! sessions, personal access tokens, the admin user list and the people directory, with real
//! sessions created through identity. Every JSON body is validated against the generated
//! OpenAPI document. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use support::build::{members_of_this_build, of_this_build};
use support::spec::Spec;
use support::{
    MAYA, TOM, TestApp, app_with, authenticate, body_json, get, header_of, http_app, send, sign_in,
    widgets,
};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Role, SYSTEM_USER_ID};
use wrapt_http::HttpApp;
use wrapt_identity::{SeedUser, SignInMethod, StartSession};

const MERGE_PATCH: &str = "application/merge-patch+json";

/// A signed-in browser: its cookie and CSRF token.
struct Browser {
    cookie: String,
    csrf: String,
}

async fn browser(t: &TestApp, app: &HttpApp, user: UserId) -> Browser {
    let cookie = sign_in(app, user).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

/// The OpenAPI document the app serves.
fn spec(t: &TestApp) -> Spec {
    Spec::new(&wrapt_app::http::document(&t.app).unwrap())
}

enum Credential<'a> {
    /// Cookie and CSRF token, from the SPA's origin.
    Session(&'a Browser),
    /// The session cookie without the CSRF token.
    CookieOnly(&'a Browser),
    Bearer(&'a str),
}

fn request(
    method: &str,
    path: &str,
    who: &Credential<'_>,
    body: Option<(&str, &Value)>,
    key: Option<&str>,
) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(path);
    match who {
        Credential::Session(br) => {
            b = b
                .header(header::COOKIE, &br.cookie)
                .header(header::ORIGIN, support::APP_ORIGIN)
                .header("x-csrf-token", &br.csrf);
        }
        Credential::CookieOnly(br) => {
            b = b
                .header(header::COOKIE, &br.cookie)
                .header(header::ORIGIN, support::APP_ORIGIN);
        }
        Credential::Bearer(token) => {
            b = b.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
    }
    if let Some(key) = key {
        b = b.header("idempotency-key", key);
    }
    match body {
        Some((content_type, json)) => {
            let bytes = serde_json::to_vec(json).unwrap();
            b.header(header::CONTENT_TYPE, content_type)
                .header(header::CONTENT_LENGTH, bytes.len())
                .body(Body::from(bytes))
                .unwrap()
        }
        None => b.body(Body::empty()).unwrap(),
    }
}

async fn json_of(app: &HttpApp, req: Request<Body>, expect: StatusCode) -> Value {
    let res = send(app, req, None).await;
    assert_eq!(res.status(), expect, "{:?}", res.headers());
    body_json(res).await
}

/// A request that expects a problem document with `code`.
async fn problem(app: &HttpApp, req: Request<Body>, status: StatusCode, code: &str) -> Value {
    let res = send(app, req, None).await;
    assert_eq!(res.status(), status);
    assert!(header_of(&res, "content-type").starts_with("application/problem+json"));
    let body = body_json(res).await;
    assert_eq!(body["code"], code, "{body}");
    body
}

async fn create_token(app: &HttpApp, br: &Browser, name: &str) -> Value {
    let body = json!({"name": name});
    json_of(
        app,
        request(
            "POST",
            "/api/v1/me/tokens",
            &Credential::Session(br),
            Some(("application/json", &body)),
            None,
        ),
        StatusCode::CREATED,
    )
    .await
}

// ------------------------------------------------------------------------- bootstrap and me

#[tokio::test]
async fn bootstrap_carries_the_sessions_csrf_token_and_every_field() {
    let t = app_with(vec![widgets()]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;

    let res = send(
        &app,
        request(
            "GET",
            "/api/v1/bootstrap",
            &Credential::Session(&maya),
            None,
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(header_of(&res, "cache-control"), "no-store");
    let body = body_json(res).await;
    spec(&t).check("GET", "/api/v1/bootstrap", 200, "application/json", &body);

    assert_eq!(body["csrf_token"], maya.csrf);
    assert_eq!(body["user"]["id"], MAYA.as_uuid().to_string());
    assert_eq!(body["user"]["email"], "maya@wrapt.example");
    assert_eq!(body["user"]["handle"], "@maya");
    assert_eq!(body["user"]["display_name"], "Maya Lind");
    assert!(body["user"]["avatar_url"].is_null());
    assert!(body["user"]["timezone"].is_string());
    assert_eq!(body["role"], "admin");
    assert_eq!(body["data_classes"], json!([]));
    assert_eq!(
        body["settings"],
        members_of_this_build(
            json!({"ab.show_chance_to_beat": false, "product.default_dashboard": "product-health", "system.instance_name": {"name": "Wrapt"}, "system.maintenance": {"read_only": false}})
        )
    );
    assert_eq!(
        body["features"],
        json!(of_this_build(&[
            "ab.enabled",
            "analytics.attribution_readouts",
            "analytics.enabled",
            "boards.enabled",
            "campaigns.enabled",
            "crm.enabled",
            "loops.enabled",
            "meetings.enabled",
            "notes.enabled",
            "outreach.enabled",
            "product.enabled",
            "revenue.enabled",
            "tasks.enabled",
            "threads.enabled",
            "web.enabled"
        ]))
    );
    assert_eq!(
        body["release"],
        json!({"version": "dev", "min_client_version": "0"})
    );
    assert_eq!(
        body["environment"],
        json!({"name": "development", "data_mode": "sample"})
    );
    assert_eq!(body["telemetry"], json!({"dsn": null}));
    assert_eq!(
        body["modules"],
        json!(of_this_build(&[
            "directory",
            "tasks",
            "ab",
            "notes",
            "boards",
            "threads",
            "loops",
            "meetings",
            "crm",
            "campaigns",
            "outreach",
            "shell",
            "analytics",
            "web",
            "product",
            "revenue",
            "widgets"
        ]))
    );
    // the shell's preferences (SV8a D13): the defaults when the user has not set any
    assert_eq!(body["preferences"]["theme"], "system");
    assert_eq!(body["preferences"]["single_key_shortcuts"], true);
    assert_eq!(body["preferences"]["working_days"], json!([1, 2, 3, 4, 5]));
    assert_eq!(body["preferences"]["recent_refs"], json!([]));
    assert_eq!(body["preferences"]["version"], 1);
    // Home's Ask (HL2): an admin session, but no provider key in this configuration
    assert_eq!(
        body["ask"],
        json!({"available": false, "reason": "not_configured"})
    );
}

async fn bootstrap_of(t: &TestApp, app: &HttpApp, who: &Browser) -> Value {
    let body = json_of(
        app,
        request(
            "GET",
            "/api/v1/bootstrap",
            &Credential::Session(who),
            None,
            None,
        ),
        StatusCode::OK,
    )
    .await;
    spec(t).check("GET", "/api/v1/bootstrap", 200, "application/json", &body);
    body
}

/// OS6g D4: `setup_pending` is true only for an admin while setup is pending, and absent (not
/// false) in every other case.
#[tokio::test]
async fn bootstrap_setup_pending_is_true_only_for_an_admin_while_setup_is_pending() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let tom = browser(&t, &app, TOM).await;

    // Complete (the fixture seeds an active admin): absent for everyone.
    let body = bootstrap_of(&t, &app, &maya).await;
    assert!(body.get("setup_pending").is_none(), "{body}");

    sqlx::query("UPDATE identity.instance SET setup_completed_at = NULL")
        .execute(t.test.admin())
        .await
        .unwrap();
    let body = bootstrap_of(&t, &app, &maya).await;
    assert_eq!(body["setup_pending"], true, "{body}");
    let body = bootstrap_of(&t, &app, &tom).await;
    assert!(body.get("setup_pending").is_none(), "a member: {body}");
}

#[tokio::test]
async fn bootstrap_without_credentials_is_401() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let res = send(&app, get("/api/v1/bootstrap"), None).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(res).await["code"], "unauthenticated");
}

#[tokio::test]
async fn bootstrap_for_a_token_has_an_empty_csrf_token() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let created = create_token(&app, &maya, "bootstrap").await;
    let token = created["token"].as_str().unwrap();

    let body = json_of(
        &app,
        request(
            "GET",
            "/api/v1/bootstrap",
            &Credential::Bearer(token),
            None,
            None,
        ),
        StatusCode::OK,
    )
    .await;
    spec(&t).check("GET", "/api/v1/bootstrap", 200, "application/json", &body);
    assert_eq!(body["csrf_token"], "");
    assert_eq!(
        body["modules"],
        json!(of_this_build(&[
            "directory",
            "tasks",
            "ab",
            "notes",
            "boards",
            "threads",
            "loops",
            "meetings",
            "crm",
            "campaigns",
            "outreach",
            "shell",
            "analytics",
            "web",
            "product",
            "revenue"
        ]))
    );
}

#[tokio::test]
async fn me_is_the_signed_in_user() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let tom = browser(&t, &app, TOM).await;
    let body = json_of(
        &app,
        request("GET", "/api/v1/me", &Credential::Session(&tom), None, None),
        StatusCode::OK,
    )
    .await;
    spec(&t).check("GET", "/api/v1/me", 200, "application/json", &body);
    assert_eq!(body["user"]["email"], "tom@wrapt.example");
    assert_eq!(body["role"], "member");
    assert_eq!(body["data_classes"], json!([]));
    assert!(body.get("csrf_token").is_none());

    let res = send(&app, get("/api/v1/me"), None).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

// ------------------------------------------------------------------------- sessions

#[tokio::test]
async fn sessions_mark_the_current_one_and_revoke_only_the_callers_own() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let first = browser(&t, &app, MAYA).await;
    let second = browser(&t, &app, MAYA).await;
    let tom = browser(&t, &app, TOM).await;

    let list = json_of(
        &app,
        request(
            "GET",
            "/api/v1/me/sessions",
            &Credential::Session(&first),
            None,
            None,
        ),
        StatusCode::OK,
    )
    .await;
    spec(&t).check("GET", "/api/v1/me/sessions", 200, "application/json", &list);
    let items = list["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{list}");
    let current: Vec<_> = items.iter().filter(|s| s["current"] == true).collect();
    assert_eq!(current.len(), 1);
    assert!(items.iter().all(|s| s["sign_in_method"] == "password"));
    let current_id = current[0]["id"].as_str().unwrap().to_owned();
    let other_id = items
        .iter()
        .find(|s| s["id"] != current_id.as_str())
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // The other session of the same user is seen as current from its own cookie.
    let from_second = json_of(
        &app,
        request(
            "GET",
            "/api/v1/me/sessions",
            &Credential::Session(&second),
            None,
            None,
        ),
        StatusCode::OK,
    )
    .await;
    let second_current = from_second["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["current"] == true)
        .unwrap()["id"]
        .as_str()
        .unwrap();
    assert_ne!(second_current, current_id);

    // Someone else's session and an unknown id are 404.
    let tom_list = json_of(
        &app,
        request(
            "GET",
            "/api/v1/me/sessions",
            &Credential::Session(&tom),
            None,
            None,
        ),
        StatusCode::OK,
    )
    .await;
    let tom_session = tom_list["items"][0]["id"].as_str().unwrap().to_owned();
    for id in [
        tom_session.as_str(),
        "0192f000-0000-7000-8000-00000000ffff",
        "not-a-uuid",
    ] {
        problem(
            &app,
            request(
                "DELETE",
                &format!("/api/v1/me/sessions/{id}"),
                &Credential::Session(&first),
                None,
                None,
            ),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
    }

    // Revoking one's other session is 204, and it then no longer authenticates.
    let res = send(
        &app,
        request(
            "DELETE",
            &format!("/api/v1/me/sessions/{other_id}"),
            &Credential::Session(&first),
            None,
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let after = json_of(
        &app,
        request(
            "GET",
            "/api/v1/me/sessions",
            &Credential::Session(&first),
            None,
            None,
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(after["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn an_unsafe_cookie_request_without_the_csrf_token_is_403() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let list = json_of(
        &app,
        request(
            "GET",
            "/api/v1/me/sessions",
            &Credential::Session(&maya),
            None,
            None,
        ),
        StatusCode::OK,
    )
    .await;
    let id = list["items"][0]["id"].as_str().unwrap();
    problem(
        &app,
        request(
            "DELETE",
            &format!("/api/v1/me/sessions/{id}"),
            &Credential::CookieOnly(&maya),
            None,
            None,
        ),
        StatusCode::FORBIDDEN,
        "forbidden",
    )
    .await;
}

// ------------------------------------------------------------------------- tokens

#[tokio::test]
async fn tokens_are_created_listed_and_revoked() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let doc = spec(&t);

    let empty = json_of(
        &app,
        request(
            "GET",
            "/api/v1/me/tokens",
            &Credential::Session(&maya),
            None,
            None,
        ),
        StatusCode::OK,
    )
    .await;
    doc.check("GET", "/api/v1/me/tokens", 200, "application/json", &empty);
    assert_eq!(empty, json!({"items": []}));

    let body = json!({"name": "ci", "scopes": ["tasks:read", "dc:revenue"], "expires_in_days": 30});
    let created = json_of(
        &app,
        request(
            "POST",
            "/api/v1/me/tokens",
            &Credential::Session(&maya),
            Some(("application/json", &body)),
            None,
        ),
        StatusCode::CREATED,
    )
    .await;
    doc.check(
        "POST",
        "/api/v1/me/tokens",
        201,
        "application/json",
        &created,
    );
    let token = created["token"].as_str().unwrap();
    assert!(token.starts_with("hrn_pat_"), "{token}");
    assert!(wrapt_identity::pat_is_well_formed(token));
    assert_eq!(created["name"], "ci");
    assert_eq!(created["scopes"], json!(["tasks:read", "dc:revenue"]));
    let id = created["id"].as_str().unwrap().to_owned();

    let list = json_of(
        &app,
        request(
            "GET",
            "/api/v1/me/tokens",
            &Credential::Session(&maya),
            None,
            None,
        ),
        StatusCode::OK,
    )
    .await;
    doc.check("GET", "/api/v1/me/tokens", 200, "application/json", &list);
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    let item = &list["items"][0];
    assert_eq!(item["id"], id.as_str());
    assert_eq!(item["name"], "ci");
    assert!(item["last_used_at"].is_null());
    assert!(item.get("token").is_none());
    assert!(
        !list.to_string().contains("hrn_pat_"),
        "the secret is shown once"
    );

    // The token works as a bearer credential.
    let me = json_of(
        &app,
        request("GET", "/api/v1/me", &Credential::Bearer(token), None, None),
        StatusCode::OK,
    )
    .await;
    assert_eq!(me["user"]["handle"], "@maya");

    // Revoke: 204, and the token stops working.
    let res = send(
        &app,
        request(
            "DELETE",
            &format!("/api/v1/me/tokens/{id}"),
            &Credential::Session(&maya),
            None,
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let res = send(
        &app,
        request("GET", "/api/v1/me", &Credential::Bearer(token), None, None),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn someone_elses_token_cannot_be_revoked() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let tom = browser(&t, &app, TOM).await;
    let created = create_token(&app, &maya, "mine").await;
    let id = created["id"].as_str().unwrap();
    problem(
        &app,
        request(
            "DELETE",
            &format!("/api/v1/me/tokens/{id}"),
            &Credential::Session(&tom),
            None,
            None,
        ),
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;
}

#[tokio::test]
async fn invalid_token_requests_are_rejected_before_anything_is_created() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let post = |body: Value| {
        request(
            "POST",
            "/api/v1/me/tokens",
            &Credential::Session(&maya),
            Some(("application/json", &body)),
            None,
        )
    };
    for body in [
        json!({"name": ""}),
        json!({"name": "x".repeat(101)}),
        json!({"name": "ok", "expires_in_days": 0}),
        json!({"name": "ok", "expires_in_days": 366}),
        json!({"name": "ok", "scopes": ["nonsense"]}),
        json!({"name": "ok", "scopes": []}),
    ] {
        problem(
            &app,
            post(body.clone()),
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_failed",
        )
        .await;
    }
    problem(
        &app,
        post(json!({"name": "ok", "admin": true})),
        StatusCode::BAD_REQUEST,
        "unknown_field",
    )
    .await;
    let list = json_of(
        &app,
        request(
            "GET",
            "/api/v1/me/tokens",
            &Credential::Session(&maya),
            None,
            None,
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(list["items"], json!([]));
}

#[tokio::test]
async fn a_token_created_with_an_idempotency_key_never_reaches_the_idempotency_table() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let body = json!({"name": "keyed"});
    let post = || {
        request(
            "POST",
            "/api/v1/me/tokens",
            &Credential::Session(&maya),
            Some(("application/json", &body)),
            Some("create-keyed-1"),
        )
    };

    let created = json_of(&app, post(), StatusCode::CREATED).await;
    let token = created["token"].as_str().unwrap().to_owned();
    assert!(token.starts_with("hrn_pat_"));

    // The stored outcome has the status and no body.
    let rows: Vec<(i64, Value)> =
        sqlx::query_as("SELECT status, response FROM api.idempotency WHERE key = 'create-keyed-1'")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, 201);
    assert_eq!(rows[0].1["omitted"], true, "{}", rows[0].1);
    assert!(rows[0].1["body"].is_null());
    let everything: Vec<String> =
        sqlx::query_scalar("SELECT row_to_json(i)::text FROM api.idempotency i")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    let secret = token.strip_prefix("hrn_pat_").unwrap();
    assert!(
        everything.iter().all(|row| !row.contains(secret)),
        "no part of the token is stored"
    );

    // A retry with the same key is a conflict that says what happened and carries no token.
    let res = send(&app, post(), None).await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    let retry = body_json(res).await;
    assert_eq!(retry["code"], "conflict");
    assert_eq!(retry["completed_status"], 201);
    assert!(!retry.to_string().contains(secret), "{retry}");

    // Still one token.
    let list = json_of(
        &app,
        request(
            "GET",
            "/api/v1/me/tokens",
            &Credential::Session(&maya),
            None,
            None,
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn creating_and_revoking_tokens_need_a_recent_sign_in() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let created = create_token(&app, &maya, "before").await;
    let id = created["id"].as_str().unwrap().to_owned();

    t.clock.advance(jiff::SignedDuration::from_secs(16 * 60));
    let body = json!({"name": "late"});
    problem(
        &app,
        request(
            "POST",
            "/api/v1/me/tokens",
            &Credential::Session(&maya),
            Some(("application/json", &body)),
            None,
        ),
        StatusCode::FORBIDDEN,
        "step_up_required",
    )
    .await;
    problem(
        &app,
        request(
            "DELETE",
            &format!("/api/v1/me/tokens/{id}"),
            &Credential::Session(&maya),
            None,
            None,
        ),
        StatusCode::FORBIDDEN,
        "step_up_required",
    )
    .await;
    // Reading still works.
    json_of(
        &app,
        request(
            "GET",
            "/api/v1/me/tokens",
            &Credential::Session(&maya),
            None,
            None,
        ),
        StatusCode::OK,
    )
    .await;
}

#[tokio::test]
async fn a_token_cannot_create_a_token() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let created = create_token(&app, &maya, "boot").await;
    let token = created["token"].as_str().unwrap();
    let body = json!({"name": "child"});
    let res = send(
        &app,
        request(
            "POST",
            "/api/v1/me/tokens",
            &Credential::Bearer(token),
            Some(("application/json", &body)),
            None,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    let list = json_of(
        &app,
        request(
            "GET",
            "/api/v1/me/tokens",
            &Credential::Session(&maya),
            None,
            None,
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_token_cannot_list_or_revoke_browser_sessions() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let created = create_token(&app, &maya, "boot").await;
    let token = created["token"].as_str().unwrap();
    let list = json_of(
        &app,
        request(
            "GET",
            "/api/v1/me/sessions",
            &Credential::Session(&maya),
            None,
            None,
        ),
        StatusCode::OK,
    )
    .await;
    let id = list["items"][0]["id"].as_str().unwrap().to_owned();
    problem(
        &app,
        request(
            "GET",
            "/api/v1/me/sessions",
            &Credential::Bearer(token),
            None,
            None,
        ),
        StatusCode::FORBIDDEN,
        "forbidden",
    )
    .await;
    problem(
        &app,
        request(
            "DELETE",
            &format!("/api/v1/me/sessions/{id}"),
            &Credential::Bearer(token),
            None,
            None,
        ),
        StatusCode::FORBIDDEN,
        "forbidden",
    )
    .await;
    // The session is untouched and still authenticates.
    let after = json_of(
        &app,
        request(
            "GET",
            "/api/v1/me/sessions",
            &Credential::Session(&maya),
            None,
            None,
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(after["items"][0]["id"], id.as_str());
}

// ------------------------------------------------------------------------- admin users

#[tokio::test]
async fn a_member_cannot_list_or_change_users() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let _maya = browser(&t, &app, MAYA).await;
    let tom = browser(&t, &app, TOM).await;
    problem(
        &app,
        request(
            "GET",
            "/api/v1/admin/users",
            &Credential::Session(&tom),
            None,
            None,
        ),
        StatusCode::FORBIDDEN,
        "forbidden",
    )
    .await;
    let patch = json!({"role": "admin"});
    problem(
        &app,
        request(
            "PATCH",
            &format!("/api/v1/admin/users/{}", TOM.as_uuid()),
            &Credential::Session(&tom),
            Some((MERGE_PATCH, &patch)),
            None,
        ),
        StatusCode::FORBIDDEN,
        "forbidden",
    )
    .await;
    let res = send(&app, get("/api/v1/admin/users"), None).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn an_admin_lists_users_with_a_working_cursor() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let doc = spec(&t);

    let all = json_of(
        &app,
        request(
            "GET",
            "/api/v1/admin/users",
            &Credential::Session(&maya),
            None,
            None,
        ),
        StatusCode::OK,
    )
    .await;
    doc.check("GET", "/api/v1/admin/users", 200, "application/json", &all);
    let ids: Vec<&str> = all["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [MAYA.as_uuid().to_string(), TOM.as_uuid().to_string()],
        "the system user is not listed"
    );
    assert!(all["next_cursor"].is_null());
    let maya_row = &all["items"][0];
    assert_eq!(maya_row["email"], "maya@wrapt.example");
    assert_eq!(maya_row["role"], "admin");
    assert_eq!(maya_row["status"], "active");
    assert!(maya_row["avatar_url"].is_null());
    // A development sign-in does not record a login time; the member is present and null.
    assert!(maya_row.get("last_login_at").is_some_and(Value::is_null));

    let page1 = json_of(
        &app,
        request(
            "GET",
            "/api/v1/admin/users?limit=1",
            &Credential::Session(&maya),
            None,
            None,
        ),
        StatusCode::OK,
    )
    .await;
    doc.check(
        "GET",
        "/api/v1/admin/users",
        200,
        "application/json",
        &page1,
    );
    assert_eq!(page1["items"].as_array().unwrap().len(), 1);
    let cursor = page1["next_cursor"].as_str().expect("a cursor");
    let page2 = json_of(
        &app,
        request(
            "GET",
            &format!("/api/v1/admin/users?limit=1&cursor={cursor}"),
            &Credential::Session(&maya),
            None,
            None,
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(page2["items"][0]["id"], TOM.as_uuid().to_string());
    assert!(page2["next_cursor"].is_null());
}

#[tokio::test]
async fn a_bad_cursor_or_limit_is_an_invalid_query() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    for query in [
        "cursor=!!not-base64!!",
        "cursor=aGVsbG8",
        "limit=0",
        "limit=201",
        "limit=x",
        "sort=id",
    ] {
        problem(
            &app,
            request(
                "GET",
                &format!("/api/v1/admin/users?{query}"),
                &Credential::Session(&maya),
                None,
                None,
            ),
            StatusCode::BAD_REQUEST,
            "invalid_query",
        )
        .await;
    }
}

#[tokio::test]
async fn an_admin_changes_a_role_and_the_last_admin_cannot_be_demoted() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let doc = spec(&t);
    let tom_path = format!("/api/v1/admin/users/{}", TOM.as_uuid());
    let maya_path = format!("/api/v1/admin/users/{}", MAYA.as_uuid());
    let patch = |path: &str, role: &str| {
        let body = json!({ "role": role });
        request(
            "PATCH",
            path,
            &Credential::Session(&maya),
            Some((MERGE_PATCH, &body)),
            None,
        )
    };

    // Maya is the only admin.
    problem(
        &app,
        patch(&maya_path, "member"),
        StatusCode::CONFLICT,
        "conflict",
    )
    .await;

    let promoted = json_of(&app, patch(&tom_path, "admin"), StatusCode::OK).await;
    doc.check(
        "PATCH",
        "/api/v1/admin/users/{id}",
        200,
        "application/json",
        &promoted,
    );
    assert_eq!(promoted["id"], TOM.as_uuid().to_string());
    assert_eq!(promoted["role"], "admin");
    assert_eq!(promoted["status"], "active");

    // With two admins Maya may step down.
    let demoted = json_of(&app, patch(&maya_path, "member"), StatusCode::OK).await;
    assert_eq!(demoted["role"], "member");
}

#[tokio::test]
async fn a_role_patch_needs_a_role_a_known_user_and_a_recent_sign_in() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let maya = browser(&t, &app, MAYA).await;
    let tom_path = format!("/api/v1/admin/users/{}", TOM.as_uuid());
    let send_patch = |path: &str, body: Value| {
        request(
            "PATCH",
            path,
            &Credential::Session(&maya),
            Some((MERGE_PATCH, &body)),
            None,
        )
    };
    problem(
        &app,
        send_patch(&tom_path, json!({})),
        StatusCode::UNPROCESSABLE_ENTITY,
        "validation_failed",
    )
    .await;
    problem(
        &app,
        send_patch(&tom_path, json!({"role": "admin", "status": "suspended"})),
        StatusCode::BAD_REQUEST,
        "unknown_field",
    )
    .await;
    problem(
        &app,
        send_patch(
            "/api/v1/admin/users/0192f000-0000-7000-8000-00000000ffff",
            json!({"role": "guest"}),
        ),
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;

    t.clock.advance(jiff::SignedDuration::from_secs(16 * 60));
    problem(
        &app,
        send_patch(&tom_path, json!({"role": "admin"})),
        StatusCode::FORBIDDEN,
        "step_up_required",
    )
    .await;
    // Listing is a read: no step-up.
    json_of(
        &app,
        request(
            "GET",
            "/api/v1/admin/users",
            &Credential::Session(&maya),
            None,
            None,
        ),
        StatusCode::OK,
    )
    .await;
}

// ------------------------------------------------------------------------- people directory (ID2 B5–B8)

async fn seed_person(t: &TestApp, handle: &str, name: &str, role: Role) -> UserId {
    let id = UserId::new();
    let email = format!("{}@wrapt.example", handle.trim_start_matches('@'));
    t.app
        .platform
        .identity
        .seed_users(&[SeedUser {
            id,
            email: &email,
            handle,
            display_name: name,
            role,
        }])
        .await
        .unwrap();
    id
}

async fn guest_browser(t: &TestApp, user: UserId) -> Browser {
    let session = t
        .app
        .platform
        .identity
        .start_session(StartSession::new(user, SignInMethod::Password))
        .await
        .unwrap();
    Browser {
        cookie: session.set_cookie.split(';').next().unwrap().to_owned(),
        csrf: session.info.csrf_token,
    }
}

async fn directory_json(
    t: &TestApp,
    app: &HttpApp,
    who: &Browser,
    path: &str,
    template: &str,
) -> Value {
    let body = json_of(
        app,
        request("GET", path, &Credential::Session(who), None, None),
        StatusCode::OK,
    )
    .await;
    spec(t).check("GET", template, 200, "application/json", &body);
    body
}

fn summary_fields(item: &Value) {
    let fields: BTreeSet<&str> = item
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        fields,
        ["id", "handle", "display_name", "avatar_url", "active"].into()
    );
    assert!(
        item["id"]
            .as_str()
            .is_some_and(|id| Uuid::parse_str(id).is_ok())
    );
    assert!(item["active"].is_boolean());
}

fn directory_ids(body: &Value) -> Vec<String> {
    body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            summary_fields(item);
            item["id"].as_str().unwrap().to_owned()
        })
        .collect()
}

#[tokio::test]
async fn directory_operations_require_credentials() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    for path in [
        "/api/v1/users",
        "/api/v1/users/@maya",
        "/api/v1/users:batchGet?handles=maya",
    ] {
        problem(&app, get(path), StatusCode::UNAUTHORIZED, "unauthenticated").await;
    }
}

#[tokio::test]
async fn directory_search_and_inactive_filter_are_member_reads() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let tom = browser(&t, &app, TOM).await;
    let lena = seed_person(&t, "@lena", "Lena Reed", Role::Member).await;
    sqlx::query("UPDATE identity.\"user\" SET status = 'deactivated' WHERE id = $1")
        .bind(lena.as_uuid())
        .execute(t.test.admin())
        .await
        .unwrap();
    let found = directory_json(&t, &app, &tom, "/api/v1/users?q=may", "/api/v1/users").await;
    assert_eq!(directory_ids(&found), [MAYA.as_uuid().to_string()]);
    let active = directory_json(&t, &app, &tom, "/api/v1/users", "/api/v1/users").await;
    assert_eq!(
        directory_ids(&active),
        [MAYA.as_uuid().to_string(), TOM.as_uuid().to_string()]
    );
    assert!(active["next_cursor"].is_null());
    let all = directory_json(
        &t,
        &app,
        &tom,
        "/api/v1/users?include_inactive=true",
        "/api/v1/users",
    )
    .await;
    assert_eq!(
        directory_ids(&all),
        [
            lena.as_uuid().to_string(),
            MAYA.as_uuid().to_string(),
            TOM.as_uuid().to_string()
        ]
    );
    assert_eq!(all["items"][0]["active"], false);
    assert!(all["items"][0]["avatar_url"].is_null());
}

#[tokio::test]
async fn directory_queries_reject_invalid_parameters_with_field_pointers() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let tom = browser(&t, &app, TOM).await;
    let spec = spec(&t);
    for (query, field) in [
        ("limit=0".to_owned(), "limit"),
        ("limit=51".to_owned(), "limit"),
        ("limit=no".to_owned(), "limit"),
        ("limit=%2B1".to_owned(), "limit"),
        ("include_inactive=yes".to_owned(), "include_inactive"),
        ("include_inactive=True".to_owned(), "include_inactive"),
        ("unknown=1".to_owned(), "unknown"),
        ("q=ma&q=to".to_owned(), "q"),
        (
            "include_inactive=false&include_inactive=true".to_owned(),
            "include_inactive",
        ),
        ("limit=1&limit=2".to_owned(), "limit"),
        ("cursor=&cursor=".to_owned(), "cursor"),
        (format!("q={}", "a".repeat(65)), "q"),
        ("cursor=!!not-base64!!".to_owned(), "cursor"),
        ("cursor=e30".to_owned(), "cursor"),
        ("q=%GG".to_owned(), "q"),
        ("q=%+1".to_owned(), "q"),
        ("q=%+0".to_owned(), "q"),
        ("q=%00".to_owned(), "q"),
        ("q=%".to_owned(), "q"),
        ("q=%FF".to_owned(), "q"),
    ] {
        let body = problem(
            &app,
            request(
                "GET",
                &format!("/api/v1/users?{query}"),
                &Credential::Session(&tom),
                None,
                None,
            ),
            StatusCode::BAD_REQUEST,
            "invalid_query",
        )
        .await;
        assert_eq!(
            body["errors"][0]["pointer"],
            format!("/{field}"),
            "{query}: {body}"
        );
        spec.check(
            "GET",
            "/api/v1/users",
            400,
            "application/problem+json",
            &body,
        );
    }
    for query in [
        format!("q=%40{}", "a".repeat(64)),
        format!("q={}", "%C3%A9".repeat(64)),
    ] {
        directory_json(
            &t,
            &app,
            &tom,
            &format!("/api/v1/users?{query}"),
            "/api/v1/users",
        )
        .await;
    }
}

#[tokio::test]
async fn directory_cursors_bind_normalised_filters_and_visit_each_person_once() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let tom = browser(&t, &app, TOM).await;
    seed_person(&t, "@alba", "Alba Stone", Role::Member).await;
    seed_person(&t, "@amara", "Amara Vale", Role::Member).await;
    let first = directory_json(&t, &app, &tom, "/api/v1/users?q=a&limit=1", "/api/v1/users").await;
    let cursor = first["next_cursor"].as_str().unwrap();
    assert!(!cursor.contains('='));
    for query in ["q=b", "q=a&include_inactive=true"] {
        let body = problem(
            &app,
            request(
                "GET",
                &format!("/api/v1/users?{query}&cursor={cursor}"),
                &Credential::Session(&tom),
                None,
                None,
            ),
            StatusCode::BAD_REQUEST,
            "cursor_mismatch",
        )
        .await;
        assert_eq!(body["errors"][0]["pointer"], "/cursor");
    }
    let second = directory_json(
        &t,
        &app,
        &tom,
        &format!("/api/v1/users?q=+%40A+&include_inactive=false&limit=50&cursor={cursor}"),
        "/api/v1/users",
    )
    .await;
    assert_eq!(second["items"][0]["handle"], "@amara");
    assert!(second["next_cursor"].is_null());
    for query in ["", "q=a"] {
        let base = if query.is_empty() {
            "limit=1".to_owned()
        } else {
            format!("{query}&limit=1")
        };
        let all = directory_json(
            &t,
            &app,
            &tom,
            &format!("/api/v1/users?{query}"),
            "/api/v1/users",
        )
        .await;
        let mut next = None;
        let mut seen = Vec::new();
        for _ in 0..10 {
            let path = match &next {
                Some(cursor) => format!("/api/v1/users?{base}&cursor={cursor}"),
                None => format!("/api/v1/users?{base}"),
            };
            let page = directory_json(&t, &app, &tom, &path, "/api/v1/users").await;
            seen.extend(directory_ids(&page));
            next = page["next_cursor"].as_str().map(str::to_owned);
            if next.is_none() {
                break;
            }
        }
        assert!(next.is_none(), "pagination terminates");
        assert_eq!(seen, directory_ids(&all));
        assert_eq!(seen.len(), seen.iter().collect::<BTreeSet<_>>().len());
    }
}

/// A NUL inside a decoded cursor is `400 invalid_query`, not the
/// `500` Postgres would cause, even when the cursor's query hash still matches.
#[tokio::test]
async fn a_cursor_whose_decoded_name_has_a_nul_is_invalid_query() {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let tom = browser(&t, &app, TOM).await;
    seed_person(&t, "@alba", "Alba Stone", Role::Member).await;
    seed_person(&t, "@amara", "Amara Vale", Role::Member).await;
    let first = directory_json(&t, &app, &tom, "/api/v1/users?q=a&limit=1", "/api/v1/users").await;
    let cursor = first["next_cursor"].as_str().unwrap();
    let mut payload: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(cursor).unwrap()).unwrap();
    payload["sort_name"] = json!("al\u{0}ba");
    let forged = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
    let body = problem(
        &app,
        request(
            "GET",
            &format!("/api/v1/users?q=a&limit=1&cursor={forged}"),
            &Credential::Session(&tom),
            None,
            None,
        ),
        StatusCode::BAD_REQUEST,
        "invalid_query",
    )
    .await;
    assert_eq!(body["errors"][0]["pointer"], "/cursor");
    spec(&t).check(
        "GET",
        "/api/v1/users",
        400,
        "application/problem+json",
        &body,
    );
}

#[tokio::test]
async fn directory_lookups_have_only_summary_fields_and_uniform_not_found_problems() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let tom = browser(&t, &app, TOM).await;
    let gia = seed_person(&t, "@gia", "Gia Stone", Role::Guest).await;
    let guest = guest_browser(&t, gia).await;
    let maya = directory_json(
        &t,
        &app,
        &tom,
        &format!("/api/v1/users/{}", MAYA.as_uuid()),
        "/api/v1/users/{id}",
    )
    .await;
    summary_fields(&maya);
    for handle in ["@maya", "%40maya", "@MAYA"] {
        let by_handle = directory_json(
            &t,
            &app,
            &tom,
            &format!("/api/v1/users/{handle}"),
            "/api/v1/users/{id}",
        )
        .await;
        summary_fields(&by_handle);
        assert_eq!(by_handle, maya);
    }
    let unknown = Uuid::now_v7();
    let mut missing = Vec::new();
    for (br, key) in [
        (&tom, "not-a-uuid".to_owned()),
        (&tom, unknown.to_string()),
        (&tom, "@bad!".to_owned()),
        (&tom, "@system".to_owned()),
        (&guest, TOM.as_uuid().to_string()),
    ] {
        let mut body = problem(
            &app,
            request(
                "GET",
                &format!("/api/v1/users/{key}"),
                &Credential::Session(br),
                None,
                None,
            ),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
        spec(&t).check(
            "GET",
            "/api/v1/users/{id}",
            404,
            "application/problem+json",
            &body,
        );
        let object = body.as_object_mut().unwrap();
        object.remove("instance");
        object.remove("request_id");
        missing.push(body);
    }
    assert!(missing.windows(2).all(|pair| pair[0] == pair[1]));
    let system = directory_json(
        &t,
        &app,
        &guest,
        &format!("/api/v1/users/{}", SYSTEM_USER_ID.as_uuid()),
        "/api/v1/users/{id}",
    )
    .await;
    summary_fields(&system);
    assert_eq!(system["display_name"], "Harness");
    assert_eq!(system["active"], true);
    let batch = directory_json(
        &t,
        &app,
        &tom,
        &format!(
            "/api/v1/users:batchGet?ids={},{unknown}&handles=@tom,tom,@maya",
            MAYA.as_uuid()
        ),
        "/api/v1/users:batchGet",
    )
    .await;
    assert_eq!(
        directory_ids(&batch),
        [MAYA.as_uuid().to_string(), TOM.as_uuid().to_string()]
    );
    assert_eq!(batch["items"][0], maya);
}

#[tokio::test]
async fn directory_batches_validate_keys_and_count_distinct_normalised_keys() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let tom = browser(&t, &app, TOM).await;
    let too_many = (0..101)
        .map(|_| Uuid::now_v7().to_string())
        .collect::<Vec<_>>()
        .join(",");
    let mixed_ids = (0..100)
        .map(|_| Uuid::now_v7().to_string())
        .collect::<Vec<_>>()
        .join(",");
    for (query, pointer) in [
        (String::new(), "/ids"),
        ("ids=".to_owned(), "/ids"),
        ("ids=not-a-uuid".to_owned(), "/ids"),
        (format!("ids={},", MAYA.as_uuid()), "/ids"),
        (format!("ids={too_many}"), "/ids"),
        (format!("ids={mixed_ids}&handles=tom"), "/handles"),
        ("handles=@bad!".to_owned(), "/handles"),
        ("handles=tom,,maya".to_owned(), "/handles"),
        ("handles=tom&handles=maya".to_owned(), "/handles"),
        (
            format!("ids={}&ids={}", MAYA.as_uuid(), TOM.as_uuid()),
            "/ids",
        ),
        ("unknown=tom".to_owned(), "/unknown"),
    ] {
        let body = problem(
            &app,
            request(
                "GET",
                &format!("/api/v1/users:batchGet?{query}"),
                &Credential::Session(&tom),
                None,
                None,
            ),
            StatusCode::BAD_REQUEST,
            "invalid_query",
        )
        .await;
        assert_eq!(body["errors"][0]["pointer"], pointer, "{query}: {body}");
    }
    let duplicates = ["@TOM", "tom"].repeat(60).join(",");
    let batch = directory_json(
        &t,
        &app,
        &tom,
        &format!("/api/v1/users:batchGet?handles={duplicates}"),
        "/api/v1/users:batchGet",
    )
    .await;
    assert_eq!(directory_ids(&batch), [TOM.as_uuid().to_string()]);
    let inactive = seed_person(&t, "@omar", "Omar Vale", Role::Member).await;
    sqlx::query("UPDATE identity.\"user\" SET status = 'suspended' WHERE id = $1")
        .bind(inactive.as_uuid())
        .execute(t.test.admin())
        .await
        .unwrap();
    let person = directory_json(&t, &app, &tom, "/api/v1/users/@omar", "/api/v1/users/{id}").await;
    summary_fields(&person);
    assert_eq!(person["active"], false);
    let batch = directory_json(
        &t,
        &app,
        &tom,
        "/api/v1/users:batchGet?handles=omar,@missing",
        "/api/v1/users:batchGet",
    )
    .await;
    assert_eq!(directory_ids(&batch), [inactive.as_uuid().to_string()]);
    assert_eq!(batch["items"][0], person);
}

#[tokio::test]
async fn directory_guests_see_only_themselves_and_shared_group_members() {
    let t = app_with(vec![]).await;
    support::load_fixture_people(&t).await;
    let gus = seed_person(&t, "@gus", "Gus Gray", Role::Guest).await;
    let ines = seed_person(&t, "@ines", "Ines Moreau", Role::Member).await;
    let group = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO identity.\"group\" (id, slug, name, source) VALUES ($1, 'g1', 'G1', 'local')",
    )
    .bind(group)
    .execute(t.test.admin())
    .await
    .unwrap();
    for user in [gus, ines, SYSTEM_USER_ID] {
        sqlx::query("INSERT INTO identity.group_member (group_id, user_id) VALUES ($1, $2)")
            .bind(group)
            .bind(user.as_uuid())
            .execute(t.test.admin())
            .await
            .unwrap();
    }
    let app = http_app(&t);
    let guest = guest_browser(&t, gus).await;
    let list = directory_json(&t, &app, &guest, "/api/v1/users", "/api/v1/users").await;
    assert_eq!(
        directory_ids(&list),
        [gus.as_uuid().to_string(), ines.as_uuid().to_string()]
    );
    let batch = directory_json(
        &t,
        &app,
        &guest,
        &format!(
            "/api/v1/users:batchGet?ids={},{},{}",
            TOM.as_uuid(),
            ines.as_uuid(),
            gus.as_uuid()
        ),
        "/api/v1/users:batchGet",
    )
    .await;
    assert_eq!(
        directory_ids(&batch),
        [ines.as_uuid().to_string(), gus.as_uuid().to_string()]
    );
}

#[tokio::test]
async fn directory_and_bootstrap_preserve_the_seeded_display_names() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let tom = browser(&t, &app, TOM).await;
    let bootstrap = json_of(
        &app,
        request(
            "GET",
            "/api/v1/bootstrap",
            &Credential::Session(&tom),
            None,
            None,
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(bootstrap["user"]["display_name"], "Tom Becker");
    let people = directory_json(
        &t,
        &app,
        &tom,
        "/api/v1/users:batchGet?handles=@maya,@tom",
        "/api/v1/users:batchGet",
    )
    .await;
    directory_ids(&people);
    assert_eq!(people["items"][0]["display_name"], "Maya Lind");
    assert_eq!(people["items"][1]["display_name"], "Tom Becker");
}

#[tokio::test]
async fn the_document_describes_every_platform_operation() {
    let t = app_with(vec![]).await;
    let doc = wrapt_app::http::document(&t.app).unwrap();
    let spec = Spec::new(&doc);
    let mut ids = spec.operation_ids();
    // the modules' operations have their own tests (the shell's: `tests/api_shell.rs`; Notes':
    // `tests/api_notes/`; the files service's: `tests/api_files.rs`; the Tasks module's:
    // `wrapt-tasks`' tests; Threads': `wrapt-threads`' tests; the console service's `threads_*`
    // operations: `tests/console.rs`; the Loops module's: `tests/api_loops.rs`; the integrations
    // service's: `tests/integrations_api.rs`; the CRM's: `tests/api_crm/`; Meetings': `tests/api_meetings.rs`; Web's: `tests/web_api.rs`; A/B Tests': `tests/api_ab.rs`; Campaigns': `tests/api_campaigns/`; the plugins service's: `tests/plugin_gating.rs`; the Directory's: `tests/directory/peek.rs` and `tests/directory/rest_merge.rs`)
    ids.retain(|id| {
        ![
            "ab_",
            "asks_",
            "health_",
            "integrations_",
            "privacy_",
            "crm_",
            "companies_",
            "deals_",
            "analytics_",
            "people_",
            "threads_",
            "admin_runners_",
            "admin_lima_runner_",
            "admin_runner_pairings_",
            "admin_runner_pairing_tokens_",
            "admin_runner_servers_",
            "runner_aws_",
            "runner_chart",
            "runner_install_",
            "admin_local_runner_",
            "loops_",
            "meetings_",
            "web_",
            "product_",
            "notes_",
            "boards_",
            "campaigns_",
            "outreach_",
            "files_",
            "comments_",
            "inbox_",
            "review_",
            "tasks_",
            "preferences_",
            "visits_",
            "onboarding_",
            "rum_",
            "views_",
            "revenue_",
            "projects_",
            "plugins_",
            "marketplaces_",
            "me_plugin_prefs_",
            "directory_",
        ]
        .iter()
        .any(|prefix| id.starts_with(prefix))
    });
    assert_eq!(
        ids,
        [
            "admin_agents_freeze",
            "admin_agents_unfreeze",
            "admin_ai_payer_get",
            "admin_ai_payer_set",
            "admin_audit_export",
            "admin_audit_get",
            "admin_audit_list",
            "admin_auth_providers_create",
            "admin_auth_providers_disable",
            "admin_auth_providers_enable",
            "admin_auth_providers_get",
            "admin_auth_providers_list",
            "admin_auth_providers_set_secret",
            "admin_auth_providers_test",
            "admin_auth_providers_update",
            "admin_consumers_list",
            "admin_consumers_replay",
            "admin_consumers_reset",
            "admin_consumers_unblock",
            "admin_dead_letters_list",
            "admin_dead_letters_retry",
            "admin_dead_letters_skip",
            "admin_demo_apply",
            "admin_demo_remove",
            "admin_demo_status",
            "admin_event_types_list",
            "admin_first_invite_get",
            "admin_grants_create",
            "admin_grants_list",
            "admin_grants_update",
            "admin_instance_checklist_get",
            "admin_instance_environment_get",
            "admin_instance_get",
            "admin_instance_preset_apply",
            "admin_instance_presets_list",
            "admin_instance_setup_complete",
            "admin_instance_step_complete",
            "admin_instance_step_dismiss",
            "admin_instance_step_reopen",
            "admin_instance_steps_list",
            "admin_invites_create",
            "admin_invites_list",
            "admin_invites_resend",
            "admin_invites_revoke",
            "admin_jobs_cancel",
            "admin_jobs_get",
            "admin_jobs_list",
            "admin_jobs_retry",
            "admin_mail_get",
            "admin_mail_test",
            "admin_mail_update",
            "admin_move_cancel",
            "admin_move_checks",
            "admin_move_digitalocean_choices",
            "admin_move_get",
            "admin_move_links",
            "admin_move_links_refresh",
            "admin_move_paired_machines",
            "admin_move_person_deactivate",
            "admin_move_provider_test",
            "admin_move_reconnect",
            "admin_move_reconnect_done",
            "admin_move_reconnect_test",
            "admin_move_retry",
            "admin_move_server_connect",
            "admin_move_server_create",
            "admin_move_server_destroy",
            "admin_move_server_get",
            "admin_move_server_release",
            "admin_move_server_setup_file",
            "admin_move_start",
            "admin_move_switch",
            "admin_move_target_await",
            "admin_move_target_await_get",
            "admin_move_target_connect",
            "admin_move_target_release",
            "admin_move_targets",
            "admin_move_thread_decide",
            "admin_onboarding_step_update",
            "admin_onboarding_steps_list",
            "admin_queues_list",
            "admin_queues_pause",
            "admin_queues_resume",
            "admin_search_kinds_list",
            "admin_search_reindex",
            "admin_seed_packs_apply",
            "admin_settings_get",
            "admin_settings_list",
            "admin_settings_update",
            "admin_signup_get",
            "admin_signup_requests_approve",
            "admin_signup_requests_deny",
            "admin_signup_requests_list",
            "admin_signup_update",
            "admin_users_list",
            "admin_users_password_reset_link",
            "admin_users_update",
            "admin_workflows_cancel",
            "admin_workflows_get",
            "admin_workflows_list",
            "auth_jwks",
            "bootstrap_get",
            "me_account_create",
            "me_get",
            "me_passkeys_list",
            "me_passkeys_remove",
            "me_passkeys_rename",
            "me_password_change",
            "me_password_get",
            "me_sessions_list",
            "me_sessions_revoke",
            "me_sign_in_methods_link",
            "me_sign_in_methods_list",
            "me_sign_in_methods_unlink",
            "me_tokens_create",
            "me_tokens_list",
            "me_tokens_revoke",
            "me_tokens_revoke_current",
            "me_update",
            "push_config_get",
            "push_config_update",
            "push_subscription_remove",
            "push_subscription_upsert",
            "refs_get",
            "refs_links",
            "refs_resolve",
            "search_query",
            "users_batch_get",
            "users_get",
            "users_list",
            "version_get",
        ]
    );
    let schemas = &spec.document()["components"]["schemas"];
    for name in [
        "Bootstrap",
        "Me",
        "UserView",
        "SessionSummary",
        "SessionList",
        "PatSummary",
        "PatList",
        "PatCreate",
        "CreatedPat",
        "AdminUser",
        "AdminUserPage",
        "AdminUserPatch",
        "AgentEpoch",
        "AgentFreezeRequest",
        "UserSummary",
        "UserSummaryPage",
        "UserSummaryList",
        "Role",
        "DataClass",
        "SignInMethod",
    ] {
        assert!(schemas.get(name).is_some(), "no schema {name}");
    }
    for (path, statuses) in [
        ("/api/v1/users", vec![400, 401]),
        ("/api/v1/users/{id}", vec![401, 404]),
        ("/api/v1/users:batchGet", vec![400, 401]),
    ] {
        for status in statuses {
            assert_eq!(
                spec.response_schema("GET", path, status, "application/problem+json")["$ref"],
                "#/components/schemas/Problem"
            );
        }
    }
}

#[tokio::test]
async fn nullable_members_are_required_and_optional_request_members_are_not() {
    let t = app_with(vec![]).await;
    let doc = wrapt_app::http::document(&t.app).unwrap();
    let spec = Spec::new(&doc);
    let schemas = &spec.document()["components"]["schemas"];
    let required = |name: &str| -> Vec<String> {
        schemas[name]["required"]
            .as_array()
            .unwrap_or_else(|| panic!("{name} has no required list"))
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect()
    };
    for (name, nullable) in [
        ("UserView", vec!["avatar_url"]),
        ("SessionSummary", vec!["ip", "user_agent"]),
        ("PatSummary", vec!["last_used_at"]),
        ("AdminUser", vec!["avatar_url", "last_login_at"]),
        ("AdminUserPage", vec!["next_cursor"]),
        ("UserSummary", vec!["avatar_url"]),
        ("UserSummaryPage", vec!["next_cursor"]),
        ("Telemetry", vec!["dsn"]),
    ] {
        let required = required(name);
        for member in nullable {
            assert!(required.contains(&member.to_owned()), "{name}.{member}");
        }
    }
    assert_eq!(required("PatCreate"), ["name"]);
    assert!(schemas["AdminUserPatch"].get("required").is_none());
    assert!(required("Bootstrap").contains(&"preferences".to_owned()));
}
