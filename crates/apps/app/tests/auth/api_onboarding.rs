//! The first-run checklist through the assembled app (ADR-0109, plan OB1 Task 8): the steps and
//! their statuses from real connections, `complete` refusing and then lifting the gate, the
//! Granola self-report, guests, a pending admin's narrowed view and the OpenAPI shapes. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::integrations::{Api, borrowed, master_key};
use support::{MAYA, TOM, pending_user};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_integrations_google::CALENDAR_SCOPE;
use wrapt_integrations_google::fake::{FakeGoogle, Fixtures};

const GET: &str = "/api/v1/onboarding";
const COMPLETE: &str = "/api/v1/onboarding:complete";
const TICK: &str = "/api/v1/onboarding/steps/{id}:tick";
const INBOX: &str = "/api/v1/inbox/items";

/// An app whose integrations hold only the master key: Google is not configured.
async fn key_only() -> Api {
    let key = master_key();
    let api = Api::new(&[("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", key.as_str())]).await;
    support::require_google_and_granola(&api.t).await;
    api
}

/// An app with Google (a fake) configured.
async fn with_google() -> (Api, FakeGoogle) {
    let fake = FakeGoogle::start(Fixtures::calendar()).await;
    let pair = |k: &str, v: String| (k.to_owned(), v);
    let settings = vec![
        pair("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", master_key()),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__CLIENT_ID",
            fake.client_id().to_owned(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__CLIENT_SECRET",
            fake.client_secret().to_owned(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__API_BASE_URL",
            fake.api_base_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__MEET_BASE_URL",
            fake.base_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__DRIVE_BASE_URL",
            fake.base_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__AUTH_URL",
            fake.auth_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__TOKEN_URL",
            fake.token_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__REVOKE_URL",
            fake.revoke_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__USERINFO_URL",
            fake.userinfo_url().to_string(),
        ),
    ];
    let api = Api::new(&borrowed(&settings)).await;
    support::require_google_and_granola(&api.t).await;
    (api, fake)
}

/// Writes a connection row the way the connectors leave one (the secrets are not needed to read
/// the status).
async fn connection(
    api: &Api,
    provider: &str,
    owner: Option<UserId>,
    status: &str,
    scopes: &[&str],
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO integrations.connection (id, provider, scope_kind, owner_user_id, \
         external_account_id, display_name, granted_scopes, status, created_by, created_at, \
         updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, now(), now())",
    )
    .bind(id)
    .bind(provider)
    .bind(if owner.is_some() { "user" } else { "org" })
    .bind(owner.map(|o| o.as_uuid()))
    .bind(id.to_string())
    .bind(format!("{provider}-account@wrapt.example"))
    .bind(scopes.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
    .bind(status)
    .bind(owner.unwrap_or(MAYA).as_uuid())
    .execute(api.t.test.admin())
    .await
    .unwrap();
    id
}

/// Tom ticks the Granola step.
async fn tick_granola(api: &Api) {
    let uri = "/api/v1/onboarding/steps/granola:tick";
    let body = json!({"done": true});
    api.check(Some(&api.tom), "POST", TICK, uri, Some(&body), 200)
        .await;
}

fn step<'a>(view: &'a Value, id: &str) -> &'a Value {
    view["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap_or_else(|| panic!("no step {id} in {view}"))
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_steps_and_their_statuses_follow_the_connections() {
    let (api, _fake) = with_google().await;
    pending_user(&api.t, TOM).await;

    let view = api.check(Some(&api.tom), "GET", GET, GET, None, 200).await;
    assert_eq!(view["state"], "pending");
    assert_eq!(view["required"], true);
    assert_eq!(view["can_complete"], false);
    let ids: Vec<_> = view["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["google", "granola"]);
    assert_eq!(step(&view, "google")["status"], "todo");
    assert_eq!(step(&view, "google")["required"], true);
    assert_eq!(step(&view, "granola")["status"], "todo");
    assert_eq!(step(&view, "granola")["required"], true);

    // A Google connection that needs reauthentication needs a reconnect, and so does one without
    // the Calendar scope.
    let stale = connection(&api, "google", Some(TOM), "needs_reauth", &[CALENDAR_SCOPE]).await;
    let view = api.check(Some(&api.tom), "GET", GET, GET, None, 200).await;
    assert_eq!(step(&view, "google")["status"], "needs_reconnect");
    assert_eq!(step(&view, "google")["reason"], "reauth_required");
    assert_eq!(step(&view, "google")["connection_id"], stale.to_string());
    sqlx::query("DELETE FROM integrations.connection WHERE id = $1")
        .bind(stale)
        .execute(api.t.test.admin())
        .await
        .unwrap();
    connection(&api, "google", Some(TOM), "active", &["openid"]).await;
    let view = api.check(Some(&api.tom), "GET", GET, GET, None, 200).await;
    assert_eq!(step(&view, "google")["status"], "needs_reconnect");
    assert_eq!(step(&view, "google")["reason"], "scope_missing");
    assert_eq!(view["can_complete"], false);

    // A working connection and a tick finish both; someone else's never count.
    connection(&api, "google", Some(TOM), "active", &[CALENDAR_SCOPE]).await;
    tick_granola(&api).await;
    let view = api.check(Some(&api.tom), "GET", GET, GET, None, 200).await;
    assert_eq!(step(&view, "google")["status"], "connected");
    assert_eq!(
        step(&view, "google")["account"],
        "google-account@wrapt.example"
    );
    assert_eq!(step(&view, "granola")["status"], "done");
    assert_eq!(view["can_complete"], true);
    let maya = api.check(Some(&api.maya), "GET", GET, GET, None, 200).await;
    assert_eq!(maya["state"], "done");
    assert_eq!(step(&maya, "google")["status"], "todo");
    assert_eq!(step(&maya, "granola")["status"], "todo");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn complete_refuses_then_lifts_the_gate_and_is_idempotent() {
    let (api, _fake) = with_google().await;
    pending_user(&api.t, TOM).await;

    let (status, _, gated) = api.call(Some(&api.tom), "GET", INBOX, None).await;
    assert_eq!(
        (status, gated["code"].as_str()),
        (403, Some("onboarding_required"))
    );

    let (status, content, refused) = api.call(Some(&api.tom), "POST", COMPLETE, None).await;
    assert_eq!(status, 409, "{refused}");
    api.spec.check("POST", COMPLETE, 409, &content, &refused);
    assert_eq!(refused["code"], "onboarding_incomplete");
    assert_eq!(refused["missing"], json!(["google", "granola"]));
    // Still gated.
    let (status, _, _) = api.call(Some(&api.tom), "GET", INBOX, None).await;
    assert_eq!(status, 403);

    // One step is not enough: the missing list shrinks.
    tick_granola(&api).await;
    let (_, _, refused) = api.call(Some(&api.tom), "POST", COMPLETE, None).await;
    assert_eq!(refused["missing"], json!(["google"]));

    connection(&api, "google", Some(TOM), "active", &[CALENDAR_SCOPE]).await;
    let done = api
        .check(Some(&api.tom), "POST", COMPLETE, COMPLETE, None, 200)
        .await;
    assert_eq!(done["state"], "done");
    let me = api
        .check(Some(&api.tom), "GET", "/api/v1/me", "/api/v1/me", None, 200)
        .await;
    assert_eq!(me["onboarding"]["state"], "done");
    // The gate is lifted: a following call passes.
    let (status, _, body) = api.call(Some(&api.tom), "GET", INBOX, None).await;
    assert_eq!(status, 200, "{body}");

    // Completing again changes nothing and still answers 200.
    let again = api
        .check(Some(&api.tom), "POST", COMPLETE, COMPLETE, None, 200)
        .await;
    assert_eq!(again["state"], "done");
    let onboarded: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.outbox WHERE type = 'identity.user.onboarded'",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(onboarded, 1, "one event, not one per call");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_provider_the_server_has_not_configured_is_unavailable_and_not_required() {
    let api = key_only().await;
    pending_user(&api.t, TOM).await;
    let view = api.check(Some(&api.tom), "GET", GET, GET, None, 200).await;
    assert_eq!(step(&view, "google")["status"], "unavailable");
    assert_eq!(step(&view, "google")["required"], false);
    assert_eq!(step(&view, "granola")["required"], true);
    let (_, _, refused) = api.call(Some(&api.tom), "POST", COMPLETE, None).await;
    assert_eq!(refused["missing"], json!(["granola"]));

    tick_granola(&api).await;
    let done = api
        .check(Some(&api.tom), "POST", COMPLETE, COMPLETE, None, 200)
        .await;
    assert_eq!(done["state"], "done");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn with_no_encryption_key_nothing_is_required() {
    let api = Api::new(&[]).await;
    pending_user(&api.t, TOM).await;
    let view = api.check(Some(&api.tom), "GET", GET, GET, None, 200).await;
    assert_eq!(view["can_complete"], true);
    assert_eq!(step(&view, "google")["status"], "unavailable");
    let done = api
        .check(Some(&api.tom), "POST", COMPLETE, COMPLETE, None, 200)
        .await;
    assert_eq!(done["state"], "done");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_granola_step_is_a_self_report_that_never_blocks() {
    let api = key_only().await;
    support::set_step_policy(&api.t, "granola", "optional").await;
    pending_user(&api.t, TOM).await;
    let uri = "/api/v1/onboarding/steps/granola:tick";

    let view = api
        .check(Some(&api.tom), "POST", TICK, uri, Some(&json!({})), 200)
        .await;
    assert_eq!(step(&view, "granola")["status"], "done");
    // Ticking twice keeps one row.
    api.check(
        Some(&api.tom),
        "POST",
        TICK,
        uri,
        Some(&json!({"done": true})),
        200,
    )
    .await;
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.onboarding_tick")
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 1);
    let view = api.check(Some(&api.tom), "GET", GET, GET, None, 200).await;
    assert_eq!(step(&view, "granola")["status"], "done");

    let view = api
        .check(
            Some(&api.tom),
            "POST",
            TICK,
            uri,
            Some(&json!({"done": false})),
            200,
        )
        .await;
    assert_eq!(step(&view, "granola")["status"], "todo");
    assert_eq!(view["can_complete"], true, "an optional step never blocks");

    // Only a self-report step can be ticked.
    for id in ["google", "github", "nope"] {
        let uri = format!("/api/v1/onboarding/steps/{id}:tick");
        let (status, _, body) = api
            .call(Some(&api.tom), "POST", &uri, Some(&json!({})))
            .await;
        assert_eq!(status, 422, "{id}: {body}");
        assert_eq!(body["code"], "validation_failed");
    }
}

#[tokio::test]
async fn a_guest_has_no_checklist() {
    let api = key_only().await;
    // A connection step never applies to a guest; a self-report step stays as an admin set it.
    support::set_step_policy(&api.t, "granola", "optional").await;
    sqlx::query("UPDATE identity.\"user\" SET role = 'guest' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(api.t.test.admin())
        .await
        .unwrap();
    api.t.app.platform.identity.evict_cached_user(TOM);
    let view = api.check(Some(&api.tom), "GET", GET, GET, None, 200).await;
    assert_eq!(view["state"], "not_required");
    assert_eq!(view["required"], false);
    assert_eq!(view["can_complete"], true);
    let done = api
        .check(Some(&api.tom), "POST", COMPLETE, COMPLETE, None, 200)
        .await;
    assert_eq!(done["state"], "not_required");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_pending_admin_sees_only_their_own_connections() {
    let (api, _fake) = with_google().await;
    // An org connection and another person's user connection exist.
    connection(&api, "google", None, "active", &[CALENDAR_SCOPE]).await;
    connection(&api, "google", Some(TOM), "active", &[CALENDAR_SCOPE]).await;
    pending_user(&api.t, MAYA).await;

    let (status, _, list) = api
        .call(
            Some(&api.maya),
            "GET",
            "/api/v1/integrations/connections",
            None,
        )
        .await;
    assert_eq!(status, 200, "{list}");
    assert!(list.as_array().unwrap().is_empty(), "{list}");
    // Neither connection satisfies Maya's own Google step.
    let view = api.check(Some(&api.maya), "GET", GET, GET, None, 200).await;
    assert_eq!(view["state"], "pending");
    assert_eq!(step(&view, "google")["status"], "todo");
}

/// The number of required steps Tom has done, as the Users list shows it.
async fn steps_done(api: &Api) -> Value {
    const USERS: &str = "/api/v1/admin/users";
    let list = api
        .check(Some(&api.maya), "GET", USERS, USERS, None, 200)
        .await;
    let users = list["items"].as_array().unwrap();
    let tom = users.iter().find(|u| u["email"] == "tom@wrapt.example");
    tom.unwrap()["onboarding"]["steps_done"].clone()
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_users_list_counts_a_required_self_report_step_before_and_after_its_tick() {
    let api = key_only().await;
    pending_user(&api.t, TOM).await;
    assert_eq!(steps_done(&api).await, 0);
    tick_granola(&api).await;
    assert_eq!(steps_done(&api).await, 1);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_users_list_counts_no_optional_step() {
    let (api, _fake) = with_google().await;
    for step in ["google", "granola"] {
        support::set_step_policy(&api.t, step, "optional").await;
    }
    pending_user(&api.t, TOM).await;
    connection(&api, "google", Some(TOM), "active", &[CALENDAR_SCOPE]).await;
    tick_granola(&api).await;
    assert_eq!(steps_done(&api).await, 0);
}

#[tokio::test]
async fn the_onboarding_operations_are_in_the_document() {
    let api = key_only().await;
    let doc = serde_json::to_value(wrapt_app::http::document(&api.t.app).unwrap()).unwrap();
    for (path, verb, id) in [
        ("/api/v1/onboarding", "get", "onboarding_get"),
        ("/api/v1/onboarding:complete", "post", "onboarding_complete"),
        (
            "/api/v1/onboarding/steps/{id}:tick",
            "post",
            "onboarding_tick_step",
        ),
    ] {
        assert_eq!(doc["paths"][path][verb]["operationId"], id, "{verb} {path}");
    }
    let schemas = doc["components"]["schemas"].as_object().unwrap();
    for name in [
        "OnboardingView",
        "OnboardingStepView",
        "OnboardingStepStatus",
        "OnboardingStateView",
        "OnboardingTickBody",
    ] {
        assert!(schemas.contains_key(name), "{name}");
    }
    // There is no waiver anywhere.
    assert!(
        !doc["paths"].as_object().unwrap().keys().any(|p| {
            (p.contains("/onboarding") || p.contains("/admin/")) && p.contains("waive")
        }),
        "no onboarding waiver route"
    );
}
