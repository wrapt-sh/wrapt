//! OV4i group B: the three `/admin/lima-runner` routes over a fake `LimaRunnerHost`: who may,
//! the refusals with their stable codes, what a setup writes, the order of disable, and the
//! public unpair endpoint on the managed profile.

use serde_json::{Value, json};
use wrapt_threads::runner::lima::{self, LIMA_RUNNER, LimaPhase, MANAGED_PROFILE};
use wrapt_threads::runner::{NewProfile, create_profile};
use wrapt_threads_api::AllowedFor;

use super::support::http::{Api, Reply};
use super::support::*;

const URL: &str = "/api/v1/admin/lima-runner";
const SETUP: &str = "/api/v1/admin/lima-runner:setup";
const DISABLE: &str = "/api/v1/admin/lima-runner:disable";
const SOCKET: &str = "unix:///home/ann/.lima/wrapt-lima/sock/docker.sock";

async fn api() -> Api {
    let api = Api::new().await;
    sqlx::raw_sql(
        "GRANT USAGE ON SCHEMA audit TO harness_settings; \
         GRANT INSERT ON audit.entry TO harness_settings",
    )
    .execute(api.fx.test.admin())
    .await
    .unwrap();
    api
}

async fn get(api: &Api, session: &str) -> Reply {
    api.call_as_session(session, "GET", URL, URL, &[], None)
        .await
}

async fn setup_with(api: &Api, session: &str, body: Value) -> Reply {
    api.call_as_session(session, "POST", SETUP, SETUP, &[], Some(body))
        .await
}

async fn setup(api: &Api, session: &str) -> Reply {
    setup_with(api, session, json!({"acknowledge": true})).await
}

async fn disable(api: &Api, session: &str) -> Reply {
    api.call_as_session(session, "POST", DISABLE, DISABLE, &[], None)
        .await
}

fn codes(body: &Value) -> Vec<String> {
    body["reasons"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|r| r["code"].as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

async fn count(api: &Api, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(api.fx.test.admin())
        .await
        .unwrap()
}

async fn audits(api: &Api, action: &'static str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE action = $1")
        .bind(action)
        .fetch_one(api.fx.test.admin())
        .await
        .unwrap()
}

/// Nothing of a setup was written: no setting row, no account, no profile, no kick.
async fn assert_nothing_written(api: &Api) {
    assert_eq!(api.fx.deps.settings.get(&LIMA_RUNNER).phase, LimaPhase::Off);
    assert_eq!(
        count(
            api,
            "SELECT count(*) FROM settings.value WHERE key LIKE 'threads.lima_runner%'"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            api,
            "SELECT count(*) FROM identity.service_account WHERE name = 'lima-runner'"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            api,
            "SELECT count(*) FROM threads.runner_profile WHERE name = 'managed-lima'"
        )
        .await,
        0
    );
    assert!(!api.fx.lima.calls().contains(&"kick".to_owned()));
}

/// The sub-steps and the final write, as the app's job does them.
async fn finish_setup(api: &Api) {
    let deps = &api.fx.deps;
    lima::ensure_account(deps).await.unwrap();
    lima::ensure_profile(deps, SOCKET, None).await.unwrap();
    lima::bind(deps).await.unwrap();
    lima::enable_profile(deps).await.unwrap();
    lima::finish_setup(deps, lima::setting_version(deps))
        .await
        .unwrap();
}

async fn eventually_stopped(api: &Api) {
    for _ in 0..50 {
        if api.fx.lima.calls().contains(&"stop".to_owned()) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("the host was not woken");
}

#[tokio::test]
async fn a_good_machine_is_available_and_off() {
    let api = api().await;
    let r = get(&api, "sess-admin").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["available"], true);
    assert_eq!(r.body["reasons"], json!([]));
    assert_eq!(r.body["state"], "off");
    assert_eq!(r.body["profile"], MANAGED_PROFILE);
    assert_eq!(r.body["vm"], "wrapt-lima");
    assert_eq!(
        r.body["sizes"],
        json!({"cpus": 4, "memory_gib": 8, "disk_gib": 60})
    );
    assert_eq!(r.body["image_source"], "source");
    assert!(r.body["last_error"].is_null());
    let ids: Vec<&str> = r.body["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["lima", "vm", "guard", "plane", "image", "runner"]);
    assert!(
        r.body["steps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["state"] == "todo")
    );
}

#[tokio::test]
async fn a_member_gets_404_and_an_agent_is_forbidden() {
    let api = api().await;
    for session in ["sess-ann", "sess-bob"] {
        assert_eq!(get(&api, session).await.status, 404);
        assert_eq!(setup(&api, session).await.status, 404);
        assert_eq!(disable(&api, session).await.status, 404);
    }
    let r = api.call("tok-agent", "GET", URL, URL, &[], None).await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_nothing_written(&api).await;
}

#[tokio::test]
async fn setup_and_disable_need_a_session_with_a_recent_sign_in() {
    let api = api().await;
    let r = setup(&api, "sess-admin-old").await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.code(), "step_up_required", "{}", r.body);
    let r = disable(&api, "sess-admin-old").await;
    assert_eq!(r.code(), "step_up_required", "{}", r.body);
    // A token is not a session.
    let r = api
        .call(
            "tok-admin",
            "POST",
            SETUP,
            SETUP,
            &[],
            Some(json!({"acknowledge": true})),
        )
        .await;
    assert!(r.status == 403 || r.status == 401, "{}", r.body);
    assert_nothing_written(&api).await;
}

#[tokio::test]
async fn setup_without_the_acknowledgement_is_refused() {
    let api = api().await;
    for body in [json!({}), json!({"acknowledge": false})] {
        let r = setup_with(&api, "sess-admin", body).await;
        assert_eq!(r.status, 409, "{}", r.body);
        assert_eq!(r.reason(), "acknowledgement_required", "{}", r.body);
        assert!(codes(&r.body).contains(&"acknowledgement_required".to_owned()));
    }
    assert_nothing_written(&api).await;
    // The GET does not ask for it.
    assert_eq!(get(&api, "sess-admin").await.body["available"], true);
}

#[tokio::test]
async fn each_reason_of_the_machine_refuses_with_a_409_and_writes_nothing() {
    for code in [
        "unsupported_os",
        "unsupported_mac",
        "no_virtualization",
        "lima_missing",
        "lima_version",
        "server_in_container",
        "server_is_root",
        "thread_image_unavailable",
        "docker_cli_missing",
        "not_available",
    ] {
        let api = api().await;
        api.fx.lima.refuse(code);
        let r = get(&api, "sess-admin").await;
        assert_eq!(r.body["available"], false, "{code}");
        assert!(
            codes(&r.body).contains(&code.to_owned()),
            "{code}: {}",
            r.body
        );
        let r = setup(&api, "sess-admin").await;
        assert_eq!(r.status, 409, "{code}: {}", r.body);
        assert_eq!(r.reason(), code, "{}", r.body);
        assert!(codes(&r.body).contains(&code.to_owned()));
        assert_nothing_written(&api).await;
    }
}

#[tokio::test]
async fn a_profile_with_the_name_that_the_setting_does_not_own_is_a_reason() {
    let api = api().await;
    create_profile(
        &api.fx.deps,
        &NewProfile {
            name: MANAGED_PROFILE.to_owned(),
            kind: "docker".to_owned(),
            config: json!({"host": "unix:///mine.sock"}),
            secret_refs: json!({}),
            capabilities: json!({}),
            backend_identity: None,
            allowed_for: AllowedFor::default(),
            enabled: false,
            by: None,
        },
    )
    .await
    .unwrap();
    let r = get(&api, "sess-admin").await;
    assert_eq!(r.body["available"], false);
    assert!(
        codes(&r.body).contains(&"profile_name_taken".to_owned()),
        "{}",
        r.body
    );
    let r = setup(&api, "sess-admin").await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "profile_name_taken");
    assert_eq!(api.fx.deps.settings.get(&LIMA_RUNNER).phase, LimaPhase::Off);
    assert!(!api.fx.lima.calls().contains(&"kick".to_owned()));
}

#[tokio::test]
async fn bad_sizes_are_422_and_write_nothing() {
    let api = api().await;
    for body in [
        json!({"acknowledge": true, "cpus": 0}),
        json!({"acknowledge": true, "cpus": 65}),
        json!({"acknowledge": true, "memory_gib": 1}),
        json!({"acknowledge": true, "memory_gib": 257}),
        json!({"acknowledge": true, "disk_gib": 19}),
        json!({"acknowledge": true, "disk_gib": 2049}),
    ] {
        let r = setup_with(&api, "sess-admin", body.clone()).await;
        assert_eq!(r.status, 422, "{body}: {}", r.body);
    }
    assert_nothing_written(&api).await;
    // The limits themselves are accepted.
    let r = setup_with(
        &api,
        "sess-admin",
        json!({"acknowledge": true, "cpus": 1, "memory_gib": 2, "disk_gib": 20}),
    )
    .await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(
        r.body["sizes"],
        json!({"cpus": 1, "memory_gib": 2, "disk_gib": 20})
    );
}

#[tokio::test]
async fn setup_writes_the_phase_and_the_audit_row_and_kicks_the_host() {
    let api = api().await;
    let r = setup_with(
        &api,
        "sess-admin",
        json!({"acknowledge": true, "cpus": 6, "memory_gib": 12, "disk_gib": 80}),
    )
    .await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(r.body["state"], "setting_up");
    assert_eq!(
        r.body["sizes"],
        json!({"cpus": 6, "memory_gib": 12, "disk_gib": 80})
    );
    let s = api.fx.deps.settings.get(&LIMA_RUNNER);
    assert_eq!(s.phase, LimaPhase::Setup);
    assert_eq!(s.acknowledged_by, Some(user(4).as_uuid()));
    assert!(s.acknowledged_at.is_some() && s.requested_at.is_some());
    assert_eq!(audits(&api, "threads.lima_runner.setup_requested").await, 1);
    assert_eq!(api.fx.lima.calls(), ["kick"]);
    // The request does no long work: no account or profile yet, the account is not trusted.
    assert_eq!(
        count(
            &api,
            "SELECT count(*) FROM identity.service_account WHERE name = 'lima-runner'"
        )
        .await,
        0
    );
    assert_eq!(get(&api, "sess-admin").await.body["state"], "setting_up");
    // A second request while it runs is busy, and changes nothing.
    let r = setup(&api, "sess-admin").await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "lima_runner_busy");
    assert_eq!(audits(&api, "threads.lima_runner.setup_requested").await, 1);
    assert_eq!(api.fx.lima.calls(), ["kick"]);
}

#[tokio::test]
async fn a_failed_setup_shows_failed_and_try_again_clears_the_error() {
    let api = api().await;
    setup(&api, "sess-admin").await;
    lima::fail_setup(
        &api.fx.deps,
        Some(wrapt_threads_api::LimaStepId::Vm),
        "vm_name_taken",
        "A VM named wrapt-lima already exists.",
    )
    .await
    .unwrap();
    let r = get(&api, "sess-admin").await;
    assert_eq!(r.body["state"], "failed");
    assert_eq!(r.body["last_error"]["step"], "vm");
    assert_eq!(r.body["last_error"]["code"], "vm_name_taken");
    let vm = r.body["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "vm")
        .unwrap()
        .clone();
    assert_eq!(vm["state"], "failed");
    // Disable when it is off (after a failure) answers 200.
    assert_eq!(disable(&api, "sess-admin").await.status, 200);
    // Try again.
    let r = setup(&api, "sess-admin").await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(r.body["state"], "setting_up");
    assert!(r.body["last_error"].is_null());
    assert!(
        r.body["steps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["state"] == "todo")
    );
}

#[tokio::test]
async fn setup_while_the_runner_is_on_is_refused_with_lima_runner_on() {
    let api = api().await;
    setup(&api, "sess-admin").await;
    finish_setup(&api).await;
    let r = get(&api, "sess-admin").await;
    assert_eq!(r.body["state"], "starting");
    let r = setup(&api, "sess-admin").await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "lima_runner_on");
    assert!(
        r.body["detail"]
            .as_str()
            .unwrap()
            .contains("Turn the runner off first")
    );
    assert_eq!(
        api.fx.deps.settings.get(&LIMA_RUNNER).phase,
        LimaPhase::Enabled
    );
    assert_eq!(audits(&api, "threads.lima_runner.setup_requested").await, 1);
}

#[tokio::test]
async fn a_controller_failure_is_turned_off_then_set_up_again() {
    let api = api().await;
    setup(&api, "sess-admin").await;
    finish_setup(&api).await;
    // The supervisor gives up on the controller; the phase stays `enabled`.
    lima::write_status(
        &api.fx.deps,
        json!({
            "child_state": "failed",
            "last_error": {
                "step": null,
                "code": "controller",
                "message": "the controller exited (exit status: 1)",
            },
        }),
    )
    .await
    .unwrap();
    let r = get(&api, "sess-admin").await;
    assert_eq!(r.body["state"], "failed", "{}", r.body);
    assert_eq!(r.body["last_error"]["code"], "controller");
    // Try again is refused while the runner is on; Turn off is the way out.
    let r = setup(&api, "sess-admin").await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "lima_runner_on");
    let r = disable(&api, "sess-admin").await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(
        api.fx.deps.settings.get(&LIMA_RUNNER).phase,
        LimaPhase::Stopping
    );
    eventually_stopped(&api).await;
    lima::complete_disable(&api.fx.deps).await.unwrap();
    let r = get(&api, "sess-admin").await;
    assert_eq!(r.body["state"], "off", "{}", r.body);
    assert!(r.body["last_error"].is_null(), "{}", r.body);
    let r = setup(&api, "sess-admin").await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(
        api.fx.deps.settings.get(&LIMA_RUNNER).phase,
        LimaPhase::Setup
    );
}

#[tokio::test]
async fn disable_stops_the_profile_asks_the_holder_and_the_second_call_answers_202() {
    let api = api().await;
    setup(&api, "sess-admin").await;
    finish_setup(&api).await;
    let account = api
        .fx
        .deps
        .settings
        .get(&LIMA_RUNNER)
        .service_account_id
        .unwrap();
    let r = disable(&api, "sess-admin").await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(r.body["state"], "stopping");
    let enabled: bool = sqlx::query_scalar(
        "SELECT enabled FROM threads.runner_profile WHERE name = 'managed-lima'",
    )
    .fetch_one(api.fx.test.admin())
    .await
    .unwrap();
    assert!(!enabled);
    assert_eq!(
        api.fx.deps.settings.get(&LIMA_RUNNER).phase,
        LimaPhase::Stopping
    );
    assert!(
        lima::accepts_account(&api.fx.deps, account),
        "trusted while it drains"
    );
    assert_eq!(
        audits(&api, "threads.lima_runner.disable_requested").await,
        1
    );
    assert_eq!(audits(&api, "threads.lima_runner.disabled").await, 0);
    eventually_stopped(&api).await;
    // Again while stopping: 202, nothing new. A setup meanwhile is busy.
    let r = disable(&api, "sess-admin").await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(
        audits(&api, "threads.lima_runner.disable_requested").await,
        1
    );
    let r = setup(&api, "sess-admin").await;
    assert_eq!(r.reason(), "lima_runner_busy");
    // The holder finishes: off, no longer trusted; disable answers 200; setup works again.
    lima::complete_disable(&api.fx.deps).await.unwrap();
    assert!(!lima::accepts_account(&api.fx.deps, account));
    assert_eq!(audits(&api, "threads.lima_runner.disabled").await, 1);
    let r = disable(&api, "sess-admin").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "off");
    let r = setup(&api, "sess-admin").await;
    assert_eq!(r.status, 202, "{}", r.body);
}

#[tokio::test]
async fn disable_while_setting_up_is_busy_and_when_off_does_nothing() {
    let api = api().await;
    let r = disable(&api, "sess-admin").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        audits(&api, "threads.lima_runner.disable_requested").await,
        0
    );
    setup(&api, "sess-admin").await;
    let r = disable(&api, "sess-admin").await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "lima_runner_busy");
    assert_eq!(
        api.fx.deps.settings.get(&LIMA_RUNNER).phase,
        LimaPhase::Setup
    );
}

#[tokio::test]
async fn the_managed_profile_cannot_be_unpaired_from_the_public_endpoint() {
    let api = api().await;
    setup(&api, "sess-admin").await;
    finish_setup(&api).await;
    let uri = "/api/v1/admin/runners/managed-lima:unpair";
    let r = api
        .call_as_session(
            "sess-admin",
            "POST",
            "/api/v1/admin/runners/{name}:unpair",
            uri,
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "runner_managed", "{}", r.body);
    let (retired, enabled): (Option<wrapt_core::Timestamp>, bool) = sqlx::query_as(
        "SELECT retired_at, enabled FROM threads.runner_profile WHERE name = 'managed-lima'",
    )
    .fetch_one(api.fx.test.admin())
    .await
    .unwrap();
    assert!(retired.is_none() && enabled);
    assert_eq!(
        count(
            &api,
            "SELECT count(*) FROM threads.runner_binding WHERE profile = 'managed-lima'"
        )
        .await,
        1
    );
}
