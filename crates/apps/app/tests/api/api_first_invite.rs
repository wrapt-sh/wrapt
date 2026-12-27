//! The first-invite checklist and its gate through the assembled app (OV5d, ADR-0125 section 7):
//! `GET /admin/first-invite`, and `POST /admin/invites` refused with `409
//! first_invite_checklist_incomplete` until every required item is green, only for the first
//! invite. The public origin of the app is configuration, so the https path runs on a configured
//! `https://wrapt.example`. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use support::{
    MAYA, TOM, TestApp, authenticate, body_json, build_on, config, grant_platform_roles, http_app,
    load_fixture_people, send, session_cookie, sign_in,
};
use wrapt_app::ProcessRole;
use wrapt_http::HttpApp;
use wrapt_identity::password::SessionRequest;
use wrapt_testkit::TestDb;

const PUBLIC: &str = "https://wrapt.example";
const CHECKLIST: &str = "/api/v1/admin/first-invite";
const INVITES: &str = "/api/v1/admin/invites";
const PROVIDERS: &str = "/api/v1/admin/auth-providers";
const GOOD: &str = "velvet-harbor-58-quartz";

/// A fresh local instance (password sign-in off, one local owner) whose public origin is
/// `origin`; `extra` adds configuration.
async fn world(origin: &str, extra: &[(&str, &str)]) -> (TestApp, HttpApp) {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let mut all = vec![("WRAPT__IDENTITY__PASSWORD__ENABLED", "false")];
    if origin != support::APP_ORIGIN {
        all.push(("WRAPT__IDENTITY__PUBLIC_ORIGIN", origin));
        all.push(("WRAPT__HTTP__APP_ORIGIN", origin));
    }
    all.extend_from_slice(extra);
    let cfg = config(&test, &all);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    let app = http_app(&t);
    (t, app)
}

struct Browser {
    cookie: String,
    csrf: String,
    origin: String,
}

/// The local owner (an admin) with its `local` session.
async fn owner(t: &TestApp, origin: &str) -> Browser {
    let made = t
        .app
        .platform
        .identity
        .instance()
        .create_local_owner(&SessionRequest {
            presented: None,
            ip: None,
            user_agent: None,
        })
        .await
        .unwrap();
    let session = made.session.expect("a local session");
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser {
        cookie,
        csrf,
        origin: origin.to_owned(),
    }
}

fn call(who: &Browser, method: &str, path: &str, body: Option<&Value>) -> Request<Body> {
    let b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, &who.cookie)
        .header(header::ORIGIN, &who.origin)
        .header("x-csrf-token", &who.csrf);
    match body {
        Some(json) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    }
}

/// Creates the owner's account; returns the new password session.
async fn create_account(t: &TestApp, app: &HttpApp, b: &Browser) -> Browser {
    let res = send(
        app,
        call(
            b,
            "POST",
            "/api/v1/me/account:create",
            Some(&json!({
                "email": "ada@wrapt.example",
                "display_name": "Ada Fictional",
                "password": GOOD,
            })),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let cookie = session_cookie(&res);
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser {
        cookie,
        csrf,
        origin: b.origin.clone(),
    }
}

async fn checklist(app: &HttpApp, b: &Browser) -> Value {
    let res = send(app, call(b, "GET", CHECKLIST, None), None).await;
    let status = res.status();
    let body = body_json(res).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn item<'a>(list: &'a Value, id: &str) -> &'a Value {
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == id)
        .unwrap_or_else(|| panic!("no item {id} in {list}"))
}

fn state(list: &Value, id: &str) -> String {
    item(list, id)["state"].as_str().unwrap().to_owned()
}

async fn invite(app: &HttpApp, b: &Browser, email: &str) -> (StatusCode, Value) {
    let res = send(
        app,
        call(
            b,
            "POST",
            INVITES,
            Some(&json!({"emails": [email], "role": "member", "send_email": false})),
        ),
        None,
    )
    .await;
    let status = res.status();
    (status, body_json(res).await)
}

/// The ids named by a refused invite, in order.
fn blockers(body: &Value) -> Vec<String> {
    body["items"]
        .as_array()
        .unwrap_or_else(|| panic!("no items in {body}"))
        .iter()
        .map(|i| i["id"].as_str().unwrap().to_owned())
        .collect()
}

/// An enabled shared runner profile nobody acknowledged (a solo instance may enable one).
async fn shared_runner(t: &TestApp, name: &str) {
    sqlx::query("INSERT INTO threads.runner_profile (name, kind, enabled, implicit, cross_thread, acknowledgement_missing, capabilities, backend_identity) VALUES ($1, 'docker', true, false, 'shared', false, $2, 'docker:daemon-1')")
        .bind(name)
        .bind(json!({"docker_in_thread": "privileged-vm", "egress": "host-guard", "isolation": "vm", "snapshots": true, "snapshot_kind": "copy", "console": "tunnel"}))
        .execute(t.test.admin())
        .await
        .unwrap();
}

async fn acknowledge(t: &TestApp, name: &str) {
    sqlx::query("UPDATE threads.runner_profile SET acknowledged_at = now() WHERE name = $1")
        .bind(name)
        .execute(t.test.admin())
        .await
        .unwrap();
}

/// The managed local runner as OV2 leaves it: a `host` profile named `managed-local` and the
/// `threads.local_runner` setting that owns it (a recorded service account).
async fn managed_local_runner(t: &TestApp) {
    sqlx::query("INSERT INTO threads.runner_profile (name, kind, enabled, implicit, cross_thread, acknowledgement_missing, capabilities, backend_identity) VALUES ('managed-local', 'host', true, false, 'shared', false, $1, 'host:local')")
        .bind(json!({"docker_in_thread": "privileged-vm", "egress": "host-guard", "isolation": "vm", "snapshots": true, "snapshot_kind": "copy", "console": "tunnel"}))
        .execute(t.test.admin())
        .await
        .unwrap();
    set_setting(
        t,
        "threads.local_runner",
        json!({"enabled": false, "stopping": false, "profile": "managed-local",
               "service_account_id": uuid::Uuid::now_v7()}),
    )
    .await;
}

async fn set_setting(t: &TestApp, key: &str, value: Value) {
    sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ($1, $2, 1, $3, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value")
        .bind(key)
        .bind(value)
        .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app.platform.settings.load().await.unwrap();
}

async fn choose_payer(t: &TestApp) {
    sqlx::query(
        "INSERT INTO threads.ai_payer (choice, chosen_at) VALUES ('company_account', now())",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
}

// ------------------------------------------------------------------------------ the gate

#[tokio::test]
async fn first_invite_refused_until_every_required_item_green() {
    let (t, app) = world(PUBLIC, &[]).await;
    let local = owner(&t, PUBLIC).await;
    shared_runner(&t, "shared-daemon").await;

    // Local mode keeps its own answer: the account comes first (the checklist names it).
    let (status, body) = invite(&app, &local, "new@wrapt.example").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "account_required");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM identity.invite")
            .fetch_one(t.test.admin())
            .await
            .unwrap(),
        0,
        "a refused invite writes nothing"
    );

    // 1 account (the account's password also turns sign-in on: items 1 and 3 clear together).
    let b = create_account(&t, &app, &local).await;
    let (status, body) = invite(&app, &b, "new@wrapt.example").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "first_invite_checklist_incomplete");
    // The runners row is a to-do, not a gate.
    assert_eq!(blockers(&body), ["ai"]);
    assert!(
        body["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["state"] == "attention" && i["detail"].is_string())
    );

    // 4 runners.
    acknowledge(&t, "shared-daemon").await;
    let (status, body) = invite(&app, &b, "new@wrapt.example").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(blockers(&body), ["ai"]);

    // 5 who pays.
    choose_payer(&t).await;
    let list = checklist(&app, &b).await;
    assert_eq!(list["ready"], true, "{list}");
    assert_eq!(list["phase"], "pending");
    let (status, body) = invite(&app, &b, "new@wrapt.example").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(checklist(&app, &b).await["phase"], "done");
}

#[tokio::test]
async fn no_runner_is_a_to_do_that_does_not_block_the_first_invite() {
    let (t, app) = world(PUBLIC, &[]).await;
    let local = owner(&t, PUBLIC).await;
    let b = create_account(&t, &app, &local).await;
    choose_payer(&t).await;

    let list = checklist(&app, &b).await;
    assert_eq!(state(&list, "runners"), "attention", "{list}");
    assert_eq!(item(&list, "runners")["required"], false);
    assert_eq!(
        item(&list, "runners")["detail"],
        "No default runner is chosen yet, so no thread can start."
    );
    assert_eq!(list["ready"], true, "{list}");
    let (status, body) = invite(&app, &b, "new@wrapt.example").await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn first_invite_refused_while_the_address_is_local() {
    let (t, app) = world(support::APP_ORIGIN, &[]).await;
    let local = owner(&t, support::APP_ORIGIN).await;
    let b = create_account(&t, &app, &local).await;
    choose_payer(&t).await;

    // Everything else is green; the loopback address alone blocks, and says what to do.
    let list = checklist(&app, &b).await;
    assert_eq!(state(&list, "address"), "blocked");
    assert_eq!(
        item(&list, "address")["detail"],
        "Move Wrapt to a server first"
    );
    assert_eq!(list["ready"], false);
    let (status, body) = invite(&app, &b, "new@wrapt.example").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(blockers(&body), ["address"]);
    assert_eq!(body["items"][0]["state"], "blocked");
}

#[tokio::test]
async fn address_item_never_green_on_loopback() {
    let (t, app) = world(support::APP_ORIGIN, &[]).await;
    let local = owner(&t, support::APP_ORIGIN).await;
    let list = checklist(&app, &local).await;
    let address = item(&list, "address");
    assert_eq!(address["state"], "blocked");
    assert_eq!(address["required"], true);
    // Move exists (ADR-0130 finding 3): the row opens Settings, Move Wrapt.
    assert_eq!(address["link"]["to"], "/settings/move");
    assert_eq!(address["link"]["disabled"], false);
    assert_eq!(
        address["link"]["note"],
        "Wrapt answers only on this computer or your home network. Move it to a server with a \
         public address; a free wrapt.sh name comes later."
    );
    assert_ne!(address["state"], "green");
}

#[tokio::test]
async fn invite_not_gated_after_first_invite() {
    let (t, app) = world(PUBLIC, &[]).await;
    let local = owner(&t, PUBLIC).await;
    let b = create_account(&t, &app, &local).await;
    choose_payer(&t).await;
    let (status, body) = invite(&app, &b, "one@wrapt.example").await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // An item turns red afterwards: the gate is gone, the checklist still reports.
    sqlx::query("DELETE FROM threads.ai_payer")
        .execute(t.test.admin())
        .await
        .unwrap();
    let list = checklist(&app, &b).await;
    assert_eq!(list["phase"], "done");
    assert_eq!(list["ready"], false);
    assert_eq!(state(&list, "ai"), "attention");
    let (status, body) = invite(&app, &b, "two@wrapt.example").await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

// ------------------------------------------------------------------------------ item states

#[tokio::test]
async fn item_states_reflect_configuration() {
    let (t, app) = world(PUBLIC, &[]).await;
    let local = owner(&t, PUBLIC).await;

    // account: local mode is attention, with the way to fix it.
    let list = checklist(&app, &local).await;
    assert_eq!(list["phase"], "pending");
    assert_eq!(state(&list, "account"), "attention");
    assert_eq!(item(&list, "account")["detail"], "Create your account");
    assert_eq!(state(&list, "address"), "green");
    assert_eq!(state(&list, "signin"), "attention");
    assert_eq!(state(&list, "ai"), "attention");
    for required in ["account", "address", "signin", "ai"] {
        assert_eq!(item(&list, required)["required"], true, "{required}");
    }
    assert_eq!(item(&list, "mail")["required"], false);
    assert_eq!(item(&list, "runners")["required"], false);

    // The account turns password sign-in on: both go green.
    let b = create_account(&t, &app, &local).await;
    let list = checklist(&app, &b).await;
    assert_eq!(state(&list, "account"), "green");
    assert_eq!(
        item(&list, "account")["detail"],
        "You are signed in as Ada Fictional (ada@wrapt.example)."
    );
    assert_eq!(state(&list, "signin"), "green");

    // runners: none is a to-do; the managed local runner is informational and never blocks.
    assert_eq!(state(&list, "runners"), "attention");
    managed_local_runner(&t).await;
    let list = checklist(&app, &b).await;
    assert_eq!(state(&list, "runners"), "attention", "{list}");
    let rows = item(&list, "runners")["runners"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], "managed-local");
    assert_eq!(rows[0]["kind_label"], "Managed local runner");
    assert_eq!(
        rows[0]["effect"],
        "stops taking threads once a second person is active"
    );

    // A solo-instance shared runner enabled without consent is attention; after consent, green.
    shared_runner(&t, "shared-daemon").await;
    let list = checklist(&app, &b).await;
    assert_eq!(state(&list, "runners"), "attention", "{list}");
    assert_eq!(item(&list, "runners")["missing"], json!(["shared-daemon"]));
    assert_eq!(
        item(&list, "runners")["detail"],
        "Two runners are set up. Check what changes when a second person becomes active."
    );
    assert_eq!(
        item(&list, "runners")["link"]["to"],
        "/admin/threads.runners"
    );
    let row = item(&list, "runners")["runners"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "shared-daemon")
        .unwrap()
        .clone();
    assert_eq!(row["acknowledged"], false);
    assert_eq!(row["kind_label"], "Shared daemon");
    assert_eq!(
        row["effect"],
        "needs your acknowledgement that every active person's threads run on it"
    );
    acknowledge(&t, "shared-daemon").await;
    let list = checklist(&app, &b).await;
    // Acknowledged, but still no default runner: a to-do that names nothing missing.
    assert_eq!(state(&list, "runners"), "attention", "{list}");
    assert_eq!(item(&list, "runners")["missing"], json!([]));

    // who pays: unset is attention, a choice is green and names the choice.
    assert_eq!(state(&list, "ai"), "attention");
    choose_payer(&t).await;
    let list = checklist(&app, &b).await;
    assert_eq!(state(&list, "ai"), "green");
    assert!(
        item(&list, "ai")["detail"]
            .as_str()
            .unwrap()
            .contains("Company account"),
        "{list}"
    );
    assert_eq!(list["ready"], true);
    // No raw ids reach the screen.
    let text = list.to_string();
    assert!(!text.contains(&b.csrf));
}

#[tokio::test]
async fn sign_in_needs_a_method_that_admits_an_invitee() {
    let (t, app) = world(PUBLIC, &[("WRAPT__IDENTITY__PASSKEY__ENABLED", "true")]).await;
    let local = owner(&t, PUBLIC).await;
    let b = create_account(&t, &app, &local).await;
    assert_eq!(state(&checklist(&app, &b).await, "signin"), "green");

    // Password off: nothing admits an invitee.
    sqlx::query("UPDATE identity.auth_provider SET enabled = false WHERE kind = 'password'")
        .execute(t.test.admin())
        .await
        .unwrap();
    let list = checklist(&app, &b).await;
    assert_eq!(state(&list, "signin"), "attention", "{list}");
    assert_eq!(item(&list, "signin")["link"]["to"], "/admin/signin");

    // Passkey only: a passkey needs an existing account, so it does not count.
    let res = send(
        &app,
        call(
            &b,
            "POST",
            PROVIDERS,
            Some(&json!({"slug": "passkey", "display_name": "Passkeys", "kind": "passkey"})),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    assert_eq!(state(&checklist(&app, &b).await, "signin"), "attention");

    // Magic link only: it never creates an account, so it does not count either.
    let list = body_json(send(&app, call(&b, "GET", PROVIDERS, None), None).await).await;
    let id = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["kind"] == "magic_link")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let res = send(
        &app,
        call(&b, "POST", &format!("{PROVIDERS}/{id}:enable"), None),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(state(&checklist(&app, &b).await, "signin"), "attention");

    // The password back on: green.
    sqlx::query("UPDATE identity.auth_provider SET enabled = true WHERE kind = 'password'")
        .execute(t.test.admin())
        .await
        .unwrap();
    assert_eq!(state(&checklist(&app, &b).await, "signin"), "green");
}

#[tokio::test]
async fn mail_is_optional_and_never_blocks() {
    let (t, app) = world(PUBLIC, &[("WRAPT__MAIL__TRANSPORT", "disabled")]).await;
    let local = owner(&t, PUBLIC).await;
    let list = checklist(&app, &local).await;
    let mail = item(&list, "mail");
    assert_eq!(mail["state"], "off");
    assert_eq!(mail["required"], false);
    assert!(mail["detail"].as_str().unwrap().contains("copy"), "{mail}");

    // Mail on (the development transport): green, and still not required.
    let (t, app) = world(PUBLIC, &[]).await;
    let local = owner(&t, PUBLIC).await;
    let list = checklist(&app, &local).await;
    assert_eq!(state(&list, "mail"), "green");
    assert_eq!(item(&list, "mail")["required"], false);
}

// ------------------------------------------------------------------------------ authorization

#[tokio::test]
async fn checklist_is_admin_only() {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, &[]);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    let app = http_app(&t);

    let res = send(
        &app,
        Request::builder()
            .method("GET")
            .uri(CHECKLIST)
            .body(Body::empty())
            .unwrap(),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    let cookie = sign_in(&app, TOM).await;
    let csrf = authenticate(&t, &cookie).await.csrf_token.unwrap();
    let member = Browser {
        cookie,
        csrf,
        origin: support::APP_ORIGIN.to_owned(),
    };
    let res = send(&app, call(&member, "GET", CHECKLIST, None), None).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    let cookie = sign_in(&app, MAYA).await;
    let csrf = authenticate(&t, &cookie).await.csrf_token.unwrap();
    let admin = Browser {
        cookie,
        csrf,
        origin: support::APP_ORIGIN.to_owned(),
    };
    // With several people the instance is not pending: the checklist is informational.
    let list = checklist(&app, &admin).await;
    assert_eq!(list["phase"], "done");
}

#[tokio::test]
async fn an_unmanaged_profile_named_managed_local_needs_acknowledgement() {
    let (t, app) = world(PUBLIC, &[]).await;
    let local = owner(&t, PUBLIC).await;
    let b = create_account(&t, &app, &local).await;
    // An ordinary Docker profile that merely carries the managed runner's name.
    shared_runner(&t, "managed-local").await;
    let list = checklist(&app, &b).await;
    assert_eq!(state(&list, "runners"), "attention", "{list}");
    assert_eq!(item(&list, "runners")["missing"], json!(["managed-local"]));
    let effect = item(&list, "runners")["runners"][0]["effect"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!effect.contains("stops taking threads"), "{effect}");
    assert!(effect.contains("needs your acknowledgement"), "{effect}");
    acknowledge(&t, "managed-local").await;
    let list = checklist(&app, &b).await;
    assert_eq!(item(&list, "runners")["missing"], json!([]), "{list}");
}

#[tokio::test]
async fn the_checklist_and_the_gate_survive_threads_being_off() {
    let (t, app) = world(PUBLIC, &[]).await;
    let local = owner(&t, PUBLIC).await;
    let b = create_account(&t, &app, &local).await;
    set_setting(
        &t,
        "threads.enabled",
        json!({"all": false, "groups": [], "users": [], "percentage": 0}),
    )
    .await;

    let list = checklist(&app, &b).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 6, "{list}");
    assert_eq!(state(&list, "runners"), "green", "{list}");
    assert_eq!(
        item(&list, "runners")["detail"],
        "Threads is off; no runner is in use."
    );
    // Nothing stored: who pays stays required and not green.
    assert_eq!(state(&list, "ai"), "attention", "{list}");
    assert_eq!(item(&list, "ai")["required"], true);
    let (status, body) = invite(&app, &b, "new@wrapt.example").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "first_invite_checklist_incomplete");
    assert_eq!(blockers(&body), ["ai"]);

    // A stored choice reads as stored even while Threads is off.
    choose_payer(&t).await;
    let list = checklist(&app, &b).await;
    assert_eq!(state(&list, "ai"), "green", "{list}");
    assert!(
        item(&list, "ai")["detail"]
            .as_str()
            .unwrap()
            .contains("Company account"),
        "{list}"
    );
}
