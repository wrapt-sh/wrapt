//! The admin invite endpoints through the assembled app (OB1 Task 6, ADR-0109): every shape of
//! plan section 3.1 against the OpenAPI document, admin-only and step-up rules, the inline email
//! (sent, failed, not requested, mail disabled), the token shown once and stored nowhere, and
//! `AdminUser.onboarding`. Plus the dev-stack safety checks of Task 7. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use futures_core::future::BoxFuture;
use serde_json::{Value, json};
use support::spec::Spec;
use support::{
    MAYA, TOM, TestApp, app_pool, authenticate, body_json, config, get_with, grant_platform_roles,
    header_of, http_app, load_fixture_people, pending_user, send, sign_in,
};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_core::id::UserId;
use wrapt_http::HttpApp;
use wrapt_mail::{OutgoingEmail, Transport, TransportError, TransportReceipt};
use wrapt_mail_api::codes;
use wrapt_testkit::TestDb;

const INVITES: &str = "/api/v1/admin/invites";

struct Browser {
    cookie: String,
    csrf: String,
}

async fn browser(t: &TestApp, app: &HttpApp, user: UserId) -> Browser {
    let cookie = sign_in(app, user).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

/// A transport that remembers every message and can be told to fail.
#[derive(Default)]
struct Capture {
    sent: Mutex<Vec<(String, String, String)>>,
    fail: AtomicBool,
}

impl Transport for Capture {
    fn send<'a>(
        &'a self,
        email: &'a OutgoingEmail,
    ) -> BoxFuture<'a, Result<TransportReceipt, TransportError>> {
        if self.fail.load(Ordering::SeqCst) {
            return Box::pin(std::future::ready(Err(TransportError::Permanent {
                code: codes::CONNECTION,
                smtp_status: None,
            })));
        }
        self.sent.lock().unwrap().push((
            "to".to_owned(),
            email.subject.clone(),
            email.text.clone(),
        ));
        Box::pin(std::future::ready(Ok(TransportReceipt {
            provider_message_id: None,
        })))
    }
}

/// The dev-configured app (mail enabled, `wrapt.example` a Workspace domain) with `transport`
/// as its mail transport, or with mail disabled when `mail_enabled` is false.
async fn world(transport: Arc<Capture>, mail_enabled: bool) -> (TestApp, HttpApp) {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    // The development configuration now turns password sign-in on, which moves an invite link to
    // the server's accept page; these tests assert the SPA link, so password sign-in is off.
    let settings: &[(&str, &str)] = if mail_enabled {
        &[("WRAPT__IDENTITY__PASSWORD__ENABLED", "false")]
    } else {
        &[
            ("WRAPT__MAIL__TRANSPORT", "disabled"),
            ("WRAPT__IDENTITY__PASSWORD__ENABLED", "false"),
        ]
    };
    let cfg = config(&test, settings);
    let clock = wrapt_testkit::manual_clock();
    let dyn_clock: Arc<dyn wrapt_core::time::Clock> = clock.clone();
    let transport: Option<Arc<dyn Transport>> = mail_enabled.then_some(transport as _);
    let app = Box::pin(build_with(
        cfg,
        ProcessRole::Server,
        Overrides {
            db: Some(app_pool(&test).await),
            clock: Some(dyn_clock),
            mail_transport: transport,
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
    key: Option<&str>,
) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, &who.cookie)
        .header(header::ORIGIN, support::APP_ORIGIN)
        .header("x-csrf-token", &who.csrf);
    if let Some(key) = key {
        b = b.header("idempotency-key", key);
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

async fn ok(app: &HttpApp, r: Request<Body>) -> Value {
    let res = send(app, r, None).await;
    let status = res.status();
    let body = body_json(res).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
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

async fn create(app: &HttpApp, who: &Browser, body: &Value) -> Value {
    ok(app, req(who, "POST", INVITES, Some(body), None)).await
}

fn secret_of(link: &str) -> &str {
    link.split_once('#')
        .unwrap()
        .1
        .strip_prefix("hrn_inv_")
        .unwrap()
}

// ------------------------------------------------------------------------------ create

#[tokio::test]
async fn create_answers_every_outcome_shape_and_sends_the_email_inline() {
    let transport = Arc::new(Capture::default());
    let (t, app) = world(transport.clone(), true).await;
    let doc = spec(&t);
    let maya = browser(&t, &app, MAYA).await;

    let body = json!({"emails": [
        "Lena.Brandt@Wrapt.example",
        "tom@wrapt.example",
        "not-an-email",
        "someone@elsewhere.example",
        "lena.brandt@wrapt.example"
    ], "role": "member"});
    let res = create(&app, &maya, &body).await;
    doc.check("POST", INVITES, 200, "application/json", &res);
    assert_eq!(res["email_enabled"], true);
    let results = res["results"].as_array().unwrap();
    let outcomes: Vec<_> = results
        .iter()
        .map(|r| r["outcome"].as_str().unwrap())
        .collect();
    assert_eq!(
        outcomes,
        [
            "invited",
            "already_a_user",
            "invalid_email",
            "invalid_domain",
            "invite_pending"
        ]
    );
    let invited = &results[0];
    assert_eq!(invited["email"], "lena.brandt@wrapt.example");
    assert_eq!(invited["email_status"], "sent");
    let link = invited["link"].as_str().unwrap();
    assert!(
        link.starts_with("http://localhost:5173/invite#hrn_inv_"),
        "{link}"
    );
    let invite = &invited["invite"];
    assert_eq!(invite["state"], "pending");
    assert_eq!(invite["role"], "member");
    assert_eq!(invite["delivery"], "email");
    assert_eq!(invite["invited_by"]["name"], "Maya Lind");
    assert_eq!(invite["invited_by"]["id"], MAYA.as_uuid().to_string());
    assert!(invite["redeemed_user"].is_null() && invite["revoke_reason"].is_null());
    // Only an invited address has an invite, a link and an email status.
    for other in &results[1..] {
        for key in ["invite", "link", "email_status"] {
            assert!(other.get(key).is_none(), "{other}");
        }
    }

    // The email names the inviter and the role, carries the link and no tracking.
    let sent = transport.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    let (_, subject, text) = &sent[0];
    assert!(subject.contains("Maya Lind"), "{subject}");
    assert!(
        text.contains("Maya Lind") && text.contains("member"),
        "{text}"
    );
    assert!(text.contains(link), "{text}");
    assert!(!text.contains("utm_") && !text.contains("pixel"), "{text}");
}

#[tokio::test]
async fn a_failed_email_never_loses_the_link_and_send_email_false_is_not_requested() {
    let transport = Arc::new(Capture::default());
    let (t, app) = world(transport.clone(), true).await;
    let maya = browser(&t, &app, MAYA).await;

    transport.fail.store(true, Ordering::SeqCst);
    let res = create(
        &app,
        &maya,
        &json!({"emails": ["a.one@wrapt.example"], "role": "member"}),
    )
    .await;
    let first = &res["results"][0];
    assert_eq!(first["outcome"], "invited");
    assert_eq!(first["email_status"], "failed");
    assert!(first["link"].as_str().unwrap().contains("#hrn_inv_"));

    transport.fail.store(false, Ordering::SeqCst);
    let res = create(
        &app,
        &maya,
        &json!({"emails": ["b.two@wrapt.example"], "role": "guest", "send_email": false}),
    )
    .await;
    let second = &res["results"][0];
    assert_eq!(second["email_status"], "not_requested");
    assert_eq!(second["invite"]["delivery"], "link");
    assert!(transport.sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn with_mail_disabled_nothing_is_sent_and_the_link_is_the_delivery() {
    let transport = Arc::new(Capture::default());
    let (t, app) = world(transport.clone(), false).await;
    let maya = browser(&t, &app, MAYA).await;
    let res = create(
        &app,
        &maya,
        &json!({"emails": ["c.three@wrapt.example"], "role": "member"}),
    )
    .await;
    assert_eq!(res["email_enabled"], false);
    let r = &res["results"][0];
    assert_eq!(r["email_status"], "not_requested");
    assert_eq!(r["invite"]["delivery"], "link");
    assert!(r["link"].as_str().unwrap().contains("#hrn_inv_"));
    assert!(transport.sent.lock().unwrap().is_empty());
    let page = ok(&app, req(&maya, "GET", INVITES, None, None)).await;
    assert_eq!(page["email_enabled"], false);
}

#[tokio::test]
async fn create_validates_the_batch_and_the_body() {
    let (t, app) = world(Arc::new(Capture::default()), true).await;
    let maya = browser(&t, &app, MAYA).await;
    let many: Vec<String> = (0..51).map(|i| format!("p{i}@wrapt.example")).collect();
    for body in [
        json!({"emails": [], "role": "member"}),
        json!({"emails": many, "role": "member"}),
    ] {
        problem(
            &app,
            req(&maya, "POST", INVITES, Some(&body), None),
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_failed",
        )
        .await;
    }
    let res = send(
        &app,
        req(
            &maya,
            "POST",
            INVITES,
            Some(&json!({"emails": ["x@wrapt.example"], "role": "owner"})),
            None,
        ),
        None,
    )
    .await;
    assert!(res.status().is_client_error());
}

// ------------------------------------------------------------------------------ authorization

#[tokio::test]
async fn a_member_gets_forbidden_and_an_admin_invite_needs_the_step_up() {
    let (t, app) = world(Arc::new(Capture::default()), true).await;
    let tom = browser(&t, &app, TOM).await;
    let maya = browser(&t, &app, MAYA).await;
    let created = create(
        &app,
        &maya,
        &json!({"emails": ["d.four@wrapt.example"], "role": "admin"}),
    )
    .await;
    let id = created["results"][0]["invite"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let body = json!({"emails": ["e.five@wrapt.example"], "role": "member"});
    for r in [
        req(&tom, "POST", INVITES, Some(&body), None),
        req(&tom, "GET", INVITES, None, None),
        req(&tom, "POST", &format!("{INVITES}/{id}:resend"), None, None),
        req(&tom, "POST", &format!("{INVITES}/{id}:revoke"), None, None),
    ] {
        problem(&app, r, StatusCode::FORBIDDEN, "forbidden").await;
    }

    // Sixteen minutes on, an admin invite (create or resend) needs a fresh sign-in; a member
    // invite does not.
    t.clock.advance(jiff::SignedDuration::from_secs(16 * 60));
    problem(
        &app,
        req(
            &maya,
            "POST",
            INVITES,
            Some(&json!({"emails": ["f.six@wrapt.example"], "role": "admin"})),
            None,
        ),
        StatusCode::FORBIDDEN,
        "step_up_required",
    )
    .await;
    problem(
        &app,
        req(&maya, "POST", &format!("{INVITES}/{id}:resend"), None, None),
        StatusCode::FORBIDDEN,
        "step_up_required",
    )
    .await;
    let res = create(
        &app,
        &maya,
        &json!({"emails": ["g.seven@wrapt.example"], "role": "member"}),
    )
    .await;
    assert_eq!(res["results"][0]["outcome"], "invited");
}

// ------------------------------------------------------------------------------ list, resend, revoke

#[tokio::test]
async fn list_filters_pages_and_never_shows_a_link() {
    let (t, app) = world(Arc::new(Capture::default()), true).await;
    let doc = spec(&t);
    let maya = browser(&t, &app, MAYA).await;
    for n in ["h.a", "h.b", "h.c"] {
        create(
            &app,
            &maya,
            &json!({"emails": [format!("{n}@wrapt.example")], "role": "member"}),
        )
        .await;
        t.clock.advance(jiff::SignedDuration::from_secs(1));
    }
    let page = ok(
        &app,
        req(&maya, "GET", &format!("{INVITES}?limit=2"), None, None),
    )
    .await;
    doc.check("GET", INVITES, 200, "application/json", &page);
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["email"], "h.c@wrapt.example", "newest first");
    let cursor = page["next_cursor"].as_str().unwrap();
    let rest = ok(
        &app,
        req(
            &maya,
            "GET",
            &format!("{INVITES}?limit=2&cursor={cursor}"),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(rest["items"].as_array().unwrap().len(), 1);
    assert!(rest["next_cursor"].is_null());
    assert_eq!(page["email_enabled"], true);
    let text = page.to_string() + &rest.to_string();
    assert!(
        !text.contains("hrn_inv_") && !text.contains("\"link\""),
        "{text}"
    );

    let none = ok(
        &app,
        req(
            &maya,
            "GET",
            &format!("{INVITES}?state=redeemed"),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(none["items"], json!([]));
    let pending = ok(
        &app,
        req(
            &maya,
            "GET",
            &format!("{INVITES}?state=pending"),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(pending["items"].as_array().unwrap().len(), 3);

    for bad in ["limit=0", "limit=101", "state=nope", "colour=red"] {
        problem(
            &app,
            req(&maya, "GET", &format!("{INVITES}?{bad}"), None, None),
            StatusCode::BAD_REQUEST,
            "invalid_query",
        )
        .await;
    }
}

#[tokio::test]
async fn resend_replaces_the_invite_and_revoke_closes_it() {
    let transport = Arc::new(Capture::default());
    let (t, app) = world(transport.clone(), true).await;
    let doc = spec(&t);
    let maya = browser(&t, &app, MAYA).await;
    let created = create(
        &app,
        &maya,
        &json!({"emails": ["i.nine@wrapt.example"], "role": "member", "send_email": false}),
    )
    .await;
    let old = created["results"][0]["invite"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let old_link = created["results"][0]["link"].as_str().unwrap().to_owned();

    // Resend with the default (email sent) and without a body at all.
    let path = format!("{INVITES}/{old}:resend");
    let resent = ok(&app, req(&maya, "POST", &path, None, None)).await;
    doc.check(
        "POST",
        "/api/v1/admin/invites/{id}:resend",
        200,
        "application/json",
        &resent,
    );
    let new_id = resent["invite"]["id"].as_str().unwrap().to_owned();
    assert_ne!(new_id, old);
    assert_eq!(resent["invite"]["state"], "pending");
    assert_eq!(resent["email_status"], "sent");
    let link = resent["link"].as_str().unwrap();
    assert_ne!(link, old_link);
    assert_eq!(transport.sent.lock().unwrap().len(), 1);

    // The old row is revoked with reason `resent`; resending it again is a conflict.
    let all = ok(
        &app,
        req(
            &maya,
            "GET",
            &format!("{INVITES}?state=revoked"),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(all["items"][0]["id"], old);
    assert_eq!(all["items"][0]["revoke_reason"], "resent");
    problem(
        &app,
        req(&maya, "POST", &path, None, None),
        StatusCode::CONFLICT,
        "conflict",
    )
    .await;

    // send_email false on the second resend.
    let body = json!({"send_email": false});
    let again = ok(
        &app,
        req(
            &maya,
            "POST",
            &format!("{INVITES}/{new_id}:resend"),
            Some(&body),
            None,
        ),
    )
    .await;
    assert_eq!(again["email_status"], "not_requested");
    let newest = again["invite"]["id"].as_str().unwrap().to_owned();

    // Revoke: 200 InviteView; again is a conflict; an unknown id is 404.
    let revoke = format!("{INVITES}/{newest}:revoke");
    let revoked = ok(&app, req(&maya, "POST", &revoke, None, None)).await;
    doc.check(
        "POST",
        "/api/v1/admin/invites/{id}:revoke",
        200,
        "application/json",
        &revoked,
    );
    assert_eq!(revoked["state"], "revoked");
    assert_eq!(revoked["revoke_reason"], "revoked");
    problem(
        &app,
        req(&maya, "POST", &revoke, None, None),
        StatusCode::CONFLICT,
        "conflict",
    )
    .await;
    problem(
        &app,
        req(
            &maya,
            "POST",
            &format!("{INVITES}/{}:revoke", uuid::Uuid::now_v7()),
            None,
            None,
        ),
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;
}

// ------------------------------------------------------------------------------ the token

#[tokio::test]
async fn a_keyed_retry_and_every_table_never_hold_the_token_or_the_link() {
    let transport = Arc::new(Capture::default());
    let (t, app) = world(transport.clone(), true).await;
    let maya = browser(&t, &app, MAYA).await;
    let body = json!({"emails": ["j.ten@wrapt.example"], "role": "member"});
    let first = ok(
        &app,
        req(&maya, "POST", INVITES, Some(&body), Some("invite-key-1")),
    )
    .await;
    let link = first["results"][0]["link"].as_str().unwrap().to_owned();
    let secret = secret_of(&link).to_owned();
    let id = first["results"][0]["invite"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // The stored outcome has the status and no body; a retry is a conflict without the token.
    let stored: Vec<(i64, Value)> =
        sqlx::query_as("SELECT status, response FROM api.idempotency WHERE key = 'invite-key-1'")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].0, 200);
    assert_eq!(stored[0].1["omitted"], true, "{}", stored[0].1);
    let retry = send(
        &app,
        req(&maya, "POST", INVITES, Some(&body), Some("invite-key-1")),
        None,
    )
    .await;
    assert_eq!(retry.status(), StatusCode::CONFLICT);
    assert!(!body_json(retry).await.to_string().contains(&secret));

    // The same for a keyed resend.
    let resent = ok(
        &app,
        req(
            &maya,
            "POST",
            &format!("{INVITES}/{id}:resend"),
            None,
            Some("resend-key-1"),
        ),
    )
    .await;
    let link2 = resent["link"].as_str().unwrap().to_owned();
    let secret2 = secret_of(&link2).to_owned();
    let retry = send(
        &app,
        req(
            &maya,
            "POST",
            &format!("{INVITES}/{id}:resend"),
            None,
            Some("resend-key-1"),
        ),
        None,
    )
    .await;
    assert_eq!(retry.status(), StatusCode::CONFLICT);
    assert!(!body_json(retry).await.to_string().contains(&secret2));

    // Revoke and list leave no trace either.
    let list = ok(&app, req(&maya, "GET", INVITES, None, None)).await;
    assert!(!list.to_string().contains(&secret));

    // Every row of the idempotency, identity, events and audit tables (the audit rows and
    // domain events the invite service writes) is free of both secrets and both links.
    let tables: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_schema::text, table_name::text FROM information_schema.tables \
         WHERE table_schema IN ('api', 'identity', 'events', 'audit') AND table_type = 'BASE TABLE'",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    assert!(tables.iter().any(|(s, n)| s == "identity" && n == "invite"));
    assert!(tables.iter().any(|(s, n)| s == "api" && n == "idempotency"));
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
            for needle in [&secret, &secret2, &link, &link2] {
                assert!(
                    !row.contains(needle.as_str()),
                    "{schema}.{table} holds a secret: {row}"
                );
            }
        }
    }
    assert!(scanned > 4);
    // The one place the link exists besides the response is the email.
    assert_eq!(transport.sent.lock().unwrap().len(), 2);
}

// ------------------------------------------------------------------------------ AdminUser

#[tokio::test]
async fn admin_users_carry_the_onboarding_block_and_the_inviter() {
    let (t, app) = world(Arc::new(Capture::default()), true).await;
    let doc = spec(&t);
    let maya = browser(&t, &app, MAYA).await;
    pending_user(&t, TOM).await;
    sqlx::query("UPDATE identity.\"user\" SET invited_by = $2 WHERE id = $1")
        .bind(TOM.as_uuid())
        .bind(MAYA.as_uuid())
        .execute(t.test.admin())
        .await
        .unwrap();

    let list = ok(&app, req(&maya, "GET", "/api/v1/admin/users", None, None)).await;
    doc.check("GET", "/api/v1/admin/users", 200, "application/json", &list);
    let by = |email: &str| -> Value {
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["email"] == email)
            .cloned()
            .unwrap()
    };
    let maya_row = by("maya@wrapt.example");
    assert_eq!(maya_row["onboarding"]["state"], "done");
    assert!(maya_row["onboarding"]["onboarded_at"].is_string());
    assert!(maya_row["onboarding"]["steps_done"].is_null());
    assert!(maya_row["onboarding"]["steps_total"].is_null());
    assert_eq!(maya_row["onboarding"]["needs_attention"], false);
    assert!(maya_row["invited_by"].is_null());

    let tom_row = by("tom@wrapt.example");
    assert_eq!(tom_row["onboarding"]["state"], "pending");
    assert!(tom_row["onboarding"]["onboarded_at"].is_null());
    assert_eq!(tom_row["onboarding"]["steps_done"], 0);
    assert_eq!(tom_row["onboarding"]["steps_total"], 0);
    assert_eq!(tom_row["onboarding"]["needs_attention"], false);
    assert_eq!(
        tom_row["invited_by"],
        json!({"id": MAYA.as_uuid().to_string(), "name": "Maya Lind"})
    );

    // A guest never sees the checklist.
    sqlx::query("UPDATE identity.\"user\" SET role = 'guest' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app.platform.identity.evict_cached_user(TOM);
    let list = ok(&app, req(&maya, "GET", "/api/v1/admin/users", None, None)).await;
    let tom_row = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["email"] == "tom@wrapt.example")
        .unwrap();
    assert_eq!(tom_row["onboarding"]["state"], "not_required");
    assert!(tom_row["onboarding"]["steps_done"].is_null());
    assert!(tom_row["onboarding"]["steps_total"].is_null());

    // The role update answers the same shape.
    let patch = json!({"role": "member"});
    let bytes = serde_json::to_vec(&patch).unwrap();
    let updated = ok(
        &app,
        Request::builder()
            .method("PATCH")
            .uri(format!("/api/v1/admin/users/{}", TOM.as_uuid()))
            .header(header::COOKIE, &maya.cookie)
            .header(header::ORIGIN, support::APP_ORIGIN)
            .header("x-csrf-token", &maya.csrf)
            .header(header::CONTENT_TYPE, "application/merge-patch+json")
            .header(header::CONTENT_LENGTH, bytes.len())
            .body(Body::from(bytes))
            .unwrap(),
    )
    .await;
    doc.check(
        "PATCH",
        "/api/v1/admin/users/{id}",
        200,
        "application/json",
        &updated,
    );
    assert_eq!(updated["onboarding"]["state"], "pending");
}

// ------------------------------------------------------------------------------ Task 7

/// The dev sign-in seeds, a bootstrap admin and a user row that existed before the migration are
/// onboarded: they are not gated, and the first-run gate lets them through.
#[tokio::test]
async fn dev_seeds_bootstrap_admins_and_pre_migration_users_are_onboarded_and_pass_the_gate() {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = support::config_with_bootstrap_admins(&test, &["maya@wrapt.example"]);
    let t = support::build_on(test, cfg, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    let app = http_app(&t);

    // A row written the way the old code wrote it: no `onboarded_at` in the insert, then the
    // migration's backfill statement (the only thing that sets it for existing people).
    let old = UserId::from_uuid(uuid::Uuid::now_v7());
    sqlx::query(
        "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at) \
         VALUES ($1, 'old.timer@wrapt.example', '@oldtimer', 'Old Timer', 'member', 'active', now(), now())",
    )
    .bind(old.as_uuid())
    .execute(t.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE identity.\"user\" SET onboarded_at = now() WHERE onboarded_at IS NULL")
        .execute(t.test.admin())
        .await
        .unwrap();

    for (user, name) in [(MAYA, "Maya Lind"), (TOM, "Tom Becker"), (old, "Old Timer")] {
        // The dev sign-in serves the seeds only: sessions come from identity directly.
        let started = t
            .app
            .platform
            .identity
            .start_session(wrapt_identity::StartSession::new(
                user,
                wrapt_identity::SignInMethod::Dev,
            ))
            .await
            .unwrap();
        let b = Browser {
            cookie: started.set_cookie.split(';').next().unwrap().to_owned(),
            csrf: started.info.csrf_token,
        };
        let me = ok(&app, get_with("/api/v1/me", &b.cookie)).await;
        assert_eq!(me["user"]["display_name"], name);
        assert_eq!(me["onboarding"]["state"], "done", "{name}: {me}");
        // Not refused by the gate on an ordinary operation.
        let res = send(&app, get_with("/api/v1/me/tokens", &b.cookie), None).await;
        assert_eq!(res.status(), StatusCode::OK, "{name}");
    }
    let nulls: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM identity.\"user\" WHERE onboarded_at IS NULL AND NOT is_system",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(nulls, 0);
}
