//! "Use this computer as a runner" (OV3, D5): gating, the runner agent's status, the address of
//! this computer and the steps that set the runner up. Pure logic behind the [`Commands`] trait
//! (the real one is `runnersys`); nothing here starts a process itself.
//!
//! The runner always runs threads in Docker (`--kind docker`): on a Mac inside one Lima VM
//! (`lima`), on Ubuntu through the installer run with `pkexec`. A `host` kind has no code path.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::Serialize;

use crate::lima::{self, GUEST_BINARY, GUEST_INSTALLER, PAIR_PORT, RUNNER_KIND, VM_NAME};
use crate::localserver::BoxFuture;
use crate::start::Platform;

/// The thread image this build was made for: a full `image@sha256:...` reference stamped at build
/// time through `WRAPT_DESKTOP_THREAD_IMAGE`. Development builds and releases made before the
/// image is published have none, and the runner card then says "Not available in this build".
pub const STAMPED_IMAGE: Option<&str> = option_env!("WRAPT_DESKTOP_THREAD_IMAGE");

const STATUS_TRIES: usize = 20;
const STATUS_PAUSE: Duration = Duration::from_secs(3);
const FAST: Duration = Duration::from_secs(30);
const SLOW: Duration = Duration::from_secs(30 * 60);
const COPY: Duration = Duration::from_secs(5 * 60);
const SHUTDOWN: Duration = Duration::from_secs(3 * 60);

const MSG_CREATE: &str = "The virtual machine could not be created.";
const MSG_START: &str = "The virtual machine could not be started.";
const MSG_INSTALL: &str = "The runner could not be installed.";
const MSG_CANNOT_READ: &str = "Cannot read the runner's state";
const MSG_PROMPT: &str = "The administrator prompt was closed or refused. Try again.";

/// Where the installer puts the unit of the runner on Linux (its existence means "installed").
pub const LINUX_UNIT: &str = "/etc/systemd/system/wrapt-runner.service";

fn lock<X>(m: &Mutex<X>) -> MutexGuard<'_, X> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------------------------

/// A command line to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    pub program: PathBuf,
    pub args: Vec<String>,
}

impl Cmd {
    #[must_use]
    pub fn new(program: &Path, args: &[&str]) -> Self {
        Self {
            program: program.to_path_buf(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
        }
    }
}

/// What a command answered. A command that could not be started has no code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    #[must_use]
    pub fn ok(stdout: &str) -> Self {
        Self {
            code: Some(0),
            stdout: stdout.to_owned(),
            stderr: String::new(),
        }
    }

    #[must_use]
    pub fn fail(code: i32, stderr: &str) -> Self {
        Self {
            code: Some(code),
            stdout: String::new(),
            stderr: stderr.to_owned(),
        }
    }

    fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// `pkexec` ends with 126 when the prompt was dismissed and 127 when it was refused.
    fn prompt_refused(&self) -> bool {
        matches!(self.code, Some(126 | 127))
    }

    /// The last line it said, for the page's detail line.
    fn detail(&self) -> Option<String> {
        let text = if self.stderr.trim().is_empty() {
            &self.stdout
        } else {
            &self.stderr
        };
        let line = text.lines().rev().find(|l| !l.trim().is_empty())?;
        let line: String = line
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(200)
            .collect();
        (!line.is_empty()).then_some(line)
    }
}

/// An interface of this computer with an IPv4 address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Iface {
    pub name: String,
    pub addr: Ipv4Addr,
}

/// What the runner mode needs from the computer (the shell's pattern: a fake in tests).
pub trait Commands: Send + Sync + 'static {
    /// `limactl`: `/opt/homebrew/bin`, `/usr/local/bin`, then `PATH`. Looked up every time, so
    /// "Try again" notices a Lima that was installed meanwhile.
    fn limactl(&self) -> Option<PathBuf>;
    /// `pkexec`, the desktop's graphical administrator prompt.
    fn pkexec(&self) -> Option<PathBuf>;
    /// The text of `/etc/os-release`.
    fn os_release(&self) -> Option<String>;
    /// The installer's unit of the runner exists (Linux).
    fn runner_installed(&self) -> bool;
    /// Runs one command; ends it after `timeout`.
    fn run<'a>(&'a self, cmd: &'a Cmd, timeout: Duration) -> BoxFuture<'a, Output>;
    /// Writes the Lima template into the app's data directory (owner only) and returns its path.
    ///
    /// # Errors
    /// The file could not be written.
    fn write_template(&self, text: &str) -> std::io::Result<PathBuf>;
    /// The IPv4 addresses of this computer's interfaces.
    fn interfaces(&self) -> BoxFuture<'_, Vec<Iface>>;
    /// Waits between two reads of the status.
    fn pause(&self, d: Duration) -> BoxFuture<'_, ()>;
}

// ---------------------------------------------------------------------------------------------
// Gating
// ---------------------------------------------------------------------------------------------

/// Whether, and if not why, the runner mode can start here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    Ready,
    /// "Not available in this build": no thread image stamped, no bundled runner files, or no
    /// pinned VM image for this Mac's architecture.
    Unavailable,
    /// A Mac without Lima.
    NoLima,
    /// Linux without `pkexec`.
    NoPkexec,
    /// Linux that is not Ubuntu 24.04.
    NotUbuntu,
    /// Windows: no runner mode yet.
    Windows,
}

/// What the gate reads.
#[derive(Debug, Clone, Copy)]
pub struct Facts<'a> {
    pub platform: Platform,
    pub arch: &'a str,
    pub thread_image: Option<&'a str>,
    /// The bundle carries the runner files.
    pub resources: bool,
    pub limactl: bool,
    pub pkexec: bool,
    pub os_release: Option<&'a str>,
}

/// `REF@sha256:<64 hex digits>`, the installer's rule.
#[must_use]
pub fn valid_thread_image(reference: &str) -> bool {
    let Some((name, digest)) = reference.split_once("@sha256:") else {
        return false;
    };
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._/:-".contains(c))
        && digest.len() == 64
        && digest
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

/// The stamped reference when there is a valid one.
#[must_use]
pub fn stamped_image(stamped: Option<&str>) -> Option<String> {
    stamped.filter(|s| valid_thread_image(s)).map(str::to_owned)
}

/// `ID=ubuntu` and `VERSION_ID=24.04` in the text of `/etc/os-release`.
#[must_use]
pub fn ubuntu_2404(os_release: &str) -> bool {
    let value = |key: &str| {
        os_release.lines().find_map(|line| {
            let (k, v) = line.split_once('=')?;
            (k == key).then(|| v.trim().trim_matches(['"', '\'']).to_owned())
        })
    };
    value("ID").as_deref() == Some("ubuntu") && value("VERSION_ID").as_deref() == Some("24.04")
}

/// The gate. Pure; the order is the order the reasons are reported in.
#[must_use]
pub fn gate(f: &Facts<'_>) -> Availability {
    if f.platform == Platform::Windows {
        return Availability::Windows;
    }
    if !f.thread_image.is_some_and(valid_thread_image) || !f.resources {
        return Availability::Unavailable;
    }
    match f.platform {
        Platform::Mac => {
            if lima::image_for(f.arch).is_none() {
                Availability::Unavailable
            } else if !f.limactl {
                Availability::NoLima
            } else {
                Availability::Ready
            }
        }
        _ => {
            if !f.os_release.is_some_and(ubuntu_2404) {
                Availability::NotUbuntu
            } else if !f.pkexec {
                Availability::NoPkexec
            } else {
                Availability::Ready
            }
        }
    }
}

/// `<resources>/runner` when the bundle carries both runner files.
#[must_use]
pub fn runner_dir(resources: Option<&Path>) -> Option<PathBuf> {
    let dir = resources?.join("runner");
    (dir.join("wrapt-sandbox").is_file() && dir.join("wrapt-install.sh").is_file()).then_some(dir)
}

// ---------------------------------------------------------------------------------------------
// The runner agent's status
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pairing {
    Unpaired,
    WaitingConfirmation,
    Paired,
}

/// `wrapt-sandbox runner status --json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerStatus {
    pub pairing: Pairing,
    pub fingerprint: Option<String>,
    pub code: Option<String>,
    /// An RFC 3339 time.
    pub expires_at: Option<String>,
    pub core_url: Option<String>,
    pub profile: Option<String>,
}

/// Reads the status: the last line that is a JSON object (a VM may print a warning first).
/// `None` for anything that is not a status.
#[must_use]
pub fn parse_status(text: &str) -> Option<RunnerStatus> {
    let line = text
        .lines()
        .rev()
        .find(|l| l.trim_start().starts_with('{'))?;
    let value: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let object = value.as_object()?;
    let pairing = match object.get("state")?.as_str()? {
        "unpaired" => Pairing::Unpaired,
        "waiting for confirmation" => Pairing::WaitingConfirmation,
        "paired" => Pairing::Paired,
        _ => return None,
    };
    // An absent value is none; a value that is not a short plain string makes the whole answer
    // unreadable (nothing odd is ever shown).
    let text_of = |key: &str, max: usize| -> Option<Option<String>> {
        match object.get(key) {
            None | Some(serde_json::Value::Null) => Some(None),
            Some(serde_json::Value::String(s))
                if s.len() <= max && !s.chars().any(char::is_control) =>
            {
                Some(Some(s.clone()))
            }
            Some(_) => None,
        }
    };
    Some(RunnerStatus {
        pairing,
        fingerprint: text_of("fingerprint", 120)?,
        code: text_of("code", 32)?,
        expires_at: text_of("code_expires_at", 40)?,
        core_url: text_of("core_url", 300)?,
        profile: text_of("profile", 80)?,
    })
}

// ---------------------------------------------------------------------------------------------
// The address of this computer
// ---------------------------------------------------------------------------------------------

/// The first IPv4 address that Wrapt could dial: not loopback, not link-local, and not on a
/// virtual interface of this computer (bridges, containers, tunnels).
#[must_use]
pub fn pick_address(interfaces: &[Iface]) -> Option<String> {
    const VIRTUAL: [&str; 11] = [
        "lo", "bridge", "docker", "br-", "veth", "vmnet", "utun", "awdl", "llw", "virbr", "tun",
    ];
    interfaces
        .iter()
        .find(|i| {
            !i.addr.is_loopback()
                && !i.addr.is_link_local()
                && !i.addr.is_unspecified()
                && !VIRTUAL.iter().any(|p| i.name.starts_with(p))
        })
        .map(|i| i.addr.to_string())
}

/// `ifconfig` (macOS): an interface line, then indented `inet <address> ...` lines.
#[must_use]
pub fn parse_ifconfig(text: &str) -> Vec<Iface> {
    let mut out = Vec::new();
    let mut name = None;
    for line in text.lines() {
        if !line.starts_with(char::is_whitespace) {
            name = line.split_once(':').map(|(n, _)| n.to_owned());
        } else if let (Some(name), Some(rest)) = (&name, line.trim().strip_prefix("inet "))
            && let Some(addr) = rest.split_whitespace().next().and_then(|a| a.parse().ok())
        {
            out.push(Iface {
                name: name.clone(),
                addr,
            });
        }
    }
    out
}

/// `ip -4 -o addr` (Linux): `2: enp3s0    inet 192.168.1.50/24 brd ...`.
#[must_use]
pub fn parse_ip_addr(text: &str) -> Vec<Iface> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let _index = words.next()?;
            let name = words.next()?.trim_end_matches(':').to_owned();
            if words.next()? != "inet" {
                return None;
            }
            let addr = words.next()?.split('/').next()?.parse().ok()?;
            Some(Iface { name, addr })
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Linux command lines
// ---------------------------------------------------------------------------------------------

/// The installer's runner mode through `pkexec`.
#[must_use]
pub fn linux_install(pkexec: &Path, installer: &Path, binary: &Path, thread_image: &str) -> Cmd {
    let installer = installer.to_string_lossy();
    let binary = binary.to_string_lossy();
    Cmd::new(
        pkexec,
        &[
            &installer,
            "--runner",
            "--kind",
            RUNNER_KIND,
            "--sandbox-binary",
            &binary,
            "--thread-image",
            thread_image,
        ],
    )
}

/// The runner agent's status through `pkexec` (the state directory belongs to its own user).
#[must_use]
pub fn linux_status(pkexec: &Path) -> Cmd {
    Cmd::new(
        pkexec,
        &[lima::GUEST_INSTALLED_BINARY, "runner", "status", "--json"],
    )
}

// ---------------------------------------------------------------------------------------------
// What the page reads
// ---------------------------------------------------------------------------------------------

/// What `runner.html` shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunnerView {
    /// `mac`, `linux` or `win`.
    pub computer: &'static str,
    pub availability: Availability,
    /// `none`, `preparing`, `pair`, `pending`, `paired`, `stopped`, `unknown` or `unreadable`.
    pub state: &'static str,
    pub steps: Vec<&'static str>,
    /// The step in progress, or the one that failed (1-based).
    pub step: usize,
    pub failed: bool,
    pub error: Option<String>,
    pub detail: Option<String>,
    /// The steps just ended (reported once): the page says the runner is ready to be paired.
    pub prepared: bool,
    pub address: Option<String>,
    pub port: u16,
    pub code: Option<String>,
    pub expires_at: Option<String>,
    pub fingerprint: Option<String>,
    pub core_url: Option<String>,
    pub profile: Option<String>,
    pub can_stop: bool,
    pub can_remove: bool,
    /// The page reads the state again every few seconds (not where every read asks for the
    /// administrator's password).
    pub auto_refresh: bool,
}

/// What the Start card knows between two reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cache {
    pub exists: bool,
    pub state: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunnerError {
    /// The runner mode cannot start here.
    NotAvailable,
    /// This computer's runner cannot be stopped or removed from the app.
    Unsupported,
    /// The command failed.
    Failed,
}

/// What the shell needs from the runner mode (object safe, so the shell tests use a fake).
pub trait RunnerControl: Send + Sync {
    /// Whether the runner mode can start here, and if not why (looked up fresh).
    fn availability(&self) -> Availability;
    fn cached(&self) -> Cache;
    fn refresh_exists(&self) -> BoxFuture<'_, ()>;
    fn view(&self, refresh: bool) -> BoxFuture<'_, RunnerView>;
    /// Starts the steps in the background (nothing when they run already or cannot start).
    fn prepare(&self);
    fn stop(&self) -> BoxFuture<'_, Result<(), RunnerError>>;
    fn remove(&self) -> BoxFuture<'_, Result<(), RunnerError>>;
}

// ---------------------------------------------------------------------------------------------
// The runner
// ---------------------------------------------------------------------------------------------

/// What the runner mode is built from.
#[derive(Debug, Clone)]
pub struct Config {
    pub platform: Platform,
    /// `std::env::consts::ARCH`.
    pub arch: String,
    /// The validated stamped thread image.
    pub thread_image: Option<String>,
    /// `<resources>/runner`, when the bundle carries it.
    pub resources: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Flow {
    Idle,
    Preparing {
        step: usize,
    },
    Failed {
        step: usize,
        message: String,
        detail: Option<String>,
    },
    /// Ended well; reported once by the next view.
    Done,
}

struct Inner<C> {
    commands: C,
    config: Config,
    flow: Mutex<Flow>,
    /// The last status read (Linux shows it between "Refresh" reads).
    last: Mutex<Option<RunnerStatus>>,
    cache: Mutex<Cache>,
}

/// The runner mode of this computer.
pub struct Runner<C: Commands>(Arc<Inner<C>>);

impl<C: Commands> Clone for Runner<C> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

fn steps_of(platform: Platform) -> Vec<&'static str> {
    if platform == Platform::Mac {
        vec![
            "Creating the virtual machine",
            "Installing the runner",
            "Starting the runner",
        ]
    } else {
        vec!["Installing the runner", "Starting the runner"]
    }
}

const fn computer_of(platform: Platform) -> &'static str {
    match platform {
        Platform::Mac => "mac",
        Platform::Linux => "linux",
        Platform::Windows => "win",
    }
}

impl<C: Commands> Runner<C> {
    #[must_use]
    pub fn new(commands: C, config: Config) -> Self {
        Self(Arc::new(Inner {
            commands,
            config,
            flow: Mutex::new(Flow::Idle),
            last: Mutex::new(None),
            cache: Mutex::new(Cache::default()),
        }))
    }

    fn mac(&self) -> bool {
        self.0.config.platform == Platform::Mac
    }

    #[must_use]
    pub fn availability(&self) -> Availability {
        let c = &self.0.config;
        let os = self.0.commands.os_release();
        gate(&Facts {
            platform: c.platform,
            arch: &c.arch,
            thread_image: c.thread_image.as_deref(),
            resources: c.resources.is_some(),
            limactl: self.0.commands.limactl().is_some(),
            pkexec: self.0.commands.pkexec().is_some(),
            os_release: os.as_deref(),
        })
    }

    fn set_flow(&self, flow: Flow) {
        *lock(&self.0.flow) = flow;
    }

    fn set_cache(&self, exists: bool, state: Option<&'static str>) {
        *lock(&self.0.cache) = Cache { exists, state };
    }

    fn blank_view(&self, availability: Availability) -> RunnerView {
        RunnerView {
            computer: computer_of(self.0.config.platform),
            availability,
            state: "none",
            steps: steps_of(self.0.config.platform),
            step: 0,
            failed: false,
            error: None,
            detail: None,
            prepared: false,
            address: None,
            port: PAIR_PORT,
            code: None,
            expires_at: None,
            fingerprint: None,
            core_url: None,
            profile: None,
            can_stop: false,
            can_remove: false,
            auto_refresh: self.mac(),
        }
    }

    // --- the steps ---

    /// Marks the steps as started. `false` when they run already or cannot start here.
    pub fn begin(&self) -> bool {
        if self.availability() != Availability::Ready {
            return false;
        }
        let mut flow = lock(&self.0.flow);
        if matches!(*flow, Flow::Preparing { .. }) {
            return false;
        }
        *flow = Flow::Preparing { step: 1 };
        true
    }

    fn step(&self, n: usize) {
        self.set_flow(Flow::Preparing { step: n });
    }

    fn fail(&self, step: usize, message: &str, out: Option<&Output>) {
        let message = if out.is_some_and(Output::prompt_refused) {
            MSG_PROMPT
        } else {
            message
        };
        self.set_flow(Flow::Failed {
            step,
            message: message.to_owned(),
            detail: out.and_then(Output::detail),
        });
    }

    /// The steps. `begin` first; ends in `Done` or `Failed`.
    pub async fn run(&self) {
        if self.mac() {
            self.run_mac().await;
        } else {
            self.run_linux().await;
        }
    }

    async fn exec(&self, cmd: &Cmd, timeout: Duration) -> Output {
        self.0.commands.run(cmd, timeout).await
    }

    /// `Some(None)`: no VM; `None`: the list could not be read.
    async fn find_vm(&self, lima: &Path) -> Option<Option<lima::Vm>> {
        let out = self.exec(&lima::list(lima), FAST).await;
        if !out.success() {
            return None;
        }
        let vms = lima::parse_list(&out.stdout)?;
        Some(vms.into_iter().find(|v| v.name == VM_NAME))
    }

    async fn read_status(&self) -> Option<RunnerStatus> {
        let cmd = if self.mac() {
            lima::status(&self.0.commands.limactl()?)
        } else {
            linux_status(&self.0.commands.pkexec()?)
        };
        let out = self.exec(&cmd, FAST).await;
        if !out.success() {
            return None;
        }
        parse_status(&out.stdout)
    }

    async fn run_mac(&self) {
        let c = &self.0.config;
        let (Some(lima), Some(resources), Some(image), Some(pinned)) = (
            self.0.commands.limactl(),
            c.resources.as_ref(),
            c.thread_image.as_ref(),
            lima::image_for(&c.arch),
        ) else {
            self.fail(1, MSG_CREATE, None);
            return;
        };
        // 1: the virtual machine.
        self.step(1);
        let Some(vm) = self.find_vm(&lima).await else {
            self.fail(1, MSG_CREATE, None);
            return;
        };
        let existed = vm.is_some();
        match vm {
            Some(vm) if vm.running => {}
            Some(_) => {
                let out = self.exec(&lima::start_existing(&lima), SLOW).await;
                if !out.success() {
                    self.fail(1, MSG_START, Some(&out));
                    return;
                }
            }
            None => {
                let Ok(template) = self.0.commands.write_template(&lima::template(&pinned)) else {
                    self.fail(1, MSG_CREATE, None);
                    return;
                };
                let out = self.exec(&lima::start_new(&lima, &template), SLOW).await;
                if !out.success() {
                    self.fail(1, MSG_CREATE, Some(&out));
                    return;
                }
            }
        }
        // 2: the runner, unless an existing VM already has one that answers.
        self.step(2);
        if !(existed && self.read_status().await.is_some()) {
            for (file, guest) in [
                ("wrapt-sandbox", GUEST_BINARY),
                ("wrapt-install.sh", GUEST_INSTALLER),
            ] {
                let out = self
                    .exec(&lima::copy_in(&lima, &resources.join(file), guest), COPY)
                    .await;
                if !out.success() {
                    self.fail(2, MSG_INSTALL, Some(&out));
                    return;
                }
            }
            let out = self.exec(&lima::install(&lima, image), SLOW).await;
            if !out.success() {
                self.fail(2, MSG_INSTALL, Some(&out));
                return;
            }
        }
        // 3: until it reports a code or a pairing.
        self.step(3);
        let mut last = None;
        for attempt in 0..STATUS_TRIES {
            if attempt > 0 {
                self.0.commands.pause(STATUS_PAUSE).await;
            }
            if let Some(status) = self.read_status().await {
                let ready = status.code.is_some() || status.pairing != Pairing::Unpaired;
                last = Some(status);
                if ready {
                    break;
                }
            }
        }
        self.finish(3, last);
    }

    async fn run_linux(&self) {
        let c = &self.0.config;
        let (Some(pkexec), Some(resources), Some(image)) = (
            self.0.commands.pkexec(),
            c.resources.as_ref(),
            c.thread_image.as_ref(),
        ) else {
            self.fail(1, MSG_INSTALL, None);
            return;
        };
        self.step(1);
        let cmd = linux_install(
            &pkexec,
            &resources.join("wrapt-install.sh"),
            &resources.join("wrapt-sandbox"),
            image,
        );
        let out = self.exec(&cmd, SLOW).await;
        if !out.success() {
            self.fail(1, MSG_INSTALL, Some(&out));
            return;
        }
        // One read: every read is an administrator prompt. "Refresh" reads again.
        self.step(2);
        let out = self.exec(&linux_status(&pkexec), FAST).await;
        if out.prompt_refused() {
            self.fail(2, MSG_CANNOT_READ, Some(&out));
            return;
        }
        let status = out.success().then(|| parse_status(&out.stdout)).flatten();
        self.finish(2, status);
    }

    fn finish(&self, step: usize, status: Option<RunnerStatus>) {
        let Some(status) = status else {
            self.fail(step, MSG_CANNOT_READ, None);
            return;
        };
        self.set_cache(true, Some(state_of(status.pairing)));
        *lock(&self.0.last) = Some(status);
        self.set_flow(Flow::Done);
    }

    // --- what is read ---

    fn apply(view: &mut RunnerView, status: &RunnerStatus) {
        view.state = state_of(status.pairing);
        view.fingerprint.clone_from(&status.fingerprint);
        view.code.clone_from(&status.code);
        view.expires_at.clone_from(&status.expires_at);
        view.core_url.clone_from(&status.core_url);
        view.profile.clone_from(&status.profile);
    }

    /// The state now. Reads the VM on a Mac every time; on Linux the runner is read only when
    /// `refresh` asks (each read is an administrator prompt).
    pub async fn view(&self, refresh: bool) -> RunnerView {
        let availability = self.availability();
        let mut view = self.blank_view(availability);
        if availability != Availability::Ready {
            self.set_cache(false, None);
            return view;
        }
        let flow = lock(&self.0.flow).clone();
        match flow {
            Flow::Preparing { step } => {
                view.state = "preparing";
                view.step = step;
                view.can_remove = false;
                return view;
            }
            Flow::Failed {
                step,
                message,
                detail,
            } => {
                view.state = "preparing";
                view.step = step;
                view.failed = true;
                view.error = Some(message);
                view.detail = detail;
                view.can_remove = self.mac();
                return view;
            }
            Flow::Done => {
                view.prepared = true;
                self.set_flow(Flow::Idle);
            }
            Flow::Idle => {}
        }
        if self.mac() {
            self.mac_state(&mut view).await;
        } else {
            self.linux_state(&mut view, refresh).await;
        }
        if view.state == "pair" {
            view.address = pick_address(&self.0.commands.interfaces().await);
        }
        let exists = view.state != "none";
        let known = matches!(view.state, "pair" | "pending" | "paired" | "stopped");
        self.set_cache(exists, known.then_some(view.state));
        view
    }

    async fn mac_state(&self, view: &mut RunnerView) {
        let Some(lima) = self.0.commands.limactl() else {
            return;
        };
        match self.find_vm(&lima).await {
            None => {
                view.state = "unreadable";
                view.error = Some(MSG_CANNOT_READ.to_owned());
            }
            Some(None) => {
                *lock(&self.0.last) = None;
            }
            Some(Some(vm)) if !vm.running => {
                view.state = "stopped";
                view.can_remove = true;
            }
            Some(Some(_)) => {
                view.can_stop = true;
                view.can_remove = true;
                match self.read_status().await {
                    Some(status) => Self::apply(view, &status),
                    None => {
                        view.state = "unreadable";
                        view.error = Some(MSG_CANNOT_READ.to_owned());
                    }
                }
            }
        }
    }

    async fn linux_state(&self, view: &mut RunnerView, refresh: bool) {
        let known = lock(&self.0.last).clone();
        if !self.0.commands.runner_installed() && known.is_none() {
            return;
        }
        if refresh {
            let Some(pkexec) = self.0.commands.pkexec() else {
                return;
            };
            let out = self.exec(&linux_status(&pkexec), FAST).await;
            match out.success().then(|| parse_status(&out.stdout)).flatten() {
                Some(status) => {
                    Self::apply(view, &status);
                    *lock(&self.0.last) = Some(status);
                }
                None => {
                    view.state = "unreadable";
                    view.error = Some(if out.prompt_refused() {
                        MSG_PROMPT.to_owned()
                    } else {
                        MSG_CANNOT_READ.to_owned()
                    });
                }
            }
        } else if let Some(status) = known {
            Self::apply(view, &status);
        } else {
            view.state = "unknown";
        }
    }

    /// What the Start card shows: whether a runner is set up here, and its state when that is
    /// cheap to know (a Mac reads its VM, Linux the unit file).
    pub async fn refresh_exists(&self) {
        if self.availability() != Availability::Ready {
            self.set_cache(false, None);
            return;
        }
        if matches!(
            *lock(&self.0.flow),
            Flow::Preparing { .. } | Flow::Failed { .. }
        ) {
            self.set_cache(true, Some("preparing"));
            return;
        }
        if !self.mac() {
            let status = lock(&self.0.last).clone();
            let exists = self.0.commands.runner_installed() || status.is_some();
            self.set_cache(exists, status.map(|s| state_of(s.pairing)));
            return;
        }
        let Some(lima) = self.0.commands.limactl() else {
            return;
        };
        match self.find_vm(&lima).await {
            Some(Some(vm)) if vm.running => {
                let state = self.read_status().await.map(|s| state_of(s.pairing));
                self.set_cache(true, state);
            }
            Some(Some(_)) => self.set_cache(true, Some("stopped")),
            Some(None) => self.set_cache(false, None),
            None => {}
        }
    }

    #[must_use]
    pub fn cached(&self) -> Cache {
        *lock(&self.0.cache)
    }

    /// "Stop runner" (a Mac: stops the VM).
    ///
    /// # Errors
    /// [`RunnerError`].
    pub async fn stop(&self) -> Result<(), RunnerError> {
        let lima = self.control_lima()?;
        let out = self.exec(&lima::stop(&lima), SHUTDOWN).await;
        if !out.success() {
            return Err(RunnerError::Failed);
        }
        self.set_flow(Flow::Idle);
        self.set_cache(true, Some("stopped"));
        Ok(())
    }

    /// "Remove runner" (a Mac: deletes the VM and everything in it).
    ///
    /// # Errors
    /// [`RunnerError`].
    pub async fn remove(&self) -> Result<(), RunnerError> {
        let lima = self.control_lima()?;
        let out = self.exec(&lima::delete(&lima), SHUTDOWN).await;
        if !out.success() {
            return Err(RunnerError::Failed);
        }
        self.set_flow(Flow::Idle);
        *lock(&self.0.last) = None;
        self.set_cache(false, None);
        Ok(())
    }

    fn control_lima(&self) -> Result<PathBuf, RunnerError> {
        if self.availability() != Availability::Ready {
            return Err(RunnerError::NotAvailable);
        }
        if !self.mac() {
            return Err(RunnerError::Unsupported);
        }
        self.0.commands.limactl().ok_or(RunnerError::NotAvailable)
    }
}

const fn state_of(pairing: Pairing) -> &'static str {
    match pairing {
        Pairing::Unpaired => "pair",
        Pairing::WaitingConfirmation => "pending",
        Pairing::Paired => "paired",
    }
}

impl<C: Commands> RunnerControl for Runner<C> {
    fn availability(&self) -> Availability {
        Self::availability(self)
    }

    fn cached(&self) -> Cache {
        Self::cached(self)
    }

    fn refresh_exists(&self) -> BoxFuture<'_, ()> {
        Box::pin(Self::refresh_exists(self))
    }

    fn view(&self, refresh: bool) -> BoxFuture<'_, RunnerView> {
        Box::pin(Self::view(self, refresh))
    }

    fn prepare(&self) {
        if self.begin() {
            let runner = self.clone();
            tokio::spawn(async move { runner.run().await });
        }
    }

    fn stop(&self) -> BoxFuture<'_, Result<(), RunnerError>> {
        Box::pin(Self::stop(self))
    }

    fn remove(&self) -> BoxFuture<'_, Result<(), RunnerError>> {
        Box::pin(Self::remove(self))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[path = "runnermode_tests.rs"]
mod tests;
