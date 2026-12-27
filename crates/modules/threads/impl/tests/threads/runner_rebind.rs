//! OV3 G1, T1 (plan D6, ADR-0125 section 9 M2): the managed local runner's one rebind from
//! `host:<hostname>` to `host-key:SHA256:<fingerprint>`, fenced by the lease. Requests go through
//! the real internal routes in the controller's order: announce, claim the lease with a poll that
//! names an `owner`, then `:rebind`. No lease is inserted by hand at rebind time.

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_threads::ThreadsDeps;
use wrapt_threads::runner::local::MANAGED_PROFILE;
use wrapt_threads::runner::{MAX_OPERATION, TTL};
use wrapt_threads::sandbox::router_as;

use super::runner_pairing_guard::{call_as, confirmed, proof};
use super::support::http::Api;
use super::support::*;

const OLD: &str = "host:laptop.example";
const KEY_A: &str = "host-key:SHA256:Zm9vYmFyZmljdGlvbmFsa2V5QQ";
const KEY_B: &str = "host-key:SHA256:Zm9vYmFyZmljdGlvbmFsa2V5Qg";
const ACTION: &str = "threads.runner.identity_rebound";

fn plane() -> Uuid {
    Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0b01)
}

fn other_plane() -> Uuid {
    Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0b02)
}

/// One request as the account `who` (id `id`), through the internal router.
async fn call(
    deps: &ThreadsDeps,
    who: (&str, Uuid),
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let app = router_as(deps.clone(), who.0, who.1);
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

fn announce_body(identity: &str) -> Value {
    json!({"kind": "host", "capabilities": {"docker_in_thread": "none", "isolation": "process"},
           "backend_identity": identity})
}

async fn announce(fx: &Fx, name: &str, identity: &str) -> (u16, Value) {
    call(
        &fx.deps,
        ("plane", plane()),
        "POST",
        &format!("/sandbox/runners/{name}:announce"),
        Some(announce_body(identity)),
    )
    .await
}

/// A poll as the controller incarnation `owner`; the answer's status (`204` is served).
async fn poll(fx: &Fx, name: &str, owner: &str) -> (u16, Value) {
    let (status, body) = call(
        &fx.deps,
        ("plane", plane()),
        "GET",
        &format!("/sandbox/commands?runner={name}&owner={owner}"),
        None,
    )
    .await;
    (if status == 204 { 200 } else { status }, body)
}

async fn rebind_as(
    fx: &Fx,
    who: (&str, Uuid),
    name: &str,
    from: &str,
    to: &str,
    incarnation: &str,
) -> (u16, Value) {
    call(
        &fx.deps,
        who,
        "POST",
        &format!("/sandbox/runners/{name}:rebind"),
        Some(json!({"from": from, "to": to, "incarnation": incarnation})),
    )
    .await
}

async fn rebind(fx: &Fx, from: &str, to: &str, incarnation: &str) -> (u16, Value) {
    rebind_as(
        fx,
        ("plane", plane()),
        MANAGED_PROFILE,
        from,
        to,
        incarnation,
    )
    .await
}

async fn switch_on(fx: &Fx) {
    fx.set(
        "threads.local_runner",
        json!({
            "enabled": true,
            "profile": MANAGED_PROFILE,
            "service_account_id": plane(),
            "acknowledged_by": user(1).as_uuid(),
            "acknowledged_at": "2026-11-30T10:00:00Z",
        }),
    )
    .await;
}

/// One human member: the instance of a person who runs Wrapt on a laptop.
async fn single_member(fx: &Fx) {
    sqlx::query(
        "UPDATE identity.\"user\" SET status = 'suspended' WHERE id <> $1 AND NOT is_system",
    )
    .bind(user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
}

/// The first run of a controller: announce, claim the lease with `first`, a thread on the
/// managed runner that is then suspended with a workspace, a snapshot and a machine. Then the
/// controller "restarts": its lease and binding are gone, as if the process had exited long ago.
async fn populated(fx: &Fx) -> String {
    switch_on(fx).await;
    single_member(fx).await;
    assert_eq!(announce(fx, MANAGED_PROFILE, OLD).await.0, 200);
    assert_eq!(poll(fx, MANAGED_PROFILE, "inc-0").await.0, 200);
    let key = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "work", "runner": MANAGED_PROFILE})),
        )
        .await
        .unwrap()
        .summary
        .key;
    fx.service
        .suspend(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    fx.report_sandbox(&key, "suspended_hot").await;
    fx.exec(
        "UPDATE threads.sandbox SET workspace_ref = 'ws-example', snapshot_ref = 'snap-example',
            machine = '{\"id\": \"proc-1\"}'::jsonb WHERE thread_id = $1",
        &key,
    )
    .await;
    fx.no_lease(MANAGED_PROFILE).await;
    key
}

/// The new controller process: announces the old identity again (claiming the unbound profile)
/// and takes the lease under `incarnation`, as `Controller::join` does.
async fn restart(fx: &Fx, incarnation: &str) {
    assert_eq!(announce(fx, MANAGED_PROFILE, OLD).await.0, 200);
    assert_eq!(poll(fx, MANAGED_PROFILE, incarnation).await.0, 200);
}

async fn sandbox_row(fx: &Fx, key: &str) -> Value {
    sqlx::query_scalar("SELECT to_jsonb(s) FROM threads.sandbox s WHERE s.thread_id = (SELECT id FROM threads.thread WHERE number = $1)")
        .bind(number_of(key))
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn profile_row(fx: &Fx, name: &str) -> Value {
    sqlx::query_scalar("SELECT to_jsonb(p) FROM threads.runner_profile p WHERE name = $1")
        .bind(name)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn audit(fx: &Fx) -> Vec<Value> {
    sqlx::query_scalar("SELECT details FROM audit.entry WHERE action = $1 ORDER BY occurred_at")
        .bind(ACTION)
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
}

fn without(mut row: Value, keys: &[&str]) -> Value {
    for k in keys {
        row.as_object_mut().unwrap().remove(*k);
    }
    row
}

/// A refusal: `409 runner_identity_changed`, the profile row, the sandbox row and the audit log
/// unchanged.
async fn refused(fx: &Fx, key: &str, answer: (u16, Value), what: &str, before: (&Value, &Value)) {
    assert_eq!(answer.0, 409, "{what}: {}", answer.1);
    assert_eq!(answer.1["code"], "runner_identity_changed", "{what}");
    assert_eq!(
        &profile_row(fx, MANAGED_PROFILE).await,
        before.0,
        "{what}: the profile is unchanged"
    );
    assert_eq!(&sandbox_row(fx, key).await, before.1, "{what}: the sandbox");
    assert!(audit(fx).await.is_empty(), "{what}: nothing is audited");
}

async fn snapshot(fx: &Fx, key: &str) -> (Value, Value) {
    (
        profile_row(fx, MANAGED_PROFILE).await,
        sandbox_row(fx, key).await,
    )
}

#[tokio::test]
async fn the_lease_holder_rebinds_a_populated_managed_runner_and_nothing_else_changes() {
    let fx = Fx::new().await;
    let key = populated(&fx).await;
    restart(&fx, "inc-a").await;
    let sandbox_before = sandbox_row(&fx, &key).await;
    let profile_before = profile_row(&fx, MANAGED_PROFILE).await;
    assert_eq!(profile_before["backend_identity"], OLD);

    let (status, view) = rebind(&fx, OLD, KEY_A, "inc-a").await;
    assert_eq!(status, 200, "{view}");
    assert_eq!(view["backend_identity"], KEY_A);
    assert_eq!(view["name"], MANAGED_PROFILE);

    // Only the identity (and its timestamp) changed on the profile; the sandbox is untouched.
    let profile_after = profile_row(&fx, MANAGED_PROFILE).await;
    assert_eq!(profile_after["backend_identity"], KEY_A);
    let ignore = ["backend_identity", "updated_at"];
    assert_eq!(
        without(profile_after, &ignore),
        without(profile_before, &ignore)
    );
    assert_eq!(sandbox_row(&fx, &key).await, sandbox_before);
    assert_eq!(sandbox_before["runner"], MANAGED_PROFILE);
    assert_eq!(sandbox_before["workspace_ref"], "ws-example");
    assert_eq!(sandbox_before["snapshot_ref"], "snap-example");

    // The audit row names both identities.
    let rows = audit(&fx).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["from"], OLD);
    assert_eq!(rows[0]["to"], KEY_A);
    assert_eq!(rows[0]["profile"], MANAGED_PROFILE);

    // (b) The next announce carries the key identity and is plain; the old one is now refused.
    let (status, view) = announce(&fx, MANAGED_PROFILE, KEY_A).await;
    assert_eq!(status, 200, "{view}");
    assert_eq!(view["backend_identity"], KEY_A);
    let (status, view) = announce(&fx, MANAGED_PROFILE, OLD).await;
    assert_eq!(
        (status, &view["code"]),
        (409, &json!("runner_identity_changed"))
    );

    // A resume of the suspended thread is delivered to the managed runner and accepted.
    fx.service
        .resume(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    let (status, commands) = poll(&fx, MANAGED_PROFILE, "inc-a").await;
    assert_eq!(status, 200);
    let command = commands["commands"]
        .as_array()
        .and_then(|c| c.iter().find(|c| c["thread"] == key.as_str()))
        .unwrap_or_else(|| panic!("the resume is delivered: {commands}"))
        .clone();
    assert_eq!(command["desired"], "running");
    let epoch = commands["epochs"][MANAGED_PROFILE].as_u64().unwrap();
    let (status, body) = call(
        &fx.deps,
        ("plane", plane()),
        "POST",
        &format!("/sandbox/{}/state", command["sandbox"].as_str().unwrap()),
        Some(json!({
            "generation": command["generation"], "transition": "attach", "attempt": 1,
            "state": "ready", "workspace_ref": "ws-example", "epoch": epoch,
            "runner_user": "ann",
        })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(sandbox_row(&fx, &key).await["runner"], MANAGED_PROFILE);
}

#[tokio::test]
async fn a_second_rebind_is_refused_whatever_it_names() {
    let fx = Fx::new().await;
    let key = populated(&fx).await;
    restart(&fx, "inc-a").await;
    assert_eq!(rebind(&fx, OLD, KEY_A, "inc-a").await.0, 200);
    let before = snapshot(&fx, &key).await;
    let one = audit(&fx).await;
    assert_eq!(one.len(), 1);
    // host-key: to another host-key:, and the old from again.
    for (from, to) in [(KEY_A, KEY_B), (OLD, KEY_B), (OLD, KEY_A)] {
        let answer = rebind(&fx, from, to, "inc-a").await;
        assert_eq!(answer.0, 409, "{from} -> {to}: {}", answer.1);
        assert_eq!(answer.1["code"], "runner_identity_changed");
        assert_eq!(snapshot(&fx, &key).await, before);
    }
    assert_eq!(audit(&fx).await, one);
}

#[tokio::test]
async fn a_rebind_that_does_not_go_from_host_to_host_key_is_refused() {
    let fx = Fx::new().await;
    let key = populated(&fx).await;
    restart(&fx, "inc-a").await;
    let (p, s) = snapshot(&fx, &key).await;
    for (from, to, what) in [
        (OLD, "host:other.example", "host to host"),
        (OLD, "docker:daemon-1", "to a docker identity"),
        (OLD, "", "to nothing"),
        (
            "host:other.example",
            KEY_A,
            "from does not match the record",
        ),
        ("", KEY_A, "from nothing"),
    ] {
        let answer = rebind(&fx, from, to, "inc-a").await;
        refused(&fx, &key, answer, what, (&p, &s)).await;
    }
}

#[tokio::test]
async fn another_account_the_wrong_incarnation_or_an_expired_lease_is_refused() {
    let fx = Fx::new().await;
    let key = populated(&fx).await;
    restart(&fx, "inc-a").await;
    let (p, s) = snapshot(&fx, &key).await;

    // Another control-plane account, even with the right incarnation id.
    let answer = rebind_as(
        &fx,
        ("other", other_plane()),
        MANAGED_PROFILE,
        OLD,
        KEY_A,
        "inc-a",
    )
    .await;
    refused(&fx, &key, answer, "another account", (&p, &s)).await;

    // The recorded account with an incarnation that does not hold the lease.
    let answer = rebind(&fx, OLD, KEY_A, "inc-b").await;
    refused(&fx, &key, answer, "another incarnation", (&p, &s)).await;
    let answer = rebind(&fx, OLD, KEY_A, "").await;
    refused(&fx, &key, answer, "no incarnation", (&p, &s)).await;

    // The right incarnation, but the lease ran out.
    fx.advance(i64::try_from(TTL.as_secs()).unwrap() + 1);
    let answer = rebind(&fx, OLD, KEY_A, "inc-a").await;
    refused(&fx, &key, answer, "an expired lease", (&p, &s)).await;
    // Still refused past the takeover window; and a poll renews it, after which it passes.
    fx.advance(i64::try_from(MAX_OPERATION.as_secs()).unwrap());
    let answer = rebind(&fx, OLD, KEY_A, "inc-a").await;
    refused(&fx, &key, answer, "a lease past its window", (&p, &s)).await;
    assert_eq!(poll(&fx, MANAGED_PROFILE, "inc-a").await.0, 200);
    assert_eq!(rebind(&fx, OLD, KEY_A, "inc-a").await.0, 200);
}

#[tokio::test]
async fn a_profile_the_setting_does_not_own_is_refused() {
    let fx = Fx::new().await;
    switch_on(&fx).await;
    single_member(&fx).await;
    // A file-configured host profile: the server's file enables it, the setting does not own it.
    let mut file = fx.deps.clone();
    file.host_runner_enabled = true;
    let a = call(
        &file,
        ("plane", plane()),
        "POST",
        "/sandbox/runners/lab:announce",
        Some(announce_body(OLD)),
    )
    .await;
    assert_eq!(a.0, 200, "{}", a.1);
    let polled = call(
        &file,
        ("plane", plane()),
        "GET",
        "/sandbox/commands?runner=lab&owner=inc-a",
        None,
    )
    .await;
    assert!(matches!(polled.0, 200 | 204), "{}", polled.1);
    let before = profile_row(&fx, "lab").await;
    let (status, body) = call(
        &file,
        ("plane", plane()),
        "POST",
        "/sandbox/runners/lab:rebind",
        Some(json!({"from": OLD, "to": KEY_A, "incarnation": "inc-a"})),
    )
    .await;
    assert_eq!(
        (status, &body["code"]),
        (409, &json!("runner_identity_changed"))
    );
    assert_eq!(profile_row(&fx, "lab").await, before);
    assert!(audit(&fx).await.is_empty());
}

#[tokio::test]
async fn a_profile_of_another_kind_is_refused() {
    let fx = Fx::new().await;
    let key = populated(&fx).await;
    restart(&fx, "inc-a").await;
    sqlx::query("UPDATE threads.runner_profile SET kind = 'docker' WHERE name = $1")
        .bind(MANAGED_PROFILE)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let (p, s) = snapshot(&fx, &key).await;
    let answer = rebind(&fx, OLD, KEY_A, "inc-a").await;
    refused(&fx, &key, answer, "a docker profile", (&p, &s)).await;
}

#[tokio::test]
async fn the_setting_off_or_another_recorded_account_refuses() {
    let fx = Fx::new().await;
    let key = populated(&fx).await;
    restart(&fx, "inc-a").await;
    let (p, s) = snapshot(&fx, &key).await;
    fx.set(
        "threads.local_runner",
        json!({
            "enabled": true,
            "profile": MANAGED_PROFILE,
            "service_account_id": other_plane(),
            "acknowledged_by": user(1).as_uuid(),
            "acknowledged_at": "2026-11-30T10:00:00Z",
        }),
    )
    .await;
    let answer = rebind(&fx, OLD, KEY_A, "inc-a").await;
    refused(
        &fx,
        &key,
        answer,
        "the setting records another account",
        (&p, &s),
    )
    .await;
    fx.set(
        "threads.local_runner",
        json!({"enabled": false, "profile": MANAGED_PROFILE, "service_account_id": plane()}),
    )
    .await;
    let answer = rebind(&fx, OLD, KEY_A, "inc-a").await;
    refused(&fx, &key, answer, "the setting is off", (&p, &s)).await;
}

#[tokio::test]
async fn a_paired_runner_account_never_rebinds() {
    let api = Api::new().await;
    let fx = &api.fx;
    let key = populated(fx).await;
    restart(fx, "inc-a").await;
    let (p, s) = snapshot(fx, &key).await;
    let paired = confirmed(&api).await;
    let uri = format!("/sandbox/runners/{MANAGED_PROFILE}:rebind");
    let header = proof(fx, paired.key(), "POST", &uri);
    let (status, body) = call_as(
        fx,
        &paired,
        "POST",
        &uri,
        Some(json!({"from": OLD, "to": KEY_A, "incarnation": "inc-a"})),
        Some(header),
    )
    .await;
    refused(fx, &key, (status, body), "a paired account", (&p, &s)).await;
}

#[tokio::test]
async fn announcing_the_key_identity_against_a_host_record_is_still_refused() {
    let fx = Fx::new().await;
    let key = populated(&fx).await;
    let (p, s) = snapshot(&fx, &key).await;
    // Only the route rebinds; an announce never does, populated or not.
    let answer = announce(&fx, MANAGED_PROFILE, KEY_A).await;
    refused(&fx, &key, answer, "announce of the key identity", (&p, &s)).await;
    // The old identity is still accepted, as before.
    assert_eq!(announce(&fx, MANAGED_PROFILE, OLD).await.0, 200);
}
