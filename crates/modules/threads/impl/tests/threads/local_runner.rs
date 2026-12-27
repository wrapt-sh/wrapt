//! OV2 F1 and F5: the guarded `threads.local_runner` setting and the live gate it opens at the
//! five `host` sites (create, enable, announce in the core; create and enable in the admin API).

use serde_json::{Value, json};
use wrapt_core::{Clock, Ctx, ErrorCode, HasErrorCode};
use wrapt_settings::{GuardedWrite, SettingPatch, SettingsError};
use wrapt_threads::runner::local::{self, LOCAL_RUNNER, MANAGED_PROFILE};
use wrapt_threads::runner::{NewProfile, create_profile, set_profile_enabled};
use wrapt_threads::{LateThreads, ThreadsDeps};
use wrapt_threads_api::internal::RunnerAnnounce;
use wrapt_threads_api::{AllowedFor, EnableRunner, RunnerInput, ThreadsError, ThreadsRunnerAdmin};

use super::support::*;

const KEY: &str = "threads.local_runner";

fn account() -> uuid::Uuid {
    uuid::Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0a01)
}

/// An administrator who signed in just now.
fn fresh_admin(fx: &Fx, n: u128) -> Ctx {
    let cx = fx.cx(admin(n));
    let at = cx.now();
    fx.cx(admin(n).with_auth_time(at))
}

async fn grant_audit(fx: &Fx) {
    sqlx::raw_sql(
        "GRANT USAGE ON SCHEMA audit TO harness_settings; \
         GRANT INSERT ON audit.entry TO harness_settings",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn stored(fx: &Fx) -> Option<Value> {
    sqlx::query_scalar("SELECT value FROM settings.value WHERE key = $1")
        .bind(KEY)
        .fetch_optional(fx.test.admin())
        .await
        .unwrap()
        .flatten()
}

/// Seeds the setting as the owning service would have left it (raw row, then a cache reload).
async fn switch_on(fx: &Fx) {
    fx.set(
        KEY,
        json!({
            "enabled": true,
            "profile": MANAGED_PROFILE,
            "service_account_id": account(),
            "acknowledged_by": user(1).as_uuid(),
            "acknowledged_at": "2026-11-30T10:00:00Z",
        }),
    )
    .await;
}

#[tokio::test]
async fn the_setting_is_off_by_default_and_guarded() {
    let fx = Fx::new().await;
    let value = fx.deps.settings.get(&LOCAL_RUNNER);
    assert!(!value.enabled);
    assert_eq!(value.profile, MANAGED_PROFILE);
    assert!(value.service_account_id.is_none() && value.acknowledged_by.is_none());
    let spec = fx.deps.settings.registry().get(KEY).expect("registered");
    assert!(spec.guarded() && spec.admin_only());
    assert!(GuardedWrite::for_key(KEY).is_some());
}

#[tokio::test]
async fn generic_patch_and_reset_of_the_setting_are_refused() {
    let fx = Fx::new().await;
    grant_audit(&fx).await;
    let cx = fresh_admin(&fx, 1);
    let attempts = [
        SettingPatch::Merge(json!({"enabled": true})),
        SettingPatch::Merge(json!({
            "enabled": true,
            "service_account_id": account(),
            "acknowledged_by": user(1).as_uuid(),
            "acknowledged_at": "2026-11-30T10:00:00Z",
        })),
        SettingPatch::Reset,
    ];
    for patch in attempts {
        let err = fx
            .deps
            .settings
            .update(&cx, KEY, patch, None)
            .await
            .expect_err("guarded");
        assert!(matches!(err, SettingsError::Guarded(_)), "{err:?}");
        assert_eq!(err.error_code(), ErrorCode::Conflict);
    }
    assert!(stored(&fx).await.is_none());
    assert!(!local::is_on(&fx.deps));
}

#[tokio::test]
async fn only_the_owning_service_writes_it_and_the_actor_and_time_are_server_derived() {
    let fx = Fx::new().await;
    grant_audit(&fx).await;
    // A member, the system and an administrator without a recent sign-in are refused.
    for cx in [
        fx.cx(member(1)),
        Ctx::system("threads.tests", fx.clock.clone()),
        fx.cx(admin(1)),
    ] {
        let err = local::record_enabled(&fx.deps, &cx, account())
            .await
            .expect_err("refused");
        assert!(matches!(err, SettingsError::Authz(_)), "{err:?}");
    }
    assert!(stored(&fx).await.is_none());

    // An administrator with a fresh sign-in writes it; the record names her, at the clock's time.
    let cx = fresh_admin(&fx, 1);
    let at = cx.now().to_string();
    let value = local::record_enabled(&fx.deps, &cx, account())
        .await
        .unwrap();
    assert!(value.enabled);
    assert_eq!(value.service_account_id, Some(account()));
    assert_eq!(value.acknowledged_by, Some(user(1).as_uuid()));
    assert_eq!(value.acknowledged_at.as_deref(), Some(at.as_str()));
    assert!(local::is_on(&fx.deps));
    let row = stored(&fx).await.unwrap();
    assert_eq!(row["acknowledged_by"], json!(user(1).as_uuid()));
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE details->>'key' = 'threads.local_runner'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(audited, 1);

    // Enabling again is a no-op: the acknowledgement keeps its first person and time.
    fx.clock.advance(jiff::SignedDuration::from_secs(3600));
    let again = fresh_admin(&fx, 2);
    let value = local::record_enabled(&fx.deps, &again, account())
        .await
        .unwrap();
    assert_eq!(value.acknowledged_by, Some(user(1).as_uuid()));
    assert_eq!(value.acknowledged_at.as_deref(), Some(at.as_str()));

    // Disabling keeps the account and the acknowledgement on record.
    let value = local::record_disabled(&fx.deps, &again).await.unwrap();
    assert!(!value.enabled);
    assert_eq!(value.service_account_id, Some(account()));
    assert_eq!(value.acknowledged_by, Some(user(1).as_uuid()));
    assert!(!local::is_on(&fx.deps));
    // A member cannot disable either.
    switch_on(&fx).await;
    assert!(
        local::record_disabled(&fx.deps, &fx.cx(member(1)))
            .await
            .is_err()
    );
    assert!(local::is_on(&fx.deps));
}

#[tokio::test]
async fn an_enabled_record_without_its_account_and_acknowledgement_is_invalid() {
    let fx = Fx::new().await;
    let spec = fx.deps.settings.registry().get(KEY).unwrap();
    assert!(spec.decode(&json!({"enabled": true})).is_err());
    assert!(spec.decode(&json!({"profile": "docker"})).is_err());
    assert!(spec.decode(&json!({"enabled": false})).is_ok());
    assert!(spec.decode(&json!({"surprise": 1})).is_err());
}

// ---- the live gate (F5), site by site -------------------------------------------------------

fn managed() -> NewProfile {
    host_profile(MANAGED_PROFILE)
}

fn host_profile(name: &str) -> NewProfile {
    NewProfile {
        name: name.to_owned(),
        kind: "host".to_owned(),
        config: json!({"root": "/srv/wp-host"}),
        secret_refs: json!({}),
        capabilities: json!({"docker_in_thread": "none", "isolation": "process"}),
        backend_identity: Some("host:laptop.example".to_owned()),
        allowed_for: AllowedFor::default(),
        enabled: false,
        by: None,
    }
}

fn announce_body() -> RunnerAnnounce {
    RunnerAnnounce {
        kind: "host".to_owned(),
        capabilities: json!({"docker_in_thread": "none", "isolation": "process"}),
        backend_identity: "host:laptop.example".to_owned(),
    }
}

fn file_on(fx: &Fx) -> ThreadsDeps {
    let mut deps = fx.deps.clone();
    deps.host_runner_enabled = true;
    deps
}

fn input(name: &str) -> RunnerInput {
    RunnerInput {
        name: name.to_owned(),
        kind: "host".to_owned(),
        config: json!({"root": "/srv/wp-host"}),
        secret_refs: json!({}),
        allowed_for: None,
        enabled: false,
    }
}

fn admin_service(deps: &ThreadsDeps) -> std::sync::Arc<dyn ThreadsRunnerAdmin> {
    let late = LateThreads::new();
    late.set(deps.clone());
    late.runner_admin().unwrap()
}

#[tokio::test]
async fn site_core_create_follows_the_file_or_the_setting() {
    let fx = Fx::new().await;
    // File off, setting off: refused, as today.
    assert_eq!(
        create_profile(&fx.deps, &managed()).await.unwrap_err(),
        ThreadsError::HostRunnerDisabled
    );
    // Setting on: the managed profile, and only that name.
    switch_on(&fx).await;
    assert_eq!(
        create_profile(&fx.deps, &host_profile("other"))
            .await
            .unwrap_err(),
        ThreadsError::HostRunnerDisabled
    );
    assert_eq!(
        create_profile(&fx.deps, &managed()).await.unwrap().kind,
        "host"
    );
    // File on, setting off: any name, as today.
    let fx = Fx::new().await;
    assert!(
        create_profile(&file_on(&fx), &host_profile("other"))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn site_core_enable_follows_the_file_or_the_setting() {
    let fx = Fx::new().await;
    create_profile(&file_on(&fx), &managed()).await.unwrap();
    let by = Some(user(1).as_uuid());
    assert_eq!(
        set_profile_enabled(&fx.deps, MANAGED_PROFILE, true, by)
            .await
            .unwrap_err(),
        ThreadsError::HostRunnerDisabled
    );
    switch_on(&fx).await;
    assert!(
        set_profile_enabled(&fx.deps, MANAGED_PROFILE, true, by)
            .await
            .unwrap()
            .enabled
    );
    // Another host profile stays refused with the setting alone.
    create_profile(&file_on(&fx), &host_profile("other"))
        .await
        .unwrap();
    assert_eq!(
        set_profile_enabled(&fx.deps, "other", true, by)
            .await
            .unwrap_err(),
        ThreadsError::HostRunnerDisabled
    );
    // The file alone enables it, as today.
    assert!(
        set_profile_enabled(&file_on(&fx), "other", true, by)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn site_announce_follows_the_file_or_the_setting() {
    let fx = Fx::new().await;
    let refused = wrapt_threads::runner::announce(&fx.deps, MANAGED_PROFILE, &announce_body())
        .await
        .unwrap_err();
    assert!(
        refused
            .detail
            .as_deref()
            .unwrap_or("")
            .contains("host_runner_disabled"),
        "{refused:?}"
    );
    switch_on(&fx).await;
    let other = wrapt_threads::runner::announce(&fx.deps, "other", &announce_body()).await;
    assert!(other.is_err());
    let ok = wrapt_threads::runner::announce(&fx.deps, MANAGED_PROFILE, &announce_body())
        .await
        .unwrap();
    assert_eq!(ok.kind, "host");
    let fx = Fx::new().await;
    assert!(
        wrapt_threads::runner::announce(&file_on(&fx), "other", &announce_body())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn site_admin_api_create_follows_the_file_or_the_setting() {
    let fx = Fx::new().await;
    let cx = fresh_admin(&fx, 1);
    let svc = admin_service(&fx.deps);
    assert_eq!(
        svc.create_runner(&cx, input(MANAGED_PROFILE))
            .await
            .unwrap_err(),
        ThreadsError::HostRunnerDisabled
    );
    switch_on(&fx).await;
    assert_eq!(
        svc.create_runner(&cx, input("other")).await.unwrap_err(),
        ThreadsError::HostRunnerDisabled
    );
    assert_eq!(
        svc.create_runner(&cx, input(MANAGED_PROFILE))
            .await
            .unwrap()
            .kind,
        "host"
    );
    let fx = Fx::new().await;
    let cx = fresh_admin(&fx, 1);
    assert!(
        admin_service(&file_on(&fx))
            .create_runner(&cx, input("other"))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn site_admin_api_enable_follows_the_file_or_the_setting() {
    let fx = Fx::new().await;
    create_profile(&file_on(&fx), &managed()).await.unwrap();
    create_profile(&file_on(&fx), &host_profile("other"))
        .await
        .unwrap();
    let cx = fresh_admin(&fx, 1);
    let svc = admin_service(&fx.deps);
    let ack = || EnableRunner { acknowledge: true };
    assert_eq!(
        svc.enable_runner(&cx, MANAGED_PROFILE, ack())
            .await
            .unwrap_err(),
        ThreadsError::HostRunnerDisabled
    );
    switch_on(&fx).await;
    assert_eq!(
        svc.enable_runner(&cx, "other", ack()).await.unwrap_err(),
        ThreadsError::HostRunnerDisabled
    );
    assert!(
        svc.enable_runner(&cx, MANAGED_PROFILE, ack())
            .await
            .unwrap()
            .enabled
    );
    assert!(
        admin_service(&file_on(&fx))
            .enable_runner(&cx, "other", ack())
            .await
            .unwrap()
            .enabled
    );
}

#[tokio::test]
async fn the_account_check_accepts_the_recorded_id_only_while_the_setting_is_on() {
    let fx = Fx::new().await;
    assert!(!local::accepts_account(&fx.deps, account()));
    switch_on(&fx).await;
    assert!(local::accepts_account(&fx.deps, account()));
    assert!(!local::accepts_account(&fx.deps, uuid::Uuid::from_u128(7)));
    fx.set(
        KEY,
        json!({
            "enabled": false,
            "service_account_id": account(),
            "acknowledged_by": user(1).as_uuid(),
            "acknowledged_at": "2026-11-30T10:00:00Z",
        }),
    )
    .await;
    assert!(!local::accepts_account(&fx.deps, account()));
}

#[tokio::test]
async fn the_seam_defaults_to_a_refusing_host() {
    use wrapt_threads_api::{LocalRunnerHost, LocalRunnerState, ToolchainFacts};
    let host = wrapt_threads_api::RefusingLocalRunner;
    let facts = host.facts().await;
    assert!(!facts.available);
    assert_eq!(facts.toolchain, ToolchainFacts::Unavailable);
    assert_eq!(facts.in_container, None);
    let refusals = host.doctor().await.unwrap();
    assert_eq!(refusals[0].code, "local_runner_unavailable");
    assert_eq!(
        host.start().await.unwrap_err().code,
        "local_runner_unavailable"
    );
    assert!(host.stop().await.is_err());
    let state = host.state();
    assert_eq!(state.state, LocalRunnerState::Off);
    assert!(state.last_error.is_none());
}

/// The announce stamp is recorded by the announce handler for the managed account, not
/// derived from the profile's `updated_at`, which any profile update bumps.
#[tokio::test]
async fn announced_since_counts_only_the_recorded_announce_after_the_start() {
    use wrapt_core::Timestamp;
    let fx = Fx::new().await;
    grant_audit(&fx).await;
    let deps = file_on(&fx);
    let long_ago = Timestamp::from_microsecond(1_000_000_000).unwrap();
    let far_future = Timestamp::from_microsecond(
        wrapt_core::time::SystemClock.now().as_microsecond() + 3_600_000_000,
    )
    .unwrap();
    assert!(!local::announced_since(&deps, long_ago));
    // A profile update (here the core's own announce function) is not the stamp.
    wrapt_threads::runner::announce(&deps, MANAGED_PROFILE, &announce_body())
        .await
        .unwrap();
    assert!(
        !local::announced_since(&deps, long_ago),
        "a profile update is not an announce stamp"
    );
    local::record_announced(&deps).await.unwrap();
    assert!(local::announced_since(&deps, long_ago));
    assert!(
        !local::announced_since(&deps, far_future),
        "an announce older than the start does not count"
    );
}

// ---- the stopping phase, the status key and the stop path (PR 423 fixes) ------------------------

const STATUS_KEY: &str = "threads.local_runner_status";

/// The phase after a disable was requested and before the lock holder finished it.
async fn switch_stopping(fx: &Fx) {
    fx.set(
        KEY,
        json!({
            "enabled": true,
            "stopping": true,
            "profile": MANAGED_PROFILE,
            "service_account_id": account(),
            "acknowledged_by": user(1).as_uuid(),
            "acknowledged_at": "2026-11-30T10:00:00Z",
        }),
    )
    .await;
}

/// B4: a disable asked from any process only records `stopping`; the account stays
/// trusted and the gate stays open until the holder's supervisor has finished and writes off.
#[tokio::test]
async fn the_stopping_phase_keeps_the_account_trusted_and_the_gate_open_until_it_is_off() {
    let fx = Fx::new().await;
    grant_audit(&fx).await;
    switch_on(&fx).await;
    let value = local::request_disable(&fx.deps, &fresh_admin(&fx, 1))
        .await
        .unwrap();
    assert!(value.enabled && value.stopping);
    assert!(local::accepts_account(&fx.deps, account()));
    assert!(local::host_allowed(&fx.deps, MANAGED_PROFILE));
    // A second request changes nothing.
    let again = local::request_disable(&fx.deps, &fresh_admin(&fx, 1))
        .await
        .unwrap();
    assert_eq!(again, value);
    // The holder finishes: off, the account is no longer trusted, the record keeps the account.
    let done = local::finish_disable(&fx.deps).await.unwrap();
    assert!(!done.enabled && !done.stopping);
    assert_eq!(done.service_account_id, Some(account()));
    assert!(!local::accepts_account(&fx.deps, account()));
    assert!(!local::host_allowed(&fx.deps, MANAGED_PROFILE));
}

#[tokio::test]
async fn a_disable_whose_audit_row_fails_is_finished_by_the_next_attempt() {
    let fx = Fx::new().await;
    grant_audit(&fx).await;
    switch_on(&fx).await;
    local::request_disable(&fx.deps, &fresh_admin(&fx, 1))
        .await
        .unwrap();
    let audits = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM audit.entry WHERE action = 'threads.local_runner.disabled'",
        )
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
    };
    sqlx::query(
        "ALTER TABLE audit.entry
         ADD CONSTRAINT refused CHECK (action <> 'threads.local_runner.disabled')",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    local::complete_disable(&fx.deps).await.unwrap_err();
    assert!(
        local::is_stopping(&fx.deps),
        "a runner that is off would never get its audit row"
    );
    sqlx::query("ALTER TABLE audit.entry DROP CONSTRAINT refused")
        .execute(fx.test.admin())
        .await
        .unwrap();
    local::complete_disable(&fx.deps).await.unwrap();
    assert!(!local::host_allowed(&fx.deps, MANAGED_PROFILE));
    assert_eq!(audits().await, 1);
}

#[tokio::test]
async fn a_stopping_record_that_is_not_enabled_is_invalid_and_a_member_cannot_request_a_disable() {
    let fx = Fx::new().await;
    let spec = fx.deps.settings.registry().get(KEY).unwrap();
    assert!(spec.decode(&json!({"stopping": true})).is_err());
    switch_on(&fx).await;
    assert!(
        local::request_disable(&fx.deps, &fx.cx(member(1)))
            .await
            .is_err()
    );
    assert!(!local::is_stopping(&fx.deps));
}

/// M5: the runtime status is its own guarded key; the generic admin calls refuse
/// it and only the service writes it.
#[tokio::test]
async fn the_status_key_is_guarded_and_written_only_by_the_service() {
    let fx = Fx::new().await;
    grant_audit(&fx).await;
    let spec = fx
        .deps
        .settings
        .registry()
        .get(STATUS_KEY)
        .expect("registered");
    assert!(spec.guarded() && spec.admin_only());
    assert!(GuardedWrite::for_key(STATUS_KEY).is_some());
    let cx = fresh_admin(&fx, 1);
    for patch in [
        SettingPatch::Merge(json!({"state": "running"})),
        SettingPatch::Reset,
    ] {
        let err = fx
            .deps
            .settings
            .update(&cx, STATUS_KEY, patch, None)
            .await
            .expect_err("guarded");
        assert!(matches!(err, SettingsError::Guarded(_)), "{err:?}");
    }
    let sys = Ctx::system("threads.tests", fx.clock.clone());
    local::write_status(
        &fx.deps,
        &sys,
        json!({"state": "starting", "child_started_at": "2026-11-30T10:00:00Z"}),
    )
    .await
    .unwrap();
    let s = local::runtime_status(&fx.deps);
    assert_eq!(s.state, wrapt_threads_api::LocalRunnerState::Starting);
    assert_eq!(s.child_started_at.as_deref(), Some("2026-11-30T10:00:00Z"));
    assert!(s.announced_at.is_none());
}

/// A non-holder reports what the holder wrote; off and stopping follow the main setting.
#[tokio::test]
async fn every_process_reports_the_state_from_the_status_key() {
    use wrapt_threads_api::LocalRunnerState as S;
    let fx = Fx::new().await;
    grant_audit(&fx).await;
    let sys = Ctx::system("threads.tests", fx.clock.clone());
    // Off whatever a stale status says.
    local::write_status(&fx.deps, &sys, json!({"state": "running"}))
        .await
        .unwrap();
    assert_eq!(local::status_view(&fx.deps).state, S::Off);
    switch_on(&fx).await;
    assert_eq!(local::status_view(&fx.deps).state, S::Running);
    local::write_status(
        &fx.deps,
        &sys,
        json!({"state": "failed", "last_error": "boom"}),
    )
    .await
    .unwrap();
    let v = local::status_view(&fx.deps);
    assert_eq!(
        (v.state, v.last_error.as_deref()),
        (S::Failed, Some("boom"))
    );
    // A disable was requested: stopping, even before the holder wrote it.
    local::write_status(
        &fx.deps,
        &sys,
        json!({"state": "running", "last_error": null}),
    )
    .await
    .unwrap();
    switch_stopping(&fx).await;
    assert_eq!(local::status_view(&fx.deps).state, S::Stopping);
}

#[tokio::test]
async fn record_announced_stamps_the_clock_and_keeps_the_rest_of_the_status() {
    let fx = Fx::new().await;
    grant_audit(&fx).await;
    let sys = Ctx::system("threads.tests", fx.clock.clone());
    local::write_status(
        &fx.deps,
        &sys,
        json!({"state": "starting", "child_started_at": "2026-11-30T10:00:00Z"}),
    )
    .await
    .unwrap();
    local::record_announced(&fx.deps).await.unwrap();
    let s = local::runtime_status(&fx.deps);
    assert_eq!(
        s.announced_at.as_deref(),
        Some(fx.clock.now().to_string().as_str())
    );
    assert_eq!(s.child_started_at.as_deref(), Some("2026-11-30T10:00:00Z"));
    assert_eq!(s.state, wrapt_threads_api::LocalRunnerState::Starting);
}

/// B1: the stop goes through the thread stop path (desired state suspended, the
/// thread suspended), for the managed profile's sandboxes only.
#[tokio::test]
async fn stop_managed_sandboxes_suspends_the_managed_profiles_threads_only() {
    let fx = Fx::new().await;
    let managed = fx.start("on this computer").await;
    let other = fx.start("somewhere else").await;
    fx.exec(
        "UPDATE threads.sandbox SET runner = 'managed-local', state = 'ready' WHERE thread_id = $1",
        &managed.summary.key,
    )
    .await;
    fx.exec(
        "UPDATE threads.sandbox SET state = 'ready' WHERE thread_id = $1",
        &other.summary.key,
    )
    .await;
    let stopped = local::stop_managed_sandboxes(&fx.deps).await.unwrap();
    assert_eq!(stopped, 1);
    let read = |column: &'static str, key: String| {
        let fx = &fx;
        async move {
            let sql = format!(
                "SELECT {column} FROM threads.{} WHERE {} = (SELECT id FROM threads.thread WHERE number = $1)",
                if column == "status" {
                    "thread"
                } else {
                    "sandbox"
                },
                if column == "status" {
                    "id"
                } else {
                    "thread_id"
                },
            );
            sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(sql))
                .bind(number_of(&key))
                .fetch_one(fx.test.admin())
                .await
                .unwrap()
        }
    };
    let key_of = |t: &wrapt_threads_api::Thread| t.summary.key.clone();
    assert_eq!(read("desired_state", key_of(&managed)).await, "suspended");
    assert_eq!(read("desired_state", key_of(&other)).await, "running");
    assert_eq!(read("status", key_of(&managed)).await, "suspended");
    assert_ne!(read("status", key_of(&other)).await, "suspended");
    // Nothing left to stop.
    assert_eq!(local::stop_managed_sandboxes(&fx.deps).await.unwrap(), 0);
}

/// The drain waits for processes on the host. A hot-suspended sandbox (a stopped one whose
/// directory is kept, ADR-0117 section 5) holds none, so once the stop path has suspended a
/// sandbox the count reaches zero.
#[tokio::test]
async fn the_active_count_is_zero_once_every_sandbox_is_suspended_or_over() {
    let fx = Fx::new().await;
    let t = fx.start("on this computer").await;
    fx.exec(
        "UPDATE threads.sandbox SET runner = 'managed-local', state = 'ready' WHERE thread_id = $1",
        &t.summary.key,
    )
    .await;
    assert_eq!(local::active_sandboxes(&fx.deps).await.unwrap(), 1);
    for state in [
        "suspending",
        "suspended_hot",
        "suspended_cold",
        "terminated",
    ] {
        fx.report_sandbox(&t.summary.key, state).await;
        let want = i64::from(state == "suspending");
        assert_eq!(
            local::active_sandboxes(&fx.deps).await.unwrap(),
            want,
            "{state}"
        );
    }
}
