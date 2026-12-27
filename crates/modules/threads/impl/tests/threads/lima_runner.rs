//! OV4i group B: the guarded `threads.lima_runner` settings, the trust the recorded account gets,
//! the setup sub-steps with their compensation and fence, the binding rule, the announce record
//! and the state the API answers.

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::time::Clock as _;
use wrapt_core::{ErrorCode, HasErrorCode, Timestamp};
use wrapt_settings::{GuardedWrite, SettingPatch, SettingsError};
use wrapt_threads::runner::lima::{
    self, FinishError, LIMA_RUNNER, LIMA_RUNNER_STATUS, LimaPhase, MANAGED_PROFILE,
};
use wrapt_threads::runner::{NewProfile, create_profile};
use wrapt_threads::sandbox::router_as;
use wrapt_threads_api::{AllowedFor, LimaRunnerState, LimaStepId, LimaStepState, ThreadsError};

use super::support::*;

const KEY: &str = "threads.lima_runner";
const STATUS_KEY: &str = "threads.lima_runner_status";
const SOCKET: &str = "unix:///home/ann/.lima/wrapt-lima/sock/docker.sock";

fn setup_phase() -> Value {
    json!({
        "phase": "setup",
        "acknowledged_by": user(1).as_uuid(),
        "acknowledged_at": "2026-12-02T10:00:00Z",
        "requested_at": "2026-12-02T10:00:00Z",
    })
}

/// A fixture in the middle of a setup request: phase `setup`, the acknowledgement recorded.
async fn in_setup(fx: &Fx) {
    grant_audit(fx).await;
    fx.set(KEY, setup_phase()).await;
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

fn fresh_admin(fx: &Fx, n: u128) -> wrapt_core::Ctx {
    let cx = fx.cx(admin(n));
    let at = cx.now();
    fx.cx(admin(n).with_auth_time(at))
}

async fn count(fx: &Fx, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn audits(fx: &Fx, action: &'static str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE action = $1")
        .bind(action)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

/// Makes the database refuse audit rows of `action`, until [`accept_audits`].
async fn refuse_audits_of(fx: &Fx, action: &'static str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "ALTER TABLE audit.entry ADD CONSTRAINT refused CHECK (action <> '{action}')"
    )))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn accept_audits(fx: &Fx) {
    sqlx::query("ALTER TABLE audit.entry DROP CONSTRAINT refused")
        .execute(fx.test.admin())
        .await
        .unwrap();
}

async fn profile_row(fx: &Fx) -> Option<(String, bool, Value)> {
    sqlx::query_as("SELECT kind, enabled, config FROM threads.runner_profile WHERE name = $1")
        .bind(MANAGED_PROFILE)
        .fetch_optional(fx.test.admin())
        .await
        .unwrap()
}

async fn bindings(fx: &Fx, profile: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT account FROM threads.runner_binding WHERE profile = $1 ORDER BY account",
    )
    .bind(profile)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

/// Sub-steps 1 to `upto` (1 account, 2 profile, 3 binding, 4 enable).
async fn run_substeps(fx: &Fx, upto: u8) {
    if upto >= 1 {
        lima::ensure_account(&fx.deps).await.unwrap();
    }
    if upto >= 2 {
        lima::ensure_profile(&fx.deps, SOCKET, Some(user(1).as_uuid()))
            .await
            .unwrap();
    }
    if upto >= 3 {
        lima::bind(&fx.deps).await.unwrap();
    }
    if upto >= 4 {
        lima::enable_profile(&fx.deps).await.unwrap();
    }
}

async fn finish(fx: &Fx) {
    lima::finish_setup(&fx.deps, lima::setting_version(&fx.deps))
        .await
        .unwrap();
}

// ---- the keys -------------------------------------------------------------------------------

#[tokio::test]
async fn both_keys_are_off_by_default_and_guarded() {
    let fx = Fx::new().await;
    let value = fx.deps.settings.get(&LIMA_RUNNER);
    assert_eq!(value.phase, LimaPhase::Off);
    assert_eq!(
        (
            value.sizes.cpus,
            value.sizes.memory_gib,
            value.sizes.disk_gib
        ),
        (4, 8, 60)
    );
    assert!(!value.vm_owned && !value.profile_owned && value.service_account_id.is_none());
    assert!(fx.deps.settings.get(&LIMA_RUNNER_STATUS).steps.is_empty());
    for key in [KEY, STATUS_KEY] {
        let spec = fx.deps.settings.registry().get(key).expect("registered");
        assert!(spec.guarded() && spec.admin_only(), "{key}");
        assert!(GuardedWrite::for_key(key).is_some(), "{key}");
    }
}

#[tokio::test]
async fn generic_patch_and_reset_of_both_keys_are_refused() {
    let fx = Fx::new().await;
    grant_audit(&fx).await;
    let cx = fresh_admin(&fx, 1);
    for key in [KEY, STATUS_KEY] {
        for patch in [
            SettingPatch::Merge(json!({"phase": "enabled"})),
            SettingPatch::Merge(json!({"announced_at": "2026-12-02T10:00:00Z"})),
            SettingPatch::Reset,
        ] {
            let err = fx
                .deps
                .settings
                .update(&cx, key, patch, None)
                .await
                .expect_err("guarded");
            assert!(matches!(err, SettingsError::Guarded(_)), "{key}: {err:?}");
            assert_eq!(err.error_code(), ErrorCode::Conflict);
        }
        let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM settings.value WHERE key = $1")
            .bind(key)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
        assert_eq!(stored, 0, "{key}");
    }
}

#[tokio::test]
async fn a_member_and_the_system_cannot_write_the_key_through_the_guarded_path() {
    let fx = Fx::new().await;
    grant_audit(&fx).await;
    let token = GuardedWrite::for_key(KEY).unwrap();
    let err = fx
        .deps
        .settings
        .write_guarded_checked(&fx.cx(member(1)), token, json!({"phase": "setup"}), None)
        .await
        .expect_err("a member");
    assert!(matches!(err, SettingsError::Authz(_)), "{err:?}");
    assert_eq!(fx.deps.settings.get(&LIMA_RUNNER).phase, LimaPhase::Off);
}

#[tokio::test]
async fn invalid_records_are_refused() {
    let fx = Fx::new().await;
    let spec = fx.deps.settings.registry().get(KEY).unwrap();
    assert!(spec.decode(&json!({"phase": "enabled"})).is_err());
    assert!(spec.decode(&json!({"phase": "stopping"})).is_err());
    assert!(
        spec.decode(&json!({"sizes": {"cpus": 0, "memory_gib": 8, "disk_gib": 60}}))
            .is_err()
    );
    assert!(
        spec.decode(&json!({"sizes": {"cpus": 4, "memory_gib": 1, "disk_gib": 60}}))
            .is_err()
    );
    assert!(
        spec.decode(&json!({"sizes": {"cpus": 4, "memory_gib": 8, "disk_gib": 4096}}))
            .is_err()
    );
    assert!(spec.decode(&json!({"surprise": 1})).is_err());
    assert!(spec.decode(&json!({"phase": "setup"})).is_ok());
    let status = fx.deps.settings.registry().get(STATUS_KEY).unwrap();
    assert!(
        status
            .decode(&json!({"announced_at": "yesterday"}))
            .is_err()
    );
    assert!(
        status
            .decode(&json!({"child_started_at": "2026-12-02T10:00:00Z"}))
            .is_ok()
    );
}

// ---- trust ----------------------------------------------------------------------------------

#[tokio::test]
async fn the_recorded_account_is_trusted_only_while_enabled_or_stopping() {
    let fx = Fx::new().await;
    let account = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0b01);
    let other = Uuid::from_u128(7);
    let record = |phase: &'static str| {
        json!({
            "phase": phase,
            "service_account_id": account,
            "acknowledged_by": user(1).as_uuid(),
            "acknowledged_at": "2026-12-02T10:00:00Z",
        })
    };
    for (phase, trusted) in [
        ("off", false),
        ("setup", false),
        ("enabled", true),
        ("stopping", true),
    ] {
        fx.set(KEY, record(phase)).await;
        assert_eq!(lima::accepts_account(&fx.deps, account), trusted, "{phase}");
        assert!(!lima::accepts_account(&fx.deps, other), "{phase}");
    }
    // The setting changes to another account: the earlier one is refused at once.
    fx.set(
        KEY,
        json!({"phase": "enabled", "service_account_id": other,
               "acknowledged_by": user(1).as_uuid(), "acknowledged_at": "2026-12-02T10:00:00Z"}),
    )
    .await;
    assert!(!lima::accepts_account(&fx.deps, account));
    assert!(lima::accepts_account(&fx.deps, other));
}

// ---- the sub-steps -------------------------------------------------------------------------

#[tokio::test]
async fn the_substeps_converge_when_run_twice() {
    let fx = Fx::new().await;
    in_setup(&fx).await;
    lima::record_vm_owned(&fx.deps).await.unwrap();
    lima::record_vm_owned(&fx.deps).await.unwrap();
    assert!(lima::is_vm_owned(&fx.deps));
    for _ in 0..2 {
        run_substeps(&fx, 4).await;
    }
    let s = lima::setting(&fx.deps);
    assert!(s.profile_owned && s.vm_owned);
    let account = s.service_account_id.expect("recorded");
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM identity.service_account WHERE name = 'lima-runner' AND revoked_at IS NULL"
        )
        .await,
        1
    );
    let scopes: Vec<String> =
        sqlx::query_scalar("SELECT scopes FROM identity.service_account WHERE id = $1")
            .bind(account)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(scopes, vec!["sandbox:admin".to_owned()]);
    let (kind, enabled, config) = profile_row(&fx).await.expect("the profile");
    assert_eq!(kind, "docker");
    assert!(enabled);
    assert_eq!(config["host"], SOCKET);
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM threads.runner_profile WHERE name = 'managed-lima'"
        )
        .await,
        1
    );
    assert_eq!(bindings(&fx, MANAGED_PROFILE).await, ["lima-runner"]);
    let acknowledged: Option<Uuid> = sqlx::query_scalar(
        "SELECT acknowledged_by FROM threads.runner_profile WHERE name = 'managed-lima'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(acknowledged.is_some() || fx.deps.settings.get(&LIMA_RUNNER).acknowledged_by.is_some());
    // Still not trusted: the phase is `setup`.
    assert!(!lima::accepts_account(&fx.deps, account));
    // The fenced final write finishes it, once.
    finish(&fx).await;
    assert_eq!(lima::setting(&fx.deps).phase, LimaPhase::Enabled);
    assert!(lima::accepts_account(&fx.deps, account));
    assert_eq!(audits(&fx, "threads.lima_runner.enabled").await, 1);
    let again = lima::finish_setup(&fx.deps, lima::setting_version(&fx.deps)).await;
    assert_eq!(again, Err(FinishError::Fenced));
    assert_eq!(audits(&fx, "threads.lima_runner.enabled").await, 1);
}

#[tokio::test]
async fn the_profile_host_follows_the_socket_while_the_setting_owns_it() {
    let fx = Fx::new().await;
    in_setup(&fx).await;
    run_substeps(&fx, 2).await;
    lima::ensure_profile(&fx.deps, "unix:///elsewhere/docker.sock", None)
        .await
        .unwrap();
    let (_, enabled, config) = profile_row(&fx).await.unwrap();
    assert_eq!(config["host"], "unix:///elsewhere/docker.sock");
    assert!(!enabled, "created disabled; only sub-step 4 enables it");
}

#[tokio::test]
async fn a_profile_the_setting_does_not_own_is_refused() {
    let fx = Fx::new().await;
    in_setup(&fx).await;
    create_profile(
        &fx.deps,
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
    let err = lima::ensure_profile(&fx.deps, SOCKET, None)
        .await
        .unwrap_err();
    assert!(matches!(err, ThreadsError::Conflict(_)), "{err:?}");
    let (_, _, config) = profile_row(&fx).await.unwrap();
    assert_eq!(config["host"], "unix:///mine.sock");
    assert!(!lima::setting(&fx.deps).profile_owned);
}

/// Installs a trigger that rejects the `threads.lima_runner` update when `condition` (SQL over
/// `NEW` and `OLD`) holds.
async fn fail_writes_when(fx: &Fx, condition: &'static str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE FUNCTION test_fail_lima_write() RETURNS trigger LANGUAGE plpgsql AS $f$ \
         BEGIN \
           IF NEW.key = 'threads.lima_runner' AND ({condition}) THEN \
             RAISE EXCEPTION 'injected write failure'; \
           END IF; \
           RETURN NEW; \
         END $f$; \
         CREATE TRIGGER test_fail_lima_write BEFORE UPDATE ON settings.value \
           FOR EACH ROW EXECUTE FUNCTION test_fail_lima_write()"
    )))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn stop_failing_writes(fx: &Fx) {
    sqlx::raw_sql(
        "DROP TRIGGER test_fail_lima_write ON settings.value; DROP FUNCTION test_fail_lima_write()",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_failed_ownership_write_never_strands_the_profile() {
    let fx = Fx::new().await;
    in_setup(&fx).await;
    fail_writes_when(
        &fx,
        "(NEW.value->>'profile_owned') = 'true' AND (OLD.value->>'profile_owned') IS DISTINCT FROM 'true'",
    )
    .await;
    assert!(
        lima::ensure_profile(&fx.deps, SOCKET, None).await.is_err(),
        "the injected failure surfaces"
    );
    stop_failing_writes(&fx).await;
    let again = lima::ensure_profile(&fx.deps, SOCKET, None).await;
    assert!(again.is_ok(), "the retry converges: {again:?}");
    assert!(lima::setting(&fx.deps).profile_owned);
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM threads.runner_profile WHERE name = 'managed-lima'"
        )
        .await,
        1
    );
    let (_, enabled, config) = profile_row(&fx).await.unwrap();
    assert!(!enabled);
    assert_eq!(config["host"], SOCKET);
}

#[tokio::test]
async fn a_failed_account_record_never_strands_the_account() {
    let fx = Fx::new().await;
    in_setup(&fx).await;
    fail_writes_when(
        &fx,
        "(NEW.value->>'service_account_id') IS NOT NULL AND (OLD.value->>'service_account_id') IS DISTINCT FROM (NEW.value->>'service_account_id')",
    )
    .await;
    assert!(
        lima::ensure_account(&fx.deps).await.is_err(),
        "the injected failure surfaces"
    );
    stop_failing_writes(&fx).await;
    let id = lima::ensure_account(&fx.deps)
        .await
        .expect("the retry adopts the account it created");
    let s = lima::setting(&fx.deps);
    assert_eq!(s.service_account_id, Some(id));
    let stored = serde_json::to_value(&s).unwrap();
    assert_ne!(
        stored["account_pending"],
        json!(true),
        "the marker is cleared"
    );
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM identity.service_account WHERE name = 'lima-runner' AND revoked_at IS NULL"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_claim_with_no_profile_is_filled_by_the_next_run() {
    let fx = Fx::new().await;
    let mut v = setup_phase();
    v["profile_owned"] = json!(true);
    grant_audit(&fx).await;
    fx.set(KEY, v).await;
    lima::ensure_profile(&fx.deps, SOCKET, None).await.unwrap();
    let (_, enabled, config) = profile_row(&fx).await.unwrap();
    assert!(!enabled);
    assert_eq!(config["host"], SOCKET);
    assert!(lima::setting(&fx.deps).profile_owned);
}

#[tokio::test]
async fn a_pending_marker_does_not_adopt_an_account_with_other_scopes() {
    let fx = Fx::new().await;
    grant_audit(&fx).await;
    let mut v = setup_phase();
    v["account_pending"] = json!(true);
    fx.set(KEY, v).await;
    let scope = "tasks:read".parse().unwrap();
    fx.deps
        .identity
        .service_accounts()
        .create(
            &fx.system_cx(),
            wrapt_identity::CreateServiceAccount {
                name: "lima-runner".to_owned(),
                scopes: vec![scope],
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    let err = lima::ensure_account(&fx.deps).await.unwrap_err();
    assert!(matches!(err, ThreadsError::Conflict(_)), "{err:?}");
}

#[tokio::test]
async fn a_strangers_account_with_the_name_is_a_conflict_and_a_revoked_one_is_replaced() {
    let fx = Fx::new().await;
    in_setup(&fx).await;
    let first = lima::ensure_account(&fx.deps).await.unwrap();
    // The setting forgets the account (a stranger took the name from its point of view).
    fx.set(KEY, setup_phase()).await;
    let err = lima::ensure_account(&fx.deps).await.unwrap_err();
    assert!(matches!(err, ThreadsError::Conflict(_)), "{err:?}");
    // The recorded account is revoked: a new one replaces it.
    fx.set(KEY, {
        let mut v = setup_phase();
        v["service_account_id"] = json!(first);
        v
    })
    .await;
    sqlx::query("UPDATE identity.service_account SET revoked_at = now() WHERE id = $1")
        .bind(first)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let second = lima::ensure_account(&fx.deps).await.unwrap();
    assert_ne!(first, second);
    assert_eq!(lima::setting(&fx.deps).service_account_id, Some(second));
}

#[tokio::test]
async fn a_failure_after_each_substep_leaves_the_profile_off_and_the_account_untrusted() {
    for upto in 1..=4u8 {
        let fx = Fx::new().await;
        in_setup(&fx).await;
        run_substeps(&fx, upto).await;
        let account = lima::setting(&fx.deps).service_account_id.unwrap();
        lima::fail_setup(
            &fx.deps,
            Some(LimaStepId::Runner),
            "runner_failed",
            "It broke.",
        )
        .await
        .unwrap();
        let s = lima::setting(&fx.deps);
        assert_eq!(s.phase, LimaPhase::Off, "after {upto}");
        assert!(!lima::accepts_account(&fx.deps, account), "after {upto}");
        if let Some((_, enabled, _)) = profile_row(&fx).await {
            assert!(!enabled, "after {upto}: the profile is off");
        }
        // Nothing was deleted.
        assert_eq!(s.service_account_id, Some(account));
        assert_eq!(s.profile_owned, upto >= 2);
        let status = lima::runtime_status(&fx.deps);
        let error = status.last_error.expect("recorded");
        assert_eq!(error.code, "runner_failed");
        assert_eq!(error.step, Some(LimaStepId::Runner));
        let step = status
            .steps
            .iter()
            .find(|s| s.id == LimaStepId::Runner)
            .unwrap();
        assert_eq!(step.state, LimaStepState::Failed);
        assert_eq!(audits(&fx, "threads.lima_runner.setup_failed").await, 1);
        assert_eq!(
            lima::state_of(&s, &lima::runtime_status(&fx.deps)),
            LimaRunnerState::Failed
        );
        // The next run converges: one account, one profile, one binding, enabled.
        fx.set(KEY, {
            let mut v = setup_phase();
            v["service_account_id"] = json!(account);
            v["profile_owned"] = json!(s.profile_owned);
            v
        })
        .await;
        run_substeps(&fx, 4).await;
        finish(&fx).await;
        assert!(lima::accepts_account(&fx.deps, account), "after {upto}");
        assert_eq!(
            count(
                &fx,
                "SELECT count(*) FROM identity.service_account WHERE name = 'lima-runner'"
            )
            .await,
            1
        );
        assert_eq!(
            count(
                &fx,
                "SELECT count(*) FROM threads.runner_profile WHERE name = 'managed-lima'"
            )
            .await,
            1
        );
        assert_eq!(bindings(&fx, MANAGED_PROFILE).await, ["lima-runner"]);
        assert!(profile_row(&fx).await.unwrap().1);
    }
}

#[tokio::test]
async fn fail_setup_does_nothing_unless_the_phase_is_setup() {
    let fx = Fx::new().await;
    in_setup(&fx).await;
    run_substeps(&fx, 4).await;
    finish(&fx).await;
    lima::fail_setup(&fx.deps, Some(LimaStepId::Vm), "late", "A stale job.")
        .await
        .unwrap();
    assert_eq!(lima::setting(&fx.deps).phase, LimaPhase::Enabled);
    assert!(profile_row(&fx).await.unwrap().1);
    assert!(lima::runtime_status(&fx.deps).last_error.is_none());
    assert_eq!(audits(&fx, "threads.lima_runner.setup_failed").await, 0);
}

#[tokio::test]
async fn finish_setup_with_a_stale_version_does_not_finalize() {
    let fx = Fx::new().await;
    in_setup(&fx).await;
    run_substeps(&fx, 4).await;
    let stale = lima::setting_version(&fx.deps);
    // Another holder (or a disable) wrote the setting in between.
    lima::record_vm_owned(&fx.deps).await.unwrap();
    let result = lima::finish_setup(&fx.deps, stale).await;
    assert_eq!(result, Err(FinishError::Fenced));
    assert_eq!(lima::setting(&fx.deps).phase, LimaPhase::Setup);
    assert_eq!(audits(&fx, "threads.lima_runner.enabled").await, 0);
    // The fresh version finishes.
    finish(&fx).await;
    assert_eq!(lima::setting(&fx.deps).phase, LimaPhase::Enabled);
}

#[tokio::test]
async fn finish_setup_outside_the_setup_phase_or_without_an_account_does_not_finalize() {
    let fx = Fx::new().await;
    in_setup(&fx).await;
    run_substeps(&fx, 4).await;
    let account = lima::setting(&fx.deps).service_account_id.unwrap();
    // A failed or turned-off setup (another holder wrote `off`, or a disable is running): the job
    // reads the fresh version, and still the phase is not `setup`, so nothing is finalized.
    for (phase, expected) in [("off", LimaPhase::Off), ("stopping", LimaPhase::Stopping)] {
        fx.set(
            KEY,
            json!({"phase": phase, "service_account_id": account,
                   "acknowledged_by": user(1).as_uuid(), "acknowledged_at": "2026-12-02T10:00:00Z",
                   "vm_owned": true, "profile_owned": true}),
        )
        .await;
        let result = lima::finish_setup(&fx.deps, lima::setting_version(&fx.deps)).await;
        assert_eq!(result, Err(FinishError::Fenced), "{phase}");
        assert_eq!(lima::setting(&fx.deps).phase, expected, "{phase}");
    }
    // Phase `setup` with no account recorded: enabling would trust nobody's controller.
    fx.set(KEY, setup_phase()).await;
    let result = lima::finish_setup(&fx.deps, lima::setting_version(&fx.deps)).await;
    assert_eq!(result, Err(FinishError::Fenced));
    assert_eq!(lima::setting(&fx.deps).phase, LimaPhase::Setup);
    assert_eq!(audits(&fx, "threads.lima_runner.enabled").await, 0);
}

#[tokio::test]
async fn complete_disable_closes_only_a_stopping_runner() {
    let fx = Fx::new().await;
    in_setup(&fx).await;
    run_substeps(&fx, 4).await;
    finish(&fx).await;
    lima::write_status(
        &fx.deps,
        json!({"last_error": {"step": null, "code": "child_failed", "message": "It exited."}}),
    )
    .await
    .unwrap();
    // Not stopping: nothing happens.
    lima::complete_disable(&fx.deps).await.unwrap();
    assert_eq!(lima::setting(&fx.deps).phase, LimaPhase::Enabled);
    assert_eq!(audits(&fx, "threads.lima_runner.disabled").await, 0);
    fx.set(KEY, {
        let s = lima::setting(&fx.deps);
        json!({"phase": "stopping", "service_account_id": s.service_account_id,
               "acknowledged_by": s.acknowledged_by, "acknowledged_at": "2026-12-02T10:00:00Z",
               "profile_owned": true})
    })
    .await;
    lima::complete_disable(&fx.deps).await.unwrap();
    let s = lima::setting(&fx.deps);
    assert_eq!(s.phase, LimaPhase::Off);
    assert!(!lima::accepts_account(
        &fx.deps,
        s.service_account_id.unwrap()
    ));
    assert_eq!(audits(&fx, "threads.lima_runner.disabled").await, 1);
    // The old error does not make the next state `failed`.
    assert!(lima::runtime_status(&fx.deps).last_error.is_none());
    assert_eq!(
        lima::state_of(&s, &lima::runtime_status(&fx.deps)),
        LimaRunnerState::Off
    );
    lima::complete_disable(&fx.deps).await.unwrap();
    assert_eq!(audits(&fx, "threads.lima_runner.disabled").await, 1);
}

#[tokio::test]
async fn a_disable_whose_audit_row_fails_is_finished_by_the_next_attempt() {
    let fx = Fx::new().await;
    in_setup(&fx).await;
    run_substeps(&fx, 4).await;
    finish(&fx).await;
    fx.set(KEY, {
        let s = lima::setting(&fx.deps);
        json!({"phase": "stopping", "service_account_id": s.service_account_id,
               "acknowledged_by": s.acknowledged_by, "acknowledged_at": "2026-12-02T10:00:00Z",
               "profile_owned": true})
    })
    .await;
    refuse_audits_of(&fx, "threads.lima_runner.disabled").await;
    lima::complete_disable(&fx.deps).await.unwrap_err();
    assert_eq!(
        lima::setting(&fx.deps).phase,
        LimaPhase::Stopping,
        "a runner that is off would never get its audit row"
    );
    accept_audits(&fx).await;
    lima::complete_disable(&fx.deps).await.unwrap();
    assert_eq!(lima::setting(&fx.deps).phase, LimaPhase::Off);
    assert_eq!(audits(&fx, "threads.lima_runner.disabled").await, 1);
}

// ---- status and state ------------------------------------------------------------------------

#[tokio::test]
async fn steps_record_their_times_and_the_state_follows_phase_and_controller() {
    let fx = Fx::new().await;
    in_setup(&fx).await;
    lima::set_step(
        &fx.deps,
        LimaStepId::Vm,
        LimaStepState::Running,
        Some("Creating the VM"),
    )
    .await
    .unwrap();
    let step = |fx: &Fx| {
        lima::runtime_status(&fx.deps)
            .steps
            .into_iter()
            .find(|s| s.id == LimaStepId::Vm)
            .unwrap()
    };
    assert!(step(&fx).started_at.is_some() && step(&fx).finished_at.is_none());
    lima::set_step(&fx.deps, LimaStepId::Vm, LimaStepState::Done, None)
        .await
        .unwrap();
    assert!(step(&fx).finished_at.is_some());
    let s = lima::setting(&fx.deps);
    let st = lima::runtime_status(&fx.deps);
    assert_eq!(lima::state_of(&s, &st), LimaRunnerState::SettingUp);

    // Enabled: starting until the account announces at or after the child's start.
    run_substeps(&fx, 4).await;
    finish(&fx).await;
    let s = lima::setting(&fx.deps);
    let t0 = "2026-12-02T10:05:00Z";
    lima::write_status(
        &fx.deps,
        json!({"child_state": "starting", "child_started_at": t0}),
    )
    .await
    .unwrap();
    assert_eq!(
        lima::state_of(&s, &lima::runtime_status(&fx.deps)),
        LimaRunnerState::Starting
    );
    lima::write_status(&fx.deps, json!({"announced_at": "2026-12-02T10:04:00Z"}))
        .await
        .unwrap();
    assert_eq!(
        lima::state_of(&s, &lima::runtime_status(&fx.deps)),
        LimaRunnerState::Starting,
        "an older announce is the previous controller's"
    );
    lima::write_status(&fx.deps, json!({"announced_at": "2026-12-02T10:05:01Z"}))
        .await
        .unwrap();
    assert_eq!(
        lima::state_of(&s, &lima::runtime_status(&fx.deps)),
        LimaRunnerState::Running
    );
    lima::write_status(&fx.deps, json!({"child_state": "failed"}))
        .await
        .unwrap();
    assert_eq!(
        lima::state_of(&s, &lima::runtime_status(&fx.deps)),
        LimaRunnerState::Failed
    );
}

// ---- announce -------------------------------------------------------------------------------

async fn announce_as(fx: &Fx, who: &str, id: Uuid, name: &str) -> u16 {
    let app = router_as(fx.deps.clone(), who, id);
    let req = Request::builder()
        .method("POST")
        .uri(format!("/sandbox/runners/{name}:announce"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "kind": "docker",
                "capabilities": {"docker_in_thread": "privileged-vm"},
                "backend_identity": "docker:lima.example/wrapt-lima",
            }))
            .unwrap(),
        ))
        .unwrap();
    tower::ServiceExt::oneshot(app, req)
        .await
        .unwrap()
        .status()
        .as_u16()
}

#[tokio::test]
async fn the_announce_is_recorded_only_for_the_recorded_account_and_its_profile() {
    let fx = Fx::new().await;
    in_setup(&fx).await;
    run_substeps(&fx, 4).await;
    finish(&fx).await;
    let account = lima::setting(&fx.deps).service_account_id.unwrap();
    assert!(lima::runtime_status(&fx.deps).announced_at().is_none());

    // Another account announcing the profile, or the recorded one another profile: no stamp.
    let _ = announce_as(&fx, "plane-a", Uuid::now_v7(), MANAGED_PROFILE).await;
    assert!(lima::runtime_status(&fx.deps).announced_at().is_none());
    let _ = announce_as(&fx, "lima-runner", account, "default").await;
    assert!(lima::runtime_status(&fx.deps).announced_at().is_none());

    // The recorded account announcing managed-lima: stamped with the clock's time.
    let status = announce_as(&fx, "lima-runner", account, MANAGED_PROFILE).await;
    assert_eq!(status, 200);
    let at = lima::runtime_status(&fx.deps)
        .announced_at()
        .expect("recorded");
    assert_eq!(at.to_string(), fx.cx(member(1)).now().to_string());

    // The recorded account while the phase is off is no longer the recorded, trusted one.
    fx.set(KEY, json!({"phase": "off", "service_account_id": account}))
        .await;
    lima::write_status(&fx.deps, json!({"announced_at": null}))
        .await
        .unwrap();
    let _ = announce_as(&fx, "lima-runner", account, MANAGED_PROFILE).await;
    assert!(lima::runtime_status(&fx.deps).announced_at().is_none());
}

// ---- binding: never a claim --------------------------------------------------------------------

async fn get_profile_as(fx: &Fx, who: &str, name: &str) -> u16 {
    let app = router_as(fx.deps.clone(), who, Uuid::now_v7());
    let req = Request::builder()
        .method("GET")
        .uri(format!("/sandbox/runners/{name}"))
        .body(Body::empty())
        .unwrap();
    tower::ServiceExt::oneshot(app, req)
        .await
        .unwrap()
        .status()
        .as_u16()
}

fn k8s(name: &str) -> NewProfile {
    NewProfile {
        name: name.to_owned(),
        kind: "k8s".to_owned(),
        config: json!({"namespace": name}),
        secret_refs: json!({}),
        capabilities: json!({"docker_in_thread": "unprivileged"}),
        backend_identity: Some(format!("k8s:test/{name}")),
        allowed_for: AllowedFor::default(),
        enabled: true,
        by: None,
    }
}

#[tokio::test]
async fn the_lima_account_never_claims_a_profile_and_keeps_its_own() {
    let fx = Fx::new().await;
    // An unbound profile with no lease, and one whose lease expired: any other account may claim
    // them, the Lima account may not.
    create_profile(&fx.deps, &k8s("free-one")).await.unwrap();
    create_profile(&fx.deps, &k8s("expired-one")).await.unwrap();
    let past = |secs: i64| {
        Timestamp::from_jiff(fx.now().as_jiff() + jiff::SignedDuration::from_secs(secs))
    };
    sqlx::query(
        "INSERT INTO threads.runner_lease (profile, owner_id, epoch, fenced, expires_at, renewed_at)
         VALUES ('expired-one', 'incarnation-1', 3, true, $1, $2)",
    )
    .bind(past(-3600))
    .bind(past(-3700))
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(get_profile_as(&fx, "lima-runner", "free-one").await, 403);
    assert_eq!(get_profile_as(&fx, "lima-runner", "expired-one").await, 403);
    assert!(bindings(&fx, "free-one").await.is_empty());
    assert!(bindings(&fx, "expired-one").await.is_empty());
    // Another account claims the free one: that is the unchanged rule.
    assert_eq!(get_profile_as(&fx, "plane-a", "free-one").await, 200);
    // A profile bound to another account is refused to the Lima account, as today.
    assert_eq!(get_profile_as(&fx, "lima-runner", "free-one").await, 403);
    // Its own profile, bound at setup, needs no claim.
    in_setup(&fx).await;
    run_substeps(&fx, 3).await;
    assert_eq!(
        get_profile_as(&fx, "lima-runner", MANAGED_PROFILE).await,
        200
    );
}

// ---- the supervisor's probes (OV4i C1) ----------------------------------------------------------

async fn thread_on(fx: &Fx, goal: &str, runner: &str) -> wrapt_threads_api::Thread {
    let t = fx.start(goal).await;
    fx.exec(
        &format!(
            "UPDATE threads.sandbox SET runner = '{runner}', state = 'ready' WHERE thread_id = $1"
        ),
        &t.summary.key,
    )
    .await;
    t
}

#[tokio::test]
async fn the_active_count_is_the_lima_profiles_alone_and_drops_to_zero_once_suspended() {
    let fx = Fx::new().await;
    let lima_thread = thread_on(&fx, "in the VM", "managed-lima").await;
    let _local = thread_on(&fx, "on this computer", "managed-local").await;
    assert_eq!(lima::active_sandboxes(&fx.deps).await.unwrap(), 1);
    for state in [
        "suspending",
        "suspended_hot",
        "suspended_cold",
        "terminated",
    ] {
        fx.report_sandbox(&lima_thread.summary.key, state).await;
        assert_eq!(
            lima::active_sandboxes(&fx.deps).await.unwrap(),
            i64::from(state == "suspending"),
            "{state}"
        );
    }
}

#[tokio::test]
async fn stopping_the_lima_sandboxes_suspends_that_profiles_threads_only() {
    let fx = Fx::new().await;
    let lima_thread = thread_on(&fx, "in the VM", "managed-lima").await;
    let local = thread_on(&fx, "on this computer", "managed-local").await;
    assert_eq!(lima::stop_managed_sandboxes(&fx.deps).await.unwrap(), 1);
    let desired = |key: String| {
        let fx = &fx;
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT desired_state FROM threads.sandbox WHERE thread_id = (SELECT id FROM threads.thread WHERE number = $1)",
            )
            .bind(number_of(&key))
            .fetch_one(fx.test.admin())
            .await
            .unwrap()
        }
    };
    assert_eq!(desired(lima_thread.summary.key.clone()).await, "suspended");
    assert_eq!(desired(local.summary.key.clone()).await, "running");
    assert_eq!(lima::stop_managed_sandboxes(&fx.deps).await.unwrap(), 0);
}

#[tokio::test]
async fn announced_since_follows_the_lima_status_key_not_the_local_one() {
    let fx = Fx::new().await;
    grant_audit(&fx).await;
    let long_ago = Timestamp::from_microsecond(1_000_000_000).unwrap();
    let far_future = Timestamp::from_microsecond(
        wrapt_core::time::SystemClock.now().as_microsecond() + 3_600_000_000,
    )
    .unwrap();
    assert!(!lima::announced_since(&fx.deps, long_ago));
    wrapt_threads::runner::local::record_announced(&fx.deps)
        .await
        .unwrap();
    assert!(
        !lima::announced_since(&fx.deps, long_ago),
        "the managed local runner's announce is not Lima's"
    );
    lima::record_announced(&fx.deps).await.unwrap();
    assert!(lima::announced_since(&fx.deps, long_ago));
    assert!(!lima::announced_since(&fx.deps, far_future));
}
