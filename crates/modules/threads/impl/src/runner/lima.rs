//! The Lima runner's guarded settings, the setup steps Threads owns and the admin flows
//! (OV4i, ADR-0125 section 3). It mirrors the managed local runner ([`super::local`]).
//!
//! `threads.lima_runner` records the phase (`off`, `setup`, `enabled`, `stopping`), who asked,
//! the sizes, the service account and what the setup created (`vm_owned`, `profile_owned`).
//! `threads.lima_runner_status` holds the setup steps, the last error and the controller's
//! runtime fields. Both keys are **guarded**: only this module writes them, through
//! [`Settings::write_guarded_checked`] with the key's [`GuardedWrite`] token.
//!
//! The account is trusted by the internal router only while the phase is `enabled` or
//! `stopping` ([`accepts_account`]), so it is never trusted before the setup finished or after it
//! was undone. The sub-steps of the runner step (account, profile, binding, enable, phase) each
//! commit on their own, are idempotent and read the ownership the setting records.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_core::time::Timestamp;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_settings::{GuardedWrite, SettingKey, SettingValue, SettingsError};
use wrapt_threads_api::{
    AllowedFor, LimaError, LimaRefusal, LimaRunnerState, LimaRunnerStatus, LimaSetupBody,
    LimaSizes, LimaStep, LimaStepId, LimaStepState, ThreadsError,
};

use super::{NewProfile, create_profile, set_profile_enabled};
use crate::ThreadsDeps;
use crate::service::{Failure, Service};

/// The name of the managed Lima profile.
pub const MANAGED_PROFILE: &str = "managed-lima";
/// The name of the Lima runner's service account. Never matched by name for trust: the setting
/// records its id.
pub const ACCOUNT_NAME: &str = "lima-runner";
/// The VM's name. Fixed; there is no override.
pub const VM_NAME: &str = "wrapt-lima";

/// The default sizes and their limits.
pub const DEFAULT_SIZES: LimaSizes = LimaSizes {
    cpus: 4,
    memory_gib: 8,
    disk_gib: 60,
};
const CPUS: (u32, u32) = (1, 64);
const MEMORY_GIB: (u32, u32) = (2, 256);
const DISK_GIB: (u32, u32) = (20, 2048);

/// The longest error message the status keeps.
const MAX_MESSAGE: usize = 300;

/// The `threads.lima_runner` key.
pub const LIMA_RUNNER: SettingKey<LimaRunnerSetting> =
    SettingKey::new("threads.lima_runner", LimaRunnerSetting::default);

/// The `threads.lima_runner_status` key.
pub const LIMA_RUNNER_STATUS: SettingKey<LimaRunnerStatusSetting> = SettingKey::new(
    "threads.lima_runner_status",
    LimaRunnerStatusSetting::default,
);

/// Where the Lima runner is in its setup and life.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LimaPhase {
    /// Not set up, or turned off.
    #[default]
    Off,
    /// A setup was requested and the lock holder runs it.
    Setup,
    /// Set up and on.
    Enabled,
    /// A disable was requested; the holder is stopping the runner.
    Stopping,
}

/// The value of `threads.lima_runner`. Default: off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LimaRunnerSetting {
    /// The phase.
    #[serde(default)]
    pub phase: LimaPhase,
    /// The sizes of the last request.
    #[serde(default)]
    pub sizes: LimaSizes,
    /// The service account the supervisor issues control-plane tokens for.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub service_account_id: Option<Uuid>,
    /// The administrator who acknowledged the setup (from the session, never the request).
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub acknowledged_by: Option<Uuid>,
    /// When, as RFC 3339 (from the clock).
    #[serde(default)]
    pub acknowledged_at: Option<String>,
    /// When the last setup was requested, as RFC 3339.
    #[serde(default)]
    pub requested_at: Option<String>,
    /// The setup created the VM (recorded before `limactl create`).
    #[serde(default)]
    pub vm_owned: bool,
    /// The setup owns the profile `managed-lima` (recorded before the profile is created, so a
    /// failed write between the two never leaves a profile the setting does not claim).
    #[serde(default)]
    pub profile_owned: bool,
    /// A `lima-runner` account is being created: written before the create, cleared with the id.
    #[serde(default)]
    pub account_pending: bool,
}

impl Default for LimaRunnerSetting {
    fn default() -> Self {
        Self {
            phase: LimaPhase::Off,
            sizes: DEFAULT_SIZES,
            service_account_id: None,
            acknowledged_by: None,
            acknowledged_at: None,
            requested_at: None,
            vm_owned: false,
            profile_owned: false,
            account_pending: false,
        }
    }
}

fn sizes_error(s: &LimaSizes) -> Option<(&'static str, &'static str)> {
    let within = |v: u32, (lo, hi): (u32, u32)| (lo..=hi).contains(&v);
    if !within(s.cpus, CPUS) {
        return Some(("/cpus", "Use 1 to 64 CPUs."));
    }
    if !within(s.memory_gib, MEMORY_GIB) {
        return Some(("/memory_gib", "Use 2 to 256 GiB of memory."));
    }
    if !within(s.disk_gib, DISK_GIB) {
        return Some(("/disk_gib", "Use 20 to 2048 GiB of disk."));
    }
    None
}

impl SettingValue for LimaRunnerSetting {
    fn check(&self) -> Result<(), Vec<wrapt_core::FieldError>> {
        let bad = |pointer: &str, message: &str| {
            Err(vec![wrapt_core::FieldError::new(
                pointer,
                "invalid_value",
                message,
            )])
        };
        if let Some((pointer, message)) = sizes_error(&self.sizes) {
            return bad(&format!("/value/sizes{pointer}"), message);
        }
        if matches!(self.phase, LimaPhase::Enabled | LimaPhase::Stopping)
            && (self.service_account_id.is_none() || self.acknowledged_by.is_none())
        {
            return bad(
                "/value/phase",
                "A Lima runner that is on records its service account and its acknowledgement.",
            );
        }
        Ok(())
    }
}

/// Registers the key: guarded and admin only.
#[must_use]
pub fn spec() -> wrapt_settings::SettingSpec {
    LIMA_RUNNER
        .spec()
        .admin_only(true)
        .guarded()
        .description(
            "The Lima runner's phase, sizes, service account and what its setup created; \
             written only by the Lima runner's own setup and disable",
        )
        .build()
}

/// The Lima runner's runtime status: the setup steps, the last error and the controller's fields.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LimaRunnerStatusSetting {
    /// The setup steps (empty before the first setup).
    #[serde(default)]
    #[schemars(with = "Vec<serde_json::Value>")]
    pub steps: Vec<LimaStep>,
    /// Why the last setup failed, or the last controller error.
    #[serde(default)]
    #[schemars(with = "Option<serde_json::Value>")]
    pub last_error: Option<LimaError>,
    /// The controller's state as the supervisor wrote it (`starting`, `running` or `failed`).
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub child_state: Option<LimaRunnerState>,
    /// When the current controller was started, as RFC 3339.
    #[serde(default)]
    pub child_started_at: Option<String>,
    /// When the Lima account last announced the profile, as RFC 3339.
    #[serde(default)]
    pub announced_at: Option<String>,
}

impl SettingValue for LimaRunnerStatusSetting {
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

impl LimaRunnerStatusSetting {
    /// When the current controller was started.
    #[must_use]
    pub fn child_started_at(&self) -> Option<Timestamp> {
        self.child_started_at.as_deref()?.parse().ok()
    }

    /// When the Lima account last announced.
    #[must_use]
    pub fn announced_at(&self) -> Option<Timestamp> {
        self.announced_at.as_deref()?.parse().ok()
    }
}

/// Registers the status key: guarded and admin only.
#[must_use]
pub fn status_spec() -> wrapt_settings::SettingSpec {
    LIMA_RUNNER_STATUS
        .spec()
        .admin_only(true)
        .guarded()
        .description(
            "The Lima runner's setup steps, last error and controller status; written only by \
             the Lima runner's setup job, supervisor and announce handler",
        )
        .build()
}

fn token() -> Result<GuardedWrite, SettingsError> {
    GuardedWrite::for_key(LIMA_RUNNER.name()).ok_or(SettingsError::NotFound)
}

fn status_token() -> Result<GuardedWrite, SettingsError> {
    GuardedWrite::for_key(LIMA_RUNNER_STATUS.name()).ok_or(SettingsError::NotFound)
}

/// The supervisor's and the job's context: the system, never a person.
fn system_cx(deps: &ThreadsDeps) -> Ctx {
    Ctx::system("threads.lima_runner", deps.clock.clone())
}

/// The setting as stored (a live read of the cache).
#[must_use]
pub fn setting(deps: &ThreadsDeps) -> LimaRunnerSetting {
    deps.settings.get(&LIMA_RUNNER)
}

/// The setting's version as this process last saw it: the fence of [`finish_setup`].
#[must_use]
pub fn setting_version(deps: &ThreadsDeps) -> wrapt_core::Version {
    deps.settings
        .entry(LIMA_RUNNER.name())
        .map_or(wrapt_core::Version::INITIAL, |e| e.version)
}

/// The runtime status as stored.
#[must_use]
pub fn runtime_status(deps: &ThreadsDeps) -> LimaRunnerStatusSetting {
    deps.settings.get(&LIMA_RUNNER_STATUS)
}

/// Whether the setup created the VM `wrapt-lima`.
#[must_use]
pub fn is_vm_owned(deps: &ThreadsDeps) -> bool {
    setting(deps).vm_owned
}

/// Whether the setup is running or waiting for the lock holder (phase `setup`).
#[must_use]
pub fn is_setting_up(deps: &ThreadsDeps) -> bool {
    setting(deps).phase == LimaPhase::Setup
}

/// Whether a disable was requested and is not finished yet.
#[must_use]
pub fn is_stopping(deps: &ThreadsDeps) -> bool {
    setting(deps).phase == LimaPhase::Stopping
}

/// Whether the runner is on (`enabled` or `stopping`).
#[must_use]
pub fn is_on(deps: &ThreadsDeps) -> bool {
    matches!(
        setting(deps).phase,
        LimaPhase::Enabled | LimaPhase::Stopping
    )
}

/// Whether `service_account_id` is the Lima runner's account while the runner is on: the setting
/// records that id and the phase is `enabled` or `stopping`.
#[must_use]
pub fn accepts_account(deps: &ThreadsDeps, service_account_id: Uuid) -> bool {
    let s = setting(deps);
    s.service_account_id == Some(service_account_id)
        && matches!(s.phase, LimaPhase::Enabled | LimaPhase::Stopping)
}

/// The Lima account announced its profile just now.
///
/// # Errors
/// [`SettingsError`]: database or validation failures.
pub async fn record_announced(deps: &ThreadsDeps) -> Result<(), SettingsError> {
    write_status(
        deps,
        json!({"announced_at": system_cx(deps).now().to_string()}),
    )
    .await
}

/// How many sandboxes of `managed-lima` still hold a process in the VM (the same state filter as
/// the managed local runner's count). The supervisor waits for zero before it stops the controller.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the count cannot be read.
pub async fn active_sandboxes(deps: &ThreadsDeps) -> Result<i64, ThreadsError> {
    super::local::active_sandboxes_on(deps, MANAGED_PROFILE).await
}

/// Asks Threads to stop every thread with a sandbox on `managed-lima`, through the same stop
/// transition the managed local runner uses. Returns how many threads changed.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the stop cannot be recorded.
pub async fn stop_managed_sandboxes(deps: &ThreadsDeps) -> Result<u32, ThreadsError> {
    super::local::stop_sandboxes_on(deps, MANAGED_PROFILE, "lima_runner_stopped").await
}

/// Whether the Lima account announced `managed-lima` at or after `since` (the start of the
/// current controller): the announce handler records the time in the Lima status key.
#[must_use]
pub fn announced_since(deps: &ThreadsDeps, since: Timestamp) -> bool {
    runtime_status(deps)
        .announced_at()
        .is_some_and(|at| at >= since)
}

/// Writes part of the runtime status (an RFC 7396 merge patch of
/// `{steps, last_error, child_state, child_started_at, announced_at}`; an array is replaced
/// whole, `null` clears a field).
///
/// # Errors
/// [`SettingsError`]: database or validation failures.
pub async fn write_status(deps: &ThreadsDeps, patch: Value) -> Result<(), SettingsError> {
    deps.settings
        .write_guarded_checked(&system_cx(deps), status_token()?, patch, None)
        .await?;
    Ok(())
}

async fn write_setting(
    deps: &ThreadsDeps,
    cx: &Ctx,
    patch: Value,
    expected: Option<wrapt_core::Version>,
) -> Result<(), SettingsError> {
    deps.settings
        .write_guarded_checked(cx, token()?, patch, expected)
        .await?;
    Ok(())
}

fn all_todo() -> Vec<LimaStep> {
    LimaStepId::ALL
        .iter()
        .copied()
        .map(LimaStep::todo)
        .collect()
}

/// The steps as the API shows them: the stored ones, or six `todo` before the first setup.
fn steps_of(stored: &LimaRunnerStatusSetting) -> Vec<LimaStep> {
    let mut steps = all_todo();
    for step in &mut steps {
        if let Some(found) = stored.steps.iter().find(|s| s.id == step.id) {
            *step = found.clone();
        }
    }
    steps
}

/// Records one step's state (a read-modify-write of the `steps` array): `running` stamps
/// `started_at`, a final state stamps `finished_at`.
///
/// # Errors
/// [`SettingsError`]: database or validation failures.
pub async fn set_step(
    deps: &ThreadsDeps,
    id: LimaStepId,
    state: LimaStepState,
    detail: Option<&str>,
) -> Result<(), SettingsError> {
    let mut steps = steps_of(&runtime_status(deps));
    let now = system_cx(deps).now();
    if let Some(step) = steps.iter_mut().find(|s| s.id == id) {
        step.state = state;
        step.detail = detail.map(|d| truncate(d, MAX_MESSAGE));
        match state {
            LimaStepState::Running => {
                step.started_at = Some(now);
                step.finished_at = None;
            }
            LimaStepState::Todo => {
                step.started_at = None;
                step.finished_at = None;
            }
            _ => {
                step.started_at.get_or_insert(now);
                step.finished_at = Some(now);
            }
        }
    }
    write_status(deps, json!({"steps": steps})).await
}

fn truncate(text: &str, max: usize) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max {
        one_line
    } else {
        let cut: String = one_line.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}\u{2026}")
    }
}

/// The state every process reports (see the module docs).
#[must_use]
pub fn state_of(setting: &LimaRunnerSetting, status: &LimaRunnerStatusSetting) -> LimaRunnerState {
    match setting.phase {
        LimaPhase::Setup => LimaRunnerState::SettingUp,
        LimaPhase::Stopping => LimaRunnerState::Stopping,
        LimaPhase::Off => {
            if status.last_error.is_some() {
                LimaRunnerState::Failed
            } else {
                LimaRunnerState::Off
            }
        }
        LimaPhase::Enabled => {
            if status.child_state == Some(LimaRunnerState::Failed) {
                LimaRunnerState::Failed
            } else if status
                .child_started_at()
                .zip(status.announced_at())
                .is_some_and(|(started, announced)| announced >= started)
            {
                LimaRunnerState::Running
            } else {
                LimaRunnerState::Starting
            }
        }
    }
}

// ---- The setup sub-steps the app's job calls (system context, no HTTP) --------------------------

fn settings_failure(e: &SettingsError) -> ThreadsError {
    match e {
        SettingsError::Authz(wrapt_authz::AuthzError::StepUpRequired) => {
            ThreadsError::StepUpRequired
        }
        SettingsError::Authz(wrapt_authz::AuthzError::NotFound) => ThreadsError::NotFound,
        SettingsError::Authz(_) => ThreadsError::Forbidden,
        SettingsError::VersionConflict { .. } => {
            ThreadsError::Conflict("The Lima runner setting changed; try again.".to_owned())
        }
        _ => ThreadsError::Unavailable,
    }
}

/// Records that the setup owns the VM `wrapt-lima`. Called before `limactl create`, so a crash
/// between the write and the create cannot orphan the claim.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the setting cannot be written.
pub async fn record_vm_owned(deps: &ThreadsDeps) -> Result<(), ThreadsError> {
    if setting(deps).vm_owned {
        return Ok(());
    }
    write_setting(deps, &system_cx(deps), json!({"vm_owned": true}), None)
        .await
        .map_err(|e| settings_failure(&e))
}

/// Sub-step 1: the recorded account when it is still live, otherwise a new `lima-runner` with the
/// scope `sandbox:admin`; its id is written into the setting at once (the phase stays `setup`, so
/// the account is not trusted yet). `account_pending` is written before the create: a live
/// `lima-runner` with exactly the scope `sandbox:admin` is adopted when the marker is set, so a
/// failed write after the create never strands the account.
///
/// # Errors
/// `Conflict` when a stranger's account has the name, `Unavailable`.
pub async fn ensure_account(deps: &ThreadsDeps) -> Result<Uuid, ThreadsError> {
    let system = crate::sandbox::system(deps);
    let accounts = deps.identity.service_accounts();
    let recorded = setting(deps).service_account_id;
    let live = accounts
        .list(&system)
        .await
        .map_err(crate::service::unavailable)?;
    if let Some(id) = recorded
        && live.iter().any(|a| a.id == id)
    {
        return Ok(id);
    }
    if let Some(found) = live.iter().find(|a| a.name == ACCOUNT_NAME) {
        let ours = setting(deps).account_pending
            && found.scopes.len() == 1
            && found.scopes[0].to_string() == "sandbox:admin";
        if !ours {
            return Err(ThreadsError::Conflict(
                "A service account named lima-runner already exists and is not the Lima runner's."
                    .to_owned(),
            ));
        }
        write_setting(
            deps,
            &system_cx(deps),
            json!({"service_account_id": found.id, "account_pending": false}),
            None,
        )
        .await
        .map_err(|e| settings_failure(&e))?;
        return Ok(found.id);
    }
    if !setting(deps).account_pending {
        write_setting(
            deps,
            &system_cx(deps),
            json!({"account_pending": true}),
            None,
        )
        .await
        .map_err(|e| settings_failure(&e))?;
    }
    let scope = "sandbox:admin"
        .parse()
        .map_err(crate::service::unavailable)?;
    // The first token is dropped: the supervisor issues its own at each start.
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
    write_setting(
        deps,
        &system_cx(deps),
        json!({"service_account_id": created.id, "account_pending": false}),
        None,
    )
    .await
    .map_err(|e| settings_failure(&e))?;
    Ok(created.id)
}

/// Sub-step 2: records `profile_owned` and then creates `managed-lima` (`docker`, `config.host` =
/// `socket`) **disabled**; or, when the setting owns it, patches `config.host` if it differs. The
/// claim comes first, so a crash between the two leaves a claim with no profile, which the next
/// run fills.
///
/// # Errors
/// `Conflict` when a profile of that name exists that the setting does not own.
pub async fn ensure_profile(
    deps: &ThreadsDeps,
    socket: &str,
    by: Option<Uuid>,
) -> Result<(), ThreadsError> {
    let owned = setting(deps).profile_owned;
    let existing = super::list_profiles(deps)
        .await?
        .into_iter()
        .find(|p| p.name == MANAGED_PROFILE);
    match existing {
        None => {
            if !owned {
                write_setting(deps, &system_cx(deps), json!({"profile_owned": true}), None)
                    .await
                    .map_err(|e| settings_failure(&e))?;
            }
            let created = create_profile(
                deps,
                &NewProfile {
                    name: MANAGED_PROFILE.to_owned(),
                    kind: "docker".to_owned(),
                    config: json!({"host": socket}),
                    secret_refs: json!({}),
                    capabilities: json!({}),
                    backend_identity: None,
                    allowed_for: AllowedFor::default(),
                    enabled: false,
                    by,
                },
            )
            .await;
            if let Err(ThreadsError::Conflict(_)) = &created
                && !owned
                && let Err(e) = write_setting(
                    deps,
                    &system_cx(deps),
                    json!({"profile_owned": false}),
                    None,
                )
                .await
            {
                tracing::warn!(error = ?e, "could not give the profile claim back");
            }
            created.map(|_| ())
        }
        Some(p) if owned => {
            if p.config.get("host").and_then(Value::as_str) != Some(socket) {
                let mut config = p.config.clone();
                config["host"] = json!(socket);
                super::patch_profile_config(deps, MANAGED_PROFILE, &config, by).await?;
            }
            Ok(())
        }
        Some(_) => Err(ThreadsError::Conflict(
            "A runner named managed-lima already exists and is not the Lima runner's.".to_owned(),
        )),
    }
}

/// Sub-step 3: binds the account to the profile (idempotent).
///
/// # Errors
/// `Unavailable`.
pub async fn bind(deps: &ThreadsDeps) -> Result<(), ThreadsError> {
    super::binding::bind_account(deps, MANAGED_PROFILE, ACCOUNT_NAME).await
}

/// Sub-step 4: enables the profile with the recorded acknowledgement.
///
/// # Errors
/// `NotFound`, `Conflict`.
pub async fn enable_profile(deps: &ThreadsDeps) -> Result<(), ThreadsError> {
    let by = setting(deps).acknowledged_by;
    set_profile_enabled(deps, MANAGED_PROFILE, true, by)
        .await
        .map(|_| ())
}

/// Why [`finish_setup`] did not finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinishError {
    /// The setting moved since the job read its version (another holder, a disable): nothing
    /// was written.
    Fenced,
    /// Any other outcome.
    Threads(ThreadsError),
}

/// Sub-step 5: one guarded write sets the phase `enabled`, fenced on `expected` (the setting's
/// version as the job read it just before), then the `Security` audit row
/// `threads.lima_runner.enabled`. A phase other than `setup` is fenced too.
///
/// # Errors
/// [`FinishError::Fenced`] when the version moved, [`FinishError::Threads`] otherwise.
pub async fn finish_setup(
    deps: &ThreadsDeps,
    expected: wrapt_core::Version,
) -> Result<(), FinishError> {
    let s = setting(deps);
    if s.phase != LimaPhase::Setup || s.service_account_id.is_none() {
        return Err(FinishError::Fenced);
    }
    let cx = system_cx(deps);
    match write_setting(deps, &cx, json!({"phase": "enabled"}), Some(expected)).await {
        Ok(()) => {}
        Err(SettingsError::VersionConflict { .. }) => return Err(FinishError::Fenced),
        Err(e) => return Err(FinishError::Threads(settings_failure(&e))),
    }
    audit_lima(
        deps,
        &cx,
        "threads.lima_runner.enabled",
        json!({"profile": MANAGED_PROFILE, "vm": VM_NAME, "service_account_id": s.service_account_id}),
    )
    .await
    .map_err(FinishError::Threads)
}

/// Compensation of a failed setup: turns the profile off again if the setting owns it and it is
/// enabled, writes phase `off`, records the failed step and the error and writes the audit row
/// `threads.lima_runner.setup_failed`. It never deletes anything. Does nothing unless the phase
/// is `setup`, so a job that lost its lock cannot undo another holder's run.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the setting cannot be written.
pub async fn fail_setup(
    deps: &ThreadsDeps,
    step: Option<LimaStepId>,
    code: &str,
    message: &str,
) -> Result<(), ThreadsError> {
    let s = setting(deps);
    if s.phase != LimaPhase::Setup {
        return Ok(());
    }
    let mut message = truncate(message, MAX_MESSAGE);
    if s.profile_owned {
        match set_profile_enabled(deps, MANAGED_PROFILE, false, None).await {
            Ok(_) | Err(ThreadsError::NotFound) => {}
            Err(error) => {
                tracing::error!(target: "lima_runner", %error, "the runner profile could not be turned off again");
                message = truncate(
                    &format!("{message} (The runner could not be turned off again.)"),
                    MAX_MESSAGE,
                );
            }
        }
    }
    let cx = system_cx(deps);
    write_setting(deps, &cx, json!({"phase": "off"}), None)
        .await
        .map_err(|e| settings_failure(&e))?;
    let mut steps = steps_of(&runtime_status(deps));
    if let Some(id) = step
        && let Some(found) = steps.iter_mut().find(|s| s.id == id)
    {
        let now = system_cx(deps).now();
        found.state = LimaStepState::Failed;
        found.detail = Some(message.clone());
        found.started_at.get_or_insert(now);
        found.finished_at = Some(now);
    }
    write_status(
        deps,
        json!({"steps": steps,
               "last_error": {"step": step, "code": code, "message": message}}),
    )
    .await
    .map_err(|e| settings_failure(&e))?;
    audit_lima(
        deps,
        &cx,
        "threads.lima_runner.setup_failed",
        json!({"profile": MANAGED_PROFILE, "step": step, "code": code}),
    )
    .await
}

/// The supervisor's closing of a disable: the old error cleared, the
/// `threads.lima_runner.disabled` audit row, then phase `off`. Does nothing unless the phase is
/// `stopping`. The phase is last, because nothing comes back to a runner that is off: after a
/// failure or a crash in between, the supervisor runs all of it again.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the setting or the audit row cannot be written.
pub async fn complete_disable(deps: &ThreadsDeps) -> Result<(), ThreadsError> {
    if !is_stopping(deps) {
        return Ok(());
    }
    let cx = system_cx(deps);
    write_status(
        deps,
        json!({"last_error": null, "child_state": null, "child_started_at": null}),
    )
    .await
    .map_err(|e| settings_failure(&e))?;
    audit_lima(
        deps,
        &cx,
        "threads.lima_runner.disabled",
        json!({"profile": MANAGED_PROFILE}),
    )
    .await?;
    write_setting(deps, &cx, json!({"phase": "off"}), None)
        .await
        .map_err(|e| settings_failure(&e))
}

/// A `Security` audit row about the Lima runner.
async fn audit_lima(
    deps: &ThreadsDeps,
    cx: &Ctx,
    action: &'static str,
    details: Value,
) -> Result<(), ThreadsError> {
    let id = super::api::subject_id(MANAGED_PROFILE);
    let subject = ExternalRef::new("thread_runner", MANAGED_PROFILE)
        .map(Ref::External)
        .map_err(crate::service::unavailable)?;
    Service::new(deps.clone())
        .run(cx, move |tx| {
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

// ---- The flows and the answer ------------------------------------------------------------------

/// Why a setup or a disable did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LimaFailure {
    /// The machine or the state refused, each reason with its stable code. Nothing was changed.
    Refused(Vec<LimaRefusal>),
    /// Any other Threads outcome.
    Threads(ThreadsError),
}

impl From<ThreadsError> for LimaFailure {
    fn from(e: ThreadsError) -> Self {
        Self::Threads(e)
    }
}

fn refusal(code: &str, message: &str) -> LimaRefusal {
    LimaRefusal {
        code: code.to_owned(),
        message: message.to_owned(),
    }
}

fn refused(code: &str, message: &str) -> LimaFailure {
    LimaFailure::Refused(vec![refusal(code, message)])
}

/// The host's reasons plus `profile_name_taken`.
async fn availability(
    deps: &ThreadsDeps,
) -> Result<(Vec<LimaRefusal>, wrapt_threads_api::LimaImageSource), ThreadsError> {
    let facts = deps.lima_runner.facts().await;
    let mut reasons = facts.reasons;
    let owned = setting(deps).profile_owned;
    if !owned
        && super::list_profiles(deps)
            .await?
            .iter()
            .any(|p| p.name == MANAGED_PROFILE)
    {
        reasons.push(refusal(
            "profile_name_taken",
            "A runner named managed-lima already exists. Rename or unpair it first.",
        ));
    }
    Ok((reasons, facts.image_source))
}

async fn view(deps: &ThreadsDeps) -> Result<LimaRunnerStatus, ThreadsError> {
    let (reasons, image_source) = availability(deps).await?;
    let s = setting(deps);
    let stored = runtime_status(deps);
    Ok(LimaRunnerStatus {
        available: reasons.is_empty(),
        reasons,
        state: state_of(&s, &stored),
        steps: steps_of(&stored),
        last_error: stored.last_error.clone(),
        profile: MANAGED_PROFILE.to_owned(),
        vm: VM_NAME.to_owned(),
        sizes: s.sizes,
        image_source,
    })
}

impl Service {
    /// `GET /admin/lima-runner`.
    ///
    /// # Errors
    /// Not an administrator (`NotFound` for a member), unavailable.
    pub async fn lima_runner_get(&self, cx: &Ctx) -> Result<LimaRunnerStatus, LimaFailure> {
        self.local_admin(cx, false)?;
        Ok(view(&self.deps).await?)
    }

    /// `POST /admin/lima-runner:setup`: checks the phase, the machine, the acknowledgement and the
    /// sizes, then writes the phase `setup` (one guarded write fenced on the version just read),
    /// resets the steps, writes the audit row and wakes the host. It does no long work.
    ///
    /// # Errors
    /// [`LimaFailure::Refused`] with the reasons (`lima_runner_busy`, `lima_runner_on`, the
    /// machine's, `acknowledgement_required`); `Invalid` for bad sizes; the other Threads outcomes.
    pub async fn lima_runner_setup(
        &self,
        cx: &Ctx,
        body: LimaSetupBody,
    ) -> Result<LimaRunnerStatus, LimaFailure> {
        self.local_admin(cx, true)?;
        let deps = &self.deps;
        let current = setting(deps);
        let version = setting_version(deps);
        match current.phase {
            LimaPhase::Setup | LimaPhase::Stopping => {
                return Err(refused(
                    "lima_runner_busy",
                    "The Lima runner is being set up or turned off. Wait until it is done.",
                ));
            }
            LimaPhase::Enabled => {
                return Err(refused(
                    "lima_runner_on",
                    "Turn the runner off first, then set it up again.",
                ));
            }
            LimaPhase::Off => {}
        }
        let (mut reasons, _) = availability(deps).await?;
        if body.acknowledge != Some(true) {
            reasons.push(refusal(
                "acknowledgement_required",
                "Acknowledge that threads of different people share the VM.",
            ));
        }
        if !reasons.is_empty() {
            return Err(LimaFailure::Refused(reasons));
        }
        let sizes = LimaSizes {
            cpus: body.cpus.unwrap_or(DEFAULT_SIZES.cpus),
            memory_gib: body.memory_gib.unwrap_or(DEFAULT_SIZES.memory_gib),
            disk_gib: body.disk_gib.unwrap_or(DEFAULT_SIZES.disk_gib),
        };
        if let Some((pointer, message)) = sizes_error(&sizes) {
            return Err(crate::service::invalid(pointer, message).into());
        }
        let now = cx.now().to_string();
        let patch = json!({
            "phase": "setup",
            "sizes": sizes,
            "acknowledged_by": cx.principal().user_id.as_uuid(),
            "acknowledged_at": now,
            "requested_at": now,
        });
        match write_setting(deps, cx, patch, Some(version)).await {
            Ok(()) => {}
            Err(SettingsError::VersionConflict { .. }) => {
                return Err(refused(
                    "lima_runner_busy",
                    "The Lima runner was changed just now. Try again.",
                ));
            }
            Err(e) => return Err(settings_failure(&e).into()),
        }
        write_status(deps, json!({"steps": all_todo(), "last_error": null}))
            .await
            .map_err(|e| settings_failure(&e))?;
        audit_lima(
            deps,
            cx,
            "threads.lima_runner.setup_requested",
            json!({"profile": MANAGED_PROFILE, "vm": VM_NAME, "sizes": sizes}),
        )
        .await?;
        deps.lima_runner.kick();
        Ok(view(deps).await?)
    }

    /// `POST /admin/lima-runner:disable`: the profile is marked disabled first, so no claim
    /// starts; then the phase becomes `stopping` and a "disable requested" audit row is written.
    /// The lock holder stops the runner and calls [`complete_disable`]. Disabling when off or
    /// already stopping asks nothing new.
    ///
    /// # Errors
    /// `lima_runner_busy` while a setup runs; the Threads outcomes.
    pub async fn lima_runner_disable(&self, cx: &Ctx) -> Result<LimaRunnerStatus, LimaFailure> {
        self.local_admin(cx, true)?;
        let deps = &self.deps;
        let version = setting_version(deps);
        match setting(deps).phase {
            LimaPhase::Off | LimaPhase::Stopping => return Ok(view(deps).await?),
            LimaPhase::Setup => {
                return Err(refused(
                    "lima_runner_busy",
                    "The Lima runner is being set up. Wait until it is done.",
                ));
            }
            LimaPhase::Enabled => {}
        }
        match set_profile_enabled(deps, MANAGED_PROFILE, false, None).await {
            Ok(_) | Err(ThreadsError::NotFound) => {}
            Err(e) => return Err(e.into()),
        }
        match write_setting(deps, cx, json!({"phase": "stopping"}), Some(version)).await {
            Ok(()) => {}
            Err(SettingsError::VersionConflict { .. }) => {
                return Err(refused(
                    "lima_runner_busy",
                    "The Lima runner was changed just now. Try again.",
                ));
            }
            Err(e) => return Err(settings_failure(&e).into()),
        }
        audit_lima(
            deps,
            cx,
            "threads.lima_runner.disable_requested",
            json!({"profile": MANAGED_PROFILE}),
        )
        .await?;
        // Wake the holder (best effort, never waited for: the drain may take a minute).
        let host = deps.lima_runner.clone();
        tokio::spawn(async move { host.stop().await });
        Ok(view(deps).await?)
    }
}
