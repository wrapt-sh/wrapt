//! The managed local runner's guarded setting and the live gate it opens (OV2, ADR-0123
//! section 3).
//!
//! `threads.local_runner` records that an administrator switched the managed local runner on:
//! who, when, and which service account the supervisor issues tokens for. It is **guarded**, like
//! `projects.isolation`: the generic admin settings calls refuse it (no patch, no reset), and only
//! this module writes it, through [`Settings::write_guarded_checked`] with the key's
//! [`GuardedWrite`] token. The actor and the time of the acknowledgement come from the caller's
//! session and the clock; no request field names them.
//!
//! The setting has a phase: `enabled`, then `stopping` (a disable was requested; the lock
//! holder's supervisor stops the sandboxes, drains, stops the controller, revokes the account's
//! tokens), then off. The managed account stays trusted and the gate stays open while it is
//! `enabled` or `stopping`, so a disable asked from any process never cuts the controller off
//! before the holder is done.
//!
//! The runtime status (`threads.local_runner_status`) is a second guarded key: the holder writes
//! the state, the start of the child and the last error; the announce handler writes
//! `announced_at`. Every process reads it, so a process that does not hold the lock reports the
//! real state.
//!
//! The setting also opens the gate that `[runners.host] enabled` otherwise holds alone:
//! [`host_allowed`] is "the file enables the host runner, or the setting is on and the profile is
//! the managed one". With the setting off it is exactly the file.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_authz::{AuthzError, Reason, require_admin, require_step_up};
use wrapt_core::Ctx;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_core::time::Timestamp;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_settings::{GuardedWrite, SettingKey, SettingPatch, SettingValue, SettingsError};
use wrapt_threads_api::{
    AllowedFor, LocalRunnerAdminView, LocalRunnerRefusal, LocalRunnerState, LocalRunnerStatus,
    ThreadsError, ToolchainFacts,
};

use super::{NewProfile, create_profile, set_profile_enabled};
use crate::ThreadsDeps;
use crate::service::{Failure, Service, denied, is_agent};

/// The name of the managed profile (ADR-0123 section 3).
pub const MANAGED_PROFILE: &str = "managed-local";

/// The `threads.local_runner` key.
/// Whether a profile is the managed local runner: the managed name, kind `host`, and a local
/// runner setting that records its service account. A profile that merely carries the name is
/// an ordinary one.
#[must_use]
pub fn is_managed_local(deps: &crate::ThreadsDeps, name: &str, kind: &str) -> bool {
    name == MANAGED_PROFILE
        && kind == "host"
        && deps
            .settings
            .get(&LOCAL_RUNNER)
            .service_account_id
            .is_some()
}

pub const LOCAL_RUNNER: SettingKey<LocalRunnerSetting> =
    SettingKey::new("threads.local_runner", LocalRunnerSetting::default);

/// The value of `threads.local_runner`. Default: off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LocalRunnerSetting {
    /// Whether the managed local runner is switched on.
    #[serde(default)]
    pub enabled: bool,
    /// A disable was requested and the lock holder has not finished it: the account stays
    /// trusted and the gate stays open until the holder writes `enabled: false`.
    #[serde(default)]
    pub stopping: bool,
    /// The managed profile's name; always [`MANAGED_PROFILE`].
    #[serde(default = "managed_profile")]
    pub profile: String,
    /// The service account the supervisor issues control-plane tokens for. Recorded at the first
    /// enable and kept across disables, so the account is reused and never matched by name.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub service_account_id: Option<Uuid>,
    /// The administrator who acknowledged the enable (from the session, never from the request).
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub acknowledged_by: Option<Uuid>,
    /// When, as RFC 3339 (from the clock, never from the request).
    #[serde(default)]
    pub acknowledged_at: Option<String>,
    /// The service account of the console gateway the supervisor runs beside the controller
    /// (ADR-0117, LC1). Recorded by the lock holder at the first start with a console, kept
    /// across disables; never matched by name. A gateway account only while the runner is on.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub console_account_id: Option<Uuid>,
}

fn managed_profile() -> String {
    MANAGED_PROFILE.to_owned()
}

impl Default for LocalRunnerSetting {
    fn default() -> Self {
        Self {
            enabled: false,
            stopping: false,
            profile: managed_profile(),
            service_account_id: None,
            acknowledged_by: None,
            acknowledged_at: None,
            console_account_id: None,
        }
    }
}

impl LocalRunnerSetting {
    /// When the enable was acknowledged, or `None` before the first enable.
    #[must_use]
    pub fn acknowledged_at(&self) -> Option<Timestamp> {
        self.acknowledged_at.as_deref()?.parse().ok()
    }
}

impl SettingValue for LocalRunnerSetting {
    fn check(&self) -> Result<(), Vec<wrapt_core::FieldError>> {
        let bad = |pointer: &str, message: &str| {
            Err(vec![wrapt_core::FieldError::new(
                pointer,
                "invalid_value",
                message,
            )])
        };
        if self.profile != MANAGED_PROFILE {
            return bad(
                "/value/profile",
                "The managed profile is named managed-local.",
            );
        }
        if self.stopping && !self.enabled {
            return bad(
                "/value/stopping",
                "Only an enabled local runner can be stopping.",
            );
        }
        if self.enabled
            && (self.service_account_id.is_none()
                || self.acknowledged_by.is_none()
                || self.acknowledged_at().is_none())
        {
            return bad(
                "/value/enabled",
                "An enabled local runner records its service account and its acknowledgement.",
            );
        }
        Ok(())
    }
}

/// Registers the key: guarded and admin only.
#[must_use]
pub fn spec() -> wrapt_settings::SettingSpec {
    LOCAL_RUNNER
        .spec()
        .admin_only(true)
        .guarded()
        .description(
            "Whether the managed local runner is on, who acknowledged it and its service account; \
             written only by the local runner's own enable and disable",
        )
        .build()
}

fn token() -> Result<GuardedWrite, SettingsError> {
    GuardedWrite::for_key(LOCAL_RUNNER.name()).ok_or(SettingsError::NotFound)
}

fn status_token() -> Result<GuardedWrite, SettingsError> {
    GuardedWrite::for_key(LOCAL_RUNNER_STATUS.name()).ok_or(SettingsError::NotFound)
}

/// The `threads.local_runner_status` key.
pub const LOCAL_RUNNER_STATUS: SettingKey<LocalRunnerStatusSetting> = SettingKey::new(
    "threads.local_runner_status",
    LocalRunnerStatusSetting::default,
);

/// The managed local runner's runtime status, written by the lock holder's supervisor (`state`,
/// `child_started_at`, `last_error`) and by the announce handler (`announced_at`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LocalRunnerStatusSetting {
    /// Where the runner is in its life, as the holder last wrote it.
    #[serde(default)]
    #[schemars(with = "String")]
    pub state: LocalRunnerState,
    /// When the current controller process was started, as RFC 3339.
    #[serde(default)]
    pub child_started_at: Option<String>,
    /// When the managed account last announced the managed profile, as RFC 3339.
    #[serde(default)]
    pub announced_at: Option<String>,
    /// The last error line; never a secret.
    #[serde(default)]
    pub last_error: Option<String>,
}

impl SettingValue for LocalRunnerStatusSetting {
    fn check(&self) -> Result<(), Vec<wrapt_core::FieldError>> {
        for (pointer, value) in [
            ("/value/child_started_at", &self.child_started_at),
            ("/value/announced_at", &self.announced_at),
        ] {
            if value
                .as_deref()
                .is_some_and(|v| v.parse::<Timestamp>().is_err())
            {
                return Err(vec![wrapt_core::FieldError::new(
                    pointer,
                    "invalid_value",
                    "Use an RFC 3339 time.",
                )]);
            }
        }
        Ok(())
    }
}

impl LocalRunnerStatusSetting {
    /// When the current controller was started.
    #[must_use]
    pub fn child_started_at(&self) -> Option<Timestamp> {
        self.child_started_at.as_deref()?.parse().ok()
    }

    /// When the managed account last announced.
    #[must_use]
    pub fn announced_at(&self) -> Option<Timestamp> {
        self.announced_at.as_deref()?.parse().ok()
    }
}

/// Registers the status key: guarded and admin only.
#[must_use]
pub fn status_spec() -> wrapt_settings::SettingSpec {
    LOCAL_RUNNER_STATUS
        .spec()
        .admin_only(true)
        .guarded()
        .description(
            "The managed local runner's runtime status (state, controller start, last announce, \
             last error); written only by the local runner's supervisor and announce handler",
        )
        .build()
}

/// A person with a browser session acts, never the system or a token.
fn require_human(cx: &Ctx) -> Result<(), SettingsError> {
    let p = cx.principal();
    if p.is_system() || p.kind != PrincipalKind::Session {
        return Err(SettingsError::Authz(AuthzError::Forbidden(Reason::Role)));
    }
    Ok(())
}

/// Records the enable: `enabled`, the service account, and the acknowledgement by the session's
/// user at the clock's time. Enabling again for the same account changes nothing (so the
/// acknowledgement keeps its first time). The settings service checks that the caller is an admin
/// with a recent sign-in.
///
/// # Errors
/// [`SettingsError`]: `Authz` (not a human admin session, or no step-up), `Validation`,
/// `VersionConflict`, database or audit failures.
pub async fn record_enabled(
    deps: &ThreadsDeps,
    cx: &Ctx,
    service_account_id: Uuid,
) -> Result<LocalRunnerSetting, SettingsError> {
    require_human(cx)?;
    let current = deps.settings.get(&LOCAL_RUNNER);
    if current.enabled && current.service_account_id == Some(service_account_id) {
        return Ok(current);
    }
    let patch = json!({
        "enabled": true,
        "profile": MANAGED_PROFILE,
        "service_account_id": service_account_id,
        "acknowledged_by": cx.principal().user_id.as_uuid(),
        "acknowledged_at": cx.now().to_string(),
    });
    deps.settings
        .write_guarded_checked(cx, token()?, patch, None)
        .await?;
    Ok(deps.settings.get(&LOCAL_RUNNER))
}

/// Records the disable. The account and the earlier acknowledgement stay on record.
///
/// # Errors
/// As [`record_enabled`].
pub async fn record_disabled(
    deps: &ThreadsDeps,
    cx: &Ctx,
) -> Result<LocalRunnerSetting, SettingsError> {
    require_human(cx)?;
    if !deps.settings.get(&LOCAL_RUNNER).enabled {
        return Ok(deps.settings.get(&LOCAL_RUNNER));
    }
    deps.settings
        .write_guarded_checked(
            cx,
            token()?,
            json!({"enabled": false, "stopping": false}),
            None,
        )
        .await?;
    Ok(deps.settings.get(&LOCAL_RUNNER))
}

/// Records that a disable was requested: the phase becomes `stopping`. The account stays
/// trusted and the gate stays open until the lock holder's supervisor has finished and calls
/// [`finish_disable`]. Requesting again, or when the runner is off, changes nothing.
///
/// # Errors
/// As [`record_enabled`].
pub async fn request_disable(
    deps: &ThreadsDeps,
    cx: &Ctx,
) -> Result<LocalRunnerSetting, SettingsError> {
    require_human(cx)?;
    let current = deps.settings.get(&LOCAL_RUNNER);
    if !current.enabled || current.stopping {
        return Ok(current);
    }
    deps.settings
        .write_guarded_checked(cx, token()?, json!({"stopping": true}), None)
        .await?;
    Ok(deps.settings.get(&LOCAL_RUNNER))
}

/// The supervisor's context: the system, never a person.
fn system_cx(deps: &ThreadsDeps) -> Ctx {
    Ctx::system("threads.local_runner", deps.clock.clone())
}

/// The lock holder's last step of a disable: the setting goes off. Only a `stopping` record is
/// turned off (an enable that raced in is left alone). The account and the acknowledgement stay
/// on record.
///
/// # Errors
/// [`SettingsError`]: database or validation failures.
pub async fn finish_disable(deps: &ThreadsDeps) -> Result<LocalRunnerSetting, SettingsError> {
    let current = deps.settings.get(&LOCAL_RUNNER);
    if !current.enabled || !current.stopping {
        return Ok(current);
    }
    deps.settings
        .write_guarded_checked(
            &system_cx(deps),
            token()?,
            json!({"enabled": false, "stopping": false}),
            None,
        )
        .await?;
    Ok(deps.settings.get(&LOCAL_RUNNER))
}

/// The supervisor's whole closing of a disable: the `threads.local_runner.disabled` audit row,
/// then the setting off. Does nothing when no disable is in progress. The setting is last,
/// because nothing comes back to a runner that is off: after a failure or a crash in between,
/// the supervisor runs both again.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the setting or the audit row cannot be written.
pub async fn complete_disable(deps: &ThreadsDeps) -> Result<(), ThreadsError> {
    if !is_stopping(deps) {
        return Ok(());
    }
    Service::new(deps.clone())
        .audit_local(
            &system_cx(deps),
            "threads.local_runner.disabled",
            json!({"profile": MANAGED_PROFILE}),
        )
        .await?;
    finish_disable(deps)
        .await
        .map(drop)
        .map_err(|e| settings_failure(&e))
}

/// Whether a disable was requested and is not finished yet.
#[must_use]
pub fn is_stopping(deps: &ThreadsDeps) -> bool {
    let s = deps.settings.get(&LOCAL_RUNNER);
    s.enabled && s.stopping
}

/// Writes part of the runtime status (an RFC 7396 merge patch of
/// `{state, child_started_at, announced_at, last_error}`). The supervisor writes everything but
/// `announced_at`; [`record_announced`] writes that.
///
/// # Errors
/// [`SettingsError`]: database or validation failures.
pub async fn write_status(deps: &ThreadsDeps, cx: &Ctx, patch: Value) -> Result<(), SettingsError> {
    deps.settings
        .write_guarded_checked(cx, status_token()?, patch, None)
        .await?;
    Ok(())
}

/// The managed account announced the managed profile just now.
///
/// # Errors
/// [`SettingsError`]: database or validation failures.
pub async fn record_announced(deps: &ThreadsDeps) -> Result<(), SettingsError> {
    let cx = system_cx(deps);
    write_status(deps, &cx, json!({"announced_at": cx.now().to_string()})).await
}

/// The runtime status as stored (a live read of the cache).
#[must_use]
pub fn runtime_status(deps: &ThreadsDeps) -> LocalRunnerStatusSetting {
    deps.settings.get(&LOCAL_RUNNER_STATUS)
}

/// The state every process reports: what the holder wrote, except that the runner is `off`
/// while the setting is off and `stopping` from the moment a disable was requested.
#[must_use]
pub fn status_view(deps: &ThreadsDeps) -> LocalRunnerStatus {
    let setting = deps.settings.get(&LOCAL_RUNNER);
    let stored = runtime_status(deps);
    let state = if !setting.enabled {
        LocalRunnerState::Off
    } else if setting.stopping {
        LocalRunnerState::Stopping
    } else {
        stored.state
    };
    LocalRunnerStatus {
        state,
        last_error: if setting.enabled {
            stored.last_error
        } else {
            None
        },
    }
}

/// Whether the managed local runner is switched on right now (a live read of the setting).
#[must_use]
pub fn is_on(deps: &ThreadsDeps) -> bool {
    deps.settings.get(&LOCAL_RUNNER).enabled
}

/// The live gate for a `host` profile named `profile`: the server's configuration file enables
/// the host runner, or the guarded setting is on and `profile` is the managed one. A file that
/// says no and a setting that says off refuse, exactly as before the setting existed.
#[must_use]
pub fn host_allowed(deps: &ThreadsDeps, profile: &str) -> bool {
    deps.host_runner_enabled || (profile == MANAGED_PROFILE && is_on(deps))
}

/// Whether `service_account_id` is the managed runner's account while the setting is on.
#[must_use]
pub fn accepts_account(deps: &ThreadsDeps, service_account_id: Uuid) -> bool {
    let s = deps.settings.get(&LOCAL_RUNNER);
    s.enabled && s.service_account_id == Some(service_account_id)
}

/// The name of the managed console gateway's service account (LC1). Never matched: the setting
/// records the id.
pub const CONSOLE_ACCOUNT_NAME: &str = "local-console";

/// Whether `account` is the managed console gateway's account while the runner is on (stopping
/// included, so the drain can still reach consoles) (ADR-0117, LC1).
#[must_use]
pub fn accepts_console_account(deps: &ThreadsDeps, account: Uuid) -> bool {
    let s = deps.settings.get(&LOCAL_RUNNER);
    s.enabled && s.console_account_id == Some(account)
}

/// The managed console gateway's service account (LC1): the recorded one while it still
/// exists, otherwise a new `local-console` account with `sandbox:admin`, recorded in the guarded
/// setting by the system (the supervisor that holds the lock calls this). The account's first
/// token is dropped: the supervisor issues its own at each gateway start.
///
/// # Errors
/// [`ThreadsError::Conflict`] while the runner is off or stopping; [`ThreadsError::Unavailable`]
/// when the account or the setting cannot be read or written.
pub async fn ensure_console_account(deps: &ThreadsDeps) -> Result<Uuid, ThreadsError> {
    let current = deps.settings.get(&LOCAL_RUNNER);
    if !current.enabled || current.stopping {
        return Err(ThreadsError::Conflict(
            "The local runner is not on.".to_owned(),
        ));
    }
    let system = crate::sandbox::system(deps);
    let accounts = deps.identity.service_accounts();
    let live = accounts
        .list(&system)
        .await
        .map_err(crate::service::unavailable)?;
    if let Some(id) = current.console_account_id
        && live.iter().any(|a| a.id == id)
    {
        return Ok(id);
    }
    // Names are unique among live accounts: a stranger with the name blocks a new one, and is
    // never adopted.
    if live.iter().any(|a| a.name == CONSOLE_ACCOUNT_NAME) {
        return Err(ThreadsError::Conflict(format!(
            "A service account named {CONSOLE_ACCOUNT_NAME} exists that the local runner did not \
             create; revoke it to get the console."
        )));
    }
    let scope = "sandbox:admin"
        .parse()
        .map_err(crate::service::unavailable)?;
    let created = accounts
        .create(
            &system,
            wrapt_identity::CreateServiceAccount {
                name: CONSOLE_ACCOUNT_NAME.to_owned(),
                scopes: vec![scope],
                expires_in_days: None,
            },
        )
        .await
        .map_err(crate::service::unavailable)?;
    let recorded = match token() {
        Ok(token) => deps
            .settings
            .write_guarded_checked(
                &system_cx(deps),
                token,
                json!({"console_account_id": created.id}),
                None,
            )
            .await
            .map(|_| ()),
        Err(e) => Err(e),
    };
    if let Err(e) = recorded {
        // An account nobody recorded would block every later attempt by its name.
        if accounts.revoke(&system, created.id).await.is_err() {
            tracing::warn!(account = %created.id, "the unrecorded console account could not be revoked");
        }
        return Err(settings_failure(&e));
    }
    Ok(created.id)
}

// ---- The enable rules, the flows and the answer (OV2 F2, F3, F4) --------------------------------

/// How many sandboxes of the managed profile still hold a process on the host: every state but
/// `terminated`, `failed`, `pending` (no report yet), `suspended_hot` (stopped, only the
/// directory is kept) and `suspended_cold` (the snapshot is elsewhere). The supervisor waits for zero before it stops the controller (OV2 G5).
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the count cannot be read.
pub async fn active_sandboxes(deps: &ThreadsDeps) -> Result<i64, ThreadsError> {
    active_sandboxes_on(deps, MANAGED_PROFILE).await
}

/// [`active_sandboxes`] for any managed profile (the Lima runner uses it for `managed-lima`).
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the count cannot be read.
pub(super) async fn active_sandboxes_on(
    deps: &ThreadsDeps,
    profile: &'static str,
) -> Result<i64, ThreadsError> {
    let cx = crate::sandbox::system(deps);
    wrapt_db::retry_tx(
        &deps.db,
        crate::SCHEMA,
        &cx,
        &wrapt_db::RetryPolicy::default(),
        |tx| {
            Box::pin(async move {
                let n: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM threads.sandbox WHERE runner = $1
                     AND state NOT IN ('terminated', 'failed', 'pending', 'suspended_hot', 'suspended_cold')",
                )
                .bind(profile)
                .fetch_one(&mut **tx)
                .await?;
                Ok::<_, Failure>(n)
            })
        },
    )
    .await
    .map_err(crate::service::unavailable)
}

/// Whether the managed account announced the managed profile at or after `since` (the start of
/// the current controller): the announce handler records the time in the status key, so an
/// older stamp is the previous controller's and an update of the profile by an administrator
/// counts for nothing.
#[must_use]
pub fn announced_since(deps: &ThreadsDeps, since: Timestamp) -> bool {
    runtime_status(deps)
        .announced_at()
        .is_some_and(|at| at >= since)
}

/// The incarnation id that holds the managed profile's lease (live or lapsed), when a lease
/// exists. The supervisor reads it to know whether a controller it started still holds the lease
/// (ADR-0117 §5, amendment 2026-12-10).
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the lease cannot be read.
pub async fn lease_holder(deps: &ThreadsDeps) -> Result<Option<String>, ThreadsError> {
    let cx = crate::sandbox::system(deps);
    wrapt_db::retry_tx(
        &deps.db,
        crate::SCHEMA,
        &cx,
        &wrapt_db::RetryPolicy::default(),
        |tx| Box::pin(async move { super::lease::holder(tx, MANAGED_PROFILE).await }),
    )
    .await
    .map_err(crate::service::unavailable)
}

/// Releases the managed profile's lease while the incarnation `owner` holds it, so the next
/// controller takes it over at once instead of after `expires_at + MAX_OPERATION` (ADR-0117 §5,
/// amendment 2026-12-10). Only the managed runner's supervisor calls it, in its own process and
/// while it holds the `local_runner` lock, once it has proved that `owner`'s process group has
/// ended: no call of that controller can still be in flight. It has no route. Whether the lease
/// was shortened (false when another owner, or nobody, holds it, or when it was released already
/// and not renewed since).
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the lease cannot be written.
pub async fn release_lease(deps: &ThreadsDeps, owner: &str) -> Result<bool, ThreadsError> {
    let cx = crate::sandbox::system(deps);
    let owner = owner.to_owned();
    wrapt_db::retry_tx(
        &deps.db,
        crate::SCHEMA,
        &cx,
        &wrapt_db::RetryPolicy::default(),
        |tx| {
            let (owner, now) = (owner.clone(), cx.now());
            Box::pin(async move { super::lease::release(tx, MANAGED_PROFILE, &owner, now).await })
        },
    )
    .await
    .map_err(crate::service::unavailable)
}

/// Asks Threads to stop every thread with a sandbox on the managed profile, through the same
/// stop transition the kill switch uses: the thread is suspended and the sandbox's desired state
/// becomes `suspended`, so the controller stops the workload. Returns how many threads changed.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the stop cannot be recorded.
pub async fn stop_managed_sandboxes(deps: &ThreadsDeps) -> Result<u32, ThreadsError> {
    stop_sandboxes_on(deps, MANAGED_PROFILE, "local_runner_stopped").await
}

/// [`stop_managed_sandboxes`] for any managed profile, with the reason the stop is recorded under.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the stop cannot be recorded.
pub(super) async fn stop_sandboxes_on(
    deps: &ThreadsDeps,
    profile: &'static str,
    reason: &'static str,
) -> Result<u32, ThreadsError> {
    let cx = system_cx(deps);
    let service = Service::new(deps.clone());
    let stopped = wrapt_db::retry_tx(
        &deps.db,
        crate::SCHEMA,
        &cx,
        &wrapt_db::RetryPolicy::default(),
        |tx| {
            let (service, cx) = (service.clone(), cx.clone());
            Box::pin(async move {
                crate::kill::stop_scope(
                    &service,
                    tx,
                    &cx,
                    &crate::kill::Scope::Runner(profile.to_owned()),
                    reason,
                )
                .await
            })
        },
    )
    .await
    .map_err(crate::service::unavailable)?;
    // The stop revoked the threads' grants; settle what that opened.
    let _ = crate::grants::settle(deps).await;
    Ok(stopped)
}

/// The name of the managed runner's service account. Never matched by name for trust: the setting
/// records its id; the name only detects a stranger who took it (`service_account_conflict`).
pub const ACCOUNT_NAME: &str = "local-runner";

/// Why an enable or a disable did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalFailure {
    /// The rules, the doctor or the seam refused, each with its stable code. Nothing was changed
    /// (or the change was undone).
    Refused(Vec<LocalRunnerRefusal>),
    /// Any other Threads outcome (not an administrator, no step-up, unavailable).
    Threads(ThreadsError),
}

impl From<ThreadsError> for LocalFailure {
    fn from(e: ThreadsError) -> Self {
        Self::Threads(e)
    }
}

fn refusal(code: &str, message: impl Into<String>) -> LocalRunnerRefusal {
    LocalRunnerRefusal {
        code: code.to_owned(),
        message: message.into(),
    }
}

fn settings_failure(e: &SettingsError) -> ThreadsError {
    match e {
        SettingsError::Authz(AuthzError::StepUpRequired) => ThreadsError::StepUpRequired,
        SettingsError::Authz(AuthzError::NotFound) => ThreadsError::NotFound,
        SettingsError::Authz(_) => ThreadsError::Forbidden,
        SettingsError::VersionConflict { .. } => {
            ThreadsError::Conflict("The local runner setting changed; try again.".to_owned())
        }
        _ => ThreadsError::Unavailable,
    }
}

/// Resolves `.` and `..` lexically, so `/a/b/../c` and `/a/c` compare equal.
fn lexical(path: &str) -> std::path::PathBuf {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for c in std::path::Path::new(path).components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Whether `root` is under, equal to, or contains any protected directory.
fn overlaps_protected(root: &str, protected: &[String]) -> bool {
    let root = lexical(root);
    protected.iter().map(|p| lexical(p)).any(|p| {
        // An empty path is not a directory (an unset one); only compare real ones.
        !p.as_os_str().is_empty() && (root.starts_with(&p) || p.starts_with(&root))
    })
}

/// Every enable rule of ADR-0123 section 3 that does not hold, then the real doctor's refusals.
/// `acknowledge` is `Some` for an enable and `None` for the `GET`, which does not ask for it.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the people, profiles or accounts cannot be read.
pub async fn check_rules(
    deps: &ThreadsDeps,
    acknowledge: Option<bool>,
) -> Result<Vec<LocalRunnerRefusal>, ThreadsError> {
    let mut out = Vec::new();
    if acknowledge == Some(false) {
        out.push(refusal(
            "acknowledgement_required",
            "Acknowledge that agents will run as the account this server runs as.",
        ));
    }
    if super::repo::human_members(deps).await? != 1 {
        out.push(refusal(
            "more_than_one_person",
            "Threads on this computer are for an instance with exactly one person.",
        ));
    }
    let facts = deps.local_runner.facts().await;
    if !facts.public_origin_loopback {
        out.push(refusal(
            "not_local_instance",
            "The configured public origin is not a loopback address, so this is not a local instance.",
        ));
    }
    if facts.is_root {
        out.push(refusal(
            "server_is_root",
            "The server runs as root; agents would too.",
        ));
    }
    if facts.in_container != Some(false) {
        out.push(refusal(
            "server_in_container",
            if facts.in_container.is_none() {
                "It cannot be told whether the server runs in a container, so it is treated as one."
            } else {
                "The server runs in a container, not natively on this computer."
            },
        ));
    }
    if !facts.tools_missing.is_empty() {
        out.push(refusal(
            "tools_missing",
            format!("Missing tools: {}.", facts.tools_missing.join(", ")),
        ));
    }
    match &facts.toolchain {
        ToolchainFacts::Verified { .. } => {}
        ToolchainFacts::Missing { detail } => out.push(refusal(
            "toolchain_missing",
            format!("No verified toolchain bundle: {detail}."),
        )),
        ToolchainFacts::Unavailable => out.push(refusal(
            "toolchain_missing",
            "The toolchain bundle cannot be checked by this server.",
        )),
    }
    let setting = deps.settings.get(&LOCAL_RUNNER);
    let owned = setting.service_account_id.is_some();
    if super::list_profiles(deps)
        .await?
        .iter()
        .any(|p| p.name == MANAGED_PROFILE && !(owned && p.kind == "host"))
    {
        out.push(refusal(
            "profile_name_taken",
            "A runner profile named managed-local already exists and is not the managed runner's.",
        ));
    }
    let accounts = deps
        .identity
        .service_accounts()
        .list(&crate::sandbox::system(deps))
        .await
        .map_err(crate::service::unavailable)?;
    if accounts
        .iter()
        .any(|a| a.name == ACCOUNT_NAME && Some(a.id) != setting.service_account_id)
    {
        out.push(refusal(
            "service_account_conflict",
            "A service account named local-runner already exists and is not the managed runner's.",
        ));
    }
    match &facts.run_root {
        Some(root) if overlaps_protected(root, &facts.protected_dirs) => out.push(refusal(
            "run_root_overlaps_protected",
            "The run root is under or contains the configuration, data or files directory.",
        )),
        Some(_) => {}
        None => out.push(refusal(
            "run_root_overlaps_protected",
            "The run root is not known, so it cannot be checked against the protected directories.",
        )),
    }
    match deps.local_runner.doctor().await {
        Ok(refusals) => out.extend(refusals),
        Err(e) => out.push(refusal(&e.code, e.message)),
    }
    Ok(out)
}

/// The answer of the three routes: the live rules and doctor, and the supervisor's state.
async fn view(
    deps: &ThreadsDeps,
    default_set: Option<bool>,
) -> Result<LocalRunnerAdminView, ThreadsError> {
    let reasons = check_rules(deps, None).await?;
    let setting = deps.settings.get(&LOCAL_RUNNER);
    // The runner reports its state from the shared status key; a requested disable is
    // `stopping` from the first moment, whichever process the holder is.
    let mut status = deps.local_runner.state();
    if setting.enabled && setting.stopping {
        status.state = LocalRunnerState::Stopping;
    }
    Ok(LocalRunnerAdminView {
        available: reasons.is_empty(),
        reasons,
        enabled: setting.enabled,
        state: status.state,
        last_error: status.last_error,
        profile: MANAGED_PROFILE.to_owned(),
        default_set,
    })
}

/// What the runner setup step shows while the managed profile is the instance default (G6): the
/// state of the managed runner. Only `running` is done; every other state is a todo that says
/// why.
#[must_use]
pub fn readiness(status: &LocalRunnerStatus) -> (bool, Option<String>) {
    match status.state {
        LocalRunnerState::Running => (true, None),
        LocalRunnerState::Starting => (
            false,
            Some("The local runner is starting; threads can start when it is running.".to_owned()),
        ),
        LocalRunnerState::Stopping => (
            false,
            Some("The local runner is stopping, so no thread can start.".to_owned()),
        ),
        LocalRunnerState::Failed => (
            false,
            Some(match &status.last_error {
                Some(e) => format!("The local runner failed: {e}"),
                None => "The local runner failed, so no thread can start.".to_owned(),
            }),
        ),
        LocalRunnerState::Off => (
            false,
            Some("The local runner is not running, so no thread can start.".to_owned()),
        ),
    }
}

impl Service {
    /// A human administrator; a member sees no such route (404), an agent is refused, and so is a
    /// token without the administrator scope. `act` adds the session and the recent sign-in that
    /// enable and disable need.
    pub(crate) fn local_admin(&self, cx: &Ctx, act: bool) -> Result<(), ThreadsError> {
        self.enabled(cx)?;
        if is_agent(cx) {
            return Err(ThreadsError::Forbidden);
        }
        let p = cx.principal();
        if p.role != Role::Admin {
            return Err(ThreadsError::NotFound);
        }
        // A scoped token needs the administrator scope, as on the other runner pages (ADR-0009).
        require_admin(p).map_err(denied)?;
        if act {
            if p.kind != PrincipalKind::Session {
                return Err(ThreadsError::Forbidden);
            }
            require_step_up(p, cx.now()).map_err(denied)?;
        }
        Ok(())
    }

    /// `GET /admin/local-runner`.
    ///
    /// # Errors
    /// Not an administrator (`NotFound` for a member), unavailable.
    pub async fn local_runner_get(&self, cx: &Ctx) -> Result<LocalRunnerAdminView, LocalFailure> {
        self.local_admin(cx, false)?;
        Ok(view(&self.deps, None).await?)
    }

    /// `POST /admin/local-runner:enable`: the rules and the doctor first, then, in order, the
    /// account (the setting records its id), the guarded setting (it opens the gate the profile
    /// needs), the profile, the default, the supervisor and the audit row. Enabling twice does
    /// nothing. A failure after the setting is written undoes it.
    ///
    /// # Errors
    /// [`LocalFailure::Refused`] with every reason; the other Threads outcomes.
    pub async fn local_runner_enable(
        &self,
        cx: &Ctx,
        acknowledge: bool,
    ) -> Result<LocalRunnerAdminView, LocalFailure> {
        self.local_admin(cx, true)?;
        let deps = &self.deps;
        if is_stopping(deps) {
            return Err(LocalFailure::Refused(vec![refusal(
                "local_runner_stopping",
                "The local runner is stopping; enable it again when it is off.",
            )]));
        }
        if deps.settings.get(&LOCAL_RUNNER).enabled {
            return Ok(view(deps, None).await?);
        }
        let reasons = check_rules(deps, Some(acknowledge)).await?;
        if !reasons.is_empty() {
            return Err(LocalFailure::Refused(reasons));
        }
        let (account, created) = self.ensure_account().await?;
        if let Err(e) = record_enabled(deps, cx, account).await {
            // The setting does not record the account: do not leave it to block the next enable.
            if created {
                let system = crate::sandbox::system(deps);
                let _ = deps
                    .identity
                    .service_accounts()
                    .revoke(&system, account)
                    .await;
            }
            return Err(LocalFailure::Threads(settings_failure(&e)));
        }
        let started = self.start_managed(cx).await;
        let default_set = match started {
            Ok(d) => d,
            Err(failure) => {
                // Undo: the profile off, the setting off. Best effort; the original failure wins.
                let _ = set_profile_enabled(deps, MANAGED_PROFILE, false, None).await;
                let _ = record_disabled(deps, cx).await;
                return Err(failure);
            }
        };
        self.audit_local(
            cx,
            "threads.local_runner.enabled",
            json!({"profile": MANAGED_PROFILE, "service_account_id": account,
                   "default_set": default_set}),
        )
        .await?;
        Ok(view(deps, Some(default_set)).await?)
    }

    /// `POST /admin/local-runner:disable`: the profile is marked disabled first, so no claim
    /// starts; then the setting goes into the `stopping` phase and a "disable requested" audit
    /// row is written. That is all this call does: the lock holder's supervisor stops the
    /// sandboxes, drains, stops the controller, revokes the account's tokens, and only then
    /// writes the setting off and the `threads.local_runner.disabled` audit row. The answer is
    /// `stopping` at once (the route answers 202). Disabling when it is already stopping asks
    /// nothing new; disabling when off does nothing.
    ///
    /// # Errors
    /// The Threads outcomes (not an administrator, no step-up, unavailable).
    pub async fn local_runner_disable(
        &self,
        cx: &Ctx,
    ) -> Result<LocalRunnerAdminView, LocalFailure> {
        self.local_admin(cx, true)?;
        let deps = &self.deps;
        let setting = deps.settings.get(&LOCAL_RUNNER);
        if !setting.enabled || setting.stopping {
            return Ok(view(deps, None).await?);
        }
        match set_profile_enabled(deps, MANAGED_PROFILE, false, None).await {
            Ok(_) | Err(ThreadsError::NotFound) => {}
            Err(e) => return Err(e.into()),
        }
        request_disable(deps, cx)
            .await
            .map_err(|e| settings_failure(&e))?;
        self.audit_local(
            cx,
            "threads.local_runner.disable_requested",
            json!({"profile": MANAGED_PROFILE}),
        )
        .await?;
        // Wake the supervisor of this process (best effort, never waited for: the drain is
        // the holder's business and may take a minute). Others see the phase at their next poll.
        let host = deps.local_runner.clone();
        tokio::spawn(async move {
            let _ = host.stop().await;
        });
        Ok(view(deps, None).await?)
    }

    /// The recorded account when it is still live, otherwise a new one named `local-runner`.
    async fn ensure_account(&self) -> Result<(Uuid, bool), ThreadsError> {
        let deps = &self.deps;
        let system = crate::sandbox::system(deps);
        let accounts = deps.identity.service_accounts();
        let recorded = deps.settings.get(&LOCAL_RUNNER).service_account_id;
        let live = accounts
            .list(&system)
            .await
            .map_err(crate::service::unavailable)?;
        if let Some(id) = recorded
            && live.iter().any(|a| a.id == id)
        {
            return Ok((id, false));
        }
        let scope = "sandbox:admin"
            .parse()
            .map_err(crate::service::unavailable)?;
        // The first token is dropped: the supervisor issues its own at each start, which revokes
        // every earlier one.
        let created = accounts
            .create(
                &system,
                wrapt_identity::CreateServiceAccount {
                    name: ACCOUNT_NAME.to_owned(),
                    scopes: vec![scope],
                    expires_in_days: None,
                },
            )
            .await
            .map_err(crate::service::unavailable)?;
        Ok((created.id, true))
    }

    /// The profile, the default and the supervisor. Returns whether the default was set.
    async fn start_managed(&self, cx: &Ctx) -> Result<bool, LocalFailure> {
        let deps = &self.deps;
        let by = cx.principal().user_id.as_uuid();
        let exists = super::list_profiles(deps)
            .await?
            .iter()
            .any(|p| p.name == MANAGED_PROFILE);
        if !exists {
            create_profile(
                deps,
                &NewProfile {
                    name: MANAGED_PROFILE.to_owned(),
                    kind: "host".to_owned(),
                    config: json!({}),
                    secret_refs: json!({}),
                    capabilities: json!({}),
                    backend_identity: None,
                    allowed_for: AllowedFor::default(),
                    enabled: false,
                    by: Some(by),
                },
            )
            .await?;
        }
        // Only the managed runner's own account acts for this profile (OV4a, plan D4). Added
        // whether the profile was just created or already existed (an upgrade): the binding is
        // idempotent and the name never changes.
        super::binding::bind_account(deps, MANAGED_PROFILE, ACCOUNT_NAME).await?;
        // Enabling records the acknowledgement (one person: the administrator).
        set_profile_enabled(deps, MANAGED_PROFILE, true, Some(by)).await?;
        let none_yet = {
            let (sys, deps) = (crate::sandbox::system(deps), deps.clone());
            self.run(&sys, move |tx| {
                let deps = deps.clone();
                Box::pin(async move { super::resolve::instance_default(tx, &deps).await })
            })
            .await?
            .is_none()
        };
        // The raw setting before this call, to give back when the enable rolls back.
        let previous_default = deps.settings.get(&crate::settings::DEFAULT_RUNNER);
        if none_yet {
            deps.settings
                .update(
                    cx,
                    crate::settings::DEFAULT_RUNNER.name(),
                    SettingPatch::Merge(Value::String(MANAGED_PROFILE.to_owned())),
                    None,
                )
                .await
                .map_err(|e| settings_failure(&e))?;
        }
        if let Err(e) = deps.local_runner.start().await {
            if none_yet {
                // This enable made the profile the default; the rollback gives that back.
                let restore = previous_default.map_or(SettingPatch::Reset, |v| {
                    SettingPatch::Merge(Value::String(v))
                });
                let _ = deps
                    .settings
                    .update(cx, crate::settings::DEFAULT_RUNNER.name(), restore, None)
                    .await;
            }
            return Err(LocalFailure::Refused(vec![refusal(&e.code, e.message)]));
        }
        Ok(none_yet)
    }

    async fn audit_local(
        &self,
        cx: &Ctx,
        action: &'static str,
        details: Value,
    ) -> Result<(), ThreadsError> {
        let id = super::api::subject_id(MANAGED_PROFILE);
        let subject = ExternalRef::new("thread_runner", MANAGED_PROFILE)
            .map(Ref::External)
            .map_err(crate::service::unavailable)?;
        self.run(cx, move |tx| {
            let (subject, details) = (subject.clone(), details.clone());
            Box::pin(async move {
                audit::record(
                    tx,
                    AuditDraft::new(AuditCategory::Security, action, AuditOutcome::Success)
                        .subject(subject, id)
                        .details(details),
                )
                .await?;
                Ok::<_, Failure>(())
            })
        })
        .await
    }
}
