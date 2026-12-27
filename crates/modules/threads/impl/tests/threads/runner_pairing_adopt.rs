//! OV4b T6: a paired machine adopts a populated `docker` profile from a
//! listed control-plane account. The sandboxes keep their machine, volume and snapshot ids; the old
//! controller is unbound and fenced out; the new account takes the lease only after the takeover
//! window; the profile's endpoint becomes the machine's.

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_threads::runner::{MAX_OPERATION, NewProfile, create_profile};
use wrapt_threads::sandbox::{self, router_as};
use wrapt_threads_api::AllowedFor;
use wrapt_threads_api::internal::StateReport;

use super::runner_pairing::{audit_rows, machine, meta, pair};
use super::runner_pairing_guard::{
    Pairing, account_revoked, bound, call_as, confirm, confirmed, lease, paired_with,
    pairing_state, profile_row, proof,
};
use super::support::http::Api;
use super::support::*;

const DAEMON_A: &str = "docker:daemon-a";

pub(super) async fn remote(fx: &Fx, name: &str, identity: &str) {
    remote_with_refs(fx, name, identity, json!({})).await;
}

async fn remote_with_refs(fx: &Fx, name: &str, identity: &str, secret_refs: Value) {
    create_profile(
        &fx.deps,
        &NewProfile {
            name: name.to_owned(),
            kind: "docker".to_owned(),
            config: json!({"host": "unix:///old/remote/docker.sock", "guest_core_host": "10.209.255.1"}),
            secret_refs,
            capabilities: json!({"docker_in_thread": "unprivileged"}),
            backend_identity: Some(identity.to_owned()),
            allowed_for: AllowedFor::default(),
            enabled: true,
            by: None,
        },
    )
    .await
    .unwrap();
}

fn state_report(value: Value) -> StateReport {
    serde_json::from_value(value).unwrap()
}

/// Three sandboxes on `profile`: running (th-1), suspended hot (th-2) and cold (th-3), with
/// machine, workspace and snapshot references. Returns their keys.
pub(super) async fn populate(fx: &Fx, profile: &str) -> [String; 3] {
    let mut keys = Vec::new();
    for goal in ["running", "suspended", "cold"] {
        let t = fx
            .service
            .create(
                &fx.cx(member(1)),
                input(json!({"goal": goal, "runner": profile})),
            )
            .await
            .unwrap();
        keys.push(t.summary.key);
    }
    for (n, key) in keys.iter().enumerate() {
        let sb = format!("th-{}", number_of(key));
        sandbox::report_state(
            &fx.deps,
            &sb,
            &state_report(json!({
                "generation": 1, "transition": "attach", "attempt": 1, "state": "ready", "epoch": 1,
                "machine": {"id": format!("m-{n}"), "address": format!("10.20.0.{}", n + 7)},
                "workspace_ref": format!("vol-{n}"), "snapshot_ref": format!("snap-{n}"),
            })),
        )
        .await
        .unwrap();
    }
    let cx = fx.cx(member(1));
    for key in &keys[1..] {
        fx.service.suspend(&cx, key, None).await.unwrap();
        let sb = format!("th-{}", number_of(key));
        sandbox::report_state(
            &fx.deps,
            &sb,
            &state_report(json!({
                "generation": 2, "transition": "detach", "attempt": 1, "state": "suspended_hot",
                "epoch": 1,
            })),
        )
        .await
        .unwrap();
    }
    // The third one went cold: no machine, only its snapshot.
    sqlx::query(
        "UPDATE threads.sandbox SET state = 'suspended_cold', desired_state = 'cold', machine = NULL
         WHERE id = $1",
    )
    .bind(format!("th-{}", number_of(&keys[2])))
    .execute(fx.test.admin())
    .await
    .unwrap();
    [keys[0].clone(), keys[1].clone(), keys[2].clone()]
}

pub(super) async fn sandbox_refs(
    fx: &Fx,
) -> Vec<(
    String,
    String,
    Option<Value>,
    Option<String>,
    Option<String>,
)> {
    sqlx::query_as(
        "SELECT id, state, machine, workspace_ref, snapshot_ref FROM threads.sandbox ORDER BY id",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

/// One request as a listed account through the test router; (status, body).
pub(super) async fn listed(
    fx: &Fx,
    who: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let app = router_as(fx.deps.clone(), who, Uuid::now_v7());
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

async fn signed(
    fx: &Fx,
    p: &Pairing,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let header = proof(fx, p.key(), method, uri);
    call_as(fx, p, method, uri, body, Some(header)).await
}

pub(super) async fn set_expiry(fx: &Fx, profile: &str, secs_from_now: i64) {
    sqlx::query("UPDATE threads.runner_lease SET expires_at = $2 WHERE profile = $1")
        .bind(profile)
        .bind(plus(fx.now(), secs_from_now))
        .execute(fx.test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn an_adopted_profile_moves_to_the_machine_and_the_old_controller_is_fenced_out() {
    let api = Api::new().await;
    let fx = &api.fx;
    remote(fx, "remote", DAEMON_A).await;
    fx.live_as("remote", "static-control", Some("o1")).await;
    let [running, suspended, _cold] = populate(fx, "remote").await;
    let refs = sandbox_refs(fx).await;
    let (_, _, identity, _) = profile_row(fx, "remote").await;
    let sb_running = format!("th-{}", number_of(&running));

    let mut metadata = meta();
    metadata.backend_identity = DAEMON_A.to_owned();
    let p = paired_with(&api, metadata.clone(), json!({"adopt": "remote"})).await;

    // Pending: the old controller still polls and reports.
    let (status, body) = listed(
        fx,
        "static-control",
        "GET",
        "/sandbox/commands?runner=remote&owner=o1",
        None,
    )
    .await;
    assert!(status == 200 || status == 204, "{status} {body}");
    let report = json!({"generation": 1, "transition": "observe", "attempt": 5,
                        "state": "ready", "epoch": 1});
    let (status, body) = listed(
        fx,
        "static-control",
        "POST",
        &format!("/sandbox/{sb_running}/state"),
        Some(report.clone()),
    )
    .await;
    assert_eq!(status, 200, "{body}");

    let r = confirm(&api, "sess-admin", p.id, &p.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);

    // The old account is unbound: its poll names the profile, its late report is refused.
    let (status, body) = listed(
        fx,
        "static-control",
        "GET",
        "/sandbox/commands?runner=remote&owner=o1",
        None,
    )
    .await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["code"], "runner_not_bound");
    assert_eq!(body["profile"], "remote");
    let mut late = report.clone();
    late["attempt"] = json!(6);
    let (status, _) = listed(
        fx,
        "static-control",
        "POST",
        &format!("/sandbox/{sb_running}/state"),
        Some(late),
    )
    .await;
    assert_eq!(status, 403);

    // A report with the old epoch, sent by the new account, is dropped as stale.
    let mut old_epoch = report.clone();
    old_epoch["attempt"] = json!(7);
    let (status, body) = signed(
        fx,
        &p,
        "POST",
        &format!("/sandbox/{sb_running}/state"),
        Some(old_epoch),
    )
    .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], "stale_epoch");

    // The takeover waits for the old lease's expiry plus MAX_OPERATION.
    let poll = format!("/sandbox/commands?runner={}&owner=n1", p.profile);
    assert_eq!(p.profile, "remote");
    let (status, body) = signed(fx, &p, "GET", &poll, None).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], "runner_owned");
    let window = i64::try_from(MAX_OPERATION.as_secs()).unwrap();
    set_expiry(fx, "remote", -window + 120).await;
    let (status, body) = signed(fx, &p, "GET", &poll, None).await;
    assert_eq!(status, 409, "still inside the window: {body}");
    set_expiry(fx, "remote", -window - 5).await;
    let (_, old_epoch_now) = lease(fx, "remote").await;
    let (status, body) = signed(fx, &p, "GET", &poll, None).await;
    assert_eq!(status, 200, "{body}");
    let epoch = body["epochs"]["remote"].as_u64().unwrap();
    assert!(i64::try_from(epoch).unwrap() > old_epoch_now, "{body}");
    assert_eq!(lease(fx, "remote").await.0, "n1");

    // Nothing the sandboxes reference moved.
    assert_eq!(sandbox_refs(fx).await, refs);
    let (enabled, config, after_identity, _) = profile_row(fx, "remote").await;
    assert!(enabled);
    assert_eq!(
        after_identity, identity,
        "the backend identity is unchanged"
    );
    assert_eq!(config["host"], metadata.docker_host);
    assert_eq!(config["guest_core_url"], "http://10.209.255.1:8081");
    assert!(config.get("guest_core_host").is_none(), "{config}");

    // Resuming the suspended thread reaches the new controller.
    fx.service
        .resume(&fx.cx(member(1)), &suspended, None)
        .await
        .unwrap();
    let (status, body) = signed(fx, &p, "GET", &poll, None).await;
    assert_eq!(status, 200, "{body}");
    let sb_suspended = format!("th-{}", number_of(&suspended));
    let commands = body["commands"].as_array().unwrap();
    assert!(
        commands
            .iter()
            .any(|c| c["sandbox"] == sb_suspended && c["desired"] == "running"),
        "{body}"
    );
    assert_eq!(audit_rows(fx, "threads.runner_adopted").await.len(), 1);
}

#[tokio::test]
async fn a_machine_with_another_daemon_is_refused_and_a_changed_profile_blocks_confirmation() {
    let api = Api::new().await;
    let fx = &api.fx;
    remote(fx, "remote", DAEMON_A).await;
    fx.live_as("remote", "static-control", Some("o1")).await;

    let mut other = meta();
    other.backend_identity = "docker:daemon-b".to_owned();
    let m = machine(fx, other).await;
    let r = pair(
        &api,
        "sess-admin",
        &m.address(),
        &m.code(),
        json!({"adopt": "remote"}),
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "runner_identity_changed", "{}", r.body);

    let mut same = meta();
    same.backend_identity = DAEMON_A.to_owned();
    let p = paired_with(&api, same, json!({"adopt": "remote"})).await;
    let (_, epoch) = lease(fx, "remote").await;
    sqlx::query("UPDATE threads.runner_profile SET backend_identity = 'docker:daemon-c' WHERE name = 'remote'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let r = confirm(&api, "sess-admin", p.id, &p.fingerprint()).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "runner_identity_changed");
    assert_eq!(pairing_state(fx, p.id).await, "pending");
    assert_eq!(bound(fx, "remote").await, ["static-control"]);
    assert_eq!(lease(fx, "remote").await.1, epoch);
}

#[tokio::test]
async fn adopting_one_of_two_profiles_stops_only_that_profile_of_a_listed_controller() {
    let api = Api::new().await;
    let fx = &api.fx;
    remote(fx, "a", DAEMON_A).await;
    remote(fx, "b", "docker:daemon-b").await;
    fx.live_as("a", "static-control", Some("o1")).await;
    fx.live_as("b", "static-control", Some("o1")).await;
    let (status, body) = listed(
        fx,
        "static-control",
        "GET",
        "/sandbox/commands?runner=a,b&owner=o1",
        None,
    )
    .await;
    assert!(status == 200 || status == 204, "{status} {body}");

    let mut metadata = meta();
    metadata.backend_identity = DAEMON_A.to_owned();
    let p = paired_with(&api, metadata, json!({"adopt": "a"})).await;
    let r = confirm(&api, "sess-admin", p.id, &p.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);

    let (status, body) = listed(
        fx,
        "static-control",
        "GET",
        "/sandbox/commands?runner=a,b&owner=o1",
        None,
    )
    .await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["code"], "runner_not_bound");
    assert_eq!(body["profile"], "a");
    let before = sqlx::query_scalar::<_, wrapt_core::Timestamp>(
        "SELECT renewed_at FROM threads.runner_lease WHERE profile = 'b'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    fx.advance(30);
    let (status, body) = listed(
        fx,
        "static-control",
        "GET",
        "/sandbox/commands?runner=b&owner=o1",
        None,
    )
    .await;
    assert!(status == 200 || status == 204, "{status} {body}");
    let after = sqlx::query_scalar::<_, wrapt_core::Timestamp>(
        "SELECT renewed_at FROM threads.runner_lease WHERE profile = 'b'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(after.as_jiff() > before.as_jiff(), "b's lease was renewed");
}

#[tokio::test]
async fn a_machine_pairing_again_with_a_new_key_keeps_working_until_confirmed_then_replaces_the_old()
 {
    let api = Api::new().await;
    let fx = &api.fx;
    let old = confirmed(&api).await;
    let uri = format!("/sandbox/runners/{}", old.profile);
    let (status, _) = signed(fx, &old, "GET", &uri, None).await;
    assert_eq!(status, 200);

    let new = paired_with(&api, meta(), json!({"adopt": old.profile})).await;
    let (status, body) = signed(fx, &old, "GET", &uri, None).await;
    assert_eq!(
        status, 200,
        "the old account works while the new key waits: {body}"
    );
    let r = confirm(&api, "sess-admin", new.id, &new.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);

    assert_eq!(pairing_state(fx, old.id).await, "replaced");
    assert!(account_revoked(fx, old.account_id).await);
    // The old token no longer authenticates: the guard no longer finds a confirmed pairing.
    let (status, _) = signed(fx, &old, "GET", &uri, None).await;
    assert_eq!(status, 403);
    let (status, body) = signed(fx, &new, "GET", &uri, None).await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
async fn adoption_drops_a_docker_host_secret_and_keeps_the_other_secrets() {
    let api = Api::new().await;
    let fx = &api.fx;
    remote_with_refs(
        fx,
        "remote",
        DAEMON_A,
        json!({"host": "store:old-host", "tls_ca": "store:old-ca"}),
    )
    .await;
    fx.live_as("remote", "static-control", Some("o1")).await;
    let mut metadata = meta();
    metadata.backend_identity = DAEMON_A.to_owned();
    let p = paired_with(&api, metadata.clone(), json!({"adopt": "remote"})).await;
    let r = confirm(&api, "sess-admin", p.id, &p.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);

    let refs: Value =
        sqlx::query_scalar("SELECT secret_refs FROM threads.runner_profile WHERE name = 'remote'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(
        refs.get("host").is_none(),
        "the old host secret is gone: {refs}"
    );
    assert_eq!(refs["tls_ca"], "store:old-ca", "other secrets stay: {refs}");
    let (_, config, _, _) = profile_row(fx, "remote").await;
    assert_eq!(config["host"], metadata.docker_host);
}
