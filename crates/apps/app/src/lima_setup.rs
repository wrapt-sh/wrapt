//! The Lima setup job (OV4i, ADR-0125, plan D2 and D3): the six steps the server runs when an
//! administrator presses "Set up Lima".
//!
//! The job is the [`SetupJob`] of the Lima supervisor ([`crate::lima_runner`]): only the lock holder
//! runs it, as its own task, while the phase is `setup`. It runs from step 1 every time, so
//! finished work is reused (a restarted holder converges); each step records `running`, then
//! `done`, `skipped` or `failed` with a short detail in the status key.
//!
//! * **Cancellation.** Every command runs through [`Tools`] with the job's token, so a cancel
//!   (lock lost, shutdown) kills the whole process group. The token is checked before each step
//!   and between the runner sub-steps. A cancelled job writes nothing more: no compensation, the
//!   phase stays `setup`, and the next lock holder converges.
//! * **Ownership.** A VM named `wrapt-lima` that the setting does not record as created by this
//!   setup is refused (`vm_name_taken`) before anything starts, guards or touches it. Ownership
//!   is recorded before `limactl create`, so a crash between the two cannot orphan the claim.
//! * **The runner step** goes through [`SetupStore`] (the Threads side), so tests can fail or
//!   stop it after any sub-step. Liveness is checked right before it and again right before the
//!   fenced phase write; a write that meets a moved setting version ends the job quietly.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_lima::{
    Existing, LimaError, PlaneOutcome, Sizes, Tools, VmOutcome, apply_guard, build_image,
    check_mounts, check_version, ensure_plane, ensure_vm, image_present, pull_image, socket,
    write_template,
};
use wrapt_threads::ThreadsDeps;
use wrapt_threads::runner::lima::{self, FinishError, LimaRunnerSetting, VM_NAME};
use wrapt_threads_api::{LimaStepId, LimaStepState, ThreadsError};

use crate::lima_runner::port_of;
use crate::local_runner::{CoreUrl, Liveness, Locator, SetupJob};

/// The longest error message a step records.
const MAX_MESSAGE: usize = 300;

/// What the Threads side of the job does: the setting, the step records, the ownership writes and
/// the five sub-steps of the runner step. The real one calls `wrapt_threads::runner::lima`;
/// tests wrap it to fail or stop after a sub-step.
#[async_trait]
pub trait SetupStore: Send + Sync {
    /// The setting as it is stored now (re-read from the database).
    async fn setting(&self) -> LimaRunnerSetting;
    /// Records one step's state. A failure is logged, not raised: it never decides the setup.
    async fn set_step(&self, id: LimaStepId, state: LimaStepState, detail: Option<&str>);
    /// Records that the setup owns the VM, before `limactl create`.
    async fn record_vm_owned(&self) -> Result<(), ThreadsError>;
    /// Runner sub-step 1: the service account.
    async fn ensure_account(&self) -> Result<Uuid, ThreadsError>;
    /// Runner sub-step 2: the profile, created disabled.
    async fn ensure_profile(&self, socket: &str, by: Option<Uuid>) -> Result<(), ThreadsError>;
    /// Runner sub-step 3: the binding.
    async fn bind(&self) -> Result<(), ThreadsError>;
    /// Runner sub-step 4: enables the profile.
    async fn enable_profile(&self) -> Result<(), ThreadsError>;
    /// The setting's version, read fresh: the fence of [`SetupStore::finish_setup`].
    async fn setting_version(&self) -> wrapt_core::Version;
    /// Runner sub-step 5: the fenced phase write.
    async fn finish_setup(&self, expected: wrapt_core::Version) -> Result<(), FinishError>;
    /// Compensation: profile off, phase `off`, the failed step and the error.
    async fn fail_setup(
        &self,
        step: Option<LimaStepId>,
        code: &str,
        message: &str,
    ) -> Result<(), ThreadsError>;
}

/// The real [`SetupStore`], in process through Threads.
pub struct ThreadsSetup(pub ThreadsDeps);

impl ThreadsSetup {
    async fn refresh(&self) {
        if let Err(error) = self.0.settings.load().await {
            tracing::warn!(target: "lima_runner", %error, "the settings could not be re-read");
        }
    }
}

#[async_trait]
impl SetupStore for ThreadsSetup {
    async fn setting(&self) -> LimaRunnerSetting {
        self.refresh().await;
        lima::setting(&self.0)
    }

    async fn set_step(&self, id: LimaStepId, state: LimaStepState, detail: Option<&str>) {
        if let Err(error) = lima::set_step(&self.0, id, state, detail).await {
            tracing::warn!(target: "lima_runner", %error, step = ?id, "a setup step could not be recorded");
        }
    }

    async fn record_vm_owned(&self) -> Result<(), ThreadsError> {
        lima::record_vm_owned(&self.0).await
    }

    async fn ensure_account(&self) -> Result<Uuid, ThreadsError> {
        lima::ensure_account(&self.0).await
    }

    async fn ensure_profile(&self, socket: &str, by: Option<Uuid>) -> Result<(), ThreadsError> {
        lima::ensure_profile(&self.0, socket, by).await
    }

    async fn bind(&self) -> Result<(), ThreadsError> {
        lima::bind(&self.0).await
    }

    async fn enable_profile(&self) -> Result<(), ThreadsError> {
        lima::enable_profile(&self.0).await
    }

    async fn setting_version(&self) -> wrapt_core::Version {
        self.refresh().await;
        lima::setting_version(&self.0)
    }

    async fn finish_setup(&self, expected: wrapt_core::Version) -> Result<(), FinishError> {
        lima::finish_setup(&self.0, expected).await
    }

    async fn fail_setup(
        &self,
        step: Option<LimaStepId>,
        code: &str,
        message: &str,
    ) -> Result<(), ThreadsError> {
        lima::fail_setup(&self.0, step, code, message).await
    }
}

/// Where the thread image comes from (plan D3, in this order of preference).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageSource {
    /// A published image, pinned by digest: pulled in the VM and tagged.
    Published(String),
    /// A source tree with `images/thread/build.sh`: built against the VM's Docker.
    Source(PathBuf),
    /// Nothing to put in the VM.
    None,
}

/// Everything the job uses; tests pass fakes.
pub struct SetupParts {
    /// The Threads side.
    pub store: Arc<dyn SetupStore>,
    /// Finds `limactl` and `docker` on its `path_env`, at every run.
    pub locator: Locator,
    /// The directory the VM template is written to (0700), see [`template_dir`]. `None` when the
    /// server user has no absolute config home: the `vm` step then fails.
    pub template_dir: Option<PathBuf>,
    /// Where the thread image comes from, asked at every run.
    pub image: Arc<dyn Fn() -> ImageSource + Send + Sync>,
    /// The listener, for the guard's port.
    pub core: Arc<dyn CoreUrl>,
}

/// The directory of the VM template under the server user's config home: `<config
/// home>/workplace/lima`, the CLI's rule (`XDG_CONFIG_HOME`, else `$HOME/.config`). `None` when
/// neither is set to an absolute path.
#[must_use]
pub fn template_dir(xdg_config_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    let base = xdg_config_home
        .map(PathBuf::from)
        .or_else(|| home.map(|h| Path::new(h).join(".config")))?;
    base.is_absolute()
        .then(|| base.join("workplace").join("lima"))
}

/// [`template_dir`] from the process environment.
#[must_use]
pub fn system_template_dir() -> Option<PathBuf> {
    template_dir(
        std::env::var("XDG_CONFIG_HOME").ok().as_deref(),
        std::env::var("HOME").ok().as_deref(),
    )
}

/// The Threads handles of a running app (what [`ThreadsSetup`] and the Lima supervisor use).
#[must_use]
pub fn threads_deps(app: &crate::App) -> ThreadsDeps {
    crate::modules::threads::deps(&app.platform)
}

/// The real setup job for `serve`: the real store, `limactl` and `docker` found on the server's
/// `PATH`, the template under the server user's config home, the thread image the facts say and
/// the shared managed listener.
#[must_use]
pub fn build_lima_setup(app: &crate::App, core: Arc<dyn CoreUrl>) -> Arc<dyn SetupJob> {
    let facts = app.platform.threads.lima_runner.lima_facts();
    Arc::new(LimaSetup::new(SetupParts {
        store: Arc::new(ThreadsSetup(threads_deps(app))),
        locator: Locator::system(),
        template_dir: system_template_dir(),
        image: Arc::new(move || facts.image()),
        core,
    }))
}

/// The Lima setup job.
pub struct LimaSetup {
    parts: SetupParts,
}

/// How a step ended other than by finishing.
enum Fail {
    /// The token was cancelled: nothing more is written.
    Cancelled,
    /// The job ends quietly for this reason (a lost lock, a moved setting): nothing is written.
    Quiet(&'static str),
    /// The step failed: compensation writes `off` and the error.
    Failed { code: String, message: String },
}

/// A finished step: what it produced and how it is recorded.
struct Finished<T> {
    value: T,
    state: LimaStepState,
    detail: String,
}

type Done<T> = Result<Finished<T>, Fail>;

/// The job stops (the reason is already logged or recorded).
struct Stop;

fn done<T>(value: T, detail: impl Into<String>) -> Done<T> {
    Ok(Finished {
        value,
        state: LimaStepState::Done,
        detail: detail.into(),
    })
}

fn failed(code: &str, message: impl AsRef<str>) -> Fail {
    Fail::Failed {
        code: code.to_owned(),
        message: line(message.as_ref()),
    }
}

/// One line of at most [`MAX_MESSAGE`] characters.
fn line(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_MESSAGE)
        .collect()
}

fn lima_fail(code: &str, error: &LimaError) -> Fail {
    match error {
        LimaError::Cancelled => Fail::Cancelled,
        other => failed(code, other.to_string()),
    }
}

/// The message of a runner sub-step that failed: a conflict says what is in the way, anything
/// else is in the server log.
fn runner_fail(error: &ThreadsError, conflict_code: &str) -> Fail {
    tracing::error!(target: "lima_runner", %error, "the runner step failed");
    match error {
        ThreadsError::Conflict(message) => failed(conflict_code, message),
        _ => failed(
            "runner_failed",
            "The runner could not be set up. The server log has the details.",
        ),
    }
}

const VM_NAME_TAKEN: &str = "A Lima VM named wrapt-lima already exists that Wrapt did not create. Rename or remove it with Lima, then try again.";

impl LimaSetup {
    /// A job over `parts`.
    #[must_use]
    pub fn new(parts: SetupParts) -> Self {
        Self { parts }
    }

    /// Writes `running` (after the cancel check, so a cancelled job writes nothing).
    async fn begin(
        &self,
        cancel: &CancellationToken,
        id: LimaStepId,
        detail: Option<&str>,
    ) -> Result<(), Stop> {
        if cancel.is_cancelled() {
            tracing::info!(target: "lima_runner", step = ?id, "the setup was cancelled");
            return Err(Stop);
        }
        self.parts
            .store
            .set_step(id, LimaStepState::Running, detail)
            .await;
        Ok(())
    }

    /// Records a finished step and hands back its value, or ends the job.
    async fn finish<T>(
        &self,
        cancel: &CancellationToken,
        id: LimaStepId,
        out: Done<T>,
    ) -> Result<T, Stop> {
        match out {
            Ok(finished) => {
                if cancel.is_cancelled() {
                    return Err(Stop);
                }
                self.parts
                    .store
                    .set_step(id, finished.state, Some(&finished.detail))
                    .await;
                Ok(finished.value)
            }
            Err(fail) => Err(self.stop(cancel, id, fail).await),
        }
    }

    /// Ends the job: quietly when cancelled or fenced, else with the compensation.
    async fn stop(&self, cancel: &CancellationToken, id: LimaStepId, fail: Fail) -> Stop {
        match fail {
            Fail::Cancelled => {
                tracing::info!(target: "lima_runner", step = ?id, "the setup was cancelled");
            }
            Fail::Quiet(reason) => {
                tracing::info!(target: "lima_runner", step = ?id, reason, "the setup ended without finishing");
            }
            Fail::Failed { code, message } => {
                if cancel.is_cancelled() {
                    tracing::info!(target: "lima_runner", step = ?id, "the setup was cancelled");
                } else {
                    tracing::warn!(target: "lima_runner", step = ?id, code, "a setup step failed");
                    if let Err(error) = self.parts.store.fail_setup(Some(id), &code, &message).await
                    {
                        tracing::error!(target: "lima_runner", %error, "the failure could not be recorded");
                    }
                }
            }
        }
        Stop
    }

    async fn steps(&self, cancel: &CancellationToken, liveness: &Liveness) -> Result<(), Stop> {
        // 1. Lima is there and of a supported version.
        self.begin(cancel, LimaStepId::Lima, None).await?;
        let out = self.step_lima(cancel).await;
        let tools = self.finish(cancel, LimaStepId::Lima, out).await?;

        // 2. The VM.
        self.begin(cancel, LimaStepId::Vm, None).await?;
        let out = self.step_vm(&tools).await;
        let socket = self.finish(cancel, LimaStepId::Vm, out).await?;

        // 3. The host guard, with the port of the listener.
        self.begin(cancel, LimaStepId::Guard, None).await?;
        let out = self.step_guard(&tools).await;
        self.finish(cancel, LimaStepId::Guard, out).await?;

        // 4. The image mirror.
        self.begin(cancel, LimaStepId::Plane, None).await?;
        let out = self.step_plane(&tools).await;
        self.finish(cancel, LimaStepId::Plane, out).await?;

        // 5. The thread image.
        self.begin(cancel, LimaStepId::Image, None).await?;
        let out = self.step_image(&tools, &socket).await;
        self.finish(cancel, LimaStepId::Image, out).await?;

        // 6. The runner. The lock is checked before anything is written.
        if !liveness.alive().await {
            tracing::info!(target: "lima_runner", "the lock is gone, so the runner step is left to the next holder");
            return Err(Stop);
        }
        self.begin(cancel, LimaStepId::Runner, None).await?;
        match self.step_runner(cancel, liveness, &socket).await {
            Ok(()) => {
                self.parts
                    .store
                    .set_step(LimaStepId::Runner, LimaStepState::Done, Some("Turned on"))
                    .await;
                Ok(())
            }
            Err(fail) => Err(self.stop(cancel, LimaStepId::Runner, fail).await),
        }
    }

    async fn step_lima(&self, cancel: &CancellationToken) -> Done<Tools> {
        let Some(limactl) =
            wrapt_host_toolchain::toolchain::find_in_path("limactl", &self.parts.locator.path_env)
        else {
            return Err(failed("lima_missing", "Lima is not installed on this Mac."));
        };
        let mut tools = Tools::new(limactl).with_cancel(cancel.clone());
        if let Some(docker) =
            wrapt_host_toolchain::toolchain::find_in_path("docker", &self.parts.locator.path_env)
        {
            tools = tools.with_docker(docker);
        }
        match check_version(&tools).await {
            Ok(version) => done(tools, line(&version)),
            Err(error @ LimaError::Version(_)) => Err(lima_fail("lima_version", &error)),
            Err(error) => Err(lima_fail("lima_failed", &error)),
        }
    }

    async fn step_vm(&self, tools: &Tools) -> Done<String> {
        let store = &self.parts.store;
        let setting = store.setting().await;
        let Some(template_dir) = &self.parts.template_dir else {
            return Err(failed(
                "vm_failed",
                "Wrapt cannot find this user's home folder for the VM's settings.",
            ));
        };
        let (template, _) =
            write_template(template_dir, VM_NAME).map_err(|e| lima_fail("vm_failed", &e))?;
        let owned = setting.vm_owned;
        let listed = tools
            .lima_ok(&["list", "--format", "{{.Name}}"], "limactl list")
            .await
            .map_err(|e| lima_fail("vm_failed", &e))?;
        let exists = listed.lines().any(|l| l.trim() == VM_NAME);
        if exists && !owned {
            // A VM somebody else made: no ownership is recorded, nothing is started or touched.
            return Err(failed("vm_name_taken", VM_NAME_TAKEN));
        }
        if !exists {
            // Before `limactl create`: a crash between the two cannot orphan the claim.
            if let Err(error) = store.record_vm_owned().await {
                tracing::error!(target: "lima_runner", %error, "the VM claim could not be recorded");
                return Err(failed(
                    "vm_failed",
                    "The setup could not record that it creates the VM. The server log has the details.",
                ));
            }
        }
        let sizes = Sizes {
            cpus: setting.sizes.cpus,
            memory_gib: setting.sizes.memory_gib,
            disk_gib: setting.sizes.disk_gib,
        };
        let outcome = ensure_vm(
            tools,
            VM_NAME,
            sizes,
            &template,
            Existing::RefuseUnlessOwned(owned),
        )
        .await
        .map_err(|e| match e {
            LimaError::VmNameTaken(_) => failed("vm_name_taken", VM_NAME_TAKEN),
            other => lima_fail("vm_failed", &other),
        })?;
        check_mounts(tools, VM_NAME).await.map_err(|e| match e {
            LimaError::Mounts { .. } => lima_fail("vm_mounts", &e),
            other => lima_fail("vm_failed", &other),
        })?;
        let socket = socket(tools, VM_NAME)
            .await
            .map_err(|e| lima_fail("vm_failed", &e))?;
        let detail = match outcome {
            VmOutcome::Created => "Created and started",
            VmOutcome::Started => "Started (sizes kept)",
            VmOutcome::Reused => "Already running (sizes kept)",
        };
        done(socket, detail)
    }

    async fn step_guard(&self, tools: &Tools) -> Done<()> {
        let url = self.parts.core.url().await.map_err(|error| {
            tracing::error!(target: "lima_runner", %error, "the listener is not available");
            failed(
                "guard_failed",
                "The address the runner reaches Wrapt on is not available.",
            )
        })?;
        let Some(port) = port_of(&url) else {
            return Err(failed(
                "guard_failed",
                "The address the runner reaches Wrapt on has no port.",
            ));
        };
        apply_guard(tools, VM_NAME, &port.to_string())
            .await
            .map_err(|e| lima_fail("guard_failed", &e))?;
        done((), "Applied")
    }

    async fn step_plane(&self, tools: &Tools) -> Done<()> {
        let outcome = ensure_plane(tools, VM_NAME)
            .await
            .map_err(|e| lima_fail("plane_failed", &e))?;
        done(
            (),
            match outcome {
                PlaneOutcome::Created => "Created",
                PlaneOutcome::Started => "Started",
                PlaneOutcome::Reused => "Already running",
            },
        )
    }

    async fn step_image(&self, tools: &Tools, socket: &str) -> Done<()> {
        match image_present(tools, VM_NAME).await {
            Ok(true) => {
                return Ok(Finished {
                    value: (),
                    state: LimaStepState::Skipped,
                    detail: "Already in the VM".to_owned(),
                });
            }
            Ok(false) => {}
            Err(e) => return Err(lima_fail("image_failed", &e)),
        }
        match (self.parts.image)() {
            ImageSource::Published(reference) => {
                pull_image(tools, VM_NAME, &reference)
                    .await
                    .map_err(|e| lima_fail("image_pull_failed", &e))?;
                done((), "Pulled and tagged")
            }
            ImageSource::Source(dir) => {
                if tools.docker().is_none() {
                    return Err(failed(
                        "docker_missing",
                        "Building the thread image needs the docker command on this Mac.",
                    ));
                }
                self.parts
                    .store
                    .set_step(
                        LimaStepId::Image,
                        LimaStepState::Running,
                        Some("Building the thread image from the source on this computer"),
                    )
                    .await;
                // Build output goes to the server log, never to the status.
                let mut on_line = |text: &str| {
                    tracing::info!(target: "lima_runner", build = %text);
                };
                let version = build_image(tools, VM_NAME, &dir, socket, &mut on_line)
                    .await
                    .map_err(|e| match e {
                        LimaError::NoSpace { .. } => lima_fail("image_no_space", &e),
                        other => lima_fail("image_build_failed", &other),
                    })?;
                done(
                    (),
                    format!("Built {version} from the source on this computer"),
                )
            }
            ImageSource::None => Err(failed(
                "image_unavailable",
                "This install has no thread image to put in the VM yet.",
            )),
        }
    }

    /// Step 6, the runner. Every sub-step is idempotent and reads the ownership the setting
    /// records; the fenced phase write is the last one.
    async fn step_runner(
        &self,
        cancel: &CancellationToken,
        liveness: &Liveness,
        socket: &str,
    ) -> Result<(), Fail> {
        let store = &self.parts.store;
        let by = store.setting().await.acknowledged_by;
        let between = || {
            if cancel.is_cancelled() {
                Err(Fail::Cancelled)
            } else {
                Ok(())
            }
        };
        store
            .ensure_account()
            .await
            .map_err(|e| runner_fail(&e, "account_name_taken"))?;
        between()?;
        store
            .ensure_profile(socket, by)
            .await
            .map_err(|e| runner_fail(&e, "profile_name_taken"))?;
        between()?;
        store
            .bind()
            .await
            .map_err(|e| runner_fail(&e, "runner_failed"))?;
        between()?;
        store
            .enable_profile()
            .await
            .map_err(|e| runner_fail(&e, "runner_failed"))?;
        between()?;
        // The lock is asked again just before the phase write, and the version is read right
        // after the answer: a holder that lost its lock can never finalize over another's run.
        if !liveness.alive().await {
            return Err(Fail::Quiet("the lock was lost before the phase write"));
        }
        let version = store.setting_version().await;
        match store.finish_setup(version).await {
            Ok(()) => Ok(()),
            Err(FinishError::Fenced) => {
                Err(Fail::Quiet("the setting moved before the phase write"))
            }
            Err(FinishError::Threads(error)) => Err(runner_fail(&error, "runner_failed")),
        }
    }
}

#[async_trait]
impl SetupJob for LimaSetup {
    async fn run(&self, cancel: CancellationToken, liveness: Liveness) {
        if self.steps(&cancel, &liveness).await.is_ok() {
            tracing::info!(target: "lima_runner", "the Lima setup finished");
        }
    }
}
