//! OV2 F2, F3, F4 and G6 (Threads side): the enable rules with their stable codes, the three
//! `/admin/local-runner` routes, the order of enable and disable, and the readiness of the
//! managed runner. Every test runs over a fake `LocalRunnerHost`.

use serde_json::{Value, json};
use wrapt_threads::runner::local::{self, LOCAL_RUNNER, MANAGED_PROFILE};

use super::support::http::Api;
use super::support::*;

const URL: &str = "/api/v1/admin/local-runner";
const ENABLE: &str = "/api/v1/admin/local-runner:enable";
const DISABLE: &str = "/api/v1/admin/local-runner:disable";

/// An instance with exactly one active person, and the audit grant the settings service needs.
async fn alone() -> Api {
    let api = Api::new().await;
    sqlx::query(
        "UPDATE identity.\"user\" SET status = 'suspended' WHERE id <> $1 AND NOT is_system",
    )
    .bind(user(4).as_uuid())
    .execute(api.fx.test.admin())
    .await
    .unwrap();
    sqlx::raw_sql(
        "GRANT USAGE ON SCHEMA audit TO harness_settings; \
         GRANT INSERT ON audit.entry TO harness_settings",
    )
    .execute(api.fx.test.admin())
    .await
    .unwrap();
    api
}

async fn get(api: &Api, session: &str) -> super::support::http::Reply {
    api.call_as_session(session, "GET", URL, URL, &[], None)
        .await
}

async fn enable(api: &Api, session: &str, ack: bool) -> super::support::http::Reply {
    api.call_as_session(
        session,
        "POST",
        ENABLE,
        ENABLE,
        &[],
        Some(json!({"acknowledge": ack})),
    )
    .await
}

async fn disable(api: &Api, session: &str) -> super::support::http::Reply {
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

/// Nothing of enable was written: no setting row, no account, no profile.
async fn assert_nothing_written(api: &Api) {
    assert!(!api.fx.deps.settings.get(&LOCAL_RUNNER).enabled);
    assert_eq!(
        count(
            api,
            "SELECT count(*) FROM settings.value WHERE key = 'threads.local_runner'"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            api,
            "SELECT count(*) FROM identity.service_account WHERE name = 'local-runner'"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            api,
            "SELECT count(*) FROM threads.runner_profile WHERE name = 'managed-local'"
        )
        .await,
        0
    );
    assert!(!api.fx.host.calls().contains(&"start".to_owned()));
}

/// One refusal: GET names it, enable answers 409 with it as the reason and writes nothing.
async fn refused(api: &Api, code: &str) {
    refused_with(api, code, true).await;
}

/// As [`refused`]; `pristine` is false when the test itself made an account or a profile.
async fn refused_with(api: &Api, code: &str, pristine: bool) {
    let r = get(api, "sess-admin").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["available"], false, "{}", r.body);
    assert!(
        codes(&r.body).contains(&code.to_owned()),
        "{code}: {}",
        r.body
    );
    let r = enable(api, "sess-admin", true).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert!(
        codes(&r.body).contains(&code.to_owned()),
        "{code}: {}",
        r.body
    );
    assert_eq!(r.reason(), code, "{}", r.body);
    if pristine {
        assert_nothing_written(api).await;
    } else {
        assert!(!api.fx.deps.settings.get(&LOCAL_RUNNER).enabled);
        assert!(!api.fx.host.calls().contains(&"start".to_owned()));
    }
}

#[tokio::test]
async fn a_good_machine_is_available() {
    let api = alone().await;
    let r = get(&api, "sess-admin").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["available"], true, "{}", r.body);
    assert_eq!(r.body["reasons"], json!([]));
    assert_eq!(r.body["enabled"], false);
    assert_eq!(r.body["state"], "off");
    assert_eq!(r.body["profile"], MANAGED_PROFILE);
    assert!(r.body["last_error"].is_null());
}

#[tokio::test]
async fn a_member_gets_404_and_an_agent_is_forbidden_on_all_three_routes() {
    let api = alone().await;
    for session in ["sess-ann", "sess-bob"] {
        assert_eq!(get(&api, session).await.status, 404);
        assert_eq!(enable(&api, session, true).await.status, 404);
        assert_eq!(disable(&api, session).await.status, 404);
    }
    let r = api.call("tok-agent", "GET", URL, URL, &[], None).await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_nothing_written(&api).await;
}

#[tokio::test]
async fn enable_and_disable_need_a_session_with_a_recent_sign_in() {
    let api = alone().await;
    let r = enable(&api, "sess-admin-old", true).await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.code(), "step_up_required", "{}", r.body);
    let r = disable(&api, "sess-admin-old").await;
    assert_eq!(r.code(), "step_up_required", "{}", r.body);
    // A token is not a session.
    let r = api
        .call(
            "tok-admin",
            "POST",
            ENABLE,
            ENABLE,
            &[],
            Some(json!({"acknowledge": true})),
        )
        .await;
    assert!(r.status == 403 || r.status == 401, "{}", r.body);
    assert_nothing_written(&api).await;
}

#[tokio::test]
async fn refuses_without_the_acknowledgement() {
    let api = alone().await;
    let r = enable(&api, "sess-admin", false).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "acknowledgement_required");
    assert!(codes(&r.body).contains(&"acknowledgement_required".to_owned()));
    assert_nothing_written(&api).await;
    // The GET does not ask for it: the machine itself is fine.
    assert_eq!(get(&api, "sess-admin").await.body["available"], true);
}

#[tokio::test]
async fn refuses_more_than_one_person() {
    let api = Api::new().await; // nine fictional people
    let r = get(&api, "sess-admin").await;
    assert!(
        codes(&r.body).contains(&"more_than_one_person".to_owned()),
        "{}",
        r.body
    );
    let r = enable(&api, "sess-admin", true).await;
    assert_eq!(r.status, 409);
    assert!(codes(&r.body).contains(&"more_than_one_person".to_owned()));
}

#[tokio::test]
async fn refuses_an_instance_whose_configured_public_origin_is_not_loopback_whatever_the_request_origin()
 {
    let api = alone().await;
    api.fx.host.facts(|f| f.public_origin_loopback = false);
    // The request comes from a loopback origin; only the configuration counts.
    let r = api
        .call_as_session(
            "sess-admin",
            "GET",
            URL,
            URL,
            &[
                ("host", "127.0.0.1:8080"),
                ("x-forwarded-host", "localhost"),
            ],
            None,
        )
        .await;
    assert!(
        codes(&r.body).contains(&"not_local_instance".to_owned()),
        "{}",
        r.body
    );
    refused(&api, "not_local_instance").await;
}

#[tokio::test]
async fn refuses_a_server_running_as_root() {
    let api = alone().await;
    api.fx.host.facts(|f| f.is_root = true);
    refused(&api, "server_is_root").await;
}

#[tokio::test]
async fn refuses_a_server_in_a_container_and_an_unknown_one() {
    let api = alone().await;
    api.fx.host.facts(|f| f.in_container = Some(true));
    refused(&api, "server_in_container").await;
    api.fx.host.facts(|f| f.in_container = None);
    refused(&api, "server_in_container").await;
}

#[tokio::test]
async fn refuses_missing_tools_and_names_them() {
    let api = alone().await;
    api.fx
        .host
        .facts(|f| f.tools_missing = vec!["tmux".into(), "wrapt-threadd".into()]);
    refused(&api, "tools_missing").await;
    let r = get(&api, "sess-admin").await;
    let reason = r.body["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["code"] == "tools_missing")
        .unwrap();
    let message = reason["message"].as_str().unwrap();
    assert!(
        message.contains("tmux") && message.contains("wrapt-threadd"),
        "{message}"
    );
}

#[tokio::test]
async fn refuses_a_missing_toolchain() {
    let api = alone().await;
    api.fx.host.facts(|f| {
        f.toolchain = wrapt_threads_api::ToolchainFacts::Missing {
            detail: "agent-driver/node_modules".into(),
        };
    });
    refused(&api, "toolchain_missing").await;
}

#[tokio::test]
async fn refuses_a_profile_named_managed_local_that_the_setting_does_not_own() {
    let api = alone().await;
    // A Docker profile of that name, announced by some other control plane.
    api.fx
        .announce(MANAGED_PROFILE, "docker", "docker:fx/other", "unprivileged")
        .await;
    refused_with(&api, "profile_name_taken", false).await;
    // It was neither adopted nor changed.
    let kind: String =
        sqlx::query_scalar("SELECT kind FROM threads.runner_profile WHERE name = 'managed-local'")
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(kind, "docker");
}

#[tokio::test]
async fn refuses_a_live_service_account_named_local_runner_that_the_setting_does_not_record() {
    let api = alone().await;
    let cx = api.fx.system_cx();
    api.fx
        .deps
        .identity
        .service_accounts()
        .create(
            &cx,
            wrapt_identity::CreateServiceAccount {
                name: "local-runner".into(),
                scopes: vec!["sandbox:admin".parse().unwrap()],
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    refused_with(&api, "service_account_conflict", false).await;
    assert_eq!(
        count(
            &api,
            "SELECT count(*) FROM identity.service_account WHERE name = 'local-runner'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn refuses_a_run_root_that_overlaps_a_protected_directory() {
    let api = alone().await;
    for root in [
        "/home/ann/wrapt/config/runner", // under the configuration directory
        "/home/ann/wrapt",               // contains all three
        "/home/ann/wrapt/data",          // the data directory itself
        "/home/ann/wrapt/files/../files/x", // under the files directory, after `..`
    ] {
        api.fx.host.facts(|f| f.run_root = Some(root.into()));
        refused(&api, "run_root_overlaps_protected").await;
    }
    // Siblings are fine.
    api.fx
        .host
        .facts(|f| f.run_root = Some("/home/ann/wrapt/var/runner".into()));
    assert_eq!(get(&api, "sess-admin").await.body["available"], true);
}

#[tokio::test]
async fn collects_every_refusal_and_appends_the_doctors() {
    let api = alone().await;
    api.fx.host.facts(|f| {
        f.is_root = true;
        f.tools_missing = vec!["git".into()];
    });
    api.fx.host.refuse("container_socket_accessible");
    let r = get(&api, "sess-admin").await;
    let got = codes(&r.body);
    for c in [
        "server_is_root",
        "tools_missing",
        "container_socket_accessible",
    ] {
        assert!(got.contains(&c.to_owned()), "{c}: {got:?}");
    }
    assert_eq!(r.body["available"], false);
}

#[tokio::test]
async fn a_refusing_doctor_leaves_nothing_written() {
    let api = alone().await;
    api.fx.host.refuse("container_socket_accessible");
    refused(&api, "container_socket_accessible").await;
    assert!(api.fx.host.calls().contains(&"doctor".to_owned()));
}

#[tokio::test]
async fn the_default_refusing_host_is_unavailable_with_its_own_code() {
    let mut api = alone().await;
    // A build without the seam: the refusing default.
    api.fx.host.facts(|f| *f = Default::default());
    api.fx.host.refuse("local_runner_unavailable");
    let r = get(&api, "sess-admin").await;
    assert_eq!(r.body["available"], false);
    assert!(codes(&r.body).contains(&"local_runner_unavailable".to_owned()));
    let _ = &mut api;
}

async fn setting_and_profile(
    api: &Api,
) -> (wrapt_threads::runner::local::LocalRunnerSetting, Value) {
    let s = api.fx.deps.settings.get(&LOCAL_RUNNER);
    let p = api
        .call(
            "tok-admin",
            "GET",
            "/api/v1/admin/runners/{name}",
            "/api/v1/admin/runners/managed-local",
            &[],
            None,
        )
        .await;
    assert_eq!(p.status, 200, "{}", p.body);
    (s, p.body)
}

#[tokio::test]
async fn enable_writes_the_setting_the_account_the_profile_and_starts_once() {
    let api = alone().await;
    let r = enable(&api, "sess-admin", true).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["enabled"], true);
    assert_eq!(r.body["state"], "running");
    assert_eq!(
        r.body["default_set"], false,
        "an enabled `default` profile already is the default"
    );
    let (s, profile) = setting_and_profile(&api).await;
    assert!(s.enabled);
    assert_eq!(s.acknowledged_by, Some(user(4).as_uuid()));
    // The account is created once, recorded by id, with the sandbox:admin scope.
    let row: (uuid::Uuid, Vec<String>) = sqlx::query_as(
        "SELECT id, scopes FROM identity.service_account WHERE name = 'local-runner' AND revoked_at IS NULL",
    )
    .fetch_one(api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(Some(row.0), s.service_account_id);
    assert_eq!(row.1, vec!["sandbox:admin".to_owned()]);
    assert_eq!(profile["kind"], "host");
    assert_eq!(profile["enabled"], true);
    assert_eq!(profile["acknowledged"], true);
    assert_eq!(
        api.fx.host.calls().iter().filter(|c| *c == "start").count(),
        1
    );
    assert_eq!(
        count(
            &api,
            "SELECT count(*) FROM audit.entry WHERE action = 'threads.local_runner.enabled'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn the_managed_profile_becomes_the_default_only_when_there_is_none() {
    let api = alone().await;
    // An explicit "none" is no default.
    api.fx.set("threads.default_runner", json!("")).await;
    let r = enable(&api, "sess-admin", true).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["default_set"], true);
    let list = api
        .call(
            "tok-admin",
            "GET",
            "/api/v1/admin/runners",
            "/api/v1/admin/runners",
            &[],
            None,
        )
        .await;
    assert_eq!(
        list.body["instance_default"], MANAGED_PROFILE,
        "{}",
        list.body
    );
}

#[tokio::test]
async fn an_existing_default_is_kept() {
    let api = alone().await;
    let r = enable(&api, "sess-admin", true).await;
    assert_eq!(r.body["default_set"], false);
    let list = api
        .call(
            "tok-admin",
            "GET",
            "/api/v1/admin/runners",
            "/api/v1/admin/runners",
            &[],
            None,
        )
        .await;
    assert_eq!(list.body["instance_default"], "default", "{}", list.body);
}

#[tokio::test]
async fn enabling_twice_is_a_no_op() {
    let api = alone().await;
    assert_eq!(enable(&api, "sess-admin", true).await.status, 200);
    let before = api.fx.deps.settings.get(&LOCAL_RUNNER);
    let r = enable(&api, "sess-admin", true).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["enabled"], true);
    assert_eq!(api.fx.deps.settings.get(&LOCAL_RUNNER), before);
    assert_eq!(
        api.fx.host.calls().iter().filter(|c| *c == "start").count(),
        1
    );
    assert_eq!(
        count(
            &api,
            "SELECT count(*) FROM identity.service_account WHERE name = 'local-runner'"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &api,
            "SELECT count(*) FROM audit.entry WHERE action = 'threads.local_runner.enabled'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_failing_start_rolls_the_enable_back() {
    let api = alone().await;
    *api.fx.host.start_error.lock().unwrap() = Some("spawn_failed".into());
    let r = enable(&api, "sess-admin", true).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "spawn_failed");
    assert!(!api.fx.deps.settings.get(&LOCAL_RUNNER).enabled);
    let enabled: Option<bool> = sqlx::query_scalar(
        "SELECT enabled FROM threads.runner_profile WHERE name = 'managed-local'",
    )
    .fetch_optional(api.fx.test.admin())
    .await
    .unwrap();
    assert_ne!(enabled, Some(true));
    assert_eq!(
        count(
            &api,
            "SELECT count(*) FROM audit.entry WHERE action = 'threads.local_runner.enabled'"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn a_failed_setting_write_revokes_the_account_the_enable_just_created() {
    let api = alone().await;
    // The guarded write audits in its own transaction; without the grant it fails.
    sqlx::raw_sql("REVOKE INSERT ON audit.entry FROM harness_settings")
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    let r = enable(&api, "sess-admin", true).await;
    assert!(r.status >= 400, "{}", r.body);
    assert!(!api.fx.deps.settings.get(&LOCAL_RUNNER).enabled);
    assert_eq!(
        count(
            &api,
            "SELECT count(*) FROM identity.service_account \
             WHERE name = 'local-runner' AND revoked_at IS NULL"
        )
        .await,
        0,
        "the account the failed enable created is revoked"
    );
    // The next enable is not blocked by a leftover account.
    sqlx::raw_sql("GRANT INSERT ON audit.entry TO harness_settings")
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    let r = enable(&api, "sess-admin", true).await;
    assert_eq!(r.status, 200, "{}", r.body);
}

#[tokio::test]
async fn a_rolled_back_enable_gives_the_default_back_when_it_had_set_it() {
    let api = alone().await;
    api.fx.set("threads.default_runner", json!("")).await;
    *api.fx.host.start_error.lock().unwrap() = Some("spawn_failed".into());
    let r = enable(&api, "sess-admin", true).await;
    assert_eq!(r.status, 409, "{}", r.body);
    let value: Option<String> = sqlx::query_scalar(
        "SELECT value #>> '{}' FROM settings.value WHERE key = 'threads.default_runner'",
    )
    .fetch_optional(api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        value.as_deref(),
        Some(""),
        "the default is back to the explicit none"
    );
}

/// The holder's supervisor finishing a disable: the setting off and the `disabled` audit row.
async fn holder_finishes(api: &Api) {
    local::complete_disable(&api.fx.deps).await.unwrap();
}

#[tokio::test]
async fn disable_answers_202_stopping_at_once_and_the_holder_finishes_it_later() {
    let api = alone().await;
    enable(&api, "sess-admin", true).await;
    let r = disable(&api, "sess-admin").await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(r.body["state"], "stopping");
    // Still on, in the stopping phase: the account stays trusted until the holder is done.
    assert_eq!(r.body["enabled"], true);
    let s = api.fx.deps.settings.get(&LOCAL_RUNNER);
    assert!(s.enabled && s.stopping);
    assert!(local::accepts_account(
        &api.fx.deps,
        s.service_account_id.unwrap()
    ));
    // The profile no longer takes starts, and the request is on the audit trail; the
    // `disabled` row waits for the holder.
    let (_, profile) = setting_and_profile(&api).await;
    assert_eq!(profile["enabled"], false);
    let audits = |action: &'static str| {
        let api = &api;
        async move {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM audit.entry WHERE action = $1")
                .bind(action)
                .fetch_one(api.fx.test.admin())
                .await
                .unwrap()
        }
    };
    assert_eq!(audits("threads.local_runner.disable_requested").await, 1);
    assert_eq!(audits("threads.local_runner.disabled").await, 0);
    // Asking again while it stops answers 202 and records nothing new.
    let r = disable(&api, "sess-admin").await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(audits("threads.local_runner.disable_requested").await, 1);
    // A second enable while it stops is refused.
    let r = enable(&api, "sess-admin", true).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "local_runner_stopping");
    // The GET reports stopping too.
    assert_eq!(get(&api, "sess-admin").await.body["state"], "stopping");
    // The holder finishes: off, the audit row, the account no longer trusted.
    holder_finishes(&api).await;
    let s = api.fx.deps.settings.get(&LOCAL_RUNNER);
    assert!(!s.enabled && !s.stopping);
    assert!(!local::accepts_account(
        &api.fx.deps,
        s.service_account_id.unwrap()
    ));
    assert_eq!(audits("threads.local_runner.disabled").await, 1);
    // Disabling when off does nothing (200, no new request).
    let r = disable(&api, "sess-admin").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["enabled"], false);
    assert_eq!(audits("threads.local_runner.disable_requested").await, 1);
}

/// The handler does no long work; a drain longer than the default HTTP timeout cannot
/// leave the setting on without an audit row, because the handler is not waiting for it.
#[tokio::test]
async fn disable_does_not_wait_for_a_drain_that_outlasts_the_http_timeout() {
    let api = alone().await;
    enable(&api, "sess-admin", true).await;
    *api.fx.host.stop_delay.lock().unwrap() = Some(std::time::Duration::from_secs(60));
    let began = std::time::Instant::now();
    let r = tokio::time::timeout(
        std::time::Duration::from_secs(8),
        disable(&api, "sess-admin"),
    )
    .await
    .expect("the handler answered");
    assert_eq!(r.status, 202, "{}", r.body);
    assert!(began.elapsed() < std::time::Duration::from_secs(5));
    holder_finishes(&api).await;
    assert!(!api.fx.deps.settings.get(&LOCAL_RUNNER).enabled);
}

#[tokio::test]
async fn enable_after_disable_reuses_the_account_and_the_profile() {
    let api = alone().await;
    enable(&api, "sess-admin", true).await;
    let first = api.fx.deps.settings.get(&LOCAL_RUNNER).service_account_id;
    disable(&api, "sess-admin").await;
    holder_finishes(&api).await;
    let r = enable(&api, "sess-admin", true).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        api.fx.deps.settings.get(&LOCAL_RUNNER).service_account_id,
        first
    );
    assert_eq!(
        count(
            &api,
            "SELECT count(*) FROM identity.service_account WHERE name = 'local-runner'"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &api,
            "SELECT count(*) FROM threads.runner_profile WHERE name = 'managed-local'"
        )
        .await,
        1
    );
    let (_, profile) = setting_and_profile(&api).await;
    assert_eq!(profile["enabled"], true);
}

#[tokio::test]
async fn a_revoked_recorded_account_is_replaced_not_conflicted() {
    let api = alone().await;
    enable(&api, "sess-admin", true).await;
    disable(&api, "sess-admin").await;
    holder_finishes(&api).await;
    let first = api
        .fx
        .deps
        .settings
        .get(&LOCAL_RUNNER)
        .service_account_id
        .unwrap();
    sqlx::query("UPDATE identity.service_account SET revoked_at = now() WHERE id = $1")
        .bind(first)
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    let r = enable(&api, "sess-admin", true).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_ne!(
        api.fx.deps.settings.get(&LOCAL_RUNNER).service_account_id,
        Some(first)
    );
}

#[tokio::test]
async fn the_generic_runner_routes_keep_working_for_every_name() {
    let api = alone().await;
    enable(&api, "sess-admin", true).await;
    for name in ["default", "managed-local", "local", "local-runner", "nope"] {
        let uri = format!("/api/v1/admin/runners/{name}");
        let r = api
            .call(
                "tok-admin",
                "GET",
                "/api/v1/admin/runners/{name}",
                &uri,
                &[],
                None,
            )
            .await;
        let want = if name == "default" || name == "managed-local" {
            200
        } else {
            404
        };
        assert_eq!(r.status, want, "{name}: {}", r.body);
    }
}

// ---- G6: readiness (the app's runner step maps the seam's state through this) ------------------

#[test]
fn readiness_is_done_only_for_a_running_managed_runner() {
    use wrapt_threads::runner::local::readiness;
    use wrapt_threads_api::{LocalRunnerState as S, LocalRunnerStatus};
    let at = |state, error: Option<&str>| {
        readiness(&LocalRunnerStatus {
            state,
            last_error: error.map(str::to_owned),
        })
    };
    assert_eq!(at(S::Running, None), (true, None));
    for state in [S::Starting, S::Stopping, S::Off] {
        let (done, detail) = at(state, None);
        assert!(!done && detail.is_some(), "{state:?}");
    }
    let (done, detail) = at(S::Failed, Some("the controller exited"));
    assert!(!done && detail.unwrap().contains("the controller exited"));
}

#[tokio::test]
async fn the_late_handle_hands_out_the_seam() {
    let fx = Fx::new().await;
    let late = wrapt_threads::LateThreads::new();
    assert!(late.local_runner().is_none());
    late.set(fx.deps.clone());
    fx.host
        .set_state(wrapt_threads_api::LocalRunnerState::Failed, Some("boom"));
    let state = late.local_runner().unwrap().state();
    assert_eq!(state.last_error.as_deref(), Some("boom"));
}

#[tokio::test]
async fn the_tools_rule_reads_only_the_facts() {
    let api = alone().await;
    // Every tool found, tmux included: the rule passes.
    api.fx.host.facts(|f| {
        f.tools_found = [
            "git",
            "tmux",
            "node",
            "claude",
            "wrapt-sandbox",
            "wrapt-threadd",
        ]
        .map(String::from)
        .to_vec();
        f.tools_missing.clear();
    });
    let r = get(&api, "sess-admin").await;
    assert!(
        !codes(&r.body).contains(&"tools_missing".to_owned()),
        "{}",
        r.body
    );
    assert_eq!(r.body["available"], true);
    // tmux missing: it is listed.
    api.fx.host.facts(|f| {
        f.tools_found.retain(|t| t != "tmux");
        f.tools_missing = vec!["tmux".into()];
    });
    let r = get(&api, "sess-admin").await;
    let m = r.body["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["code"] == "tools_missing")
        .unwrap();
    assert!(m["message"].as_str().unwrap().contains("tmux"));
}

/// OV4a (plan D4, task A1 e): enabling binds the managed profile to the managed account's name,
/// so no other control-plane account can act for it.
#[tokio::test]
async fn enable_binds_the_managed_profile_to_the_local_runner_account() {
    let api = alone().await;
    let r = enable(&api, "sess-admin", true).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let bound: Vec<String> = sqlx::query_scalar(
        "SELECT account FROM threads.runner_binding WHERE profile = $1 ORDER BY account",
    )
    .bind(MANAGED_PROFILE)
    .fetch_all(api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(bound, [local::ACCOUNT_NAME]);
}
