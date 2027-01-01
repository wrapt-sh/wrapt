//! OV4b T4: confirming and cancelling a pairing, the token the status route
//! delivers only after confirmation, the guard's paired path (a confirmed account needs a valid
//! `Wrapt-Runner-Proof`), `:enable` before confirmation, and the move of an adopted profile.
//! The machine is in-process (`runner_pairing::machine`); the internal routes are reached through
//! `router_as_service_account` nested under `/api/internal`, so proofs sign the full path.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_runner_pairing::{MachineKey, Metadata, sign_proof};
use wrapt_threads::runner::link::LinkCaller;
use wrapt_threads::sandbox::{router_as, router_as_service_account};
use wrapt_threads_api::internal::paths;

use super::runner_pairing::{
    Machine, PAIRINGS, count, home_profile, machine, meta, now_secs, pair, post_status, profiles,
};
use super::support::http::{Api, Reply};
use super::support::*;

const PROOF: &str = "wrapt-runner-proof";

fn confirm_path(id: Uuid) -> String {
    format!("{PAIRINGS}/{id}:confirm")
}

pub(super) async fn confirm(api: &Api, session: &str, id: Uuid, fingerprint: &str) -> Reply {
    api.call_as_session(
        session,
        "POST",
        "/api/v1/admin/runner-pairings/{id}:confirm",
        &confirm_path(id),
        &[],
        Some(json!({"fingerprint": fingerprint})),
    )
    .await
}

async fn cancel(api: &Api, session: &str, id: Uuid) -> Reply {
    api.call_as_session(
        session,
        "POST",
        "/api/v1/admin/runner-pairings/{id}:cancel",
        &format!("{PAIRINGS}/{id}:cancel"),
        &[],
        Some(json!({})),
    )
    .await
}

pub(super) async fn enable(api: &Api, name: &str, body: Value) -> Reply {
    api.call_as_session(
        "sess-admin",
        "POST",
        "/api/v1/admin/runners/{name}:enable",
        &format!("/api/v1/admin/runners/{name}:enable"),
        &[],
        Some(body),
    )
    .await
}

/// A pairing made by code, and what the tests ask about it.
pub(super) struct Pairing {
    pub(super) machine: Machine,
    pub(super) id: Uuid,
    pub(super) profile: String,
    pub(super) account: String,
    pub(super) account_id: Uuid,
}

impl Pairing {
    pub(super) fn key(&self) -> &MachineKey {
        &self.machine.key
    }
    pub(super) fn fingerprint(&self) -> String {
        self.machine.key.fingerprint()
    }
}

pub(super) async fn paired_with(api: &Api, metadata: Metadata, extra: Value) -> Pairing {
    let m = machine(&api.fx, metadata).await;
    let r = pair(api, "sess-admin", &m.address(), &m.code(), extra).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let id: Uuid = r.body["id"].as_str().unwrap().parse().unwrap();
    let (account, account_id): (String, Uuid) =
        sqlx::query_as("SELECT account_name, account_id FROM threads.runner_pairing WHERE id = $1")
            .bind(id)
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    Pairing {
        machine: m,
        id,
        profile: r.body["profile"].as_str().unwrap().to_owned(),
        account,
        account_id,
    }
}

pub(super) async fn paired(api: &Api) -> Pairing {
    paired_with(api, meta(), json!({})).await
}

pub(super) async fn confirmed(api: &Api) -> Pairing {
    let p = paired(api).await;
    let r = confirm(api, "sess-admin", p.id, &p.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);
    p
}

/// One request through the real guard decision as the account `p`, nested under
/// `/api/internal`; `proof` is the header value, if any. `uri` is relative to `/api/internal`.
pub(super) async fn call_as(
    fx: &Fx,
    p: &Pairing,
    method: &str,
    uri: &str,
    body: Option<Value>,
    proof: Option<String>,
) -> (u16, Value) {
    call_over(fx, p, None, method, uri, body, proof).await
}

/// [`call_as`] with what the hub says about the link the request came over.
pub(super) async fn call_over(
    fx: &Fx,
    p: &Pairing,
    link: Option<LinkCaller>,
    method: &str,
    uri: &str,
    body: Option<Value>,
    proof: Option<String>,
) -> (u16, Value) {
    let inner = router_as_service_account(
        fx.deps.clone(),
        Arc::new(|_, _| false),
        &p.account,
        p.account_id,
    );
    let app = Router::new().nest("/api/internal", inner);
    let mut b = Request::builder()
        .method(method)
        .uri(format!("/api/internal{uri}"));
    if let Some(proof) = proof {
        b = b.header(PROOF, proof);
    }
    if let Some(link) = link {
        b = b.extension(link);
    }
    let req = match body {
        Some(v) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&v).unwrap())),
        None => b.body(Body::empty()),
    }
    .unwrap();
    let res = tower::ServiceExt::oneshot(app, req).await.unwrap();
    let status = res.status().as_u16();
    let bytes = http_body_util::BodyExt::collect(res.into_body())
        .await
        .unwrap()
        .to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// A proof by `key` over the full path of `uri`.
pub(super) fn proof(fx: &Fx, key: &MachineKey, method: &str, uri: &str) -> String {
    sign_proof(key, method, &format!("/api/internal{uri}"), now_secs(fx))
}

async fn live_tokens(fx: &Fx, account_id: Uuid) -> i64 {
    count(
        fx,
        &format!(
            "SELECT count(*) FROM identity.service_account_token
             WHERE account_id = '{account_id}' AND revoked_at IS NULL"
        ),
    )
    .await
}

pub(super) async fn bound(fx: &Fx, profile: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT account FROM threads.runner_binding WHERE profile = $1 ORDER BY account",
    )
    .bind(profile)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

pub(super) async fn pairing_state(fx: &Fx, id: Uuid) -> String {
    sqlx::query_scalar("SELECT state FROM threads.runner_pairing WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

pub(super) async fn account_revoked(fx: &Fx, account_id: Uuid) -> bool {
    sqlx::query_scalar("SELECT revoked_at IS NOT NULL FROM identity.service_account WHERE id = $1")
        .bind(account_id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

// --- before confirmation -----------------------------------------------------------------------

/// Every request an internal route accepts, one per template and method.
fn every_route() -> Vec<(&'static str, &'static str, String, Option<Value>)> {
    let sb = "th-1";
    let id = |t: &str| t.replace("{id}", sb);
    let empty = || Some(json!({}));
    vec![
        (
            paths::COMMANDS,
            "GET",
            "/sandbox/commands?runner=build-1".to_owned(),
            None,
        ),
        (
            paths::RUNNER,
            "GET",
            "/sandbox/runners/build-1".to_owned(),
            None,
        ),
        (
            paths::RUNNER,
            "POST",
            "/sandbox/runners/build-1:announce".to_owned(),
            Some(json!({"kind": "docker", "capabilities": {}, "backend_identity": "docker:x"})),
        ),
        (
            paths::RUNNER,
            "POST",
            "/sandbox/runners/build-1:release".to_owned(),
            Some(json!({"incarnation": "cp-2", "ended": ["cp-1"], "locked_for_ms": 0})),
        ),
        (
            paths::RUNNER_SECRET,
            "GET",
            "/sandbox/runners/build-1/secrets/kube".to_owned(),
            None,
        ),
        (paths::SANDBOX, "GET", id(paths::SANDBOX), None),
        (paths::STATE, "POST", id(paths::STATE), empty()),
        (paths::STEPS, "POST", id(paths::STEPS), empty()),
        (paths::BINDING, "GET", id(paths::BINDING), None),
        (paths::REPO_CONFIG, "POST", id(paths::REPO_CONFIG), empty()),
        (paths::SEAT, "GET", id(paths::SEAT), None),
        (paths::CREDENTIALS, "GET", id(paths::CREDENTIALS), None),
        (paths::SKILL, "GET", id("/sandbox/{id}/skills/x/1"), None),
        (
            paths::HARNESS_SKILL,
            "GET",
            id("/sandbox/{id}/harness-skills/p/1/x"),
            None,
        ),
        (
            paths::WRITE_BACK,
            "POST",
            format!("/sandbox/credentials/{}:writeBack", Uuid::now_v7()),
            Some(json!({"sandbox": sb, "generation": 1, "fence": 1, "content": "x"})),
        ),
        (paths::EVENTS, "POST", id(paths::EVENTS), empty()),
        (
            paths::DRIVER_COMMANDS,
            "GET",
            id(paths::DRIVER_COMMANDS),
            None,
        ),
        (
            paths::DRIVER_COMMAND_ACK,
            "POST",
            id("/sandbox/{id}/driver-commands/1:ack"),
            empty(),
        ),
        (paths::LIMITS, "POST", id(paths::LIMITS), empty()),
        (
            paths::TUNNEL_IDENTITIES,
            "POST",
            paths::TUNNEL_IDENTITIES.to_owned(),
            Some(json!({"sandbox": sb, "machine": "m-1"})),
        ),
        (
            paths::SESSION_ARCHIVE,
            "GET",
            id(paths::SESSION_ARCHIVE),
            None,
        ),
        (
            paths::SESSION_ARCHIVE,
            "POST",
            id(paths::SESSION_ARCHIVE),
            empty(),
        ),
    ]
}

#[tokio::test]
async fn the_route_table_covers_every_internal_template() {
    let covered: std::collections::BTreeSet<&str> = every_route().iter().map(|r| r.0).collect();
    let all: std::collections::BTreeSet<&str> = paths::ALL.iter().copied().collect();
    assert_eq!(covered, all, "a new internal route needs a row here");
}

#[tokio::test]
async fn before_confirmation_a_leaked_token_reaches_no_route_and_status_delivers_nothing() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = paired(&api).await;
    assert_eq!(p.profile, "build-1");

    // A token issued behind the confirmation's back stands in for a leaked one.
    let cx = fx.system_cx();
    let leaked = fx
        .deps
        .identity
        .service_accounts()
        .issue_replacing(&cx, p.account_id)
        .await
        .unwrap();
    let found = fx
        .deps
        .identity
        .service_accounts()
        .account_of_token(&cx, leaked.token_id)
        .await
        .unwrap();
    assert_eq!(found, Some((p.account_id, p.account.clone())));

    // The guard refuses it on every route, with or without a valid proof.
    for (template, method, uri, body) in every_route() {
        let signed = proof(fx, p.key(), method, &uri);
        for header in [None, Some(signed)] {
            let (status, answer) = call_as(fx, &p, method, &uri, body.clone(), header).await;
            assert_eq!(status, 403, "{method} {template}: {answer}");
            assert_eq!(answer["code"], "runner_unconfirmed", "{method} {template}");
        }
    }

    // The machine's status route answers pending and no token.
    let r = post_status(fx, p.key(), &p.id.to_string(), "198.51.100.30").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "pending");
    assert!(r.body.get("token").is_none_or(Value::is_null), "{}", r.body);

    // The profile cannot be enabled before the fingerprint is confirmed.
    let r = enable(&api, &p.profile, json!({})).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "runner_unconfirmed", "{}", r.body);
    let enabled: bool =
        sqlx::query_scalar("SELECT enabled FROM threads.runner_profile WHERE name = $1")
            .bind(&p.profile)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(!enabled);
}

// --- confirming ----------------------------------------------------------------------------------

#[tokio::test]
async fn confirming_needs_an_admin_with_a_fresh_sign_in_and_the_right_fingerprint() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = paired(&api).await;
    let fp = p.fingerprint();

    let r = confirm(&api, "sess-admin-old", p.id, &fp).await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.code(), "step_up_required", "{}", r.body);
    let r = confirm(&api, "sess-ann", p.id, &fp).await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.code(), "forbidden", "{}", r.body);
    let r = api
        .call(
            "tok-agent",
            "POST",
            "/api/v1/admin/runner-pairings/{id}:confirm",
            &confirm_path(p.id),
            &[],
            Some(json!({"fingerprint": fp})),
        )
        .await;
    assert_eq!(r.status, 403, "{}", r.body);

    let other = MachineKey::generate().unwrap().fingerprint();
    let r = confirm(&api, "sess-admin", p.id, &other).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "fingerprint_mismatch", "{}", r.body);
    assert_eq!(pairing_state(fx, p.id).await, "pending");

    let r = confirm(&api, "sess-admin", Uuid::now_v7(), &fp).await;
    assert_eq!(r.status, 404, "{}", r.body);

    let r = confirm(&api, "sess-admin", p.id, &fp).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "confirmed");
    assert!(!r.body["confirmed_at"].is_null());
    assert_eq!(r.body["confirmed_by"], user(4).to_string());
    assert_eq!(pairing_state(fx, p.id).await, "confirmed");

    let r = confirm(&api, "sess-admin", p.id, &fp).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "pairing_not_pending", "{}", r.body);

    // Confirmation does not enable the profile; the audit row and the event name no token.
    let enabled: bool =
        sqlx::query_scalar("SELECT enabled FROM threads.runner_profile WHERE name = $1")
            .bind(&p.profile)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(!enabled);
    let rows = super::runner_pairing::audit_rows(fx, "threads.runner_pairing_confirmed").await;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].1.contains(&fp), "{}", rows[0].1);
    assert!(!rows[0].1.contains("wrpt"), "{}", rows[0].1);
    assert!(
        fx.events("threads.runner.changed")
            .await
            .iter()
            .any(|e| sqlx::Row::get::<Value, _>(e, "payload")["action"] == "pairing_confirmed")
    );
}

#[tokio::test]
async fn a_confirmed_machine_gets_a_fresh_token_each_time_and_only_the_latest_works() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    let id = p.id.to_string();
    assert_eq!(live_tokens(fx, p.account_id).await, 0);

    let first = post_status(fx, p.key(), &id, "198.51.100.31").await;
    assert_eq!(first.status, 200, "{}", first.body);
    assert!(first.no_store);
    assert_eq!(first.body["state"], "confirmed");
    assert_eq!(first.body["profile"], p.profile);
    assert_eq!(first.body["core_url"], "https://core.wrapt.example");
    assert_eq!(first.body["thread_core_url"], "https://core.wrapt.example");
    assert_eq!(first.body["thread_console_addr"], "core.wrapt.example:8091");
    let t1 = first.body["token"].as_str().unwrap().to_owned();
    assert!(!t1.is_empty());
    assert_eq!(live_tokens(fx, p.account_id).await, 1);

    let second = post_status(fx, p.key(), &id, "198.51.100.31").await;
    assert_eq!(second.status, 200, "{}", second.body);
    let t2 = second.body["token"].as_str().unwrap().to_owned();
    assert_ne!(t1, t2);
    assert_eq!(
        live_tokens(fx, p.account_id).await,
        1,
        "the first token was revoked"
    );

    // Another key cannot get the token.
    let thief = MachineKey::generate().unwrap();
    let r = post_status(fx, &thief, &id, "198.51.100.31").await;
    assert_eq!(r.status, 401, "{}", r.body);
    assert!(!r.body.to_string().contains(&t2));
    assert_eq!(live_tokens(fx, p.account_id).await, 1);
}

#[tokio::test]
async fn a_confirmed_account_needs_a_valid_proof_over_the_full_path() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    let uri = format!("/sandbox/commands?runner={}", p.profile);

    // The recorded key's proof is served; the poll claims nothing (the profile is bound).
    let ok = proof(fx, p.key(), "GET", &uri);
    let (status, body) = call_as(fx, &p, "GET", &uri, None, Some(ok)).await;
    assert!(status == 200 || status == 204, "{status}: {body}");
    let uri_profile = format!("/sandbox/runners/{}", p.profile);
    let ok = proof(fx, p.key(), "GET", &uri_profile);
    let (status, body) = call_as(fx, &p, "GET", &uri_profile, None, Some(ok)).await;
    assert_eq!(status, 200, "{body}");

    // No proof, a proof for another path, another method, an old time and garbage: 401.
    let signed_elsewhere = proof(fx, p.key(), "GET", "/sandbox/commands?runner=other");
    let wrong_method = proof(fx, p.key(), "POST", &uri);
    let stale = sign_proof(
        p.key(),
        "GET",
        &format!("/api/internal{uri}"),
        now_secs(fx) - 301,
    );
    // The path without `/api/internal` is not what the client requested.
    let stripped = sign_proof(p.key(), "GET", &uri, now_secs(fx));
    for bad in [
        None,
        Some(signed_elsewhere),
        Some(wrong_method),
        Some(stale),
        Some(stripped),
        Some("v1 nonsense".to_owned()),
    ] {
        let (status, body) = call_as(fx, &p, "GET", &uri, None, bad).await;
        assert_eq!(status, 401, "{body}");
        assert_eq!(body["code"], "runner_proof_invalid");
    }

    // Another key that signs correctly is a key change: 403 and an audit row naming it.
    let other = MachineKey::generate().unwrap();
    let theirs = proof(fx, &other, "GET", &uri);
    let (status, body) = call_as(fx, &p, "GET", &uri, None, Some(theirs)).await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["code"], "runner_key_changed");
    let rows = super::runner_pairing::audit_rows(fx, "threads.runner_key_mismatch").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "failed");
    assert!(rows[0].1.contains(&other.fingerprint()), "{}", rows[0].1);
    assert!(rows[0].1.contains(&p.profile), "{}", rows[0].1);

    // Invalid proofs are audited at most once a minute per account.
    let invalid_rows = || super::runner_pairing::audit_rows(fx, "threads.runner_proof_invalid");
    assert_eq!(invalid_rows().await.len(), 1);
    fx.advance(61);
    let ok = proof(fx, p.key(), "GET", &uri);
    let (status, _) = call_as(fx, &p, "GET", &uri, None, Some(ok)).await;
    assert!(status == 200 || status == 204);
    let (status, _) = call_as(fx, &p, "GET", &uri, None, None).await;
    assert_eq!(status, 401);
    assert_eq!(invalid_rows().await.len(), 2);
}

#[tokio::test]
async fn a_proof_with_the_right_key_and_the_wrong_clock_names_the_difference() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    let uri = format!("/sandbox/commands?runner={}", p.profile);
    let signed_at = |t: i64| sign_proof(p.key(), "GET", &format!("/api/internal{uri}"), t);
    let invalid_rows = || super::runner_pairing::audit_rows(fx, "threads.runner_proof_invalid");

    // Ahead by 400 s: the same code as any invalid proof, a detail that names the difference.
    let ahead = signed_at(now_secs(fx) + 400);
    let (status, body) = call_as(fx, &p, "GET", &uri, None, Some(ahead)).await;
    assert_eq!(status, 401, "{body}");
    assert_eq!(body["code"], "runner_proof_invalid");
    let detail = body["detail"].as_str().unwrap();
    assert!(
        detail.contains("400 seconds ahead") && detail.contains("300"),
        "{detail}"
    );
    let rows = invalid_rows().await;
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0].1.contains("\"clock_offset_secs\": 400"),
        "{}",
        rows[0].1
    );

    // Throttled as before: a second one inside the minute adds no row.
    let behind = signed_at(now_secs(fx) - 450);
    let (status, body) = call_as(fx, &p, "GET", &uri, None, Some(behind)).await;
    assert_eq!(status, 401, "{body}");
    let detail = body["detail"].as_str().unwrap();
    assert!(detail.contains("450 seconds behind"), "{detail}");
    assert_eq!(invalid_rows().await.len(), 1);

    // Behind, after the minute: a row with the negative offset.
    fx.advance(61);
    let behind = signed_at(now_secs(fx) - 450);
    let (status, _) = call_as(fx, &p, "GET", &uri, None, Some(behind)).await;
    assert_eq!(status, 401);
    let rows = invalid_rows().await;
    assert_eq!(rows.len(), 2);
    assert!(
        rows[1].1.contains("\"clock_offset_secs\": -450"),
        "{}",
        rows[1].1
    );

    // A stale proof whose signature does not verify (another path): today's detail, no offset.
    fx.advance(61);
    let elsewhere = sign_proof(
        p.key(),
        "GET",
        "/api/internal/sandbox/commands?runner=other",
        now_secs(fx) - 400,
    );
    let (status, body) = call_as(fx, &p, "GET", &uri, None, Some(elsewhere)).await;
    assert_eq!(status, 401, "{body}");
    assert_eq!(
        body["detail"],
        "the request carries no valid Wrapt-Runner-Proof"
    );
    let rows = invalid_rows().await;
    assert_eq!(rows.len(), 3);
    assert!(!rows[2].1.contains("clock_offset_secs"), "{}", rows[2].1);

    // The same request with the right time is served.
    let ok = proof(fx, p.key(), "GET", &uri);
    let (status, body) = call_as(fx, &p, "GET", &uri, None, Some(ok)).await;
    assert!(status == 200 || status == 204, "{status}: {body}");
}

#[tokio::test]
async fn cancelled_and_replaced_pairings_and_unknown_accounts_are_forbidden() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    let uri = format!("/sandbox/commands?runner={}", p.profile);
    for state in ["cancelled", "replaced"] {
        sqlx::query("UPDATE threads.runner_pairing SET state = $1 WHERE id = $2")
            .bind(state)
            .bind(p.id)
            .execute(fx.test.admin())
            .await
            .unwrap();
        let ok = proof(fx, p.key(), "GET", &uri);
        let (status, body) = call_as(fx, &p, "GET", &uri, None, Some(ok)).await;
        assert_eq!(status, 403, "{state}: {body}");
        assert_eq!(body["code"], "forbidden");
    }
    // An account with no pairing at all.
    let stranger = Pairing {
        account: "not-a-runner".to_owned(),
        account_id: Uuid::now_v7(),
        ..confirmed_shell(&p)
    };
    let (status, body) = call_as(fx, &stranger, "GET", &uri, None, None).await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["code"], "forbidden");
}

/// A copy of `p` for building a variant account.
fn confirmed_shell(p: &Pairing) -> Pairing {
    Pairing {
        machine: Machine {
            addr: p.machine.addr,
            key: p.machine.key.clone(),
            code: p.machine.code.clone(),
            joined: p.machine.joined.clone(),
        },
        id: p.id,
        profile: p.profile.clone(),
        account: p.account.clone(),
        account_id: p.account_id,
    }
}

#[tokio::test]
async fn a_listed_control_plane_account_needs_no_proof() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    // The same account, but listed: today's behaviour, no pairing lookup.
    let app = Router::new().nest(
        "/api/internal",
        router_as_service_account(
            fx.deps.clone(),
            Arc::new(|name, _| name == "static-control"),
            "static-control",
            Uuid::now_v7(),
        ),
    );
    let req = Request::builder()
        .uri("/api/internal/sandbox/commands?runner=nothing")
        .body(Body::empty())
        .unwrap();
    let res = tower::ServiceExt::oneshot(app, req).await.unwrap();
    assert_ne!(res.status().as_u16(), 401);
    assert_ne!(res.status().as_u16(), 403);
    let _ = p;
}

#[tokio::test]
async fn a_shared_backend_paired_runner_still_needs_the_acknowledgement_after_confirmation() {
    let api = Api::new().await;
    let fx = &api.fx;
    let shared = Metadata {
        capabilities: json!({"docker_in_thread": "privileged-vm"}),
        ..meta()
    };
    let p = paired_with(&api, shared, json!({})).await;
    let r = confirm(&api, "sess-admin", p.id, &p.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = enable(&api, &p.profile, json!({})).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "acknowledgement_required", "{}", r.body);
    let r = enable(&api, &p.profile, json!({"acknowledge": true})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["enabled"], true);
    let _ = fx;
}

#[tokio::test]
async fn a_confirmed_unshared_runner_can_be_enabled() {
    let api = Api::new().await;
    let p = confirmed(&api).await;
    let r = enable(&api, &p.profile, json!({})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["enabled"], true);
}

// --- cancelling ----------------------------------------------------------------------------------

#[tokio::test]
async fn cancelling_revokes_the_account_and_removes_an_unreferenced_new_profile() {
    let api = Api::new().await;
    let fx = &api.fx;
    let baseline = profiles(fx).await;
    let p = paired(&api).await;
    let cx = fx.system_cx();
    let leaked = fx
        .deps
        .identity
        .service_accounts()
        .issue_replacing(&cx, p.account_id)
        .await
        .unwrap();

    let r = cancel(&api, "sess-admin-old", p.id).await;
    assert_eq!(r.code(), "step_up_required", "{}", r.body);
    let r = cancel(&api, "sess-ann", p.id).await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(pairing_state(fx, p.id).await, "pending");

    let r = cancel(&api, "sess-admin", p.id).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "cancelled");
    assert_eq!(profiles(fx).await, baseline, "the new profile is gone");
    assert!(bound(fx, &p.profile).await.is_empty());
    assert!(account_revoked(fx, p.account_id).await);
    assert!(
        fx.deps
            .identity
            .service_accounts()
            .account_of_token(&cx, leaked.token_id)
            .await
            .unwrap()
            .is_none(),
        "the token stopped working"
    );
    let status = post_status(fx, p.key(), &p.id.to_string(), "198.51.100.32").await;
    assert_eq!(status.status, 200, "{}", status.body);
    assert_eq!(status.body["state"], "cancelled");
    assert!(status.body.get("token").is_none_or(Value::is_null));
    assert_eq!(
        super::runner_pairing::audit_rows(fx, "threads.runner_pairing_cancelled")
            .await
            .len(),
        1
    );

    let r = cancel(&api, "sess-admin", p.id).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "pairing_not_pending", "{}", r.body);

    // The name is free again: the same machine can be paired anew.
    let again = paired(&api).await;
    assert_eq!(again.profile, p.profile);
}

#[tokio::test]
async fn a_confirmed_pairing_cannot_be_cancelled() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    let r = cancel(&api, "sess-admin", p.id).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "pairing_not_pending", "{}", r.body);
    assert_eq!(pairing_state(fx, p.id).await, "confirmed");
    assert!(!account_revoked(fx, p.account_id).await);
}

#[tokio::test]
async fn a_new_profile_something_refers_to_is_left_disabled_when_its_pairing_is_cancelled() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = paired(&api).await;
    sqlx::query(
        "INSERT INTO threads.project_setting (platform_project_id, default_runner, updated_at)
         VALUES ($1, $2, now())",
    )
    .bind(Uuid::now_v7())
    .bind(&p.profile)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let r = cancel(&api, "sess-admin", p.id).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let (enabled,): (bool,) =
        sqlx::query_as("SELECT enabled FROM threads.runner_profile WHERE name = $1")
            .bind(&p.profile)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(!enabled, "kept, disabled");
    assert!(bound(fx, &p.profile).await.is_empty());
    assert!(account_revoked(fx, p.account_id).await);
}

// --- adoption ------------------------------------------------------------------------------------

pub(super) async fn profile_row(fx: &Fx, name: &str) -> (bool, Value, Option<String>, i64) {
    sqlx::query_as(
        "SELECT enabled, config, backend_identity, version FROM threads.runner_profile
         WHERE name = $1",
    )
    .bind(name)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

pub(super) async fn lease(fx: &Fx, profile: &str) -> (String, i64) {
    sqlx::query_as("SELECT owner_id, epoch FROM threads.runner_lease WHERE profile = $1")
        .bind(profile)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn confirming_an_adoption_moves_the_profile_to_the_machine() {
    let api = Api::new().await;
    let fx = &api.fx;
    home_profile(fx).await;
    sqlx::query(
        "UPDATE threads.runner_profile
         SET config = config || '{\"guest_core_host\": \"10.209.255.1\", \"keep\": \"me\"}'::jsonb
         WHERE name = 'home'",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let (_, _, identity, version) = profile_row(fx, "home").await;
    let (owner, epoch) = lease(fx, "home").await;

    let p = paired_with(&api, meta(), json!({"adopt": "home"})).await;
    assert_eq!(p.profile, "home");
    assert_eq!(bound(fx, "home").await, ["static-control"]);
    let r = confirm(&api, "sess-admin", p.id, &p.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["adopting"], true);

    assert_eq!(bound(fx, "home").await, std::slice::from_ref(&p.account));
    let (enabled, config, after_identity, after_version) = profile_row(fx, "home").await;
    assert!(enabled, "confirmation never changes the enabled flag");
    assert_eq!(after_identity, identity, "the backend identity is kept");
    assert!(after_version > version);
    assert_eq!(config["host"], "unix:///var/run/docker.sock");
    assert_eq!(config["guest_core_url"], "http://10.209.255.1:8081");
    assert!(config.get("guest_core_host").is_none(), "{config}");
    assert_eq!(config["keep"], "me");
    let (after_owner, after_epoch) = lease(fx, "home").await;
    assert_eq!(after_owner, owner, "the lease owner stays");
    assert_eq!(after_epoch, epoch + 1);

    // The old controller is unbound: its polls answer 403.
    let old = router_as(fx.deps.clone(), "static-control", Uuid::now_v7());
    let req = Request::builder()
        .uri("/sandbox/commands?runner=home&owner=o1")
        .body(Body::empty())
        .unwrap();
    let res = tower::ServiceExt::oneshot(old, req).await.unwrap();
    assert_eq!(res.status().as_u16(), 403);

    // The new account is served through the paired path with its proof.
    let uri = "/sandbox/runners/home".to_owned();
    let ok = proof(fx, p.key(), "GET", &uri);
    let (status, body) = call_as(fx, &p, "GET", &uri, None, Some(ok)).await;
    assert_eq!(status, 200, "{body}");

    let adopted = super::runner_pairing::audit_rows(fx, "threads.runner_adopted").await;
    assert_eq!(adopted.len(), 1);
    assert!(
        fx.events("threads.runner.changed")
            .await
            .iter()
            .any(|e| sqlx::Row::get::<Value, _>(e, "payload")["action"] == "adopted")
    );
    // A static-list account is not revoked: it is not a paired account.
    assert_eq!(
        super::runner_pairing::audit_rows(fx, "threads.runner_pairing_confirmed")
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn an_adoption_whose_backend_changed_before_confirmation_is_refused_and_stays_pending() {
    let api = Api::new().await;
    let fx = &api.fx;
    home_profile(fx).await;
    let p = paired_with(&api, meta(), json!({"adopt": "home"})).await;
    let (_, _, _, version) = profile_row(fx, "home").await;
    let (_, epoch) = lease(fx, "home").await;
    sqlx::query(
        "UPDATE threads.runner_profile SET backend_identity = 'docker:another-daemon'
         WHERE name = 'home'",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let r = confirm(&api, "sess-admin", p.id, &p.fingerprint()).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "runner_identity_changed", "{}", r.body);
    assert_eq!(pairing_state(fx, p.id).await, "pending");
    assert_eq!(bound(fx, "home").await, ["static-control"]);
    assert_eq!(lease(fx, "home").await.1, epoch);
    assert_eq!(profile_row(fx, "home").await.3, version);
}

#[tokio::test]
async fn a_machine_that_changed_its_key_replaces_its_old_pairing_and_account() {
    let api = Api::new().await;
    let fx = &api.fx;
    let old = confirmed(&api).await;
    // The machine pairs again with a new key, adopting its own profile.
    let new = paired_with(&api, meta(), json!({"adopt": old.profile})).await;
    assert_ne!(old.fingerprint(), new.fingerprint());
    assert_eq!(
        bound(fx, &old.profile).await,
        std::slice::from_ref(&old.account)
    );
    let r = confirm(&api, "sess-admin", new.id, &new.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);

    assert_eq!(
        bound(fx, &old.profile).await,
        std::slice::from_ref(&new.account)
    );
    assert_eq!(pairing_state(fx, old.id).await, "replaced");
    assert_eq!(pairing_state(fx, new.id).await, "confirmed");
    assert!(account_revoked(fx, old.account_id).await);
    assert!(!account_revoked(fx, new.account_id).await);
    let ended: (Option<Uuid>, bool) = sqlx::query_as(
        "SELECT ended_by, ended_at IS NOT NULL FROM threads.runner_pairing WHERE id = $1",
    )
    .bind(old.id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(ended, (Some(user(4).as_uuid()), true));
    // The old key's machine is told it was replaced and gets no token.
    let r = post_status(fx, old.key(), &old.id.to_string(), "198.51.100.33").await;
    assert_eq!(r.body["state"], "replaced", "{}", r.body);
    assert!(r.body.get("token").is_none_or(Value::is_null));
    // The new key's machine gets its token.
    let r = post_status(fx, new.key(), &new.id.to_string(), "198.51.100.33").await;
    assert_eq!(r.body["state"], "confirmed", "{}", r.body);
    assert!(r.body["token"].is_string());
}
