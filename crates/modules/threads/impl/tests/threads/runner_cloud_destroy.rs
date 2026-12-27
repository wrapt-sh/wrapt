//! OV4d C3: destroying a cloud server only when nothing remains on it. The
//! provider is the in-memory `FakeCloud`; the machine is a claim of the token found in the user
//! data the fake received; work on a profile is a sandbox row written directly, and the control
//! plane's report that releases it is an update of the same row. Races are driven by holding the
//! locks of a transaction on a second connection, not by timing.

use std::time::Duration;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_integrations_api::{CallCtx, CloudError};
use wrapt_runner_pairing::{MachineKey, Metadata, PairingToken};
use wrapt_threads::runner::cloud::reconcile;

use super::runner_cloud::{SERVERS, create, request, state_of, token_in, token_spent};
use super::runner_pairing::{PAIRINGS, TOKENS, audit_rows, claim_for, count, meta, post_claim};
use super::runner_pairing_guard::{account_revoked, bound, confirm, paired_with, pairing_state};
use super::support::cloud::user_connection;
use super::support::http::{Api, Reply};
use super::support::*;

const MIN: i64 = 60;

// --- the machines ----------------------------------------------------------------------------

/// A machine's metadata with its own Docker backend, so two machines are never the same one.
pub(super) fn meta_for(n: u32) -> Metadata {
    let mut m = meta();
    m.backend_identity = format!("docker:fictional-machine-{n}");
    m.hostname = format!("build-{n}.example");
    m
}

/// A server whose machine claimed its token.
pub(super) struct Up {
    pub(super) id: Uuid,
    pub(super) key: MachineKey,
    pub(super) pairing: Uuid,
    pub(super) meta: Metadata,
}

pub(super) fn user_data_of(fx: &Fx, name: &str) -> String {
    fx.cloud
        .servers()
        .into_iter()
        .find(|d| d.name == name)
        .expect("a droplet of that name")
        .user_data
}

/// A server created at the provider, its machine not yet paired.
pub(super) async fn bare(api: &Api, name: &str) -> Uuid {
    let r = create(api, request(api, name)).await;
    assert_eq!(r.status, 201, "{}", r.body);
    r.body["id"].as_str().unwrap().parse().unwrap()
}

/// A server created, its token claimed by a machine (profile `name`, pending) and the job run,
/// so the server is `running`.
pub(super) async fn up(api: &Api, name: &str, n: u32) -> Up {
    let id = bare(api, name).await;
    let fx = &api.fx;
    let token = token_in(&user_data_of(fx, name));
    let key = MachineKey::generate().unwrap();
    let m = meta_for(n);
    let c = post_claim(
        fx,
        &claim_for(fx, &key, &token, &m),
        &format!("198.51.100.{}", 10 + n),
    )
    .await;
    assert_eq!(c.status, 200, "{}", c.body);
    let pairing = c.body["pairing_id"].as_str().unwrap().parse().unwrap();
    reconcile(&fx.deps).await.unwrap();
    assert_eq!(state_of(fx, name).await.0, "running");
    Up {
        id,
        key,
        pairing,
        meta: m,
    }
}

/// One more profile claimed with the same key and the same machine (a token an admin made).
async fn second_token(api: &Api, name: &str) -> PairingToken {
    let r = api
        .call_as_session(
            "sess-admin",
            "POST",
            TOKENS,
            TOKENS,
            &[],
            Some(json!({"name": name})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    PairingToken::parse(r.body["token"].as_str().unwrap()).unwrap()
}

pub(super) async fn members(fx: &Fx, server: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT profile FROM threads.cloud_server_member WHERE server_id = $1 ORDER BY profile",
    )
    .bind(server)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

pub(super) async fn retired(fx: &Fx, name: &str) -> bool {
    sqlx::query_scalar("SELECT retired_at IS NOT NULL FROM threads.runner_profile WHERE name = $1")
        .bind(name)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

pub(super) async fn profile_exists(fx: &Fx, name: &str) -> bool {
    count(
        fx,
        &format!("SELECT count(*) FROM threads.runner_profile WHERE name = '{name}'"),
    )
    .await
        == 1
}

// --- the work on a profile -------------------------------------------------------------------

/// What a thread and its sandbox look like.
#[derive(Clone, Copy)]
pub(super) struct Work {
    pub(super) owner: u128,
    pub(super) private: bool,
    pub(super) status: &'static str,
    pub(super) desired: &'static str,
    pub(super) state: &'static str,
    pub(super) machine: bool,
    pub(super) workspace: bool,
    pub(super) snapshot: bool,
}

/// A finished thread whose workspace is kept.
pub(super) fn kept() -> Work {
    Work {
        owner: 1,
        private: false,
        status: "done",
        desired: "finished",
        state: "terminated",
        machine: false,
        workspace: true,
        snapshot: false,
    }
}

/// A thread that is running and holds a machine.
pub(super) fn running() -> Work {
    Work {
        status: "running",
        desired: "running",
        state: "ready",
        machine: true,
        workspace: false,
        ..kept()
    }
}

/// A paused thread: its workspace is kept hot.
pub(super) fn paused() -> Work {
    Work {
        status: "suspended",
        desired: "suspended",
        state: "suspended_hot",
        ..kept()
    }
}

/// Nothing left: a terminated sandbox with no reference.
pub(super) fn historical() -> Work {
    Work {
        workspace: false,
        ..kept()
    }
}

async fn thread_id(fx: &Fx, key: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM threads.thread WHERE number = $1")
        .bind(number_of(key))
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

/// A thread of `w.owner` with its sandbox on `profile` as `w` says. Returns its key and id.
pub(super) async fn work(fx: &Fx, profile: &str, w: Work) -> (String, Uuid) {
    let thread = fx
        .service
        .create(
            &fx.cx(member(w.owner)),
            input(json!({"goal": "fictional work", "private": w.private})),
        )
        .await
        .unwrap();
    let key = thread.summary.key.clone();
    let id = thread_id(fx, &key).await;
    sqlx::query("UPDATE threads.thread SET status = $2 WHERE id = $1")
        .bind(id)
        .bind(w.status)
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO threads.sandbox
            (id, thread_id, desired_state, state, runner, machine, workspace_ref, snapshot_ref)
         VALUES ($1, $2, $3, $4, $5,
                 CASE WHEN $6 THEN '{\"id\": \"vm-1\"}'::jsonb END,
                 CASE WHEN $7 THEN 'ws-1' END, CASE WHEN $8 THEN 'snap-1' END)
         ON CONFLICT (thread_id) DO UPDATE SET
            desired_state = EXCLUDED.desired_state, state = EXCLUDED.state,
            runner = EXCLUDED.runner, machine = EXCLUDED.machine,
            workspace_ref = EXCLUDED.workspace_ref, snapshot_ref = EXCLUDED.snapshot_ref",
    )
    .bind(format!("th-{}", number_of(&key)))
    .bind(id)
    .bind(w.desired)
    .bind(w.state)
    .bind(profile)
    .bind(w.machine)
    .bind(w.workspace)
    .bind(w.snapshot)
    .execute(fx.test.admin())
    .await
    .unwrap();
    (key, id)
}

/// The control plane's reports: everything on `profile` is released.
pub(super) async fn release_all(fx: &Fx, profile: &str) {
    sqlx::query(
        "UPDATE threads.sandbox SET state = 'terminated', machine = NULL, workspace_ref = NULL,
            snapshot_ref = NULL WHERE runner = $1",
    )
    .bind(profile)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn desired_of(fx: &Fx, thread: Uuid) -> String {
    sqlx::query_scalar("SELECT desired_state FROM threads.sandbox WHERE thread_id = $1")
        .bind(thread)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

// --- the routes ------------------------------------------------------------------------------

pub(super) async fn check(api: &Api, session: &str, id: Uuid) -> Reply {
    api.call_as_session(
        session,
        "GET",
        "/api/v1/admin/runner-servers/{id}/destroy-check",
        &format!("{SERVERS}/{id}/destroy-check"),
        &[],
        None,
    )
    .await
}

async fn purge_as(api: &Api, session: &str, id: Uuid) -> Reply {
    api.call_as_session(
        session,
        "POST",
        "/api/v1/admin/runner-servers/{id}:purge",
        &format!("{SERVERS}/{id}:purge"),
        &[],
        None,
    )
    .await
}

pub(super) async fn purge(api: &Api, id: Uuid) -> Reply {
    purge_as(api, "sess-admin", id).await
}

pub(super) async fn destroy_as(api: &Api, session: &str, id: Uuid, mode: &str) -> Reply {
    api.call_as_session(
        session,
        "POST",
        "/api/v1/admin/runner-servers/{id}:destroy",
        &format!("{SERVERS}/{id}:destroy"),
        &[],
        Some(json!({"mode": mode})),
    )
    .await
}

pub(super) async fn destroy(api: &Api, id: Uuid, mode: &str) -> Reply {
    destroy_as(api, "sess-admin", id, mode).await
}

async fn unpair(api: &Api, name: &str) -> Reply {
    api.call_as_session(
        "sess-admin",
        "POST",
        "/api/v1/admin/runners/{name}:unpair",
        &format!("/api/v1/admin/runners/{name}:unpair"),
        &[],
        Some(json!({})),
    )
    .await
}

async fn cancel(api: &Api, pairing: Uuid) -> Reply {
    api.call_as_session(
        "sess-admin",
        "POST",
        "/api/v1/admin/runner-pairings/{id}:cancel",
        &format!("{PAIRINGS}/{pairing}:cancel"),
        &[],
        Some(json!({})),
    )
    .await
}

/// What the check lists for `profile`.
fn remaining(body: &Value, profile: &str) -> Vec<Value> {
    body["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == profile)
        .unwrap_or_else(|| panic!("no profile {profile} in {body}"))["remaining"]
        .as_array()
        .unwrap()
        .clone()
}

/// How many threads of `kind` the check hides from the caller on `profile`.
fn hidden(body: &Value, profile: &str, kind: &str) -> i64 {
    body["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == profile)
        .unwrap()["hidden"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["kind"] == kind)
        .map_or(0, |h| h["count"].as_i64().unwrap())
}

// --- who may ---------------------------------------------------------------------------------

#[tokio::test]
async fn a_member_an_agent_and_an_admin_without_a_recent_sign_in_are_kept_out() {
    let api = Api::new().await;
    let id = bare(&api, "cloud-1").await;
    for (method, template, uri, body) in [
        (
            "GET",
            "/api/v1/admin/runner-servers/{id}/destroy-check",
            format!("{SERVERS}/{id}/destroy-check"),
            None,
        ),
        (
            "POST",
            "/api/v1/admin/runner-servers/{id}:purge",
            format!("{SERVERS}/{id}:purge"),
            None,
        ),
        (
            "POST",
            "/api/v1/admin/runner-servers/{id}:destroy",
            format!("{SERVERS}/{id}:destroy"),
            Some(json!({"mode": "provider"})),
        ),
    ] {
        let member = api
            .call_as_session("sess-ann", method, template, &uri, &[], body.clone())
            .await;
        assert_eq!(member.status, 403, "member {uri}: {}", member.body);
        let agent = api
            .call("tok-agent", method, template, &uri, &[], body.clone())
            .await;
        assert_eq!(agent.status, 403, "agent {uri}: {}", agent.body);
        if method == "POST" {
            let old = api
                .call_as_session("sess-admin-old", method, template, &uri, &[], body)
                .await;
            assert_eq!(old.status, 403, "{uri}: {}", old.body);
            assert_eq!(old.code(), "step_up_required", "{uri}");
        }
    }
    // Reading the check needs no recent sign-in.
    let r = check(&api, "sess-admin-old", id).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(state_of(&api.fx, "cloud-1").await.0, "creating");
    assert!(api.fx.cloud.calls_of("destroy").is_empty());
}

#[tokio::test]
async fn an_unknown_server_and_an_unknown_mode_are_refused() {
    let api = Api::new().await;
    let id = bare(&api, "cloud-1").await;
    let missing = Uuid::now_v7();
    assert_eq!(check(&api, "sess-admin", missing).await.status, 404);
    assert_eq!(purge(&api, missing).await.status, 404);
    assert_eq!(destroy(&api, missing, "provider").await.status, 404);
    let r = destroy(&api, id, "nuke").await;
    assert!(
        r.status == 400 || r.status == 422,
        "{}: {}",
        r.status,
        r.body
    );
    assert!(api.fx.cloud.calls_of("destroy").is_empty());
}

// --- refused while anything remains (the three holding cases) --------------------------------

async fn refused_while_it_holds(w: Work, hold: &str) {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up(&api, "cloud-1", 1).await;
    let (key, _) = work(fx, "cloud-1", w).await;
    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "server_in_use");
    assert_eq!(r.body["check"]["allowed"], false, "{}", r.body);
    let rem = remaining(&r.body["check"], "cloud-1");
    assert_eq!(rem.len(), 1, "{}", r.body);
    assert_eq!(rem[0]["thread"], key);
    assert!(
        rem[0]["holds"].as_array().unwrap().contains(&json!(hold)),
        "{}",
        rem[0]
    );
    // Nothing changed: the server runs, the profile is not retired, nothing was deleted.
    assert_eq!(state_of(fx, "cloud-1").await.0, "running");
    assert!(!retired(fx, "cloud-1").await);
    assert!(fx.cloud.calls_of("destroy").is_empty());
    assert_eq!(fx.cloud.servers().len(), 1);
}

#[tokio::test]
async fn destroying_is_refused_while_a_sandbox_holds_a_machine() {
    refused_while_it_holds(running(), "machine").await;
}

#[tokio::test]
async fn destroying_is_refused_while_a_sandbox_holds_a_workspace() {
    refused_while_it_holds(kept(), "workspace").await;
}

#[tokio::test]
async fn destroying_is_refused_while_a_sandbox_holds_a_snapshot() {
    refused_while_it_holds(
        Work {
            workspace: false,
            snapshot: true,
            ..kept()
        },
        "snapshot",
    )
    .await;
}

#[tokio::test]
async fn a_historical_sandbox_does_not_block_destroying() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up(&api, "cloud-1", 1).await;
    work(fx, "cloud-1", historical()).await;
    let c = check(&api, "sess-admin", s.id).await;
    assert_eq!(c.status, 200, "{}", c.body);
    assert_eq!(c.body["allowed"], true, "{}", c.body);
    assert!(remaining(&c.body, "cloud-1").is_empty());
    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "destroyed");
}

#[tokio::test]
async fn with_two_profiles_on_one_server_the_other_ones_retained_workspace_blocks_it() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up(&api, "cloud-1", 1).await;
    // A second profile claimed from the same machine with the same key.
    let token = second_token(&api, "cloud-1b").await;
    let c = post_claim(fx, &claim_for(fx, &s.key, &token, &s.meta), "198.51.100.40").await;
    assert_eq!(c.status, 200, "{}", c.body);
    assert_eq!(members(fx, s.id).await, ["cloud-1", "cloud-1b"]);
    let one = format!("{SERVERS}/{}", s.id);
    let got = api
        .call_as_session(
            "sess-admin",
            "GET",
            "/api/v1/admin/runner-servers/{id}",
            &one,
            &[],
            None,
        )
        .await;
    assert_eq!(got.body["profiles"], json!(["cloud-1", "cloud-1b"]));

    // The empty profile's server is blocked by the other profile's workspace.
    let (key, _) = work(fx, "cloud-1b", kept()).await;
    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "server_in_use");
    assert!(remaining(&r.body["check"], "cloud-1").is_empty());
    assert_eq!(remaining(&r.body["check"], "cloud-1b")[0]["thread"], key);
    assert!(!retired(fx, "cloud-1").await && !retired(fx, "cloud-1b").await);
}

#[tokio::test]
async fn after_a_purge_and_the_reports_destroying_retires_every_served_profile() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up(&api, "cloud-1", 1).await;
    let token = second_token(&api, "cloud-1b").await;
    let c = post_claim(fx, &claim_for(fx, &s.key, &token, &s.meta), "198.51.100.40").await;
    assert_eq!(c.status, 200, "{}", c.body);
    let second: Uuid = c.body["pairing_id"].as_str().unwrap().parse().unwrap();
    // The first profile is confirmed and enabled; the second still waits for confirmation.
    let r = confirm(&api, "sess-admin", s.pairing, &s.key.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);
    sqlx::query("UPDATE threads.runner_profile SET enabled = true WHERE name = 'cloud-1'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let accounts: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT account_id, profile FROM threads.runner_pairing ORDER BY profile")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(accounts.len(), 2);
    assert!(!bound(fx, "cloud-1").await.is_empty());

    let (first_key, first_id) = work(fx, "cloud-1", kept()).await;
    let (_, second_id) = work(
        fx,
        "cloud-1b",
        Work {
            workspace: false,
            snapshot: true,
            ..kept()
        },
    )
    .await;
    let blocked = destroy(&api, s.id, "provider").await;
    assert_eq!(blocked.status, 409, "{}", blocked.body);

    let p = purge(&api, s.id).await;
    assert_eq!(p.status, 200, "{}", p.body);
    assert_eq!(desired_of(fx, first_id).await, "purged");
    assert_eq!(desired_of(fx, second_id).await, "purged");
    let rem = remaining(&p.body, "cloud-1");
    assert_eq!(rem[0]["kind"], "purging", "{}", p.body);
    assert_eq!(p.body["allowed"], false);
    let audit = audit_rows(fx, "threads.runner_server_purged").await;
    assert_eq!(audit.len(), 1, "{audit:?}");
    assert!(audit[0].1.contains("\"count\": 2"), "{}", audit[0].1);

    // Until the control plane reports, it still blocks.
    let still = destroy(&api, s.id, "provider").await;
    assert_eq!(still.status, 409, "{}", still.body);
    release_all(fx, "cloud-1").await;
    release_all(fx, "cloud-1b").await;
    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "destroyed");
    assert_eq!(state_of(fx, "cloud-1").await.0, "destroyed");

    // Every served profile is retired: disabled, signed out, unbound, its pairing ended.
    for (name, pairing) in [("cloud-1", s.pairing), ("cloud-1b", second)] {
        assert!(retired(fx, name).await, "{name}");
        let enabled: bool =
            sqlx::query_scalar("SELECT enabled FROM threads.runner_profile WHERE name = $1")
                .bind(name)
                .fetch_one(fx.test.admin())
                .await
                .unwrap();
        assert!(!enabled, "{name}");
        assert!(bound(fx, name).await.is_empty(), "{name}");
        assert!(
            ["replaced", "cancelled"].contains(&pairing_state(fx, pairing).await.as_str()),
            "{name}"
        );
    }
    for (account, _) in accounts {
        assert!(account_revoked(fx, account).await);
    }
    // The thread history still names the runner.
    for id in [first_id, second_id] {
        let runner: String =
            sqlx::query_scalar("SELECT runner FROM threads.sandbox WHERE thread_id = $1")
                .bind(id)
                .fetch_one(fx.test.admin())
                .await
                .unwrap();
        assert!(runner.starts_with("cloud-1"), "{runner}");
    }
    let got = fx.service.get(&fx.cx(member(1)), &first_key).await.unwrap();
    assert_eq!(got.summary.key, first_key);
    // The droplet was deleted by the requester, with the connection on the row.
    assert!(fx.cloud.servers().is_empty());
    let calls = fx.cloud.calls_of("destroy");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].ctx, CallCtx::Person(user(4)));
    assert_eq!(calls[0].connection, Some(fx.cloud.org()));
}

// --- who is a member -------------------------------------------------------------------------

#[tokio::test]
async fn a_profile_paired_by_an_unrelated_key_is_not_a_member_and_is_not_retired() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up(&api, "cloud-1", 1).await;
    // Another machine, another key, another backend.
    let other = paired_with(&api, meta_for(2), json!({"name": "elsewhere"})).await;
    assert_eq!(other.profile, "elsewhere");
    assert_eq!(members(fx, s.id).await, ["cloud-1"]);
    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(retired(fx, "cloud-1").await);
    assert!(!retired(fx, "elsewhere").await);
    assert_eq!(pairing_state(fx, other.id).await, "pending");
    assert!(!account_revoked(fx, other.account_id).await);
    assert_eq!(r.body["profiles"], json!(["cloud-1"]));
}

/// A server whose profile is confirmed and holds a kept workspace, and a machine with another
/// key but the same backend asking to adopt that profile.
async fn adopted_by_another_key(api: &Api) -> (Up, super::runner_pairing_guard::Pairing, Uuid) {
    let fx = &api.fx;
    let s = up(api, "cloud-1", 1).await;
    let r = confirm(api, "sess-admin", s.pairing, &s.key.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let (_, thread) = work(fx, "cloud-1", kept()).await;
    let other = paired_with(api, s.meta.clone(), json!({"adopt": "cloud-1"})).await;
    assert_ne!(other.fingerprint(), s.key.fingerprint());
    (s, other, thread)
}

#[tokio::test]
async fn a_cancelled_adoption_by_another_key_keeps_the_profile_a_member() {
    let api = Api::new().await;
    let fx = &api.fx;
    let (s, other, _) = adopted_by_another_key(&api).await;
    let r = cancel(&api, other.id).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(members(fx, s.id).await, ["cloud-1"]);
    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "server_in_use");
}

#[tokio::test]
async fn a_pending_adoption_by_another_key_keeps_the_profile_a_member_and_is_ended_with_it() {
    let api = Api::new().await;
    let fx = &api.fx;
    let (s, other, _) = adopted_by_another_key(&api).await;
    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(pairing_state(fx, other.id).await, "pending");
    release_all(fx, "cloud-1").await;
    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(pairing_state(fx, other.id).await, "cancelled");
    assert!(account_revoked(fx, other.account_id).await);
    assert!(retired(fx, "cloud-1").await);
}

#[tokio::test]
async fn a_confirmed_key_rotation_keeps_the_profile_a_member() {
    let api = Api::new().await;
    let fx = &api.fx;
    let (s, other, _) = adopted_by_another_key(&api).await;
    let r = confirm(&api, "sess-admin", other.id, &other.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(pairing_state(fx, s.pairing).await, "replaced");
    // The profile's latest pairing now has a key the server never had; it is still a member.
    assert_eq!(members(fx, s.id).await, ["cloud-1"]);
    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 409, "{}", r.body);
    release_all(fx, "cloud-1").await;
    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(retired(fx, "cloud-1").await);
    assert_eq!(pairing_state(fx, other.id).await, "replaced");
    assert!(account_revoked(fx, other.account_id).await);
}

#[tokio::test]
async fn confirming_a_pairing_of_a_server_being_destroyed_is_refused() {
    let api = Api::new().await;
    let fx = &api.fx;
    let (s, other, _) = adopted_by_another_key(&api).await;
    sqlx::query("UPDATE threads.cloud_server SET state = 'destroying' WHERE id = $1")
        .bind(s.id)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let r = confirm(&api, "sess-admin", other.id, &other.fingerprint()).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "server_state");
    assert_eq!(pairing_state(fx, other.id).await, "pending");
}

// --- purge -----------------------------------------------------------------------------------

#[tokio::test]
async fn purge_never_touches_running_paused_or_legal_hold_work() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up(&api, "cloud-1", 1).await;
    let (_, run) = work(fx, "cloud-1", running()).await;
    let (_, pause) = work(fx, "cloud-1", paused()).await;
    let (_, held) = work(fx, "cloud-1", kept()).await;
    let (_, plain) = work(fx, "cloud-1", kept()).await;
    fx.privacy.hold(held);

    let c = check(&api, "sess-admin", s.id).await;
    let kinds: Vec<(String, String)> = remaining(&c.body, "cloud-1")
        .iter()
        .map(|r| {
            (
                r["thread"].as_str().unwrap().to_owned(),
                r["kind"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let of = |kind: &str| kinds.iter().filter(|(_, k)| k == kind).count();
    assert_eq!(
        (of("active"), of("held"), of("kept")),
        (2, 1, 1),
        "{kinds:?}"
    );
    assert_eq!(c.body["purgeable"], 1);

    let p = purge(&api, s.id).await;
    assert_eq!(p.status, 200, "{}", p.body);
    assert_eq!(desired_of(fx, plain).await, "purged");
    assert_eq!(desired_of(fx, run).await, "running");
    assert_eq!(desired_of(fx, pause).await, "suspended");
    assert_eq!(desired_of(fx, held).await, "finished");
    let audit = audit_rows(fx, "threads.runner_server_purged").await;
    assert!(audit[0].1.contains("\"count\": 1"), "{}", audit[0].1);

    // Legal hold keeps destroying blocked, whatever else is released.
    release_all(fx, "cloud-1").await;
    sqlx::query("UPDATE threads.sandbox SET state = 'terminated', workspace_ref = 'ws-1' WHERE thread_id = $1")
        .bind(held)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let c = check(&api, "sess-admin", s.id).await;
    assert_eq!(c.body["allowed"], false, "{}", c.body);
    assert_eq!(remaining(&c.body, "cloud-1")[0]["kind"], "held");
    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 409, "{}", r.body);
}

/// A purge computes the kept work without locks, then locks each thread; a thread the
/// owner reopened in between (status `resuming`, sandbox desired `running`) is not purged.
#[tokio::test]
async fn a_thread_reopened_while_a_purge_waits_is_not_purged() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up(&api, "cloud-1", 1).await;
    let (_, thread) = work(fx, "cloud-1", kept()).await;
    let mut held = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT id FROM threads.thread WHERE id = $1 FOR UPDATE")
        .bind(thread)
        .execute(&mut *held)
        .await
        .unwrap();
    let reopen = async {
        // Wait (bounded) until the purge is blocked on the thread row.
        let mut blocked = false;
        for _ in 0..200 {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE wait_event_type = 'Lock' AND datname = current_database()",
            )
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
            if waiting > 0 {
                blocked = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(blocked, "the purge never reached the thread row lock");
        // What a reopen commits.
        sqlx::query(
            "UPDATE threads.thread SET status = 'resuming', finished_at = NULL WHERE id = $1",
        )
        .bind(thread)
        .execute(&mut *held)
        .await
        .unwrap();
        sqlx::query("UPDATE threads.sandbox SET desired_state = 'running' WHERE thread_id = $1")
            .bind(thread)
            .execute(&mut *held)
            .await
            .unwrap();
        held.commit().await.unwrap();
    };
    let (p, ()) = tokio::join!(purge(&api, s.id), reopen);
    assert_eq!(p.status, 200, "{}", p.body);
    assert_eq!(desired_of(fx, thread).await, "running");
    let audit = audit_rows(fx, "threads.runner_server_purged").await;
    assert!(audit[0].1.contains("\"count\": 0"), "{}", audit[0].1);
}

// --- who may see which thread (B2) -----------------------------------------------------------

#[tokio::test]
async fn an_admin_who_cannot_open_a_blocking_thread_gets_counts_and_no_details() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up(&api, "cloud-1", 1).await;
    // Ann's private thread (Dana, the admin, is not a member of it) and Bob's open one.
    let (secret_key, secret) = work(
        fx,
        "cloud-1",
        Work {
            private: true,
            ..kept()
        },
    )
    .await;
    let (open_key, open) = work(fx, "cloud-1", Work { owner: 2, ..kept() }).await;

    let c = check(&api, "sess-admin", s.id).await;
    assert_eq!(c.status, 200, "{}", c.body);
    assert_eq!(c.body["allowed"], false);
    let rem = remaining(&c.body, "cloud-1");
    assert_eq!(rem.len(), 1, "{}", c.body);
    assert_eq!(rem[0]["thread"], open_key);
    assert_eq!(hidden(&c.body, "cloud-1", "kept"), 1, "{}", c.body);
    assert!(
        !c.body.to_string().contains(&secret_key),
        "the private thread's key is not disclosed: {}",
        c.body
    );
    assert_eq!(c.body["purgeable"], 1, "only the thread she may open");

    // Purge skips the thread she cannot open.
    let p = purge(&api, s.id).await;
    assert_eq!(p.status, 200, "{}", p.body);
    assert_eq!(desired_of(fx, open).await, "purged");
    assert_eq!(desired_of(fx, secret).await, "finished");
    assert!(!p.body.to_string().contains(&secret_key), "{}", p.body);

    // Destroying stays blocked, and the refusal discloses counts only.
    release_all(fx, "cloud-1").await;
    sqlx::query("UPDATE threads.sandbox SET state = 'terminated', workspace_ref = 'ws-1' WHERE thread_id = $1")
        .bind(secret)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "server_in_use");
    assert_eq!(hidden(&r.body["check"], "cloud-1", "kept"), 1);
    assert!(!r.body.to_string().contains(&secret_key), "{}", r.body);
}

// --- the provider ----------------------------------------------------------------------------

#[tokio::test]
async fn provider_mode_deletes_the_droplet_and_is_audited() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up(&api, "cloud-1", 1).await;
    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "destroyed");
    assert_eq!(r.body["destroyed_by"], "Fictional person");
    assert!(r.body["destroyed_at"].is_string());
    assert_eq!(state_of(fx, "cloud-1").await.0, "destroyed");
    assert!(fx.cloud.servers().is_empty(), "deleted at the provider");
    assert!(token_spent(fx, "cloud-1").await);
    // The reservation of the name ended with the row.
    let again = create(&api, request(&api, "cloud-2")).await;
    assert_eq!(again.status, 201, "{}", again.body);

    let requested = audit_rows(fx, "threads.runner_server_destroy_requested").await;
    assert_eq!(requested.len(), 1, "{requested:?}");
    assert!(requested[0].1.contains("cloud-1"));
    let destroyed = audit_rows(fx, "threads.runner_server_destroyed").await;
    // The retired profile's row and the server's own.
    assert_eq!(destroyed.len(), 2, "{destroyed:?}");
    assert!(
        destroyed.iter().any(|(_, d)| d.contains("\"provider\"")),
        "{destroyed:?}"
    );
    let actions: Vec<String> = fx
        .events("threads.runner.changed")
        .await
        .iter()
        .map(|row| {
            sqlx::Row::get::<Value, _>(row, "payload")["action"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert!(
        actions.contains(&"server_destroyed".to_owned()),
        "{actions:?}"
    );
}

#[tokio::test]
async fn a_transient_failure_leaves_destroying_and_the_job_finishes_it() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up(&api, "cloud-1", 1).await;
    fx.cloud.fail_destroy(Some(CloudError::Unreachable));
    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "destroying", "{}", r.body);
    assert!(r.body["error"].is_string(), "{}", r.body);
    assert_eq!(fx.cloud.servers().len(), 1, "still there");
    // The runners are already unusable.
    assert!(retired(fx, "cloud-1").await);
    assert!(
        audit_rows(fx, "threads.runner_server_destroyed")
            .await
            .len()
            == 1
    );

    // The provider is back: the next run of the job finishes it, with the row's connection.
    fx.cloud.fail_destroy(None);
    reconcile(&fx.deps).await.unwrap();
    assert_eq!(state_of(fx, "cloud-1").await.0, "destroyed");
    assert!(fx.cloud.servers().is_empty());
    let calls = fx.cloud.calls_of("destroy");
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(
        calls[1].ctx,
        CallCtx::System {
            connection: fx.cloud.org()
        }
    );
    assert_eq!(calls[1].connection, Some(fx.cloud.org()));
    let got = api
        .call_as_session(
            "sess-admin",
            "GET",
            "/api/v1/admin/runner-servers/{id}",
            &format!("{SERVERS}/{}", s.id),
            &[],
            None,
        )
        .await;
    assert_eq!(got.body["state"], "destroyed");
    assert_eq!(got.body["destroyed_by"], "Fictional person");
}

#[tokio::test]
async fn a_server_deleted_at_the_provider_counts_as_destroyed() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up(&api, "cloud-1", 1).await;
    let droplet = fx.cloud.servers()[0].provider_ref.clone();
    fx.cloud.delete_outside(&droplet);
    fx.advance(11 * MIN);
    reconcile(&fx.deps).await.unwrap();
    assert_eq!(state_of(fx, "cloud-1").await.0, "gone");
    // Its profile is not retired by the job; the admin's destroy only retires it.
    assert!(!retired(fx, "cloud-1").await);
    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "destroyed");
    assert!(retired(fx, "cloud-1").await);
}

#[tokio::test]
async fn another_admins_own_account_is_refused_and_manual_releases_the_server() {
    let api = Api::new().await;
    let fx = &api.fx;
    let dana = fx.cloud.add(user_connection("Dana's own account", user(4)));
    let mut body = request(&api, "cloud-1");
    body["connection"] = json!(dana.as_uuid());
    let created = create(&api, body).await;
    assert_eq!(created.status, 201, "{}", created.body);
    let id: Uuid = created.body["id"].as_str().unwrap().parse().unwrap();
    let token = token_in(&user_data_of(fx, "cloud-1"));
    let key = MachineKey::generate().unwrap();
    let c = post_claim(
        fx,
        &claim_for(fx, &key, &token, &meta_for(1)),
        "198.51.100.11",
    )
    .await;
    assert_eq!(c.status, 200, "{}", c.body);

    // Another admin: refused, nothing changed (M1).
    let r = destroy_as(&api, "sess-admin-2", id, "provider").await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.reason(), "cloud_connection_not_yours");
    assert_eq!(state_of(fx, "cloud-1").await.0, "creating");
    assert!(!retired(fx, "cloud-1").await);
    assert!(fx.cloud.calls_of("destroy").is_empty());
    // A following reconcile run deletes nothing.
    reconcile(&fx.deps).await.unwrap();
    assert!(fx.cloud.calls_of("destroy").is_empty());
    assert_eq!(fx.cloud.servers().len(), 1);
    assert!(
        audit_rows(fx, "threads.runner_server_destroy_requested")
            .await
            .is_empty()
    );

    // She can say she will delete it herself: the profile is retired and the row released.
    let r = destroy_as(&api, "sess-admin-2", id, "manual").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "released");
    assert!(retired(fx, "cloud-1").await);
    assert!(fx.cloud.calls_of("destroy").is_empty());
    assert_eq!(
        fx.cloud.servers().len(),
        1,
        "nothing was deleted at the provider"
    );
    assert_eq!(
        audit_rows(fx, "threads.runner_server_released").await.len(),
        1
    );
    reconcile(&fx.deps).await.unwrap();
    assert!(fx.cloud.calls_of("destroy").is_empty());
}

#[tokio::test]
async fn the_owner_of_an_own_account_can_destroy_with_it() {
    let api = Api::new().await;
    let fx = &api.fx;
    let dana = fx.cloud.add(user_connection("Dana's own account", user(4)));
    let mut body = request(&api, "cloud-1");
    body["connection"] = json!(dana.as_uuid());
    let created = create(&api, body).await;
    let id: Uuid = created.body["id"].as_str().unwrap().parse().unwrap();
    let r = destroy(&api, id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "destroyed");
    let calls = fx.cloud.calls_of("destroy");
    assert_eq!(calls[0].connection, Some(dana));
}

#[tokio::test]
async fn a_server_that_never_paired_is_destroyed_with_an_empty_check() {
    let api = Api::new().await;
    let fx = &api.fx;
    let id = bare(&api, "cloud-1").await;
    let c = check(&api, "sess-admin", id).await;
    assert_eq!(c.status, 200, "{}", c.body);
    assert_eq!(c.body["allowed"], true);
    assert_eq!(c.body["profiles"], json!([]));
    assert_eq!(c.body["purgeable"], 0);
    let r = destroy(&api, id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "destroyed");
    assert!(token_spent(fx, "cloud-1").await, "nothing can claim it now");
    assert!(fx.cloud.servers().is_empty());
    assert_eq!(members(fx, id).await, Vec::<String>::new());
}

#[tokio::test]
async fn a_second_destroy_is_idempotent() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up(&api, "cloud-1", 1).await;
    let first = destroy(&api, s.id, "provider").await;
    assert_eq!(first.status, 200, "{}", first.body);
    let second = destroy(&api, s.id, "provider").await;
    assert_eq!(second.status, 200, "{}", second.body);
    assert_eq!(second.body["state"], "destroyed");
    assert_eq!(fx.cloud.calls_of("destroy").len(), 1);
    assert_eq!(
        audit_rows(fx, "threads.runner_server_destroy_requested")
            .await
            .len(),
        1
    );
    // The same for a release.
    let id = bare(&api, "cloud-2").await;
    let a = destroy(&api, id, "manual").await;
    let b = destroy(&api, id, "manual").await;
    assert_eq!((a.status, b.status), (200, 200), "{} {}", a.body, b.body);
    assert_eq!(b.body["state"], "released");
    assert_eq!(
        audit_rows(fx, "threads.runner_server_released").await.len(),
        1
    );
}

#[tokio::test]
async fn a_failed_server_without_a_droplet_and_an_aws_row_close_to_released() {
    let api = Api::new().await;
    let fx = &api.fx;
    fx.cloud.fail_create(Some(CloudError::Refused {
        message: "You have reached your droplet limit".to_owned(),
    }));
    let r = create(&api, request(&api, "cloud-1")).await;
    assert_eq!(r.status, 422, "{}", r.body);
    let (id, state): (Uuid, String) =
        sqlx::query_as("SELECT id, state FROM threads.cloud_server WHERE name = 'cloud-1'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(state, "failed");
    let r = destroy(&api, id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "released");
    assert!(fx.cloud.calls_of("destroy").is_empty());

    // An AWS row is always manual; one that never paired is closed the same way.
    let aws = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.cloud_server
            (id, provider, name, region, size, state, error, tag, created_at, updated_at)
         VALUES ($1, 'aws', 'aws-1', 'eu-central-1', 't3.large', 'failed', 'It has not paired.',
                 'wrapt-server-aws', now(), now())",
    )
    .bind(aws)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let r = destroy(&api, aws, "provider").await;
    assert_eq!(r.status, 422, "AWS is always manual: {}", r.body);
    let r = destroy(&api, aws, "manual").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "released");
    assert!(fx.cloud.calls_of("destroy").is_empty());
}

// --- races (M2) ------------------------------------------------------------------------------

/// A transaction holding the locks a destroy takes first: the admission lock and the server row.
async fn holding(fx: &Fx, server: Uuid) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut held = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT id FROM threads.capacity_quota WHERE id = 1 FOR UPDATE")
        .execute(&mut *held)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM threads.cloud_server WHERE id = $1 FOR UPDATE")
        .bind(server)
        .execute(&mut *held)
        .await
        .unwrap();
    held
}

const LONG_ENOUGH: Duration = Duration::from_millis(600);

#[tokio::test]
async fn an_admission_that_lands_before_the_check_blocks_the_destroy() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up(&api, "cloud-1", 1).await;
    let (_, thread) = work(fx, "cloud-1", historical()).await;
    // An admission in flight holds the lock the check waits for; it commits a machine on the
    // served profile.
    let mut held = holding(fx, s.id).await;
    let racing = async {
        tokio::time::sleep(LONG_ENOUGH).await;
        sqlx::query(
            "UPDATE threads.sandbox SET state = 'ready', machine = '{\"id\": \"vm-9\"}'::jsonb
             WHERE thread_id = $1",
        )
        .bind(thread)
        .execute(&mut *held)
        .await
        .unwrap();
        held.commit().await.unwrap();
    };
    let (r, ()) = tokio::join!(destroy(&api, s.id, "provider"), racing);
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "server_in_use");
    assert!(!retired(fx, "cloud-1").await);
    assert!(fx.cloud.calls_of("destroy").is_empty());
}

#[tokio::test]
async fn an_admission_after_the_destroy_finds_the_runner_retired() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up(&api, "cloud-1", 1).await;
    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(retired(fx, "cloud-1").await);
    let late = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "late", "runner": "cloud-1"})),
        )
        .await;
    assert!(late.is_err(), "no thread starts on a destroyed server");
    assert_eq!(
        count(
            fx,
            "SELECT count(*) FROM threads.sandbox WHERE runner = 'cloud-1'"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn a_claim_that_waits_for_a_destroy_is_refused() {
    let api = Api::new().await;
    let fx = &api.fx;
    let id = bare(&api, "cloud-1").await;
    let token = token_in(&user_data_of(fx, "cloud-1"));
    let key = MachineKey::generate().unwrap();
    let claim = claim_for(fx, &key, &token, &meta_for(1));
    let mut held = holding(fx, id).await;
    let destroyed = async {
        tokio::time::sleep(LONG_ENOUGH).await;
        // What a destroy commits: the row is destroying (the token is not touched here, so the
        // refusal is the server's state and not a spent token).
        sqlx::query("UPDATE threads.cloud_server SET state = 'destroying' WHERE id = $1")
            .bind(id)
            .execute(&mut *held)
            .await
            .unwrap();
        held.commit().await.unwrap();
    };
    let (c, ()) = tokio::join!(post_claim(fx, &claim, "198.51.100.11"), destroyed);
    assert_eq!(c.status, 401, "{}", c.body);
    assert_eq!(c.body["code"], "pairing_token_invalid");
    assert!(!profile_exists(fx, "cloud-1").await);
    assert!(members(fx, id).await.is_empty());
}

#[tokio::test]
async fn a_claim_that_commits_before_the_destroy_is_retired_with_it() {
    let api = Api::new().await;
    let fx = &api.fx;
    let id = bare(&api, "cloud-1").await;
    let token = token_in(&user_data_of(fx, "cloud-1"));
    let key = MachineKey::generate().unwrap();
    // The destroy waits for the claim's lock and then sees its member.
    let held = holding(fx, id).await;
    let claim = claim_for(fx, &key, &token, &meta_for(1));
    let released = async {
        tokio::time::sleep(LONG_ENOUGH).await;
        held.rollback().await.unwrap();
    };
    let (c, ()) = tokio::join!(post_claim(fx, &claim, "198.51.100.11"), released);
    assert_eq!(c.status, 200, "{}", c.body);
    assert_eq!(members(fx, id).await, ["cloud-1"]);
    let r = destroy(&api, id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(retired(fx, "cloud-1").await);
    assert_eq!(r.body["profiles"], json!(["cloud-1"]));
}

#[tokio::test]
async fn a_second_profile_pairing_that_waits_for_a_destroy_is_refused() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up(&api, "cloud-1", 1).await;
    let token = second_token(&api, "cloud-1b").await;
    let claim = claim_for(fx, &s.key, &token, &s.meta);
    let mut held = holding(fx, s.id).await;
    let destroyed = async {
        tokio::time::sleep(LONG_ENOUGH).await;
        sqlx::query("UPDATE threads.cloud_server SET state = 'destroying' WHERE id = $1")
            .bind(s.id)
            .execute(&mut *held)
            .await
            .unwrap();
        held.commit().await.unwrap();
    };
    let (c, ()) = tokio::join!(post_claim(fx, &claim, "198.51.100.40"), destroyed);
    assert_eq!(c.status, 409, "{}", c.body);
    assert!(!profile_exists(fx, "cloud-1b").await);
    assert_eq!(members(fx, s.id).await, ["cloud-1"]);
}

#[tokio::test]
async fn a_second_profile_pairing_that_commits_before_the_destroy_is_retired_with_it() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up(&api, "cloud-1", 1).await;
    let token = second_token(&api, "cloud-1b").await;
    let claim = claim_for(fx, &s.key, &token, &s.meta);
    let held = holding(fx, s.id).await;
    let released = async {
        tokio::time::sleep(LONG_ENOUGH).await;
        held.rollback().await.unwrap();
    };
    let (c, ()) = tokio::join!(post_claim(fx, &claim, "198.51.100.40"), released);
    assert_eq!(c.status, 200, "{}", c.body);
    assert_eq!(members(fx, s.id).await, ["cloud-1", "cloud-1b"]);
    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(retired(fx, "cloud-1").await && retired(fx, "cloud-1b").await);
}

// --- unpairing a served profile (M3) ---------------------------------------------------------

#[tokio::test]
async fn unpair_is_refused_while_kept_work_remains_then_purge_unpair_and_destroy_succeed() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up(&api, "cloud-1", 1).await;
    work(fx, "cloud-1", kept()).await;
    let r = unpair(&api, "cloud-1").await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "server_in_use");
    assert!(!retired(fx, "cloud-1").await);

    let p = purge(&api, s.id).await;
    assert_eq!(p.status, 200, "{}", p.body);
    release_all(fx, "cloud-1").await;
    let r = unpair(&api, "cloud-1").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(retired(fx, "cloud-1").await);

    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "destroyed");
    // The profile was retired once.
    assert_eq!(audit_rows(fx, "threads.runner_unpaired").await.len(), 1);
}

#[tokio::test]
async fn unpair_then_destroy_with_nothing_held() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up(&api, "cloud-1", 1).await;
    work(fx, "cloud-1", historical()).await;
    let r = unpair(&api, "cloud-1").await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "destroyed");
    assert!(retired(fx, "cloud-1").await);
}

// --- T8: the firewall of a laptop server ---------------------------------------------------------

use super::runner_cloud::laptop_api;

#[tokio::test]
async fn destroying_a_laptop_server_removes_its_firewall_after_the_droplet() {
    let l = laptop_api().await;
    let (api, fx) = (&l.api, &l.api.fx);
    let id = bare(api, "cloud-1").await;
    assert_eq!(fx.cloud.firewalls().len(), 1);
    let tag = format!("wrapt-server-{id}");
    let r = destroy(api, id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "destroyed", "{}", r.body);
    assert!(fx.cloud.servers().is_empty());
    assert!(fx.cloud.firewalls().is_empty());
    let ops: Vec<&str> = fx
        .cloud
        .calls()
        .iter()
        .map(|c| c.op)
        .filter(|op| matches!(*op, "destroy" | "remove_firewall"))
        .collect();
    assert_eq!(ops, ["destroy", "remove_firewall"]);
    assert_eq!(
        fx.cloud.calls_of("remove_firewall")[0].target.as_deref(),
        Some(tag.as_str())
    );
    l.world.stop().await;
}

#[tokio::test]
async fn a_firewall_that_cannot_be_removed_keeps_the_server_destroying_and_the_job_retries_both() {
    let l = laptop_api().await;
    let (api, fx) = (&l.api, &l.api.fx);
    let id = bare(api, "cloud-1").await;
    fx.cloud.fail_firewall_removal(CloudError::Unreachable, 1);
    let r = destroy(api, id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "destroying", "{}", r.body);
    assert!(r.body["error"].is_string(), "{}", r.body);
    assert!(fx.cloud.servers().is_empty(), "the droplet is gone");
    assert_eq!(fx.cloud.firewalls().len(), 1, "the firewall is still there");
    reconcile(&fx.deps).await.unwrap();
    assert_eq!(state_of(fx, "cloud-1").await.0, "destroyed");
    assert!(fx.cloud.firewalls().is_empty());
    // The job retried the droplet's delete too, with the row's connection.
    let calls = fx.cloud.calls_of("remove_firewall");
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(
        calls[1].ctx,
        CallCtx::System {
            connection: fx.cloud.org()
        }
    );
    l.world.stop().await;
}

#[tokio::test]
async fn a_failed_droplet_delete_leaves_the_firewall_for_the_retry() {
    let l = laptop_api().await;
    let (api, fx) = (&l.api, &l.api.fx);
    let id = bare(api, "cloud-1").await;
    fx.cloud.fail_destroy(Some(CloudError::Unreachable));
    let r = destroy(api, id, "provider").await;
    assert_eq!(r.body["state"], "destroying", "{}", r.body);
    assert!(
        fx.cloud.calls_of("remove_firewall").is_empty(),
        "the firewall goes only after the droplet"
    );
    fx.cloud.fail_destroy(None);
    reconcile(&fx.deps).await.unwrap();
    assert_eq!(state_of(fx, "cloud-1").await.0, "destroyed");
    assert!(fx.cloud.firewalls().is_empty());
    l.world.stop().await;
}

#[tokio::test]
async fn a_server_with_a_stable_address_never_removes_a_firewall() {
    let api = Api::new().await;
    let fx = &api.fx;
    let id = bare(&api, "cloud-1").await;
    let r = destroy(&api, id, "provider").await;
    assert_eq!(r.body["state"], "destroyed", "{}", r.body);
    assert!(fx.cloud.calls_of("remove_firewall").is_empty());
}
