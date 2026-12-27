//! OV4b T5: a paired account acts only for the profiles it is bound to.
//! It never claims an unbound profile, whatever its lease says, and a call naming a profile it may
//! not act for answers `403 runner_not_bound` with the profile named. A paired account serves
//! `docker` only. Requests go through the real guard decision (`router_as_service_account`).

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_runner_link::StreamKind;
use wrapt_runner_pairing::MachineKey;
use wrapt_threads::runner::link::LinkCaller;
use wrapt_threads::runner::{MAX_OPERATION, NewProfile, create_profile};
use wrapt_threads::sandbox::{self, router_as, router_as_service_account};
use wrapt_threads_api::AllowedFor;
use wrapt_threads_api::internal::{InternalErrorCode, TunnelIdentityRequest, paths};

use super::runner_binding::every_route;
use super::runner_pairing::{count, meta};
use super::runner_pairing_guard::{
    Pairing, bound, call_as, confirm, confirmed, paired, paired_with, pairing_state, proof,
};
use super::support::http::Api;
use super::support::*;

fn docker(name: &str) -> NewProfile {
    NewProfile {
        name: name.to_owned(),
        kind: "docker".to_owned(),
        config: json!({"host": "unix:///other/docker.sock"}),
        secret_refs: json!({"token": "store:token"}),
        capabilities: json!({"docker_in_thread": "unprivileged"}),
        backend_identity: Some(format!("docker:{name}-daemon")),
        allowed_for: AllowedFor::default(),
        enabled: true,
        by: None,
    }
}

fn announce_body(kind: &str) -> Value {
    json!({"kind": kind, "capabilities": {"docker_in_thread": "unprivileged"},
           "backend_identity": "docker:9f3a7c1e-fictional"})
}

/// A profile and the state its lease is in.
async fn setup(fx: &Fx, name: &str, case: char) {
    create_profile(&fx.deps, &docker(name)).await.unwrap();
    fx.secrets.put(name, "token", "v");
    match case {
        // Bound to another account, live.
        'a' => fx.live_as(name, "other-plane", Some("o9")).await,
        // Unbound, no lease: nothing to do.
        'b' => {}
        // Unbound with a live lease.
        'c' => {
            fx.live_as(name, "other-plane", Some("o9")).await;
            unbind(fx, name).await;
        }
        // Unbound, expired past the takeover window.
        'd' => {
            let past = i64::try_from(MAX_OPERATION.as_secs()).unwrap() + 600;
            fx.lease_times_as(
                name,
                "other-plane",
                Some("o9"),
                plus(fx.now(), -past - 90),
                plus(fx.now(), -past),
            )
            .await;
            unbind(fx, name).await;
        }
        _ => unreachable!(),
    }
}

async fn unbind(fx: &Fx, name: &str) {
    sqlx::query("DELETE FROM threads.runner_binding WHERE profile = $1")
        .bind(name)
        .execute(fx.test.admin())
        .await
        .unwrap();
}

/// The four operations naming `name`: (label, method, uri, body).
fn operations(name: &str) -> Vec<(&'static str, &'static str, String, Option<Value>)> {
    vec![
        (
            "poll",
            "GET",
            format!("/sandbox/commands?runner={name}&owner=o1"),
            None,
        ),
        (
            "announce",
            "POST",
            format!("/sandbox/runners/{name}:announce"),
            Some(announce_body("docker")),
        ),
        (
            "profile read",
            "GET",
            format!("/sandbox/runners/{name}"),
            None,
        ),
        (
            "secret",
            "GET",
            format!("/sandbox/runners/{name}/secrets/token?owner=o1"),
            None,
        ),
    ]
}

async fn call_signed(
    fx: &Fx,
    p: &Pairing,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let header = proof(fx, p.key(), method, uri);
    call_as(fx, p, method, uri, body, Some(header)).await
}

async fn unchanged(fx: &Fx, name: &str, expected: &[&str]) {
    assert_eq!(bound(fx, name).await, expected, "bindings of {name}");
}

#[tokio::test]
async fn a_confirmed_paired_account_is_refused_with_the_profile_named_and_claims_nothing() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    for (case, name) in [('a', "pa"), ('b', "pb"), ('c', "pc"), ('d', "pd")] {
        setup(fx, name, case).await;
        let before: Vec<String> = bound(fx, name).await;
        for (label, method, uri, body) in operations(name) {
            let (status, problem) = call_signed(fx, &p, method, &uri, body).await;
            assert_eq!(status, 403, "{label} on case {case}: {problem}");
            assert_eq!(
                problem["code"], "runner_not_bound",
                "{label} on case {case}: {problem}"
            );
            assert_eq!(problem["profile"], name, "{label} on case {case}");
        }
        assert_eq!(bound(fx, name).await, before, "case {case} binds nothing");
    }
    // The leases were not touched either (no lease row was created for the unleased profile).
    assert_eq!(
        count(
            fx,
            "SELECT count(*) FROM threads.runner_lease WHERE profile = 'pb'"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn before_confirmation_the_guard_answers_unconfirmed_and_nothing_is_bound() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = paired(&api).await;
    for (case, name) in [('a', "pa"), ('b', "pb"), ('c', "pc"), ('d', "pd")] {
        setup(fx, name, case).await;
        let before = bound(fx, name).await;
        for (label, method, uri, body) in operations(name) {
            let (status, problem) = call_as(fx, &p, method, &uri, body, None).await;
            assert_eq!(status, 403, "{label} on case {case}: {problem}");
            assert_eq!(problem["code"], "runner_unconfirmed", "{label}: {problem}");
        }
        assert_eq!(bound(fx, name).await, before);
    }
}

#[tokio::test]
async fn a_legacy_listed_account_still_claims_an_expired_unbound_profile() {
    let fx = Fx::new().await;
    setup(&fx, "pd", 'd').await;
    let app = router_as(fx.deps.clone(), "plane", Uuid::now_v7());
    let req = Request::builder()
        .uri("/sandbox/commands?runner=pd&owner=o1")
        .body(Body::empty())
        .unwrap();
    let status = tower::ServiceExt::oneshot(app, req).await.unwrap().status();
    assert!(status.is_success(), "{status}");
    assert_eq!(bound(&fx, "pd").await, ["plane"]);
}

#[tokio::test]
async fn a_paired_account_serves_only_docker_for_its_own_profile() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    let uri = format!("/sandbox/runners/{}:announce", p.profile);
    let before: (String, Value, i64) = sqlx::query_as(
        "SELECT kind, capabilities, version FROM threads.runner_profile WHERE name = $1",
    )
    .bind(&p.profile)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    for (kind, code) in [
        ("host", "paired_host_refused"),
        ("podman", "paired_kind_refused"),
    ] {
        let (status, problem) = call_signed(fx, &p, "POST", &uri, Some(announce_body(kind))).await;
        assert_eq!(status, 422, "{kind}: {problem}");
        assert_eq!(problem["code"], code, "{kind}: {problem}");
    }
    let after: (String, Value, i64) = sqlx::query_as(
        "SELECT kind, capabilities, version FROM threads.runner_profile WHERE name = $1",
    )
    .bind(&p.profile)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(after, before, "the profile is unchanged");
    // The matching announce still works.
    let mut ok = announce_body("docker");
    ok["backend_identity"] = json!(meta().backend_identity);
    let (status, body) = call_signed(fx, &p, "POST", &uri, Some(ok)).await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
async fn a_paired_poll_names_the_first_refused_profile_and_serves_its_own() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    setup(fx, "pa", 'a').await;
    let own = p.profile.clone();

    let uri = format!("/sandbox/commands?runner={own},pa&owner=o1");
    let (status, problem) = call_signed(fx, &p, "GET", &uri, None).await;
    assert_eq!(status, 403, "{problem}");
    assert_eq!(problem["code"], "runner_not_bound");
    assert_eq!(problem["profile"], "pa");
    // The order does not matter: the refused profile is named, not the served one.
    let uri = format!("/sandbox/commands?runner=pa,{own}&owner=o1");
    let (_, problem) = call_signed(fx, &p, "GET", &uri, None).await;
    assert_eq!(problem["profile"], "pa");
    unchanged(fx, "pa", &["other-plane"]).await;

    let uri = format!("/sandbox/commands?runner={own}&owner=o1");
    let (status, body) = call_signed(fx, &p, "GET", &uri, None).await;
    assert!(status == 200 || status == 204, "{status} {body}");
}

/// A sandbox pinned to `profile` (the thread is made on the default runner and its sandbox moved).
async fn sandbox_on(fx: &Fx, profile: &str) -> String {
    let key = fx
        .service
        .create(&fx.cx(member(1)), input(json!({"goal": "scope"})))
        .await
        .unwrap()
        .summary
        .key;
    let id = format!("th-{}", number_of(&key));
    sqlx::query("UPDATE threads.sandbox SET runner = $2 WHERE id = $1")
        .bind(&id)
        .bind(profile)
        .execute(fx.test.admin())
        .await
        .unwrap();
    id
}

/// The answer's stable problem fields: `instance` and `request_id` name the request, not the
/// answer. (status, problem without those)
fn stable(answer: (u16, Value)) -> (u16, Value) {
    let (status, mut problem) = answer;
    if let Some(o) = problem.as_object_mut() {
        o.remove("instance");
        o.remove("request_id");
    }
    (status, problem)
}

/// D1: a paired runner's account gets the unknown
/// sandbox's answer for a sandbox of another runner and for one of a retired runner.
#[tokio::test]
async fn a_paired_account_sees_a_foreign_or_retired_runners_sandbox_as_unknown_on_every_route() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    create_profile(&fx.deps, &docker("elsewhere"))
        .await
        .unwrap();
    create_profile(&fx.deps, &docker("gone")).await.unwrap();
    let foreign = sandbox_on(fx, "elsewhere").await;
    let retired = sandbox_on(fx, "gone").await;
    sqlx::query("UPDATE threads.runner_profile SET retired_at = now() WHERE name = 'gone'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let unknown = "th-999999".to_owned();

    let templates: Vec<&str> = every_route("th-1")
        .iter()
        .filter(|r| {
            r.0.contains("{id}") || r.0 == paths::WRITE_BACK || r.0 == paths::TUNNEL_IDENTITIES
        })
        .map(|r| r.0)
        .collect();
    assert!(templates.len() >= 15, "{templates:?}");
    for (template, method, _, _) in every_route("th-1")
        .into_iter()
        .filter(|r| templates.contains(&r.0))
    {
        let mut answers = Vec::new();
        for sb in [&foreign, &retired, &unknown] {
            let (_, _, uri, body) = every_route(sb)
                .into_iter()
                .find(|r| r.0 == template && r.1 == method)
                .unwrap();
            let answer = stable(call_signed(fx, &p, method, &uri, body).await);
            assert_eq!(answer.0, 404, "{method} {template} on {sb}: {}", answer.1);
            assert_eq!(answer.1["code"], "not_found", "{method} {template}");
            assert!(answer.1.get("profile").is_none(), "{method} {template}");
            answers.push(answer);
        }
        assert_eq!(
            answers[0], answers[2],
            "{method} {template}: foreign vs unknown"
        );
        assert_eq!(
            answers[1], answers[2],
            "{method} {template}: retired vs unknown"
        );
    }
}

/// The adoption race: past the guard, a caller whose pairing an adoption just
/// replaced keeps `403`; a confirmed caller gets `404`.
#[tokio::test]
async fn a_caller_replaced_by_an_adoption_after_the_guard_keeps_403_and_a_confirmed_one_gets_404() {
    let api = Api::new().await;
    let fx = &api.fx;
    let old = confirmed(&api).await;
    let other = confirmed(&api).await;
    let sandbox = sandbox_on(fx, &old.profile).await;
    let request = TunnelIdentityRequest {
        sandbox: sandbox.clone(),
        machine: "m-1".to_owned(),
    };

    // Confirmed and bound elsewhere: unknown.
    let e =
        wrapt_threads::runner::binding::authorize_sandbox(&fx.deps, &other.account, &sandbox, true)
            .await
            .unwrap_err();
    assert!(
        matches!(e.code, InternalErrorCode::NotFound),
        "{:?}",
        e.code
    );
    let e = wrapt_threads::sandbox::tunnel_identity(&fx.deps, &other.account, &request, true)
        .await
        .unwrap_err();
    assert!(
        matches!(e.code, InternalErrorCode::NotFound),
        "{:?}",
        e.code
    );

    // An adoption by another pairing replaces `old`: its binding is gone, its pairing replaced.
    let new = paired_with(&api, meta(), json!({"adopt": old.profile})).await;
    let r = confirm(&api, "sess-admin", new.id, &new.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(pairing_state(fx, old.id).await, "replaced");
    assert!(
        bound(fx, &old.profile)
            .await
            .iter()
            .all(|a| *a != old.account)
    );

    let e =
        wrapt_threads::runner::binding::authorize_sandbox(&fx.deps, &old.account, &sandbox, true)
            .await
            .unwrap_err();
    assert!(
        matches!(e.code, InternalErrorCode::Forbidden),
        "{:?}",
        e.code
    );
    let e = wrapt_threads::sandbox::tunnel_identity(&fx.deps, &old.account, &request, true)
        .await
        .unwrap_err();
    assert!(
        matches!(e.code, InternalErrorCode::RunnerNotBound),
        "{:?}",
        e.code
    );
    // The same callers without the paired flag keep today's answers too.
    let e = wrapt_threads::runner::binding::authorize_sandbox(
        &fx.deps,
        &other.account,
        &sandbox,
        false,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(e.code, InternalErrorCode::Forbidden),
        "{:?}",
        e.code
    );
}

// --- RS3 D1: a paired account's requests stay on its own pairing's link --------------------------

/// As `call_as`, over a link serving `link` (the hub's `LinkCaller` extension), or off the link
/// for `None`.
async fn call_over(
    fx: &Fx,
    p: &Pairing,
    link: Option<Uuid>,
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
        b = b.header("wrapt-runner-proof", proof);
    }
    let mut req = match body {
        Some(v) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&v).unwrap())),
        None => b.body(Body::empty()),
    }
    .unwrap();
    if let Some(pairing) = link {
        req.extensions_mut().insert(LinkCaller {
            pairing,
            kind: StreamKind::Control,
        });
    }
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

async fn signed_over(
    fx: &Fx,
    p: &Pairing,
    link: Option<Uuid>,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let header = proof(fx, p.key(), method, uri);
    call_over(fx, p, link, method, uri, body, Some(header)).await
}

/// The routes a paired account uses, as (method, uri, body) for its own profile.
fn own_routes(profile: &str) -> Vec<(&'static str, String, Option<Value>)> {
    vec![
        ("GET", format!("/sandbox/runners/{profile}"), None),
        (
            "GET",
            format!("/sandbox/commands?runner={profile}&owner=o1"),
            None,
        ),
        (
            "POST",
            format!("/sandbox/runners/{profile}:announce"),
            Some(announce_body("docker")),
        ),
        ("GET", "/sandbox/th-999999".to_owned(), None),
        (
            "POST",
            "/sandbox/th-999999/state".to_owned(),
            Some(json!({})),
        ),
    ]
}

/// D1: with another pairing's `LinkCaller`, every route answers the unknown sandbox's `404`,
/// before the pairing's state and the proof are looked at; with its own pairing's `LinkCaller`, and
/// with none, the answers are today's.
#[tokio::test]
async fn a_paired_account_over_another_pairings_link_gets_the_unknown_sandbox_answer() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    let other = Uuid::now_v7();
    let unknown = stable(signed_over(fx, &p, Some(p.id), "GET", "/sandbox/th-999999", None).await);
    assert_eq!(unknown.0, 404, "{}", unknown.1);
    assert_eq!(unknown.1["code"], "not_found");

    for (method, uri, body) in own_routes(&p.profile) {
        let direct = signed_over(fx, &p, None, method, &uri, body.clone()).await;
        let own = signed_over(fx, &p, Some(p.id), method, &uri, body.clone()).await;
        if uri.starts_with("/sandbox/commands") {
            // The first poll takes the lease (200), later ones renew it (204).
            assert!([200, 204].contains(&own.0), "{uri}: {}", own.1);
        } else {
            assert_eq!(stable(own), stable(direct), "{method} {uri}: own link");
        }
        let foreign = signed_over(fx, &p, Some(other), method, &uri, body).await;
        assert_eq!(
            stable(foreign.clone()),
            unknown,
            "{method} {uri} over another link: {}",
            foreign.1
        );
    }
}

#[tokio::test]
async fn another_pairings_link_hides_the_state_and_the_proof_of_the_pairing() {
    let api = Api::new().await;
    let fx = &api.fx;
    let other = Uuid::now_v7();
    let uri = "/sandbox/th-999999";
    let unknown = {
        let q = confirmed(&api).await;
        stable(signed_over(fx, &q, Some(q.id), "GET", uri, None).await)
    };

    // Pending: the guard says "unconfirmed" on the pairing's own link and on none; not here.
    let pending = paired(&api).await;
    let (status, problem) = call_over(fx, &pending, Some(pending.id), "GET", uri, None, None).await;
    assert_eq!(
        (status, problem["code"].clone()),
        (403, json!("runner_unconfirmed"))
    );
    assert_eq!(
        stable(call_over(fx, &pending, Some(other), "GET", uri, None, None).await),
        unknown,
        "a pending pairing"
    );

    // Replaced: `forbidden` on its own link; not over another.
    let replaced = confirmed(&api).await;
    sqlx::query("UPDATE threads.runner_pairing SET state = 'replaced' WHERE id = $1")
        .bind(replaced.id)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let (status, problem) = signed_over(fx, &replaced, Some(replaced.id), "GET", uri, None).await;
    assert_eq!((status, problem["code"].clone()), (403, json!("forbidden")));
    assert_eq!(
        stable(signed_over(fx, &replaced, Some(other), "GET", uri, None).await),
        unknown,
        "a replaced pairing"
    );

    // A confirmed pairing with a bad proof (another key's, and none).
    let live = confirmed(&api).await;
    let wrong = MachineKey::generate().unwrap();
    let bad = proof(fx, &wrong, "GET", uri);
    let (status, problem) = call_over(
        fx,
        &live,
        Some(live.id),
        "GET",
        uri,
        None,
        Some(bad.clone()),
    )
    .await;
    assert_eq!(
        (status, problem["code"].clone()),
        (403, json!("runner_key_changed"))
    );
    assert_eq!(
        stable(call_over(fx, &live, Some(other), "GET", uri, None, Some(bad)).await),
        unknown,
        "another key's proof"
    );
    assert_eq!(
        stable(call_over(fx, &live, Some(other), "GET", uri, None, None).await),
        unknown,
        "no proof"
    );
}

// --- RS3 D2: a retired profile looks unknown to a paired account ----------------------------------

async fn retire(fx: &Fx, name: &str) {
    sqlx::query("UPDATE threads.runner_profile SET retired_at = now() WHERE name = $1")
        .bind(name)
        .execute(fx.test.admin())
        .await
        .unwrap();
}

/// A listed control-plane account (no pairing) asking `uri` directly.
async fn listed_call(fx: &Fx, method: &str, uri: &str, body: Option<Value>) -> (u16, Value) {
    let app = router_as(fx.deps.clone(), "plane", Uuid::now_v7());
    let b = Request::builder().method(method).uri(uri);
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

#[tokio::test]
async fn a_retired_profile_answers_a_confirmed_paired_account_as_an_unknown_one_does() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    create_profile(&fx.deps, &docker("gone")).await.unwrap();
    fx.secrets.put("gone", "token", "v");
    retire(fx, "gone").await;
    for (label, method, uri, body) in operations("gone") {
        let (status, problem) = call_signed(fx, &p, method, &uri, body).await;
        assert_eq!(status, 403, "{label}: {problem}");
        assert_eq!(problem["code"], "runner_not_bound", "{label}: {problem}");
        assert_eq!(problem["profile"], "gone", "{label}");
    }
    // The same operations naming a profile that never existed answer the same way.
    for (label, method, uri, body) in operations("nowhere") {
        let (status, problem) = call_signed(fx, &p, method, &uri, body).await;
        assert_eq!(status, 403, "{label}: {problem}");
        assert_eq!(problem["code"], "runner_not_bound", "{label}: {problem}");
        assert_eq!(problem["profile"], "nowhere", "{label}");
    }
}

/// Secret delivery for a paired account authorizes before it reads the profile: an unknown name,
/// another runner's profile and a retired one answer alike.
#[tokio::test]
async fn secret_delivery_does_not_tell_a_paired_account_which_profiles_exist() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    setup(fx, "pa", 'a').await;
    for name in ["pa", "nowhere"] {
        let uri = format!("/sandbox/runners/{name}/secrets/token?owner=o1");
        let (status, problem) = call_signed(fx, &p, "GET", &uri, None).await;
        assert_eq!(status, 403, "{name}: {problem}");
        assert_eq!(problem["code"], "runner_not_bound", "{name}: {problem}");
        assert_eq!(problem["profile"], name);
    }
}

/// Listed accounts keep `409 runner_retired` (the former controller's stop signal and the
/// reaper's inventory), the poll's `retired` list, and `404` for an unknown secret profile.
#[tokio::test]
async fn a_listed_account_keeps_the_retired_answers() {
    let fx = Fx::new().await;
    create_profile(&fx.deps, &docker("gone")).await.unwrap();
    fx.secrets.put("gone", "token", "v");
    retire(&fx, "gone").await;
    for (label, method, uri, body) in [
        (
            "profile read",
            "GET",
            "/sandbox/runners/gone".to_owned(),
            None,
        ),
        (
            "announce",
            "POST",
            "/sandbox/runners/gone:announce".to_owned(),
            Some(announce_body("docker")),
        ),
        (
            "secret",
            "GET",
            "/sandbox/runners/gone/secrets/token?owner=o1".to_owned(),
            None,
        ),
    ] {
        let (status, problem) = listed_call(&fx, method, &uri, body).await;
        assert_eq!(status, 409, "{label}: {problem}");
        assert_eq!(problem["code"], "runner_retired", "{label}: {problem}");
    }
    let (status, body) =
        listed_call(&fx, "GET", "/sandbox/commands?runner=gone&owner=o1", None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["retired"], json!(["gone"]));
    let (status, problem) = listed_call(
        &fx,
        "GET",
        "/sandbox/runners/nowhere/secrets/token?owner=o1",
        None,
    )
    .await;
    assert_eq!(status, 404, "{problem}");
}

/// S7: a paired caller whose pairing is no longer confirmed in the statement's snapshot (an unpair
/// or an adoption committed after the guard) keeps `409`; a confirmed one gets `403`.
#[tokio::test]
async fn a_paired_caller_whose_pairing_ended_keeps_the_retired_answer() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    create_profile(&fx.deps, &docker("gone")).await.unwrap();
    retire(fx, "gone").await;
    let e = wrapt_threads::runner::binding::authorize_profile(&fx.deps, &p.account, "gone", false)
        .await
        .unwrap_err();
    assert!(
        matches!(e.code, InternalErrorCode::RunnerNotBound),
        "{:?}",
        e.code
    );
    // A listed caller (`may_claim`) is not hidden from.
    let e = wrapt_threads::runner::binding::authorize_profile(&fx.deps, &p.account, "gone", true)
        .await
        .unwrap_err();
    assert!(
        matches!(e.code, InternalErrorCode::RunnerRetired),
        "{:?}",
        e.code
    );
    sqlx::query("UPDATE threads.runner_pairing SET state = 'replaced' WHERE id = $1")
        .bind(p.id)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let e = wrapt_threads::runner::binding::authorize_profile(&fx.deps, &p.account, "gone", false)
        .await
        .unwrap_err();
    assert!(
        matches!(e.code, InternalErrorCode::RunnerRetired),
        "{:?}",
        e.code
    );
    let e = sandbox::runner_secret(&fx.deps, "gone", "token", Some("o1"), &p.account, false)
        .await
        .unwrap_err();
    assert!(
        matches!(e.code, InternalErrorCode::RunnerRetired),
        "{:?}",
        e.code
    );
}
