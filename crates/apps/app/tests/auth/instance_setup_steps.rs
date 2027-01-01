//! OS6c C4 and B4(d): the instance setup steps through the assembled app. Admin-only and step-up
//! behaviour, the runner step against the real Threads runner admin (plan D15), the preset
//! closure against the real plugin service (plan D14), and a minimal-configuration instance (all
//! optional plugins installed, no mail, no runner, no provider) that completes setup through the
//! HTTP API. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use support::integrations::Api;
use support::{
    APP_ORIGIN, TestApp, app_with, authenticate, body_json, http_app, send, session_cookie,
};
use wrapt_app::cli::setup_notice;
use wrapt_http::HttpApp;
use wrapt_plugins_api::PluginsService;

const INSTANCE: &str = "/api/v1/admin/instance";
const STEPS: &str = "/api/v1/admin/instance/steps";
const CHECKLIST: &str = "/api/v1/admin/instance/checklist";
const PRESETS: &str = "/api/v1/admin/instance/presets";
const ENVIRONMENT: &str = "/api/v1/admin/instance/environment";
const COMPLETE: &str = "/api/v1/admin/instance/setup:complete";
const RUNNERS: &str = "/api/v1/admin/runners";
/// The plugins every preset turns on (ADR-0130 section 2).
const BASIC: [&str; 3] = ["tasks", "notes", "boards"];
const SET_DEFAULT: &str = "/api/v1/admin/runners:setDefault";

const PASSWORD: &str = "plum-orbit-7q-lantern";

fn step<'a>(list: &'a Value, id: &str) -> &'a Value {
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap_or_else(|| panic!("no step {id} in {list}"))
}

fn step_ids(list: &Value) -> Vec<&str> {
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect()
}

// ------------------------------------------------------------------ admin only, step-up

#[tokio::test]
async fn the_endpoints_are_admin_only_and_changes_need_a_fresh_sign_in() {
    let api = Api::new(&[]).await;
    let spec = [
        ("GET", INSTANCE),
        ("GET", STEPS),
        ("GET", CHECKLIST),
        ("GET", PRESETS),
        ("GET", ENVIRONMENT),
    ];
    for (verb, uri) in spec {
        let (status, _, _) = api.call(Some(&api.tom), verb, uri, None).await;
        assert_eq!(status, 404, "{verb} {uri}: a member sees nothing");
        api.check(Some(&api.maya), verb, uri, uri, None, 200).await;
    }
    let writes = [
        format!("{STEPS}/instance:dismiss"),
        format!("{STEPS}/instance:complete"),
        format!("{STEPS}/instance:reopen"),
        format!("{PRESETS}/personal:apply"),
        COMPLETE.to_owned(),
    ];
    for uri in &writes {
        let (status, _, body) = api
            .call(Some(&api.tom), "POST", uri, Some(&json!({})))
            .await;
        assert_eq!(status, 404, "{uri}: {body}");
    }

    // A personal access token of an admin is refused for every change.
    let cx = support::session_cx(&api.t, support::MAYA, wrapt_core::principal::Role::Admin, 0);
    let pat = api
        .t
        .app
        .platform
        .identity
        .tokens()
        .create(
            &cx,
            wrapt_identity::CreatePat {
                name: "Instance setup test".into(),
                scopes: Some(vec!["harness:admin".parse().unwrap()]),
                expires_in_days: Some(1),
            },
        )
        .await
        .unwrap()
        .token;
    for uri in &writes {
        let req = Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {pat}"))
            .header("Idempotency-Key", uuid::Uuid::now_v7().to_string())
            .body(Body::from("{}"))
            .unwrap();
        let res = send(&api.app, req, None).await;
        assert_eq!(res.status(), 403, "{uri}");
        assert_eq!(body_json(res).await["code"], "step_up_required", "{uri}");
    }

    // A session whose sign-in is older than the window may read but not change.
    api.t
        .clock
        .advance(jiff::SignedDuration::from_secs(16 * 60));
    api.check(Some(&api.maya), "GET", STEPS, STEPS, None, 200)
        .await;
    for uri in &writes {
        let (status, _, body) = api
            .call(Some(&api.maya), "POST", uri, Some(&json!({})))
            .await;
        assert_eq!(
            (status, body["code"].as_str()),
            (403, Some("step_up_required")),
            "{uri}"
        );
    }
}

// ------------------------------------------------------------------ the runner step (D15)

#[tokio::test]
async fn the_runner_step_is_done_only_when_an_enabled_profile_is_the_default() {
    let api = Api::new(&[]).await;
    let runner = |list: Value| step(&list, "runner").clone();
    let read = || async {
        runner(
            api.check(Some(&api.maya), "GET", STEPS, STEPS, None, 200)
                .await,
        )
    };

    // A fresh install has no runner until one is chosen.
    let fresh = read().await;
    assert_eq!(fresh["state"], "todo", "{fresh}");
    assert!(
        fresh["detail"].as_str().unwrap().contains("No runner"),
        "{fresh}"
    );

    // A profile that exists but is disabled and not the default.
    let body = json!({
        "name": "lima",
        "kind": "docker",
        "config": {"zone": "home", "max_running": 4},
        "secret_refs": {"host": "env:LIMA_DOCKER_HOST"},
    });
    let (status, _, made) = api
        .call(Some(&api.maya), "POST", RUNNERS, Some(&body))
        .await;
    assert_eq!(status, 201, "{made}");
    assert_eq!(read().await["state"], "todo");

    // Enabled, but somebody chose to have no default.
    let (status, _, out) = api
        .call(
            Some(&api.maya),
            "POST",
            SET_DEFAULT,
            Some(&json!({"name": null})),
        )
        .await;
    assert_eq!(status, 200, "{out}");
    let (status, _, out) = api
        .call(
            Some(&api.maya),
            "POST",
            &format!("{RUNNERS}/lima:enable"),
            Some(&json!({"acknowledge": true})),
        )
        .await;
    assert_eq!(status, 200, "{out}");
    let enabled = read().await;
    assert_eq!(enabled["state"], "todo", "{enabled}");
    assert!(
        enabled["detail"]
            .as_str()
            .unwrap()
            .contains("instance default"),
        "{enabled}"
    );

    // The default and enabled: done.
    let (status, _, out) = api
        .call(
            Some(&api.maya),
            "POST",
            SET_DEFAULT,
            Some(&json!({"name": "lima"})),
        )
        .await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(read().await["state"], "done");

    // A disabled default is todo again, with the reason.
    let (status, _, out) = api
        .call(
            Some(&api.maya),
            "POST",
            &format!("{RUNNERS}/lima:disable"),
            Some(&json!({})),
        )
        .await;
    assert_eq!(status, 200, "{out}");
    let disabled = read().await;
    assert_eq!(disabled["state"], "todo", "{disabled}");
    assert!(
        disabled["detail"].as_str().unwrap().contains("disabled"),
        "{disabled}"
    );

    // An explicit "none" is todo too.
    let (status, _, out) = api
        .call(
            Some(&api.maya),
            "POST",
            &format!("{RUNNERS}/lima:enable"),
            Some(&json!({"acknowledge": true})),
        )
        .await;
    assert_eq!(status, 200, "{out}");
    let (status, _, out) = api
        .call(
            Some(&api.maya),
            "POST",
            SET_DEFAULT,
            Some(&json!({"name": null})),
        )
        .await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(read().await["state"], "todo");
}

// ------------------------------------------------------------------ the AI accounts step (OV1 A2)

const BUCKETS: &str = "/api/v1/threads/pool/buckets";

#[tokio::test]
async fn the_ai_step_is_done_when_an_enabled_bucket_has_a_usable_credential() {
    use base64::Engine as _;
    let seat_key =
        base64::engine::general_purpose::STANDARD.encode(b"fictional-setup-seat-key-32-byte");
    let api = Api::new(&[("WRAPT__THREADS__SEAT_KEY", &seat_key)]).await;
    let ai = || async {
        step(
            &api.check(Some(&api.maya), "GET", STEPS, STEPS, None, 200)
                .await,
            "ai",
        )
        .clone()
    };
    let missing = || async {
        let view = api
            .check(Some(&api.maya), "GET", INSTANCE, INSTANCE, None, 200)
            .await;
        view["first_thread"]["missing"].clone()
    };

    // No bucket: the step is open and the first thread lacks a provider.
    let fresh = ai().await;
    assert_eq!(fresh["state"], "todo", "{fresh}");
    assert_eq!(fresh["title"], "AI accounts");
    assert_eq!(fresh["required"], false);
    assert_eq!(missing().await, json!(["runner", "provider"]));

    // A bucket without a credential is not usable.
    let (status, _, made) = api
        .call(
            Some(&api.maya),
            "POST",
            BUCKETS,
            Some(&json!({"label": "claude-seat-01", "provider": "anthropic",
                         "sharing": "pooled", "plan": "Claude Max"})),
        )
        .await;
    assert_eq!(status, 201, "{made}");
    let id = made["id"].as_str().unwrap().to_owned();
    assert_eq!(ai().await["state"], "todo");
    assert_eq!(missing().await, json!(["runner", "provider"]));

    // With a credential it is done and `provider` is gone.
    let (status, _, out) = api
        .call(
            Some(&api.maya),
            "POST",
            &format!("{BUCKETS}/{id}/credential"),
            Some(&json!({"credential_type": "claude_oauth_token",
                         "secret": "sk-ant-oat01-fictional-secret-SETUP001"})),
        )
        .await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(ai().await["state"], "done");
    assert_eq!(missing().await, json!(["runner"]));

    // A disabled bucket does not count.
    let (status, _, out) = api
        .call(
            Some(&api.maya),
            "POST",
            &format!("{BUCKETS}/{id}:disable"),
            Some(&json!({})),
        )
        .await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(ai().await["state"], "todo");
    assert_eq!(missing().await, json!(["runner", "provider"]));

    // The step can be skipped.
    let uri = format!("{STEPS}/ai:dismiss");
    let dismissed = api
        .check(
            Some(&api.maya),
            "POST",
            &format!("{STEPS}/{{id}}:dismiss"),
            &uri,
            Some(&json!({})),
            200,
        )
        .await;
    assert_eq!(dismissed["state"], "dismissed");
}

#[tokio::test]
async fn the_plugins_step_is_always_there_and_done_follows_its_marker() {
    let api = Api::new(&[]).await;
    let list = api
        .check(Some(&api.maya), "GET", STEPS, STEPS, None, 200)
        .await;
    assert_eq!(
        step_ids(&list),
        [
            "admin", "instance", "sign_in", "plugins", "runner", "ai", "mail"
        ]
    );
    assert_eq!(step(&list, "plugins")["state"], "todo");
    let uri = format!("{STEPS}/plugins:complete");
    let done = api
        .check(
            Some(&api.maya),
            "POST",
            &format!("{STEPS}/{{id}}:complete"),
            &uri,
            Some(&json!({})),
            200,
        )
        .await;
    assert_eq!(done["state"], "done");
    let uri = format!("{STEPS}/plugins:reopen");
    let open = api
        .check(
            Some(&api.maya),
            "POST",
            &format!("{STEPS}/{{id}}:reopen"),
            &uri,
            Some(&json!({})),
            200,
        )
        .await;
    assert_eq!(open["state"], "todo");
}

// ------------------------------------------------------------------ a fresh instance

fn token_of(notice: &str) -> String {
    let rest = notice.split_once("#token=").expect("a link").1;
    rest.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .next()
        .unwrap()
        .to_owned()
}

fn post(uri: &str, body: &Value, cookie: Option<&str>) -> Request<Body> {
    let mut b = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::ORIGIN, APP_ORIGIN)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(cookie) = cookie {
        b = b.header(header::COOKIE, cookie);
    }
    b.body(Body::from(body.to_string())).unwrap()
}

/// The first admin of a fresh instance, through the setup link: the session cookie and its CSRF
/// token. The session is a fresh sign-in, which is what the admin changes need.
struct Admin {
    cookie: String,
    csrf: String,
}

async fn first_admin(t: &TestApp, app: &HttpApp) -> Admin {
    let notice = setup_notice(&t.app).await.unwrap().expect("a setup link");
    let token = token_of(&notice);
    let res = send(
        app,
        post("/auth/setup/exchange", &json!({"token": token}), None),
        Some("203.0.113.20"),
    )
    .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let setup_cookie = res
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap())
        .find(|c| c.starts_with("wrapt_setup="))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let res = send(
        app,
        post(
            "/auth/setup/admin",
            &json!({"email": "ada@wrapt.example", "display_name": "Ada Quill", "password": PASSWORD}),
            Some(&setup_cookie),
        ),
        Some("203.0.113.20"),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let cookie = session_cookie(&res);
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Admin { cookie, csrf }
}

async fn call(
    app: &HttpApp,
    who: &Admin,
    verb: &str,
    uri: &str,
    body: Option<&Value>,
) -> (u16, Value) {
    let mut b = Request::builder()
        .method(verb)
        .uri(uri)
        .header(header::COOKIE, &who.cookie);
    if verb != "GET" {
        b = b
            .header(header::ORIGIN, APP_ORIGIN)
            .header("x-csrf-token", &who.csrf)
            .header("Idempotency-Key", uuid::Uuid::now_v7().to_string());
    }
    let req = match body {
        Some(json) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = send(app, req, None).await;
    let status = res.status().as_u16();
    (status, body_json(res).await)
}

async fn enabled_plugins(t: &TestApp, admin_cx: &wrapt_core::Ctx) -> BTreeSet<String> {
    t.app
        .platform
        .plugins
        .list(admin_cx)
        .await
        .unwrap()
        .into_iter()
        .filter(|p| p.state == wrapt_plugins_api::PluginState::Enabled)
        .map(|p| p.id)
        .collect()
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_personal_preset_leaves_core_tasks_notes_and_boards_and_a_second_application_changes_nothing()
 {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let admin = first_admin(&t, &app).await;
    let me = body_json(
        send(
            &app,
            Request::builder()
                .uri("/api/v1/me")
                .header(header::COOKIE, &admin.cookie)
                .body(Body::empty())
                .unwrap(),
            None,
        )
        .await,
    )
    .await;
    let user: wrapt_core::id::UserId = me["user"]["id"].as_str().unwrap().parse().unwrap();
    let cx = support::session_cx(&t, user, wrapt_core::principal::Role::Admin, 0);

    let before = enabled_plugins(&t, &cx).await;
    assert!(
        before.len() > 6,
        "a fresh instance has every plugin enabled: {before:?}"
    );
    let all = t.app.platform.plugins.list(&cx).await.unwrap();
    let core: BTreeSet<String> = all
        .iter()
        .filter(|p| p.core)
        .map(|p| p.id.clone())
        .collect();
    let mut want = core.clone();
    want.extend(BASIC.map(str::to_owned));
    // What they require (nothing today) stays on.
    for id in BASIC {
        want.extend(all.iter().find(|p| p.id == id).unwrap().requires.clone());
    }

    let uri = format!("{PRESETS}/personal:apply");
    let (status, first) = call(&app, &admin, "POST", &uri, Some(&json!({}))).await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["preset"], "personal");
    assert_eq!(enabled_plugins(&t, &cx).await, want, "{first}");
    let disabled: BTreeSet<String> = first["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["outcome"] == "disabled")
        .map(|p| p["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        disabled,
        before.difference(&want).cloned().collect::<BTreeSet<_>>(),
        "{first}"
    );
    // Core plugins are reported as skipped, never changed.
    let loops = first["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "loops")
        .unwrap();
    assert_eq!(loops["outcome"], "skipped", "{loops}");
    // Analytics goes after the plugins that require it: nothing was refused.
    let refused: Vec<&Value> = first["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["outcome"] == "skipped" && !core.contains(p["id"].as_str().unwrap()))
        .collect();
    assert!(refused.is_empty(), "{refused:?}");

    let (status, second) = call(&app, &admin, "POST", &uri, Some(&json!({}))).await;
    assert_eq!(status, 200, "{second}");
    let changed = second["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["outcome"] == "enabled" || p["outcome"] == "disabled")
        .count();
    assert_eq!(changed, 0, "{second}");
    assert_eq!(enabled_plugins(&t, &cx).await, want);
    let (_, view) = call(&app, &admin, "GET", INSTANCE, None).await;
    assert_eq!(view["preset"], "personal");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_local_preset_enables_tasks_notes_and_boards_marks_itself_applied_and_a_second_application_changes_nothing()
 {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let admin = first_admin(&t, &app).await;
    let me = body_json(
        send(
            &app,
            Request::builder()
                .uri("/api/v1/me")
                .header(header::COOKIE, &admin.cookie)
                .body(Body::empty())
                .unwrap(),
            None,
        )
        .await,
    )
    .await;
    let user: wrapt_core::id::UserId = me["user"]["id"].as_str().unwrap().parse().unwrap();
    let cx = support::session_cx(&t, user, wrapt_core::principal::Role::Admin, 0);
    let all = t.app.platform.plugins.list(&cx).await.unwrap();
    let mut want: BTreeSet<String> = all
        .iter()
        .filter(|p| p.core)
        .map(|p| p.id.clone())
        .collect();
    want.extend(BASIC.map(str::to_owned));
    for id in BASIC {
        want.extend(all.iter().find(|p| p.id == id).unwrap().requires.clone());
    }

    let (_, view) = call(&app, &admin, "GET", INSTANCE, None).await;
    assert_eq!(view["preset_applied"], false, "{view}");
    let uri = format!("{PRESETS}/local:apply");
    let (status, first) = call(&app, &admin, "POST", &uri, Some(&json!({}))).await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["preset"], "local");
    assert_eq!(enabled_plugins(&t, &cx).await, want, "{first}");
    let (_, view) = call(&app, &admin, "GET", INSTANCE, None).await;
    assert_eq!(view["preset"], "local");
    assert_eq!(view["preset_applied"], true, "{view}");
    let stamp: Option<wrapt_core::Timestamp> =
        sqlx::query_scalar("SELECT preset_applied_at FROM identity.instance WHERE id")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert!(stamp.is_some());

    let (status, second) = call(&app, &admin, "POST", &uri, Some(&json!({}))).await;
    assert_eq!(status, 200, "{second}");
    let changed = second["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["outcome"] == "enabled" || p["outcome"] == "disabled")
        .count();
    assert_eq!(changed, 0, "{second}");
    let again: Option<wrapt_core::Timestamp> =
        sqlx::query_scalar("SELECT preset_applied_at FROM identity.instance WHERE id")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(again, stamp);
}

// ------------------------------------------------------------------ B4(d): minimal configuration

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_minimal_configuration_instance_completes_setup_and_tasks_and_notes_work() {
    // Every optional plugin is installed; no mail, no runner, no provider is configured.
    let t = app_with(vec![]).await;
    // Pages are graph entities and a write enqueues a job: the prefixes and queues are in the
    // database, as a server's startup leaves them.
    let system = wrapt_core::Ctx::system("instance_setup_steps", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &system)
        .await
        .unwrap();
    support::sync_jobs(&t).await;
    let app = http_app(&t);
    let admin = first_admin(&t, &app).await;

    let (status, instance) = call(&app, &admin, "GET", INSTANCE, None).await;
    assert_eq!(status, 200, "{instance}");
    assert_eq!(instance["setup_state"], "pending");
    assert_eq!(instance["name"], "Wrapt");
    assert!(instance["completed_at"].is_null());
    assert!(instance.get("completed_by").is_none(), "{instance}");

    let (status, steps) = call(&app, &admin, "GET", STEPS, None).await;
    assert_eq!(status, 200, "{steps}");
    assert_eq!(step(&steps, "admin")["state"], "done");
    assert_eq!(step(&steps, "sign_in")["state"], "done");
    assert_eq!(step(&steps, "runner")["state"], "todo");

    // The checklist names the runner without an error, and leaves the done steps out.
    let (status, list) = call(&app, &admin, "GET", CHECKLIST, None).await;
    assert_eq!(status, 200, "{list}");
    let open = step_ids(&list);
    assert!(
        open.contains(&"runner") && open.contains(&"instance"),
        "{open:?}"
    );
    assert!(
        !open.contains(&"admin") && !open.contains(&"sign_in"),
        "{open:?}"
    );
    assert!(list["todo"].as_u64().unwrap() >= 2);

    // A required step cannot be dismissed.
    let (status, body) = call(
        &app,
        &admin,
        "POST",
        &format!("{STEPS}/sign_in:dismiss"),
        Some(&json!({})),
    )
    .await;
    assert_eq!(status, 409, "{body}");
    // The runner can be skipped; the checklist keeps it as dismissed.
    let (status, body) = call(
        &app,
        &admin,
        "POST",
        &format!("{STEPS}/runner:dismiss"),
        Some(&json!({})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["state"], "dismissed");

    // Instance is required too: it blocks completion until its step is done.
    let (status, body) = call(
        &app,
        &admin,
        "POST",
        &format!("{STEPS}/instance:dismiss"),
        Some(&json!({})),
    )
    .await;
    assert_eq!(status, 409, "{body}");
    let (status, body) = call(&app, &admin, "POST", COMPLETE, Some(&json!({}))).await;
    assert_eq!(status, 409, "{body}");
    let (status, body) = call(
        &app,
        &admin,
        "POST",
        &format!("{STEPS}/instance:complete"),
        Some(&json!({})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    // No runner is configured: the first thread is not ready, whatever the markers say.
    let (status, instance) = call(&app, &admin, "GET", INSTANCE, None).await;
    assert_eq!(status, 200, "{instance}");
    assert_eq!(
        instance["first_thread"],
        json!({"ready": false, "missing": ["runner", "provider"]})
    );

    // Setup completes.
    let (status, done) = call(&app, &admin, "POST", COMPLETE, Some(&json!({}))).await;
    assert_eq!(status, 200, "{done}");
    assert_eq!(done["setup_state"], "complete");
    assert!(done["completed_at"].is_string());
    // OS6g-3: the view names who completed setup, by name only.
    assert_eq!(
        done["completed_by"],
        json!({"display_name": "Ada Quill"}),
        "{done}"
    );
    let (status, again) = call(&app, &admin, "GET", INSTANCE, None).await;
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["completed_by"], json!({"display_name": "Ada Quill"}));
    // The wizard is over: presets answer 404, the checklist stays.
    let (status, _) = call(
        &app,
        &admin,
        "POST",
        &format!("{PRESETS}/personal:apply"),
        Some(&json!({})),
    )
    .await;
    assert_eq!(status, 404);
    let (status, list) = call(&app, &admin, "GET", CHECKLIST, None).await;
    assert_eq!(status, 200, "{list}");
    assert!(!step_ids(&list).contains(&"instance"));

    // Tasks and Notes work on the instance that was never configured further.
    let (status, tasks) = call(&app, &admin, "GET", "/api/v1/tasks", None).await;
    assert_eq!(status, 200, "{tasks}");
    let (status, made) = call(
        &app,
        &admin,
        "POST",
        "/api/v1/tasks",
        Some(&json!({"title": "First task"})),
    )
    .await;
    assert_eq!(status, 201, "{made}");
    let (status, spaces) = call(&app, &admin, "GET", "/api/v1/notes/spaces", None).await;
    assert_eq!(status, 200, "{spaces}");
    let (status, space) = call(
        &app,
        &admin,
        "POST",
        "/api/v1/notes/spaces",
        Some(&json!({"name": "Notes", "kind": "workspace"})),
    )
    .await;
    assert_eq!(status, 201, "{space}");
}
