//! The first-run steps as a registry with a per-instance policy (OS6e, ADR-0120 section 8): the
//! fresh-instance defaults, the company backfill, the admin routes and what each policy does to
//! the person's checklist and to a freshly invited member. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::integrations::Api;
use support::{MAYA, TOM, body_json, pending_user, send, set_step_policy};
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_identity::{CreateInvites, InviteDelivery, VerifiedGoogleIdentity, invite_token_hash};

const GET: &str = "/api/v1/onboarding";
const COMPLETE: &str = "/api/v1/onboarding:complete";
const STEPS: &str = "/api/v1/admin/onboarding/steps";
const STEP: &str = "/api/v1/admin/onboarding/steps/{id}";

/// An app whose integrations hold the master key: Google is not configured.
async fn keyed() -> Api {
    let key = support::integrations::master_key();
    Api::new(&[("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", key.as_str())]).await
}

fn step_ids(view: &Value) -> Vec<String> {
    view["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_owned())
        .collect()
}

fn step<'a>(view: &'a Value, id: &str) -> &'a Value {
    view["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap_or_else(|| panic!("no step {id} in {view}"))
}

async fn audit_rows(api: &Api) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT details FROM audit.entry WHERE action = 'shell.onboarding.step_policy_changed' \
         ORDER BY occurred_at, id",
    )
    .fetch_all(api.t.test.admin())
    .await
    .unwrap()
}

async fn policy_rows(api: &Api) -> Vec<(String, String)> {
    sqlx::query_as("SELECT step_id, policy FROM shell.onboarding_step_policy ORDER BY step_id")
        .fetch_all(api.t.test.admin())
        .await
        .unwrap()
}

fn google_identity(sub: &str, email: &str) -> VerifiedGoogleIdentity {
    VerifiedGoogleIdentity {
        sub: sub.to_owned(),
        email: email.to_owned(),
        email_verified: true,
        hd: Some("wrapt.example".to_owned()),
        name: Some("Fictional Person".to_owned()),
        picture: None,
    }
}

/// Invites `email` as a member and signs them in the way the Google callback does; returns
/// whether they came out gated, with their id.
async fn invite_member(api: &Api, email: &str, sub: &str) -> (bool, wrapt_core::id::UserId) {
    let identity = &api.t.app.platform.identity;
    let cx = support::session_cx(&api.t, MAYA, Role::Admin, 0);
    let out = identity
        .create_invites(
            &cx,
            CreateInvites {
                emails: vec![email.to_owned()],
                role: Role::Member,
                delivery: InviteDelivery::Link,
            },
        )
        .await
        .unwrap();
    let token = out[0].issued.as_ref().unwrap().token.clone();
    let user = identity
        .provision_google(
            &google_identity(sub, email),
            Some(&invite_token_hash(&token)),
        )
        .await
        .unwrap();
    let principal = identity
        .principal_for(user.id, PrincipalKind::Session)
        .await
        .unwrap()
        .unwrap();
    (principal.onboarding_pending, user.id)
}

async fn invited_member_is_gated(api: &Api, email: &str, sub: &str) -> bool {
    invite_member(api, email, sub).await.0
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_fresh_instance_has_every_step_optional_and_an_invited_member_is_created_onboarded() {
    let api = Api::new(&[]).await;
    pending_user(&api.t, TOM).await;
    let view = api.check(Some(&api.tom), "GET", GET, GET, None, 200).await;
    assert_eq!(view["can_complete"], true, "{view}");
    for s in view["steps"].as_array().unwrap() {
        assert_eq!(s["required"], false, "{s}");
        assert_eq!(s["policy"], "optional", "{s}");
    }
    assert!(step_ids(&view).contains(&"granola".to_owned()));
    assert_eq!(step(&view, "google")["owner"], "core");
    assert_eq!(step(&view, "google")["kind"], "connection");
    assert_eq!(step(&view, "google")["provider"], "google");
    assert_eq!(step(&view, "granola")["owner"], "meetings");
    assert_eq!(step(&view, "granola")["kind"], "self_report");

    // The invited member is created onboarded: the gate never closes, no checklist call needed.
    let (gated, ada) = invite_member(&api, "ada@wrapt.example", "sub-ada").await;
    assert!(!gated);
    let started = api
        .t
        .app
        .platform
        .identity
        .start_session(wrapt_identity::StartSession::new(
            ada,
            wrapt_identity::SignInMethod::Dev,
        ))
        .await
        .unwrap();
    let cookie = started.set_cookie.split(';').next().unwrap().to_owned();
    let res = send(
        &api.app,
        support::get_with("/api/v1/me/tokens", &cookie),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn with_google_required_the_same_invite_is_created_pending() {
    let api = Api::new(&[]).await;
    set_step_policy(&api.t, "google", "required").await;
    assert!(invited_member_is_gated(&api, "ada@wrapt.example", "sub-ada").await);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_required_step_of_an_enabled_module_gates_a_new_member() {
    let api = Api::new(&[]).await;
    set_step_policy(&api.t, "granola", "required").await;
    assert!(invited_member_is_gated(&api, "ada@wrapt.example", "sub-ada").await);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_backfill_requires_google_only_when_people_exist_and_only_once() {
    // People exist (Maya and Tom): the first call writes the company defaults.
    let api = keyed().await;
    let (db, clock) = (
        api.t.app.platform.db.clone(),
        api.t.app.platform.clock.clone(),
    );
    assert!(
        wrapt_shell::backfill_onboarding_policy(&db, clock.clone(), true,)
            .await
            .unwrap()
    );
    assert_eq!(
        policy_rows(&api).await,
        [("google".to_owned(), "required".to_owned())]
    );
    // Idempotent: an admin loosens Google, a later start changes nothing.
    set_step_policy(&api.t, "google", "optional").await;
    assert!(
        !wrapt_shell::backfill_onboarding_policy(&db, clock.clone(), true,)
            .await
            .unwrap()
    );
    assert_eq!(policy_rows(&api).await[0].1, "optional");
    // GET stays read-only and sees the policy.
    pending_user(&api.t, TOM).await;
    let view = api.check(Some(&api.tom), "GET", GET, GET, None, 200).await;
    assert_eq!(step(&view, "google")["required"], false);
}

#[tokio::test]
async fn the_backfill_writes_nothing_without_people_and_never_after() {
    let t = support::app_with(vec![]).await;
    let (db, clock) = (t.app.platform.db.clone(), t.app.platform.clock.clone());
    // Only the system user: a fresh instance.
    assert!(!t.app.platform.identity.has_people().await.unwrap());
    assert!(
        !wrapt_shell::backfill_onboarding_policy(&db, clock.clone(), false,)
            .await
            .unwrap()
    );
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.onboarding_step_policy")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 0);
    // People arrive later: the marker is set, so the defaults are never written.
    assert!(
        !wrapt_shell::backfill_onboarding_policy(&db, clock, true,)
            .await
            .unwrap()
    );
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.onboarding_step_policy")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn two_concurrent_backfills_write_the_defaults_once() {
    let t = support::app_with(vec![]).await;
    let (db, clock) = (t.app.platform.db.clone(), t.app.platform.clock.clone());
    let (a, b) = tokio::join!(
        wrapt_shell::backfill_onboarding_policy(&db, clock.clone(), true),
        wrapt_shell::backfill_onboarding_policy(&db, clock.clone(), true),
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert!(a ^ b, "exactly one call wrote: {a} {b}");
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.onboarding_step_policy")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 1);
    let markers: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.onboarding_policy_init")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(markers, 1);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_admin_list_shows_the_registry_and_a_patch_changes_one_policy_with_one_audit_row() {
    let api = keyed().await;
    let list = api
        .check(Some(&api.maya), "GET", STEPS, STEPS, None, 200)
        .await;
    let items = list["items"].as_array().unwrap();
    let ids: Vec<_> = items.iter().map(|i| i["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["google", "granola", "github"]);
    for item in items {
        assert_eq!(item["policy"], "optional");
        assert_eq!(item["default_policy"], "optional");
        assert_eq!(item["available"], true);
    }
    assert_eq!(items[0]["owner"], "core");
    assert_eq!(items[1]["owner"], "meetings");
    assert_eq!(items[1]["kind"], "self_report");
    assert_eq!(items[0]["provider"], "google");

    let uri = "/api/v1/admin/onboarding/steps/granola";
    let body = json!({"policy": "required"});
    let updated = api
        .check(Some(&api.maya), "PATCH", STEP, uri, Some(&body), 200)
        .await;
    assert_eq!(updated["id"], "granola");
    assert_eq!(updated["policy"], "required");
    assert_eq!(
        audit_rows(&api).await,
        [json!({"step": "granola", "old": "optional", "new": "required"})]
    );
    // The same value again changes and records nothing.
    api.check(Some(&api.maya), "PATCH", STEP, uri, Some(&body), 200)
        .await;
    assert_eq!(audit_rows(&api).await.len(), 1);

    // The change is visible in the person's next read.
    pending_user(&api.t, TOM).await;
    let view = api.check(Some(&api.tom), "GET", GET, GET, None, 200).await;
    assert_eq!(step(&view, "granola")["required"], true);
    assert_eq!(view["can_complete"], false);
    let (status, _, refused) = api.call(Some(&api.tom), "POST", COMPLETE, None).await;
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["missing"], json!(["granola"]));

    // Off hides the step and it never blocks.
    let off = json!({"policy": "off"});
    api.check(Some(&api.maya), "PATCH", STEP, uri, Some(&off), 200)
        .await;
    let view = api.check(Some(&api.tom), "GET", GET, GET, None, 200).await;
    assert!(!step_ids(&view).contains(&"granola".to_owned()));
    assert_eq!(view["can_complete"], true);
    assert_eq!(audit_rows(&api).await.len(), 2);
}

#[tokio::test]
async fn bad_requests_and_unknown_steps_are_refused() {
    let api = Api::new(&[]).await;
    let uri = "/api/v1/admin/onboarding/steps/nope";
    let (status, _, _) = api
        .call(
            Some(&api.maya),
            "PATCH",
            uri,
            Some(&json!({"policy": "optional"})),
        )
        .await;
    assert_eq!(status, 404);
    let uri = "/api/v1/admin/onboarding/steps/google";
    let (status, _, body) = api
        .call(
            Some(&api.maya),
            "PATCH",
            uri,
            Some(&json!({"policy": "maybe"})),
        )
        .await;
    assert_eq!(status, 422, "{body}");
    // A body with no policy is malformed.
    let (status, _, _) = api
        .call(Some(&api.maya), "PATCH", uri, Some(&json!({})))
        .await;
    assert_eq!(status, 400);
    assert!(policy_rows(&api).await.is_empty());
    // There is no PUT.
    let (status, _, _) = api
        .call(Some(&api.maya), "PUT", uri, Some(&json!({"policy": "off"})))
        .await;
    assert!(status == 404 || status == 405, "{status}");
}

#[tokio::test]
async fn a_member_is_refused_and_nothing_changes() {
    let api = Api::new(&[]).await;
    let (status, _, _) = api.call(Some(&api.tom), "GET", STEPS, None).await;
    assert_eq!(status, 403);
    let uri = "/api/v1/admin/onboarding/steps/google";
    let (status, _, _) = api
        .call(
            Some(&api.tom),
            "PATCH",
            uri,
            Some(&json!({"policy": "off"})),
        )
        .await;
    assert_eq!(status, 403);
    let (status, _, _) = api.call(None, "GET", STEPS, None).await;
    assert_eq!(status, 401);
    assert!(policy_rows(&api).await.is_empty());
    assert!(audit_rows(&api).await.is_empty());
}

#[tokio::test]
async fn a_stale_session_and_a_token_cannot_write_the_policy() {
    let api = Api::new(&[]).await;
    let uri = "/api/v1/admin/onboarding/steps/google";
    let body = json!({"policy": "required"});

    // A personal access token, even an admin one.
    let cx = support::session_cx(&api.t, MAYA, Role::Admin, 0);
    let token = api
        .t
        .app
        .platform
        .identity
        .tokens()
        .create(
            &cx,
            wrapt_identity::CreatePat {
                name: "Onboarding policy test".into(),
                scopes: Some(vec!["harness:admin".parse().unwrap()]),
                expires_in_days: Some(1),
            },
        )
        .await
        .unwrap();
    let req = Request::builder()
        .method("PATCH")
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {}", token.token))
        .header("Idempotency-Key", uuid::Uuid::now_v7().to_string())
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = send(&api.app, req, None).await;
    assert_eq!(res.status(), 403);
    assert_eq!(body_json(res).await["code"], "step_up_required");

    // A session whose sign-in is older than the window.
    api.t
        .clock
        .advance(jiff::SignedDuration::from_secs(16 * 60));
    let (status, _, refused) = api.call(Some(&api.maya), "PATCH", uri, Some(&body)).await;
    assert_eq!(
        (status, refused["code"].as_str()),
        (403, Some("step_up_required"))
    );
    // Reading stays open to the stale admin.
    let (status, _, _) = api.call(Some(&api.maya), "GET", STEPS, None).await;
    assert_eq!(status, 200);
    assert!(policy_rows(&api).await.is_empty());
    assert!(audit_rows(&api).await.is_empty());
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_required_granola_blocks_until_ticked_and_a_disabled_meetings_hides_it() {
    let api = Api::new(&[]).await;
    set_step_policy(&api.t, "granola", "required").await;
    pending_user(&api.t, TOM).await;
    let view = api.check(Some(&api.tom), "GET", GET, GET, None, 200).await;
    assert_eq!(step(&view, "granola")["required"], true);
    assert_eq!(view["can_complete"], false);
    let (status, _, refused) = api.call(Some(&api.tom), "POST", COMPLETE, None).await;
    assert_eq!(status, 409);
    assert_eq!(refused["missing"], json!(["granola"]));
    let tick = "/api/v1/onboarding/steps/granola:tick";
    let view = api
        .check(
            Some(&api.tom),
            "POST",
            "/api/v1/onboarding/steps/{id}:tick",
            tick,
            Some(&json!({"done": true})),
            200,
        )
        .await;
    assert_eq!(step(&view, "granola")["status"], "done");
    assert_eq!(view["can_complete"], true);
    api.check(Some(&api.tom), "POST", COMPLETE, COMPLETE, None, 200)
        .await;
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn an_unconfigured_provider_stays_unavailable_when_required() {
    // No integrations key: Google is not configured.
    let api = Api::new(&[]).await;
    set_step_policy(&api.t, "google", "required").await;
    pending_user(&api.t, TOM).await;
    let view = api.check(Some(&api.tom), "GET", GET, GET, None, 200).await;
    assert_eq!(step(&view, "google")["status"], "unavailable");
    assert_eq!(step(&view, "google")["required"], false);
    assert_eq!(step(&view, "google")["policy"], "required");
    assert_eq!(view["can_complete"], true);
}

#[tokio::test]
async fn a_failed_backfill_surfaces_an_error_and_writes_nothing() {
    let api = keyed().await;
    // Break the marker table so the storage call fails after people are known to exist.
    sqlx::query("DROP TABLE shell.onboarding_policy_init")
        .execute(api.t.test.admin())
        .await
        .unwrap();
    let (db, clock) = (
        api.t.app.platform.db.clone(),
        api.t.app.platform.clock.clone(),
    );
    wrapt_shell::backfill_onboarding_policy(&db, clock, true)
        .await
        .unwrap_err();
    // The Platform wrapper start-up calls must fail too, not log and serve.
    let result: Result<(), String> = api.t.app.platform.backfill_onboarding_policy().await;
    result.unwrap_err();
    assert!(policy_rows(&api).await.is_empty());
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn two_concurrent_first_writes_leave_the_audit_consistent_with_the_stored_policy() {
    let key = support::integrations::master_key();
    // 120 writes in one session: a fast computer reaches the rate limit (50 a second, 100 at once).
    let api = Api::new(&[
        ("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", key.as_str()),
        ("WRAPT__HTTP__RATE_LIMITS__SESSION__REQUESTS", "1000"),
        ("WRAPT__HTTP__RATE_LIMITS__SESSION__PER_SECONDS", "1"),
        ("WRAPT__HTTP__RATE_LIMITS__SESSION__BURST", "1000"),
    ])
    .await;
    for _ in 0..60 {
        // Back to an absent row and an empty trail, so each round is a first write.
        sqlx::query("DELETE FROM shell.onboarding_step_policy")
            .execute(api.t.test.admin())
            .await
            .unwrap();
        sqlx::query(
            "DELETE FROM audit.entry WHERE action = 'shell.onboarding.step_policy_changed'",
        )
        .execute(api.t.test.admin())
        .await
        .unwrap();
        let uri = "/api/v1/admin/onboarding/steps/granola";
        let required = json!({"policy": "required"});
        let optional = json!({"policy": "optional"});
        let (a, b) = tokio::join!(
            api.call(Some(&api.maya), "PATCH", uri, Some(&required)),
            api.call(Some(&api.maya), "PATCH", uri, Some(&optional)),
        );
        assert_eq!((a.0, b.0), (200, 200), "{:?} {:?}", a.2, b.2);
        let stored = policy_rows(&api).await;
        let audits = audit_rows(&api).await;
        let stored = &stored[0].1;
        // Absent means optional. The audit rows may be listed in any order (their ids are drawn
        // before the row lock), so rebuild the chain: starting at optional, each audit row must
        // start where the previous one ended, every row must be used, and the chain must end at
        // the stored policy. A lost audit event breaks the chain.
        let mut left: Vec<&Value> = audits.iter().collect();
        let mut at = "optional";
        while let Some(i) = left.iter().position(|r| r["old"] == at) {
            at = left.remove(i)["new"].as_str().unwrap();
        }
        assert!(left.is_empty(), "audit rows off the chain: {audits:?}");
        assert_eq!(at, stored, "{audits:?}");
    }
}
