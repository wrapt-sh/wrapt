//! The Lima flavour of the managed runner's supervisor (OV4i, ADR-0125 section 3, plan D2 to D6).
//!
//! The supervisor of [`crate::local_runner`] runs `wrapt-sandbox control --runner managed-lima` for
//! the Lima VM `wrapt-lima`. This module holds what differs from the managed local runner:
//!
//! * **The setting** ([`LimaSettings`]): the guarded setting `threads.lima_runner` maps its phase to
//!   [`ManagedSetting`] (`enabled` and `stopping` as for the local runner, plus `setting_up` for
//!   the phase `setup`, which the setup job runs in).
//! * **The status** ([`LimaStatus`]): the supervisor's runtime fields go to
//!   `threads.lima_runner_status` (`child_state`, `child_started_at`, `last_error`); the start is
//!   written only while a controller child is live (otherwise removed, so a dead controller is
//!   never Running); it never touches the setup `steps`, and it clears only an error it wrote
//!   itself.
//! * **The pre-start** ([`LimaLaunch`]): at every start `limactl` is there, the VM is started or
//!   reused (never created: a VM that is gone is `vm_missing`), the host guard follows the core
//!   URL's port, the image mirror runs and the thread image is present. The command is
//!   `control --runner managed-lima --core-url <url>` with an environment of `PATH`, `HOME`,
//!   `USER` and `LANG` only: no host-runner variable and no token (the supervisor adds it).
//! * **The facts** ([`LimaFacts`]): which computers can do this at all (D6).
//! * **The lock**: the advisory lock `lima_runner` ([`lock_key`]), apart from the local runner's.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use wrapt_lima::{
    LimaError, Tools, apply_guard, ensure_plane, image_present, start_vm, version_ok,
};
use wrapt_threads::ThreadsDeps;
use wrapt_threads::runner::lima::{self, LimaPhase, LimaRunnerSetting, VM_NAME};
use wrapt_threads_api::{
    LimaError as StatusError, LimaHostFacts, LimaImageSource, LimaRefusal, LimaRunnerHost,
    LimaRunnerState, LocalRunnerState, LocalRunnerStatus,
};

use crate::host_facts::HostFacts;
use crate::local_runner::{
    CoreUrl, Deps, Flavor, Launch, LaunchPlan, LaunchRefusal, Locator, LockSource, ManagedSetting,
    PgLock, Probe, RuntimeStatus, SettingSource, SetupJob, Spawner, StatusStore, Supervisor,
    Timings, TokenIssuer,
};

/// The name the advisory lock `lima_runner` is keyed by.
pub const LOCK_NAME: &str = "wrapt-lima-runner";

/// The variables copied from the server's environment into the controller's.
const PASS_THROUGH: [&str; 4] = ["PATH", "HOME", "USER", "LANG"];

/// The key of the advisory lock `lima_runner`: the first eight bytes of the SHA-256 of
/// `"wrapt-lima-runner"`, big endian, as an `i64`. It differs from the local runner's key, so the
/// two runners elect their lock holders apart.
#[must_use]
pub fn lock_key() -> i64 {
    let digest = Sha256::digest(LOCK_NAME.as_bytes());
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    i64::from_be_bytes(bytes)
}

// ---- The setting and the status ----------------------------------------------------------------------

/// The supervisor's view of the guarded setting.
#[must_use]
pub fn managed_setting(setting: &LimaRunnerSetting) -> ManagedSetting {
    ManagedSetting {
        enabled: matches!(setting.phase, LimaPhase::Enabled | LimaPhase::Stopping),
        stopping: setting.phase == LimaPhase::Stopping,
        service_account_id: setting.service_account_id,
        setting_up: setting.phase == LimaPhase::Setup,
    }
}

fn lima_state(state: LocalRunnerState) -> LimaRunnerState {
    match state {
        LocalRunnerState::Off => LimaRunnerState::Off,
        LocalRunnerState::Starting => LimaRunnerState::Starting,
        LocalRunnerState::Running => LimaRunnerState::Running,
        LocalRunnerState::Failed => LimaRunnerState::Failed,
        LocalRunnerState::Stopping => LimaRunnerState::Stopping,
    }
}

fn local_state(state: LimaRunnerState) -> LocalRunnerState {
    match state {
        LimaRunnerState::Off => LocalRunnerState::Off,
        LimaRunnerState::SettingUp | LimaRunnerState::Starting => LocalRunnerState::Starting,
        LimaRunnerState::Running => LocalRunnerState::Running,
        LimaRunnerState::Failed => LocalRunnerState::Failed,
        LimaRunnerState::Stopping => LocalRunnerState::Stopping,
    }
}

/// The longest error message the status keeps.
const MAX_ERROR: usize = 300;

/// The merge patch for `threads.lima_runner_status` that carries the holder's status: the
/// controller's state and start, and its error line. `wrote_error` remembers whether this store
/// wrote an error last, so it clears only its own: an error the setup job recorded stays. The
/// setup `steps` are never in the patch.
#[must_use]
pub fn status_patch(status: &RuntimeStatus, wrote_error: &mut bool) -> Value {
    let mut patch = json!({
        "child_state": lima_state(status.state),
        // Only while a controller child is live: a dead controller keeps no start, so the state
        // is never Running on the strength of an earlier announce.
        "child_started_at": status.child_started_at.filter(|_| status.live).map(|t| t.to_string()),
    });
    if let Some(message) = &status.last_error {
        let one_line = message.split_whitespace().collect::<Vec<_>>().join(" ");
        let clipped: String = one_line.chars().take(MAX_ERROR).collect();
        patch["last_error"] = json!({"step": null, "code": "controller", "message": clipped});
        *wrote_error = true;
    } else if *wrote_error {
        patch["last_error"] = Value::Null;
        *wrote_error = false;
    }
    patch
}

/// The guarded setting `threads.lima_runner`, re-read from the database at each poll.
pub struct LimaSettings(pub ThreadsDeps);

#[async_trait]
impl SettingSource for LimaSettings {
    async fn read(&self) -> Result<ManagedSetting, String> {
        self.0.settings.load().await.map_err(|e| e.to_string())?;
        Ok(managed_setting(&lima::setting(&self.0)))
    }

    async fn finish_disable(&self) -> Result<(), String> {
        lima::complete_disable(&self.0)
            .await
            .map_err(|e| e.to_string())
    }
}

/// The runtime status in the guarded key `threads.lima_runner_status`.
pub struct LimaStatus {
    deps: ThreadsDeps,
    wrote_error: Mutex<bool>,
}

impl LimaStatus {
    /// A store over the Threads handles.
    #[must_use]
    pub fn new(deps: ThreadsDeps) -> Self {
        Self {
            deps,
            wrote_error: Mutex::new(false),
        }
    }

    /// The state every process reports, as the API shows it.
    #[must_use]
    pub fn view(&self) -> LimaRunnerState {
        lima::state_of(
            &lima::setting(&self.deps),
            &lima::runtime_status(&self.deps),
        )
    }
}

#[async_trait]
impl StatusStore for LimaStatus {
    async fn write(&self, status: &RuntimeStatus) -> Result<(), String> {
        let patch = {
            let mut wrote = self.wrote_error.lock().map_err(|e| e.to_string())?;
            status_patch(status, &mut wrote)
        };
        lima::write_status(&self.deps, patch)
            .await
            .map_err(|e| e.to_string())
    }

    fn read(&self) -> LocalRunnerStatus {
        let stored = lima::runtime_status(&self.deps);
        LocalRunnerStatus {
            state: local_state(self.view()),
            last_error: stored.last_error.map(|e: StatusError| e.message),
        }
    }
}

/// The Threads module's view of the `managed-lima` profile.
pub struct LimaProbe(pub ThreadsDeps);

#[async_trait]
impl Probe for LimaProbe {
    async fn active_sandboxes(&self) -> Result<u64, String> {
        lima::active_sandboxes(&self.0)
            .await
            .map(|n| u64::try_from(n).unwrap_or(0))
            .map_err(|e| e.to_string())
    }

    async fn stop_sandboxes(&self) -> Result<u64, String> {
        lima::stop_managed_sandboxes(&self.0)
            .await
            .map(u64::from)
            .map_err(|e| e.to_string())
    }

    async fn announced_since(&self, since: wrapt_core::Timestamp) -> bool {
        lima::announced_since(&self.0, since)
    }
}

// ---- The pre-start -------------------------------------------------------------------------------------

/// The Lima flavour's [`Launch`]: the pre-start, run at every start so a reboot that stopped the
/// VM is repaired.
pub struct LimaLaunch {
    locator: Locator,
    vm: String,
    parent_env: BTreeMap<String, String>,
}

impl LimaLaunch {
    /// A launch for the VM `vm`. `locator` finds `limactl` (on its `path_env`) and the control
    /// plane's binary at every start; `parent_env` is the server's environment, read for the
    /// pass-through variables only.
    #[must_use]
    pub fn new(
        locator: Locator,
        vm: impl Into<String>,
        parent_env: BTreeMap<String, String>,
    ) -> Self {
        Self {
            locator,
            vm: vm.into(),
            parent_env,
        }
    }

    /// The real server: `wrapt-lima` and the process environment.
    #[must_use]
    pub fn system() -> Self {
        let env = PASS_THROUGH
            .iter()
            .filter_map(|name| {
                std::env::var(name)
                    .ok()
                    .map(|value| ((*name).to_owned(), value))
            })
            .collect();
        Self::new(Locator::system(), VM_NAME, env)
    }

    fn env(&self) -> Vec<(String, String)> {
        PASS_THROUGH
            .iter()
            .filter_map(|name| {
                self.parent_env
                    .get(*name)
                    .map(|value| ((*name).to_owned(), value.clone()))
            })
            .collect()
    }
}

fn fatal(code: &'static str, message: &str) -> LaunchRefusal {
    LaunchRefusal {
        code,
        message: message.to_owned(),
        fatal: true,
    }
}

fn retry(code: &'static str, error: &LimaError) -> LaunchRefusal {
    LaunchRefusal {
        code,
        message: error.to_string(),
        fatal: false,
    }
}

/// The port of `http://host:port`.
pub(crate) fn port_of(core_url: &str) -> Option<u16> {
    let authority = core_url.split_once("://")?.1.split('/').next()?;
    authority
        .rsplit_once(':')?
        .1
        .parse()
        .ok()
        .filter(|p| *p != 0)
}

#[async_trait]
impl Launch for LimaLaunch {
    async fn prepare(&self, core_url: &str) -> Result<LaunchPlan, LaunchRefusal> {
        // 1. limactl is there.
        let Some(limactl) =
            wrapt_host_toolchain::toolchain::find_in_path("limactl", &self.locator.path_env)
        else {
            return Err(fatal("lima_missing", "Lima is not installed on this Mac."));
        };
        // The control plane's binary is looked up at every start: one that appears later is used.
        let Some(program) = self.locator.sandbox() else {
            return Err(LaunchRefusal {
                code: "sandbox_missing",
                message: "The thread runner program was not found next to the server.".to_owned(),
                fatal: false,
            });
        };
        let Some(port) = port_of(core_url) else {
            return Err(LaunchRefusal {
                code: "core_url",
                message: "The address the runner reaches Wrapt on has no port.".to_owned(),
                fatal: false,
            });
        };
        // The steps run in a task of their own: a prepare that is dropped (the lock was lost, the
        // server is going down) cancels the token, and the steps stop what they started, the
        // whole process group of it, instead of leaving it behind.
        let cancel = CancellationToken::new();
        let guard = cancel.clone().drop_guard();
        let tools = Tools::new(limactl).with_cancel(cancel);
        let vm = self.vm.clone();
        let steps = tokio::spawn(async move { pre_start(&tools, &vm, port).await });
        let outcome = steps.await;
        guard.disarm();
        match outcome {
            Ok(Ok(())) => {}
            Ok(Err(refusal)) => return Err(refusal),
            Err(_) => {
                return Err(LaunchRefusal {
                    code: "pre_start",
                    message: "The Lima pre-start did not finish.".to_owned(),
                    fatal: false,
                });
            }
        }
        Ok(LaunchPlan {
            program,
            args: vec![
                "control".to_owned(),
                "--runner".to_owned(),
                lima::MANAGED_PROFILE.to_owned(),
                "--core-url".to_owned(),
                core_url.to_owned(),
            ],
            env: self.env(),
            // No record and no release: the Lima runner keeps today's lease rule.
            run_root: None,
        })
    }
}

/// Steps 2 to 5 of the pre-start.
async fn pre_start(tools: &Tools, vm: &str, port: u16) -> Result<(), LaunchRefusal> {
    // 2. The VM is started or reused, never created here.
    match start_vm(tools, vm).await {
        Ok(_) => {}
        Err(LimaError::VmMissing(_)) => {
            return Err(fatal("vm_missing", "The Lima VM is gone. Set it up again."));
        }
        Err(error) => return Err(retry("lima_vm", &error)),
    }
    // 3. The guard follows the listener's port, which can change at every server start.
    apply_guard(tools, vm, &port.to_string())
        .await
        .map_err(|e| retry("lima_guard", &e))?;
    // 4. The image mirror.
    ensure_plane(tools, vm).await.map_err(|e| match e {
        LimaError::PlaneBridge => fatal("plane_bridge", &e.to_string()),
        other => retry("lima_plane", &other),
    })?;
    // 5. The thread image.
    match image_present(tools, vm).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(fatal(
            "image_missing",
            "Set it up again to put the thread image back.",
        )),
        Err(error) => Err(retry("lima_image", &error)),
    }
}

// ---- The supervisor ---------------------------------------------------------------------------------------

/// Everything the Lima supervisor uses; tests pass fakes.
pub struct LimaParts {
    /// The child spawner.
    pub spawner: Arc<dyn Spawner>,
    /// The guarded setting.
    pub setting: Arc<dyn SettingSource>,
    /// The token issuer.
    pub tokens: Arc<dyn TokenIssuer>,
    /// The Threads probes.
    pub probe: Arc<dyn Probe>,
    /// The advisory lock `lima_runner`.
    pub lock: Arc<dyn LockSource>,
    /// The listener, shared with the managed local runner's supervisor.
    pub core: Arc<dyn CoreUrl>,
    /// The shared runtime status.
    pub status: Arc<dyn StatusStore>,
    /// The pre-start and the command.
    pub launch: Arc<dyn Launch>,
    /// The wall clock.
    pub clock: Arc<dyn wrapt_core::time::Clock>,
    /// The setup job; the supervisor runs it while the phase is `setup`.
    pub setup: Option<Arc<dyn SetupJob>>,
}

/// The supervisor of the Lima runner over `parts`.
#[must_use]
pub fn lima_supervisor(parts: LimaParts, timings: Timings) -> Arc<Supervisor> {
    Supervisor::with_flavor(
        Deps {
            spawner: parts.spawner,
            setting: parts.setting,
            tokens: parts.tokens,
            probe: parts.probe,
            lock: parts.lock,
            core: parts.core,
            status: parts.status,
            env: parts.launch,
            clock: parts.clock,
        },
        timings,
        Flavor::lima(parts.setup),
    )
}

/// The real Lima supervisor for `serve`: the real child, the guarded setting and status, identity
/// tokens, the Threads probes, the advisory lock `lima_runner` and the shared managed listener.
/// The setup job is C2's; pass `None` until it is wired.
#[must_use]
pub fn build_lima_supervisor(
    app: &crate::App,
    listener: Arc<dyn CoreUrl>,
    setup: Option<Arc<dyn SetupJob>>,
) -> Arc<Supervisor> {
    let platform = &app.platform;
    let threads = crate::modules::threads::deps(platform);
    lima_supervisor(
        LimaParts {
            spawner: Arc::new(crate::local_runner::ProcessSpawner),
            setting: Arc::new(LimaSettings(threads.clone())),
            status: Arc::new(LimaStatus::new(threads.clone())),
            tokens: Arc::new(crate::local_runner::IdentityTokens {
                identity: platform.identity.clone(),
                clock: platform.clock.clone(),
                actor: "local_runner",
            }),
            probe: Arc::new(LimaProbe(threads)),
            lock: Arc::new(PgLock::with_key(platform.db.pool().clone(), lock_key())),
            core: listener,
            launch: Arc::new(LimaLaunch::system()),
            clock: platform.clock.clone(),
            setup,
        },
        Timings::default(),
    )
}

// ---- Availability (plan D6) --------------------------------------------------------------------------------

/// What [`LimaFacts`] reads from the server's configuration.
#[derive(Debug, Clone, Default)]
pub struct LimaFactsInput {
    /// `[runners.lima] thread_image`: a published image pinned by digest.
    pub thread_image: Option<String>,
    /// `[runners.lima] source_dir`: a source tree with `images/thread/build.sh`.
    pub source_dir: Option<PathBuf>,
    /// The workspace root the server was built from (it exists only on the machine that built it).
    pub workspace_root: Option<PathBuf>,
}

impl LimaFactsInput {
    /// From the configuration, with the build-time workspace root.
    #[must_use]
    pub fn from_config(config: &wrapt_config::LimaRunnerSection) -> Self {
        Self {
            thread_image: config.thread_image.clone(),
            source_dir: config.source_dir.clone(),
            workspace_root: Some(PathBuf::from(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../.."
            ))),
        }
    }
}

/// The build script that marks a source tree.
const BUILD_SCRIPT: &str = "images/thread/build.sh";

/// Which computers can set up a Lima VM, and where the thread image would come from. Every command
/// goes through the injected [`HostFacts`] with a fixed argument vector, never a shell, and never
/// carries a person's input.
pub struct LimaFacts {
    host: Arc<HostFacts>,
    input: LimaFactsInput,
}

fn refusal(code: &str, message: &str) -> LimaRefusal {
    LimaRefusal {
        code: code.to_owned(),
        message: message.to_owned(),
    }
}

impl LimaFacts {
    /// Facts over a host and the configuration.
    #[must_use]
    pub fn new(host: Arc<HostFacts>, input: LimaFactsInput) -> Self {
        Self { host, input }
    }

    /// The source tree the thread image would be built from: `source_dir` when it holds
    /// `images/thread/build.sh`, else the workspace root the server was built from. `None` when
    /// a published image is configured (it comes first) or no tree has the script.
    #[must_use]
    pub fn source_tree(&self) -> Option<PathBuf> {
        if self.input.thread_image.is_some() {
            return None;
        }
        [&self.input.source_dir, &self.input.workspace_root]
            .into_iter()
            .flatten()
            .find(|dir| {
                self.host
                    .exists(&dir.join(BUILD_SCRIPT).display().to_string())
            })
            .cloned()
    }

    /// Where the thread image comes from.
    #[must_use]
    pub fn image_source(&self) -> LimaImageSource {
        if self.input.thread_image.is_some() {
            LimaImageSource::Published
        } else if self.source_tree().is_some() {
            LimaImageSource::Source
        } else {
            LimaImageSource::None
        }
    }

    /// What the setup job puts in the VM: the configured published image, else the source tree,
    /// else nothing. It follows [`image_source`](Self::image_source).
    #[must_use]
    pub fn image(&self) -> crate::lima_setup::ImageSource {
        use crate::lima_setup::ImageSource;
        if let Some(reference) = &self.input.thread_image {
            return ImageSource::Published(reference.clone());
        }
        self.source_tree()
            .map_or(ImageSource::None, ImageSource::Source)
    }

    /// The reasons this computer cannot set up Lima (empty when it can) and the image source.
    /// The first three checks end the list: on another OS, on an Intel Mac or on a Mac without
    /// virtualization nothing else is run, `limactl` least of all.
    pub async fn facts(&self) -> LimaHostFacts {
        let image_source = self.image_source();
        let early = |code: &str, message: &str| LimaHostFacts {
            reasons: vec![refusal(code, message)],
            image_source,
        };
        if self.host.os() != "macos" {
            return early(
                "unsupported_os",
                "A Lima VM on this computer is for Macs. Add another kind of runner with Add a machine.",
            );
        }
        if self.host.arch() != "aarch64" {
            return early(
                "unsupported_mac",
                "The Lima VM needs a Mac with Apple silicon.",
            );
        }
        if !self.host.hv_support().await {
            return early(
                "no_virtualization",
                "This Mac cannot run virtual machines. Virtualization is off or not available here.",
            );
        }
        let mut reasons = Vec::new();
        if self.host.in_container() != Some(false) {
            reasons.push(refusal(
                "server_in_container",
                "Wrapt runs in a container here, so it cannot start a VM on this computer.",
            ));
        }
        if self.host.is_root().await {
            reasons.push(refusal(
                "server_is_root",
                "Wrapt runs as the system administrator here. Lima refuses to run as root.",
            ));
        }
        let tools = self.host.tools().await.tools;
        if !tools.limactl.found {
            reasons.push(refusal(
                "lima_missing",
                "Lima is not installed on this Mac. Coming later: the Wrapt installer for Mac sets it up.",
            ));
        } else {
            let text = tools.limactl.version.clone().unwrap_or_default();
            if !version_ok(&text) {
                reasons.push(refusal(
                    "lima_version",
                    &format!(
                        "Wrapt needs Lima 2.2 or later (before 3). This Mac has {}.",
                        version_found(&text)
                    ),
                ));
            }
        }
        match image_source {
            LimaImageSource::None => reasons.push(refusal(
                "thread_image_unavailable",
                "This install has no thread image to put in the VM yet. It comes with a published release.",
            )),
            LimaImageSource::Source if !tools.docker.found => reasons.push(refusal(
                "docker_cli_missing",
                "Building the thread image needs the docker command on this Mac.",
            )),
            _ => {}
        }
        LimaHostFacts {
            reasons,
            image_source,
        }
    }
}

/// The version number in `limactl version 2.1.9`, or the whole line when none is found.
fn version_found(text: &str) -> String {
    text.split_whitespace()
        .find(|t| t.starts_with(|c: char| c.is_ascii_digit()))
        .unwrap_or(text.trim())
        .to_owned()
}

// ---- The server's seam (plan D2, D4) -----------------------------------------------------------------------

/// The server's [`LimaRunnerHost`]: availability from [`LimaFacts`], and the way to wake the
/// supervisor `serve` binds. Before a supervisor is bound (and in a process that does not serve) a
/// wake is a no-op: the lock holder sees the phase on its next poll anyway.
pub struct AppLimaRunner {
    facts: Arc<LimaFacts>,
    supervisor: OnceLock<Arc<Supervisor>>,
    kicks: AtomicU64,
}

impl AppLimaRunner {
    /// The seam over the host facts and the configuration.
    #[must_use]
    pub fn new(host: Arc<HostFacts>, input: LimaFactsInput) -> Self {
        Self {
            facts: Arc::new(LimaFacts::new(host, input)),
            supervisor: OnceLock::new(),
            kicks: AtomicU64::new(0),
        }
    }

    /// The facts the setup job asks for the thread image at every run.
    #[must_use]
    pub fn lima_facts(&self) -> Arc<LimaFacts> {
        self.facts.clone()
    }

    /// Binds the supervisor `serve` runs. Returns whether it was bound.
    pub fn bind(&self, supervisor: Arc<Supervisor>) -> bool {
        self.supervisor.set(supervisor).is_ok()
    }

    /// How many setup requests woke this seam, bound or not.
    #[must_use]
    pub fn kicks(&self) -> u64 {
        self.kicks.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl LimaRunnerHost for AppLimaRunner {
    async fn facts(&self) -> LimaHostFacts {
        self.facts.facts().await
    }

    fn kick(&self) {
        self.kicks.fetch_add(1, Ordering::SeqCst);
        let Some(supervisor) = self.supervisor.get().cloned() else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        // The start waits for the loop's turn (a drain can hold it): it never blocks the request.
        runtime.spawn(async move {
            if let Err(error) = supervisor.start().await {
                tracing::warn!(target: "lima_runner", code = %error.code, "the Lima runner could not be woken");
            }
        });
    }

    async fn stop(&self) {
        let Some(supervisor) = self.supervisor.get() else {
            return;
        };
        // Acknowledged at once; the drain itself is the loop's business.
        if let Err(error) = supervisor.stop().await {
            tracing::warn!(target: "lima_runner", code = %error.code, "the Lima runner could not be asked to stop");
        }
    }
}
