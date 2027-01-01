//! The machine side of OV4b pairing: `wrapt-sandbox runner run|status|pair` (plan 2026-12-02,
//! D9, review M1, M4 and M6).
//!
//! `runner run --kind k8s` is the Kubernetes mode (OV4d D6): the runner chart's Deployment runs
//! it in the cluster. It claims a pairing token it reads from a read-only mounted file and never
//! deletes, reports the namespace's identity (the very value its control plane announces later),
//! serves the namespace it runs in with the pod's own service account, and listens for the thread
//! pods on all addresses. It never shows a pairing code: a cluster is not found on a network.
//! It reports the link versions: a claim answered with a link runs over the runner link (the
//! thread forwards on `0.0.0.0` open link streams), one answered without keeps the direct mode.
//!
//! `runner run --wait-for-wrapt` (OV4d2) is the same agent for a server Wrapt creates when it has
//! no address of its own: it holds the one-time token and Wrapt's public key, serves the token
//! form of the pairing handshake and lets Wrapt dial it (`wait.rs`).
//!
//! `runner run` is the unit's command. Without an account token it pairs: it shows a one-time
//! code (the listener Wrapt dials) or claims a pairing token (it dials Wrapt), then polls the
//! signed `status` call until an admin has confirmed the key fingerprint, and only then stores
//! the account token. With a token it runs the control loop in-process, plus the two thread
//! forwards. Secrets are never in argv or in a log: the code is shown only by `runner status`,
//! tokens live in `0600` files.

pub mod forward;
pub mod home;
mod home_dial;
pub(crate) mod home_journal;
pub mod link;
mod moved;
pub mod state;
mod wait;

use std::{
    future::Future,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime},
};

use secrecy::SecretString;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use wrapt_runner_link::{
    Backoff, BackoffPreset, EndedState, PeerKey, RunnerLink, SUPPORTED_VERSIONS,
};
use wrapt_runner_pairing::{
    DEFAULT_PAIR_PORT, K8sSettings, LinkDirection, LinkInfo, MachineKey, MachineSession, Metadata,
    PairingState, PairingToken, StatusResponse, canonical_json,
    discovery::Advertiser,
    server::{Clock, machine_router_with_interval},
    sign_claim, sign_status,
};
use wrapt_threads_api::internal::{
    PAIRING_CLAIM_PATH, PAIRING_STATUS_PATH, PairingClaimResponse, PairingProblem, is_own_docker,
    paths,
};

pub use self::forward::TlsTrust;
pub use self::wait::WaitSettings;
use self::{
    link::{LinkFile, LinkParams, LinkService, Note, ThreadPort},
    state::{CodeFile, PairingFile, Paths, RunnerFile, WaitFile},
};
use crate::{
    cli::{
        CliError, Command, ControlOptions, K8sOptions, ProviderKind, RunnerCommand, RuntimeKind,
        Scope, build_served_profiles, connect_docker, control_core, docker_profile, serve_until,
    },
    control::core_client::CoreError,
    local::RecordedDocker,
    local::docker::{DockerError, DockerOps},
    runner::{
        RunnerError, SecretResolver,
        calls::{CallRecord, Computer},
    },
};

/// What a paired machine can be backed by. `host` is deliberately not a kind (ADR-0125).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, clap::ValueEnum)]
pub enum RunnerKind {
    /// Docker Engine on this machine.
    #[default]
    Docker,
    /// Docker inside a Lima VM on this machine.
    Lima,
    /// A Kubernetes cluster: the agent runs in a pod and serves its own namespace (OV4d).
    #[value(name = "k8s")]
    K8s,
}

/// What a cluster agent takes from its pod: the namespace (downward API), the thread image and
/// the optional classes the chart sets (OV4d D6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct K8sAgent {
    pub namespace: String,
    pub thread_image: String,
    pub service_account: Option<String>,
    /// `sysbox` or `kata`, from the RuntimeClass name the chart passes.
    pub runtime: Option<String>,
    pub storage_class: Option<String>,
    pub snapshot_class: Option<String>,
    /// Where thread pods may run: none by default, the cluster's own scheduling.
    pub node_selector: crate::cli::NodeSelector,
    pub tolerations: crate::cli::Tolerations,
    /// The mounted pairing token: read, never deleted.
    pub token_file: std::path::PathBuf,
}

/// The address thread pods dial in a cluster: the runner's forward service (the chart's
/// `wrapt-runner-forward`, port 8081) in the namespace.
#[must_use]
pub fn k8s_guest_core_url(namespace: &str) -> String {
    format!("http://wrapt-runner-forward.{namespace}.svc:8081")
}

impl K8sAgent {
    fn from_env(
        env: &dyn Fn(&str) -> Option<String>,
        token_file: std::path::PathBuf,
    ) -> Result<Self, CliError> {
        let get = |name: &str| {
            env(name)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let need = |name: &str, why: &str| {
            get(name).ok_or_else(|| fail(format!("{name} is not set: {why}")))
        };
        let runtime = match get("WRAPT_RUNNER_RUNTIME_CLASS") {
            None => None,
            Some(class) => {
                let lower = class.to_ascii_lowercase();
                if lower.starts_with("kata") {
                    Some("kata".to_owned())
                } else if lower.starts_with("sysbox") {
                    Some("sysbox".to_owned())
                } else {
                    return Err(fail(
                        "WRAPT_RUNNER_RUNTIME_CLASS names a RuntimeClass this runner does not know: use sysbox-runc or kata",
                    ));
                }
            }
        };
        let node_selector = match get("WRAPT_RUNNER_NODE_SELECTOR") {
            Some(v) => crate::cli::node_selector(&v)
                .map_err(|e| fail(format!("WRAPT_RUNNER_NODE_SELECTOR: {e}")))?,
            None => crate::cli::NodeSelector(Vec::new()),
        };
        let tolerations = match get("WRAPT_RUNNER_TOLERATIONS") {
            Some(v) => crate::cli::tolerations(&v)
                .map_err(|e| fail(format!("WRAPT_RUNNER_TOLERATIONS: {e}")))?,
            None => crate::cli::Tolerations(Vec::new()),
        };
        Ok(Self {
            namespace: need(
                "POD_NAMESPACE",
                "the chart sets it from the pod's namespace",
            )?,
            thread_image: need(
                "WRAPT_RUNNER_THREAD_IMAGE",
                "the chart sets it from its threadImage value",
            )?,
            service_account: get("WRAPT_RUNNER_THREAD_SERVICE_ACCOUNT"),
            runtime,
            storage_class: get("WRAPT_RUNNER_STORAGE_CLASS"),
            snapshot_class: get("WRAPT_RUNNER_SNAPSHOT_CLASS"),
            node_selector,
            tolerations,
            token_file,
        })
    }
}

/// Everything `runner run` takes from the command line.
#[derive(Clone, Debug)]
pub struct AgentSettings {
    pub state_dir: std::path::PathBuf,
    pub runtime_dir: std::path::PathBuf,
    pub docker_host: String,
    pub kind: RunnerKind,
    pub pair_listen: SocketAddr,
    pub forward_ip: IpAddr,
    pub server: Option<String>,
    /// `--wait-for-wrapt`: serve the token join instead of claiming the token (OV4d2).
    pub wait: Option<WaitSettings>,
    /// Present for `--kind k8s`: the pod's settings.
    pub k8s: Option<K8sAgent>,
    pub concurrency: u16,
    pub tunnel_ca_dir: Option<std::path::PathBuf>,
    pub tunnel_addr: Option<String>,
    pub tunnel_server_name: Option<String>,
    pub hostname: String,
}

/// The forward address of the remote host (ADR-0092); the profile's guest core URL names it.
const FORWARD_IP: &str = "10.209.255.1";

impl AgentSettings {
    /// # Errors
    /// The command is not `runner run`, or `--docker-host` is missing.
    pub fn from_command(cmd: &Command) -> Result<Self, CliError> {
        Self::from_command_with_env(cmd, &|name| std::env::var(name).ok())
    }

    /// [`Self::from_command`] over the environment reader `env` (the pod's variables for
    /// `--kind k8s`).
    ///
    /// # Errors
    /// As [`Self::from_command`], and a Kubernetes agent without its namespace or thread image.
    pub fn from_command_with_env(
        cmd: &Command,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self, CliError> {
        let Scope::Runner {
            command: RunnerCommand::Run(args),
        } = &cmd.command
        else {
            return Err(CliError::Request("expected runner run".into()));
        };
        if args.kind == RunnerKind::K8s {
            let token_file = args
                .pairing_token_file
                .clone()
                .unwrap_or_else(|| args.state_dir.join("pairing-token"));
            return Ok(Self {
                wait: wait::settings(args, &token_file)?,
                state_dir: args.state_dir.clone(),
                runtime_dir: args.runtime_dir.clone(),
                docker_host: String::new(),
                kind: args.kind,
                pair_listen: args.pair_listen,
                // The thread pods reach the pod through its service: every address.
                forward_ip: IpAddr::from([0, 0, 0, 0]),
                server: args.server.clone(),
                k8s: Some(K8sAgent::from_env(env, token_file)?),
                concurrency: args.concurrency,
                tunnel_ca_dir: args.tunnel_ca_dir.clone(),
                tunnel_addr: args.tunnel_addr.clone(),
                tunnel_server_name: args.tunnel_server_name.clone(),
                hostname: detect_hostname(),
            });
        }
        if args.pairing_token_file.is_some() {
            return Err(fail("--pairing-token-file is for --kind k8s"));
        }
        let docker_host = cmd
            .docker_host
            .clone()
            .filter(|h| !h.is_empty())
            .ok_or_else(|| {
                CliError::Request(
                    "--docker-host is required (this machine's Docker endpoint, or the Lima VM's socket)"
                        .into(),
                )
            })?;
        if !args.forward_ip.is_loopback() && args.forward_ip.to_string() != FORWARD_IP {
            return Err(CliError::Request(format!(
                "--forward-ip must be {FORWARD_IP}: the profile tells guests to dial it"
            )));
        }
        Ok(Self {
            wait: wait::settings(
                args,
                &Paths::new(&args.state_dir, &args.runtime_dir).pairing_token(),
            )?,
            state_dir: args.state_dir.clone(),
            runtime_dir: args.runtime_dir.clone(),
            docker_host,
            kind: args.kind,
            pair_listen: args.pair_listen,
            forward_ip: args.forward_ip,
            server: args.server.clone(),
            k8s: None,
            concurrency: args.concurrency,
            tunnel_ca_dir: args.tunnel_ca_dir.clone(),
            tunnel_addr: args.tunnel_addr.clone(),
            tunnel_server_name: args.tunnel_server_name.clone(),
            hostname: detect_hostname(),
        })
    }
}

fn detect_hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|h| h.trim().to_owned())
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok().filter(|h| !h.is_empty()))
        .unwrap_or_else(|| "machine".into())
}

/// What happened, for tests and for nothing else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentEvent {
    /// The pairing listener is up and the code file is written.
    Listening(SocketAddr),
    /// Wrapt dialed in with the code; the pairing is stored.
    Joined,
    /// The pairing token was claimed; the pairing is stored and the token file deleted.
    Claimed,
    /// `status` answered `pending`.
    Pending,
    /// The pairing was cancelled or never recorded: forgotten, a new code follows.
    Forgotten,
    /// `status` answered `confirmed`; the token and the runner description are stored.
    Confirmed,
    /// The control loop and the forwards are starting.
    Serving,
    /// The link service started (OV4c): the address it serves the link on (`wrapt_dials`), or
    /// `None` when this machine dials Wrapt.
    LinkStarted(Option<SocketAddr>),
    /// A link was accepted and is up.
    LinkUp,
    /// The live link ended.
    LinkDown,
    /// Wrapt refused the machine's signed request, and the machine's clock is the likely reason:
    /// Wrapt's time minus this machine's, in seconds (negative: this machine is ahead), when
    /// Wrapt's answer gave its time. The agent tries again.
    ProofRefused { clock_offset_secs: Option<i64> },
    /// The core forward (port 8081) is bound.
    CoreForward(SocketAddr),
    /// The console forward (port 8091) is bound.
    ConsoleForward(SocketAddr),
}

/// How [`run_agent`] ended without an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentEnd {
    /// The stop signal arrived.
    Stopped,
}

/// Which state write the agent task is about to make (a test seam).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateWrite {
    /// `pairing.json` gets `acknowledged_at`.
    Acknowledge,
    /// The confirmed pairing's `core-token` and `runner.json` are stored.
    Confirmation,
}

/// The hook type of [`AgentTuning::before_state_write`] (a test seam).
pub type StateWriteHook =
    Arc<dyn Fn(StateWrite) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// Timing and test hooks. The defaults are the production values.
#[derive(Clone)]
pub struct AgentTuning {
    /// Awaited just before the agent task writes `pairing.json` (acknowledge) or the
    /// confirmation; tests only.
    pub before_state_write: Option<StateWriteHook>,
    /// The time source (signatures, code lifetime, the grace period).
    pub clock: Clock,
    pub events: Option<mpsc::UnboundedSender<AgentEvent>>,
    /// `404 unknown_pairing` for this long after the join: forget the pairing.
    pub unknown_grace: Duration,
    /// The first and the longest wait between `status` calls.
    pub poll_initial: Duration,
    pub poll_max: Duration,
    /// How often the code file is refreshed (a code is replaced after 5 wrong tries).
    pub code_refresh: Duration,
    /// Per request to the core.
    pub http_timeout: Duration,
    /// The listener's minimum interval between two `hello`s from one source.
    pub hello_interval: Duration,
    /// Advertise on the local network (mDNS) while unpaired.
    pub advertise: bool,
    pub core_forward_port: u16,
    pub console_forward_port: u16,
    pub forward_trust: TlsTrust,
    /// A kubeconfig document for a Kubernetes agent, for tests; `None` is the pod's own service
    /// account.
    pub kubeconfig: Option<String>,
    /// The reconnect schedule of a machine that dials Wrapt.
    pub link_backoff: Backoff,
    /// How often a busy thread port is bound again (the SSH tunnel still up).
    pub forward_retry: Duration,
    /// The home routes of the agent stream (OV4g2).
    pub home: home::HomeTuning,
    /// The computer this process runs on, when what it knows about it can show that the processes
    /// before it have ended (Linux).
    pub computer: Option<Computer>,
}

impl Default for AgentTuning {
    fn default() -> Self {
        Self {
            before_state_write: None,
            clock: system_clock(),
            events: None,
            unknown_grace: Duration::from_secs(120),
            poll_initial: Duration::from_secs(5),
            poll_max: Duration::from_secs(60),
            code_refresh: Duration::from_secs(1),
            http_timeout: Duration::from_secs(30),
            hello_interval: Duration::from_secs(1),
            advertise: true,
            core_forward_port: 8081,
            console_forward_port: 8091,
            forward_trust: TlsTrust::Platform,
            kubeconfig: None,
            link_backoff: Backoff::new(BackoffPreset::Live),
            forward_retry: Duration::from_secs(5),
            home: home::HomeTuning::default(),
            computer: Computer::this(),
        }
    }
}

fn system_clock() -> Clock {
    Arc::new(|| {
        let now = wrapt_core::time::Clock::now(&wrapt_core::time::SystemClock).as_jiff();
        SystemTime::UNIX_EPOCH + Duration::from_secs(u64::try_from(now.as_second()).unwrap_or(0))
    })
}

fn unix(time: SystemTime) -> i64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

const REPLACED: &str = "this machine's pairing was replaced by a newer one; run `wrapt-sandbox runner pair --reset` to pair it again";

fn fail(message: impl Into<String>) -> CliError {
    CliError::Request(message.into())
}

/// The core URL must be `https`; `http` only for a loopback host.
fn require_secure(core_url: &str) -> Result<(), CliError> {
    let url = reqwest::Url::parse(core_url).map_err(|_| fail("the core URL is not valid"))?;
    let loopback = url.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost")
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    match url.scheme() {
        "https" => Ok(()),
        "http" if loopback => Ok(()),
        _ => Err(fail(
            "refusing a core URL without TLS: a paired runner talks to the core over https (http is allowed only for loopback)",
        )),
    }
}

/// What [`Agent::store_confirmation`] did.
enum Stored {
    /// `core-token` and `runner.json` are written.
    Done,
    /// The answer is not complete: nothing is written, ask again.
    Incomplete,
    /// The pairing on disk is no longer the one this round holds: nothing is written.
    Changed,
}

enum Outcome {
    /// The step is done; look at the state again.
    Next,
    /// Wrapt moved and the new configuration is stored: stop the link service and start one for
    /// the new direction.
    Moved,
    Stopped,
}

struct Agent<F> {
    settings: AgentSettings,
    tuning: AgentTuning,
    paths: Paths,
    key: Arc<MachineKey>,
    http: reqwest::Client,
    base: Command,
    connect: Option<F>,
    stop: watch::Receiver<bool>,
    /// The lease owner of the control plane that was drained because Wrapt moved (OV4g5, ADR-0125
    /// "OV4g5 as built"). The drained control plane continues as the same owner on the new Wrapt,
    /// so the lease that travelled in the bundle is renewed, not contested for ~17 minutes.
    /// Only `serve` sets it, and only after the control plane stopped and joined every worker.
    /// It lives in memory only: a new process (a restart or a crash) is a new owner. It waits out
    /// the lease, as ADR-0117 section 5 requires, unless `record` shows that the former process
    /// has ended with no call in flight.
    carried_owner: Option<String>,
    /// The record of the provider calls, with the lock of the state folder: only for the Docker
    /// daemon of this very computer. Any other backend can go on while this computer restarts.
    record: Option<Arc<CallRecord>>,
}

/// Runs this machine as a paired runner until `stop` (or an error).
///
/// # Errors
/// A state directory or key that cannot be used, a pairing that was replaced, a Docker daemon
/// that cannot be reached or that is not the threads host, or the control loop's own errors.
pub async fn run_agent<D, F, Fut>(
    cmd: &Command,
    settings: AgentSettings,
    tuning: AgentTuning,
    connect: F,
    stop: watch::Receiver<bool>,
) -> Result<AgentEnd, CliError>
where
    D: DockerOps + Clone + 'static,
    F: Fn(String) -> Fut,
    Fut: Future<Output = Result<D, DockerError>>,
{
    let paths = Paths::new(&settings.state_dir, &settings.runtime_dir);
    // A cluster agent never shows a code, so it needs no runtime directory (a pod's root
    // file system may not be writable).
    state::ensure_dir(&paths.state, 0o700)
        .and_then(|()| {
            if settings.k8s.is_some() {
                Ok(())
            } else {
                state::ensure_dir(&paths.runtime, 0o755)
            }
        })
        .map_err(|e| fail(format!("could not create the state directories: {e}")))?;
    let key = MachineKey::load_or_create(&paths.machine_key()).map_err(|e| {
        fail(format!(
            "the machine key could not be loaded or created: {e}"
        ))
    })?;
    let _ = rustls::crypto::ring::default_provider().install_default();
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(tuning.http_timeout)
        .build()
        .map_err(|_| fail("the HTTP client could not be built"))?;
    let record = match &tuning.computer {
        Some(computer)
            if settings.kind == RunnerKind::Docker && is_own_docker(&settings.docker_host) =>
        {
            CallRecord::open(&paths.state, computer.clone())
        }
        _ => None,
    };
    let mut agent = Agent {
        settings,
        tuning,
        paths,
        key: Arc::new(key),
        http,
        base: cmd.clone(),
        connect: Some(connect),
        stop,
        carried_owner: None,
        record,
    };
    agent.run().await
}

impl<D, F, Fut> Agent<F>
where
    D: DockerOps + Clone + 'static,
    F: Fn(String) -> Fut,
    Fut: Future<Output = Result<D, DockerError>>,
{
    fn emit(&self, event: AgentEvent) {
        if let Some(tx) = &self.tuning.events {
            let _ = tx.send(event);
        }
    }

    fn now(&self) -> i64 {
        unix((self.tuning.clock)())
    }

    fn stopped(&self) -> bool {
        *self.stop.borrow()
    }

    /// Waits `delay`; true when the stop signal arrived.
    async fn nap(&mut self, delay: Duration) -> bool {
        tokio::select! {
            changed = self.stop.changed() => changed.is_err() || *self.stop.borrow(),
            () = tokio::time::sleep(delay) => *self.stop.borrow(),
        }
    }

    async fn run(&mut self) -> Result<AgentEnd, CliError> {
        let mut svc: Option<LinkService> = None;
        let result = self.run_steps(&mut svc).await;
        if let Some(svc) = svc.take() {
            svc.stop().await;
        }
        result
    }

    async fn run_steps(&mut self, svc: &mut Option<LinkService>) -> Result<AgentEnd, CliError> {
        loop {
            if self.stopped() {
                return Ok(AgentEnd::Stopped);
            }
            let runner = state::read_json::<RunnerFile>(&self.paths.runner());
            let confirmed = self.paths.core_token().exists().then_some(runner).flatten();
            let pairing = state::read_json::<PairingFile>(&self.paths.pairing());
            let link = match (&confirmed, &pairing) {
                (Some(runner), _) => runner.link.clone(),
                (None, Some(pairing)) => pairing.link.clone(),
                (None, None) => None,
            };
            // After a move the confirmed state's file is the authority for the address and the
            // way to reach it (it is renamed before `pairing.json`, so a crash between the two
            // leaves this one whole).
            let moved = match (&confirmed, &pairing) {
                (Some(runner), _) if runner.moved.is_some() => {
                    Some((runner.moved.clone(), runner.core_url.clone()))
                }
                (_, Some(pairing)) => Some((pairing.moved.clone(), pairing.core_url.clone())),
                _ => None,
            };
            let (moved_record, core_url) = match moved {
                Some((record, url)) if record.is_some() => (record, Some(url)),
                _ => (None, None),
            };
            match link {
                None => {
                    if let Some(old) = svc.take() {
                        old.stop().await;
                    }
                }
                Some(info) if svc.is_none() => {
                    let Some(pairing) = &pairing else {
                        return Err(fail(
                            "this machine's pairing record is missing; run `wrapt-sandbox runner pair --reset` to pair it again",
                        ));
                    };
                    let Ok(wrapt_key) = PeerKey::from_openssh(&info.wrapt_key) else {
                        tracing::error!(
                            "this pairing names a Wrapt key that is not valid; forgetting it"
                        );
                        self.forget_pairing().map_err(|e| fail(e.to_string()))?;
                        self.emit(AgentEvent::Forgotten);
                        continue;
                    };
                    let started = LinkService::start(LinkParams {
                        paths: self.paths.clone(),
                        moved: moved_record,
                        runtime: self.paths.runtime.clone(),
                        pair_listen: self.settings.pair_listen,
                        info,
                        wrapt_key,
                        pairing_id: pairing.pairing_id.clone(),
                        core_url: core_url.unwrap_or_else(|| pairing.core_url.clone()),
                        key: self.key.clone(),
                        clock: self.tuning.clock.clone(),
                        events: self.tuning.events.clone(),
                        backoff: self.tuning.link_backoff.clone(),
                        forward_retry: self.tuning.forward_retry,
                        home: home::HomeAgent::new(
                            &self.settings.state_dir,
                            self.settings.kind,
                            &self.tuning.home,
                            self.tuning.clock.clone(),
                            &self.paths,
                        ),
                    })
                    .await
                    .map_err(fail)?;
                    *svc = Some(started);
                }
                Some(_) => {}
            }
            let step = if let Some(runner) = confirmed {
                self.serve(&runner, svc.as_mut()).await?
            } else if let Some(pairing) = pairing {
                self.poll_status(&pairing, svc.as_mut()).await?
            } else if self.token_path().exists() {
                if self.settings.wait.is_some() {
                    // Wrapt dials this machine with the token (OV4d2): wait, do not claim.
                    self.wait_listen().await?
                } else {
                    self.claim().await?
                }
            } else if self.settings.k8s.is_some() {
                return Err(fail(format!(
                    "there is no pairing token at {} and no pairing yet: a cluster agent pairs only with a one-time token (install the chart again with a new token)",
                    self.token_path().display()
                )));
            } else {
                self.listen().await?
            };
            if matches!(step, Outcome::Stopped) {
                return Ok(AgentEnd::Stopped);
            }
            if matches!(step, Outcome::Moved) {
                // The next round reads the new files and starts a link service for them.
                if let Some(old) = svc.take() {
                    old.stop().await;
                }
            }
        }
    }

    /// Where the pairing token waits: the mounted file of a cluster agent, else the state
    /// directory's.
    fn token_path(&self) -> std::path::PathBuf {
        self.settings
            .k8s
            .as_ref()
            .map_or_else(|| self.paths.pairing_token(), |k| k.token_file.clone())
    }

    /// What a cluster agent reports: its profile's announce (the identity the control plane
    /// will announce, from the same `backend_identity` function) and the settings the profile
    /// is created with.
    async fn k8s_metadata(&self, k8s: &K8sAgent) -> Result<Metadata, CliError> {
        let placeholder = RunnerFile {
            profile: "pairing".into(),
            core_url: self.settings.server.clone().unwrap_or_default(),
            thread_core_url: String::new(),
            thread_console_addr: String::new(),
            link: None,
            moved: None,
        };
        let guest = k8s_guest_core_url(&k8s.namespace);
        let mut command = control_command(&self.base, &self.settings, &placeholder, &guest);
        if let Scope::Control(options) = &mut command.command {
            options.kubeconfig_document = self.tuning.kubeconfig.clone().map(SecretString::from);
        }
        let config = command.k8s_config()?;
        let kubeconfig = self
            .tuning
            .kubeconfig
            .clone()
            .map(|doc| crate::runner::build::Kubeconfig::Secret(SecretString::from(doc)));
        let (profile, _time) =
            crate::cli::k8s_profile("pairing", config, kubeconfig.as_ref(), None).await?;
        let announce = profile.announce();
        Ok(Metadata {
            hostname: self.settings.hostname.clone(),
            kind: announce.kind,
            backend_identity: announce.backend_identity,
            capabilities: announce.capabilities,
            docker_host: String::new(),
            // A cluster agent speaks the runner link too (OV4d2): a claim answered with a link
            // runs over it; one answered without keeps the direct mode.
            link: Some(SUPPORTED_VERSIONS.to_vec()),
            k8s: Some(K8sSettings {
                namespace: k8s.namespace.clone(),
                image_stable: k8s.thread_image.clone(),
                guest_core_url: guest,
                runtime: k8s.runtime.clone(),
                storage_class: k8s.storage_class.clone(),
                snapshot_class: k8s.snapshot_class.clone(),
            }),
        })
    }

    /// What this machine reports about itself: computed exactly as the announce computes it
    /// (the profile's provider capabilities and backend identity), so the core's record and the
    /// announce agree.
    async fn metadata(&self) -> Result<Metadata, CliError> {
        if let Some(k8s) = &self.settings.k8s {
            return self.k8s_metadata(k8s).await;
        }
        let connect = self
            .connect
            .as_ref()
            .ok_or_else(|| fail("the Docker connection is gone"))?;
        let docker = connect(self.settings.docker_host.clone()).await?;
        let (profile, _) = docker_profile("pairing", self.base.local_config(), docker).await?;
        let announce = profile.announce();
        Ok(Metadata {
            hostname: self.settings.hostname.clone(),
            kind: announce.kind,
            backend_identity: announce.backend_identity,
            capabilities: announce.capabilities,
            docker_host: self.settings.docker_host.clone(),
            k8s: None,
            link: Some(SUPPORTED_VERSIONS.to_vec()),
        })
    }

    // ---- claim (the machine dials Wrapt) ----

    async fn claim(&mut self) -> Result<Outcome, CliError> {
        let text = std::fs::read_to_string(self.token_path())
            .map_err(|e| fail(format!("the pairing token file could not be read: {e}")))?;
        let token = PairingToken::parse(text.trim())
            .map_err(|_| fail("the pairing token file does not hold a pairing token"))?;
        let server = self
            .settings
            .server
            .clone()
            .ok_or_else(|| {
                fail("a pairing token is waiting in the state directory: pass --server with the Wrapt address to claim it")
            })?
            .trim_end_matches('/')
            .to_owned();
        require_secure(&server)?;
        let metadata = canonical_json(&self.metadata().await?);
        let url = format!("{server}{}{PAIRING_CLAIM_PATH}", paths::PREFIX);
        let mut wait = self.tuning.poll_initial;
        loop {
            // The token file stays until the pairing id is stored, so a restart or a lost
            // response sends the same claim again and gets the same pairing.
            let claim = sign_claim(&self.key, &token, &metadata, self.now());
            match self.post(&url, &claim).await {
                Ok((200..=299, body)) => {
                    let Ok(answer) = serde_json::from_slice::<PairingClaimResponse>(&body) else {
                        tracing::warn!("the core's answer to the claim is not valid; trying again");
                        if self.nap(wait).await {
                            return Ok(Outcome::Stopped);
                        }
                        continue;
                    };
                    let link = match answer.link.as_ref().map(claim_link) {
                        None => None,
                        Some(Some(link)) => Some(link),
                        Some(None) => {
                            tracing::warn!(
                                "the core's link in the claim answer is not valid; trying again"
                            );
                            if self.nap(wait).await {
                                return Ok(Outcome::Stopped);
                            }
                            continue;
                        }
                    };
                    let _state = self.paths.lock_state();
                    state::write_json(
                        &self.paths.pairing(),
                        &PairingFile {
                            method: "token".into(),
                            core_url: server,
                            pairing_id: answer.pairing_id,
                            joined_at: self.now(),
                            link,
                            moved: None,
                            acknowledged_at: None,
                        },
                        0o600,
                    )
                    .map_err(|e| fail(format!("the pairing could not be stored: {e}")))?;
                    drop(_state);
                    // A mounted Secret is read-only and stays; a spent token is useless.
                    if self.settings.k8s.is_none() {
                        state::remove(&self.paths.pairing_token()).map_err(|e| {
                            fail(format!("the pairing token file could not be deleted: {e}"))
                        })?;
                    }
                    tracing::info!(
                        "claimed the pairing; waiting for an admin to confirm this machine's key fingerprint"
                    );
                    self.emit(AgentEvent::Claimed);
                    return Ok(Outcome::Next);
                }
                Ok((401, _)) if self.settings.k8s.is_some() => {
                    // No code to show instead: say what to do and stop (the pod restarts and
                    // says it again, which is what `kubectl logs` shows).
                    return Err(fail(
                        "the core does not accept the pairing token (unknown, expired or already used): install the chart again with a new token",
                    ));
                }
                Ok((401, _)) => {
                    tracing::warn!(
                        "the core does not accept the pairing token (unknown, expired or used); showing a pairing code instead"
                    );
                    let _ = state::remove(&self.paths.pairing_token());
                    return Ok(Outcome::Next);
                }
                Ok((status, _)) => {
                    tracing::warn!(status, "the claim was not accepted; trying again");
                }
                Err(()) => {
                    tracing::warn!("the core could not be reached for the claim; trying again");
                }
            }
            if self.nap(wait).await {
                return Ok(Outcome::Stopped);
            }
            wait = (wait * 2).min(self.tuning.poll_max);
        }
    }

    /// `POST` JSON; the status and the body, or `Err` for a transport failure. Nothing of the
    /// request or the answer is logged.
    async fn post(&self, url: &str, body: &impl serde::Serialize) -> Result<(u16, Vec<u8>), ()> {
        let response = self
            .http
            .post(url)
            .json(body)
            .send()
            .await
            .map_err(|_| ())?;
        let status = response.status().as_u16();
        if status >= 400 {
            // A refused signature is most likely the clock: say so when Wrapt's time differs.
            self.note_clock(response.headers().get(reqwest::header::DATE));
        }
        let bytes = response.bytes().await.map_err(|_| ())?;
        Ok((status, bytes.iter().copied().take(64 * 1024).collect()))
    }

    /// Logs the clock sentence when Wrapt's `Date` differs from this machine's clock by more than
    /// the proof window: a refused signature is then most likely the clock (RS3 D3).
    fn note_clock(&self, date: Option<&reqwest::header::HeaderValue>) {
        let offset =
            crate::control::core_client::clock_offset_from_date(date, (self.tuning.clock)());
        if let Some(offset) = offset.filter(|o| o.abs() > wrapt_runner_pairing::CLOCK_WINDOW_SECS) {
            tracing::error!(
                "{}",
                crate::control::core_client::CoreError::ProofRefused {
                    clock_offset_secs: Some(offset)
                }
            );
        }
    }

    // ---- status (the machine waits for the admin) ----

    async fn poll_status(
        &mut self,
        pairing: &PairingFile,
        mut svc: Option<&mut LinkService>,
    ) -> Result<Outcome, CliError> {
        // With a link the status call goes through it: its TLS replaces the https `core_url`.
        if svc.is_none() && require_secure(&pairing.core_url).is_err() {
            tracing::error!("this pairing names a core URL without TLS; forgetting it");
            self.forget_pairing().map_err(|e| fail(e.to_string()))?;
            self.emit(AgentEvent::Forgotten);
            return Ok(Outcome::Next);
        }
        let base = svc.as_deref().map_or_else(
            || pairing.core_url.trim_end_matches('/').to_owned(),
            |link| link.control_url.clone(),
        );
        let url = format!("{base}{}{PAIRING_STATUS_PATH}", paths::PREFIX);
        let mut wait = self.tuning.poll_initial;
        let mut logged_pending = false;
        let mut unknown_since: Option<i64> = None;
        // Wrapt answered `pending` or `confirmed` for this pairing once, possibly before a
        // restart: it has recorded it, so nothing below forgets it (OV4d2).
        let mut acked = pairing.acknowledged_at.is_some();
        loop {
            if let Some(link) = svc.as_deref_mut() {
                while let Some(note) = link.try_note() {
                    if let Some(out) = self.handle_note(note)? {
                        return Ok(out);
                    }
                }
                if !acked && link.accepted() {
                    if let Some(hook) = self.tuning.before_state_write.clone() {
                        hook(StateWrite::Acknowledge).await;
                    }
                    if !self.acknowledge(pairing)? {
                        // The pairing on disk is not the one this round holds.
                        return Ok(Outcome::Next);
                    }
                    acked = true;
                }
                // A pairing Wrapt never recorded: no link accepted it in time.
                let grace = i64::try_from(self.tuning.unknown_grace.as_secs()).unwrap_or(i64::MAX);
                if !acked && self.now() - link.started_at.max(pairing.joined_at) >= grace {
                    tracing::warn!(
                        "no link to Wrapt accepted this pairing in time; forgetting it and showing a new pairing code"
                    );
                    self.forget_pairing().map_err(|e| fail(e.to_string()))?;
                    self.emit(AgentEvent::Forgotten);
                    return Ok(Outcome::Next);
                }
            }
            let request = sign_status(&self.key, &pairing.pairing_id, self.now());
            match self.post(&url, &request).await {
                Ok((200, body)) => {
                    unknown_since = None;
                    let Ok(answer) = serde_json::from_slice::<StatusResponse>(&body) else {
                        tracing::warn!("the core's status answer is not valid; asking again");
                        if let Some(out) = self.pause(wait, svc.as_deref_mut()).await? {
                            return Ok(out);
                        }
                        continue;
                    };
                    match answer.state {
                        PairingState::Pending => {
                            if !logged_pending {
                                tracing::info!(
                                    "waiting for an admin to confirm this machine's key fingerprint"
                                );
                                logged_pending = true;
                            }
                            self.emit(AgentEvent::Pending);
                        }
                        PairingState::Confirmed => {
                            if let Some(hook) = self.tuning.before_state_write.clone() {
                                hook(StateWrite::Confirmation).await;
                            }
                            match self.store_confirmation(pairing, answer)? {
                                Stored::Done => {
                                    tracing::info!("the pairing is confirmed");
                                    self.emit(AgentEvent::Confirmed);
                                    return Ok(Outcome::Next);
                                }
                                // Not stored: the pairing on disk changed (a move, or it was
                                // forgotten). `Next`, not `Moved`: the link service keeps
                                // running, and a queued `Note::Moved` restarts it next round.
                                Stored::Changed => return Ok(Outcome::Next),
                                Stored::Incomplete => {}
                            }
                        }
                        PairingState::Cancelled => {
                            tracing::info!(
                                "the pairing was cancelled; a new pairing code will be shown"
                            );
                            self.forget_pairing().map_err(|e| fail(e.to_string()))?;
                            self.emit(AgentEvent::Forgotten);
                            return Ok(Outcome::Next);
                        }
                        PairingState::Replaced => {
                            return Err(fail(REPLACED));
                        }
                    }
                }
                Ok((404, body)) if is_unknown_pairing(&body) => {
                    // The core never recorded it (a lost join response or a failed
                    // transaction): after the grace period forget it and show a new code.
                    let now = self.now();
                    let since = *unknown_since.get_or_insert(now);
                    let grace =
                        i64::try_from(self.tuning.unknown_grace.as_secs()).unwrap_or(i64::MAX);
                    if !acked && now - since.max(pairing.joined_at) >= grace {
                        tracing::warn!(
                            "the core does not know this pairing; forgetting it and showing a new pairing code"
                        );
                        self.forget_pairing().map_err(|e| fail(e.to_string()))?;
                        self.emit(AgentEvent::Forgotten);
                        return Ok(Outcome::Next);
                    }
                }
                Ok((status, _)) => {
                    unknown_since = None;
                    tracing::warn!(status, "the status call was not accepted; asking again");
                }
                Err(()) => tracing::warn!(
                    "the core could not be reached for the status call; asking again"
                ),
            }
            if let Some(out) = self.pause(wait, svc.as_deref_mut()).await? {
                return Ok(out);
            }
            wait = (wait * 2).min(self.tuning.poll_max);
        }
    }

    /// Forgets the pairing (removes `pairing.json`) under the state lock.
    fn forget_pairing(&self) -> std::io::Result<()> {
        let _state = self.paths.lock_state();
        state::remove(&self.paths.pairing())
    }

    /// Records that a link answered `pending` or `confirmed` for `pairing`: written to
    /// `pairing.json` first, and only then is a waiting token deleted (a cluster agent's mounted
    /// Secret stays: a spent token is useless). Before a Docker token goes, `pairing-token.spent`
    /// is written, so a restart after `runner pair --reset` or a forgotten pairing still starts
    /// (with a code) instead of failing for want of a token.
    ///
    /// The whole step runs under the state lock and starts by re-reading `pairing.json`: the
    /// copy on disk gets `acknowledged_at`, not the caller's in-memory `pairing`, which may be
    /// older than a move the link task persisted meanwhile. False (nothing written, no token
    /// removed) when the file is gone or names another pairing: the caller looks at the state
    /// again.
    fn acknowledge(&self, pairing: &PairingFile) -> Result<bool, CliError> {
        let _state = self.paths.lock_state();
        let Some(on_disk) = state::read_json::<PairingFile>(&self.paths.pairing())
            .filter(|p| p.pairing_id == pairing.pairing_id)
        else {
            return Ok(false);
        };
        let file = PairingFile {
            acknowledged_at: on_disk.acknowledged_at.or_else(|| Some(self.now())),
            ..on_disk
        };
        state::write_json(&self.paths.pairing(), &file, 0o600)
            .map_err(|e| fail(format!("the pairing could not be stored: {e}")))?;
        if self.settings.wait.is_some() && self.settings.k8s.is_none() {
            state::write_file(&self.paths.pairing_token_spent(), b"", 0o600)
                .map_err(|e| fail(format!("the spent-token marker could not be stored: {e}")))?;
            state::remove(&self.paths.pairing_token())
                .map_err(|e| fail(format!("the pairing token file could not be deleted: {e}")))?;
        }
        Ok(true)
    }

    /// Waits `delay`, or until the link tells the pairing loop something. `Some` ends the step.
    async fn pause(
        &mut self,
        delay: Duration,
        svc: Option<&mut LinkService>,
    ) -> Result<Option<Outcome>, CliError> {
        let Some(link) = svc else {
            return Ok(self.nap(delay).await.then_some(Outcome::Stopped));
        };
        let note = tokio::select! {
            changed = self.stop.changed() => {
                let stop = changed.is_err() || *self.stop.borrow();
                return Ok(stop.then_some(Outcome::Stopped));
            }
            () = tokio::time::sleep(delay) => return Ok(self.stopped().then_some(Outcome::Stopped)),
            note = link.note() => note,
        };
        self.handle_note(note)
    }

    /// What a link answer means for a pairing that is not confirmed yet.
    fn handle_note(&self, note: Note) -> Result<Option<Outcome>, CliError> {
        match note {
            Note::Ended(EndedState::Cancelled) => {
                tracing::info!("the pairing was cancelled; a new pairing code will be shown");
                self.forget_pairing().map_err(|e| fail(e.to_string()))?;
                self.emit(AgentEvent::Forgotten);
                Ok(Some(Outcome::Next))
            }
            Note::Ended(EndedState::Replaced) => Err(fail(REPLACED)),
            Note::Moved => Ok(Some(Outcome::Moved)),
            // Once a link was accepted a later `pairing_unknown` never resets the pairing.
            Note::Accepted | Note::Unknown => Ok(None),
        }
    }

    /// Stores the token and the runner description of a confirmed pairing. Nothing is stored
    /// when the answer is not complete ([`Stored::Incomplete`]: ask again).
    ///
    /// The write runs under the state lock and re-reads `pairing.json` before it writes
    /// anything (`core-token` included). When the file is gone, names another pairing, or its
    /// `link`, `moved` or `core_url` differ from the in-memory `pairing` (the link task
    /// persisted a move meanwhile), nothing is written ([`Stored::Changed`]).
    fn store_confirmation(
        &self,
        pairing: &PairingFile,
        answer: StatusResponse,
    ) -> Result<Stored, CliError> {
        let (Some(token), Some(profile)) = (answer.token, answer.profile) else {
            tracing::warn!("the confirmation is incomplete; asking again");
            return Ok(Stored::Incomplete);
        };
        let core_url = answer
            .core_url
            .unwrap_or_else(|| pairing.core_url.clone())
            .trim_end_matches('/')
            .to_owned();
        if pairing.link.is_none() && require_secure(&core_url).is_err() {
            tracing::error!("the confirmation names a core URL without TLS; ignoring it");
            return Ok(Stored::Incomplete);
        }
        let thread_core_url = answer.thread_core_url.unwrap_or_else(|| core_url.clone());
        let thread_console_addr = answer.thread_console_addr.unwrap_or_else(|| {
            let host = reqwest::Url::parse(&core_url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
                .unwrap_or_default();
            format!("{host}:8091")
        });
        let store = |e: std::io::Error| fail(format!("the confirmation could not be stored: {e}"));
        let _state = self.paths.lock_state();
        let unchanged = state::read_json::<PairingFile>(&self.paths.pairing()).is_some_and(|p| {
            p.pairing_id == pairing.pairing_id
                && p.link == pairing.link
                && p.moved == pairing.moved
                && p.core_url == pairing.core_url
        });
        if !unchanged {
            return Ok(Stored::Changed);
        }
        // Once the pairing moved, `runner.json`'s `core_url` and `link` are the dial address
        // (the same rewrite `moved::persist` applies to a confirmed runner).
        let runner_core_url = if pairing.moved.is_some() {
            pairing.core_url.clone()
        } else {
            core_url
        };
        state::write_file(&self.paths.core_token(), token.as_bytes(), 0o600).map_err(store)?;
        state::write_json(
            &self.paths.runner(),
            &RunnerFile {
                profile,
                core_url: runner_core_url,
                thread_core_url,
                thread_console_addr,
                link: pairing.link.clone(),
                moved: pairing.moved.clone(),
            },
            0o600,
        )
        .map_err(store)?;
        Ok(Stored::Done)
    }

    // ---- listen (Wrapt dials the machine) ----

    async fn listen(&mut self) -> Result<Outcome, CliError> {
        let metadata = self.metadata().await?;
        let clock = self.tuning.clock.clone();
        let session =
            Arc::new(Mutex::new(MachineSession::new(clock()).map_err(|e| {
                fail(format!("no randomness for a pairing code: {e}"))
            })?));
        let listener = tokio::net::TcpListener::bind(self.settings.pair_listen)
            .await
            .map_err(|e| {
                fail(format!(
                    "could not listen for pairing on {}: {e}",
                    self.settings.pair_listen
                ))
            })?;
        let addr = listener
            .local_addr()
            .map_err(|e| fail(format!("the pairing listener has no address: {e}")))?;
        let (joined_tx, mut joined_rx) = mpsc::unbounded_channel::<()>();
        let pairing_path = self.paths.pairing();
        let joined_paths = self.paths.clone();
        let joined_clock = clock.clone();
        let router = machine_router_with_interval(
            session.clone(),
            self.key.clone(),
            move || metadata.clone(),
            move |joined| {
                // Stored before the answer goes out, so a restart resumes the pairing.
                let file = PairingFile {
                    method: "code".into(),
                    core_url: joined.core_url,
                    pairing_id: joined.pairing_id,
                    joined_at: unix(joined_clock()),
                    link: joined.link,
                    moved: None,
                    acknowledged_at: None,
                };
                let _state = joined_paths.lock_state();
                if state::write_json(&pairing_path, &file, 0o600).is_err() {
                    tracing::error!("the pairing could not be stored");
                }
                let _ = joined_tx.send(());
            },
            {
                let clock = clock.clone();
                move || clock()
            },
            self.tuning.hello_interval,
        );
        let advertiser = if self.tuning.advertise {
            match Advertiser::start(
                &self.settings.hostname,
                addr.port(),
                &self.key.fingerprint_hint(),
            ) {
                Ok(advertiser) => Some(advertiser),
                Err(error) => {
                    tracing::warn!(%error, "could not advertise this machine on the local network");
                    None
                }
            }
        } else {
            None
        };
        let shutdown = CancellationToken::new();
        let server = {
            let shutdown = shutdown.clone();
            tokio::spawn(async move {
                axum::serve(
                    listener,
                    router.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .with_graceful_shutdown(shutdown.cancelled_owned())
                .await
            })
        };
        let mut shown: Option<CodeFile> = None;
        self.refresh_code(&session, &mut shown)?;
        // The code is shown only by `runner status`; the log says where to look.
        tracing::info!("a pairing code is ready: run `sudo wrapt-sandbox runner status`");
        self.emit(AgentEvent::Listening(addr));
        let mut tick = tokio::time::interval(self.tuning.code_refresh);
        let joined = loop {
            tokio::select! {
                changed = self.stop.changed() => {
                    if changed.is_err() || *self.stop.borrow() {
                        break false;
                    }
                }
                Some(()) = joined_rx.recv() => break true,
                _ = tick.tick() => self.refresh_code(&session, &mut shown)?,
            }
        };
        shutdown.cancel();
        if tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .is_err()
        {
            tracing::warn!("the pairing listener did not stop in time");
        }
        drop(advertiser);
        state::remove(&self.paths.code()).map_err(|e| fail(e.to_string()))?;
        if joined {
            tracing::info!(
                "paired with the core; waiting for an admin to confirm this machine's key fingerprint"
            );
            self.emit(AgentEvent::Joined);
            Ok(Outcome::Next)
        } else {
            Ok(Outcome::Stopped)
        }
    }

    /// Writes the code file when the code (or its expiry) is not the one on disk.
    fn refresh_code(
        &self,
        session: &Mutex<MachineSession>,
        shown: &mut Option<CodeFile>,
    ) -> Result<(), CliError> {
        let file = {
            let mut session = session.lock().unwrap_or_else(PoisonError::into_inner);
            let code = session
                .current_code((self.tuning.clock)())
                .map_err(|e| fail(format!("no randomness for a pairing code: {e}")))?;
            CodeFile {
                code: code.display(),
                expires_at: unix(session.expires_at()),
            }
        };
        if shown.as_ref() != Some(&file) {
            state::write_json(&self.paths.code(), &file, 0o600)
                .map_err(|e| fail(format!("the pairing code could not be written: {e}")))?;
            *shown = Some(file);
        }
        Ok(())
    }

    // ---- serve (confirmed: the control loop and the forwards) ----

    async fn serve(
        &mut self,
        runner: &RunnerFile,
        mut svc: Option<&mut LinkService>,
    ) -> Result<Outcome, CliError> {
        let ip = self.settings.forward_ip;
        let stop_forwards = CancellationToken::new();
        let mut direct: Vec<tokio::task::JoinHandle<()>> = Vec::new();
        let core_port = if let Some(link) = svc.as_deref_mut() {
            // The thread forwards open streams on the link; a busy port is retried, never fatal.
            let core = link
                .thread_forward(
                    ThreadPort::Core,
                    ip,
                    self.tuning.core_forward_port,
                    &stop_forwards,
                )
                .await;
            link.thread_forward(
                ThreadPort::Console,
                ip,
                self.tuning.console_forward_port,
                &stop_forwards,
            )
            .await;
            core
        } else {
            let core_listener = tokio::net::TcpListener::bind((ip, self.tuning.core_forward_port))
                .await
                .map_err(|e| fail(format!("could not bind the core forward on {ip}: {e}")))?;
            let console_listener =
                tokio::net::TcpListener::bind((ip, self.tuning.console_forward_port))
                    .await
                    .map_err(|e| {
                        fail(format!("could not bind the console forward on {ip}: {e}"))
                    })?;
            let core_addr = core_listener
                .local_addr()
                .map_err(|e| fail(e.to_string()))?;
            if let Ok(console_addr) = console_listener.local_addr() {
                self.emit(AgentEvent::ConsoleForward(console_addr));
            }
            self.emit(AgentEvent::CoreForward(core_addr));
            let (url, trust, stop) = (
                runner.thread_core_url.clone(),
                self.tuning.forward_trust.clone(),
                stop_forwards.clone(),
            );
            direct.push(tokio::spawn(async move {
                let _ = forward::serve_core(core_listener, url, trust, stop).await;
            }));
            let (addr, stop) = (runner.thread_console_addr.clone(), stop_forwards.clone());
            direct.push(tokio::spawn(async move {
                let _ = forward::serve_console(console_listener, addr, stop).await;
            }));
            core_addr.port()
        };
        let host = match ip {
            IpAddr::V4(v4) => v4.to_string(),
            IpAddr::V6(v6) => format!("[{v6}]"),
        };
        let guest_core_url = match &self.settings.k8s {
            Some(k8s) => k8s_guest_core_url(&k8s.namespace),
            None => format!("http://{host}:{core_port}"),
        };
        // With a link the control plane reaches Wrapt through the local control forward.
        let core_url = svc
            .as_deref()
            .map_or_else(|| runner.core_url.clone(), |link| link.control_url.clone());
        // The owner of this control plane: the drained one's after a move (OV4g5), else new.
        let owner = self
            .carried_owner
            .take()
            .unwrap_or_else(crate::control::new_owner_id);
        let (control_stop, control_stopped) = watch::channel(false);
        let live = svc.as_deref().map(LinkService::live);
        let mut stop = self.stop.clone();
        let mut ended: Option<EndedState> = None;
        let mut moved = false;
        let result = {
            let mut run = std::pin::pin!(self.run_control(
                runner,
                &guest_core_url,
                &core_url,
                owner.clone(),
                control_stopped,
                live
            ));
            let mut closing = false;
            loop {
                tokio::select! {
                    result = &mut run => break result,
                    _ = stop.changed(), if !closing => {
                        closing = true;
                        control_stop.send_replace(true);
                    }
                    note = next_note(&mut svc), if !closing => {
                        if let Note::Ended(state) = note {
                            ended = Some(state);
                            closing = true;
                            control_stop.send_replace(true);
                        } else if note == Note::Moved {
                            moved = true;
                            closing = true;
                            control_stop.send_replace(true);
                        }
                    }
                }
            }
        };
        stop_forwards.cancel();
        for task in direct {
            let _ = task.await;
        }
        if let Some(state) = ended {
            return self.after_end(state);
        }
        if moved {
            // `run_control` returned: the control plane was stopped and `Controller::serve`
            // joined every worker, so no provider call of this owner is still running and the
            // next control plane may continue as the same owner (OV4g5).
            self.carried_owner = Some(owner);
            return Ok(Outcome::Moved);
        }
        result.map(|()| Outcome::Stopped)
    }

    /// Wrapt told a confirmed pairing that it ended: a cancelled one is forgotten
    /// and the agent goes back to the pairing listener with a new code, without exiting (a
    /// runner started by hand has no service manager to restart it); a replaced one needs the
    /// reset.
    fn after_end(&self, state: EndedState) -> Result<Outcome, CliError> {
        match state {
            EndedState::Cancelled => {
                tracing::info!("the pairing was cancelled; a new pairing code will be shown");
                let _state = self.paths.lock_state();
                for path in [
                    self.paths.pairing(),
                    self.paths.core_token(),
                    self.paths.runner(),
                ] {
                    state::remove(&path).map_err(|e| fail(e.to_string()))?;
                }
                self.emit(AgentEvent::Forgotten);
                Ok(Outcome::Next)
            }
            EndedState::Replaced => Err(fail(REPLACED)),
        }
    }

    /// `live` is the link's watch when the machine has one: the control plane then starts only
    /// while a link is live, and an initialization that Wrapt could not answer (it is not
    /// reachable through the link) waits for a live link and tries again instead of ending the
    /// agent. A failure is transient when Wrapt was unreachable (a transport
    /// failure, typed as [`CliError::CoreUnreachable`], or a secret fetch with that cause) or the link was down when it failed.
    async fn run_control(
        &mut self,
        runner: &RunnerFile,
        guest_core_url: &str,
        core_url: &str,
        owner: String,
        mut stop: watch::Receiver<bool>,
        mut live: Option<watch::Receiver<Option<RunnerLink>>>,
    ) -> Result<(), CliError> {
        let mut control =
            control_command_at(&self.base, &self.settings, runner, guest_core_url, core_url);
        if let Scope::Control(options) = &mut control.command {
            options.kubeconfig_document = self.tuning.kubeconfig.clone().map(SecretString::from);
        }
        let Scope::Control(options) = &control.command else {
            return Err(fail("expected control settings"));
        };
        let core = control_core(&control, Some(self.tuning.clock.clone()))?;
        let secrets = SecretResolver::new(None);
        // Borrowed, not taken: a later round (after a cancelled pairing) serves again.
        let connect = self
            .connect
            .as_ref()
            .ok_or_else(|| fail("the Docker connection is gone"))?;
        let connect = |host: String| {
            // The profile names the Docker host, and an administrator can change it.
            let elsewhere = match &self.record {
                Some(record) if !is_own_docker(&host) => record.withdraw(),
                _ => Ok(()),
            };
            let docker = connect(host);
            let record = self.record.clone();
            async move {
                elsewhere.map_err(|error| DockerError::Other(error.to_string()))?;
                Ok(RecordedDocker::new(docker.await?, record))
            }
        };
        let mut backoff = self.tuning.link_backoff.clone();
        let mut announced = false;
        let (registry, reference) = loop {
            if let Some(live) = live.as_mut() {
                if live.borrow().is_none() && !announced {
                    announced = true;
                    tracing::info!("waiting for Wrapt to bring the link up before serving");
                }
                if !wait_live(live, &mut stop).await {
                    return Ok(());
                }
            }
            if *stop.borrow() {
                return Ok(());
            }
            self.emit(AgentEvent::Serving);
            tracing::info!(profile = %runner.profile, "serving the runner profile");
            let failure =
                match build_served_profiles(&control, &core, &secrets, &owner, &connect).await {
                    Ok(built) => break built,
                    Err(error) => error,
                };
            // A refused proof is most likely the machine's clock: it fixes itself (time sync), so
            // the agent says so and tries again, linked or not (RS3 D3).
            if let CliError::ClockRefused {
                message,
                clock_offset_secs,
            } = &failure
            {
                tracing::error!("{message}");
                self.emit(AgentEvent::ProofRefused {
                    clock_offset_secs: *clock_offset_secs,
                });
                let delay = backoff.next_delay(&mut rand::thread_rng());
                tokio::select! {
                    () = tokio::time::sleep(delay) => {}
                    _ = stop.changed() => return Ok(()),
                }
                continue;
            }
            let Some(live) = live.as_mut() else {
                return Err(failure);
            };
            let transient = matches!(
                failure,
                CliError::CoreUnreachable(_)
                    | CliError::Runner(RunnerError::SecretFetch {
                        cause: CoreError::Transport,
                        ..
                    })
            ) || live.borrow().is_none();
            if !transient {
                return Err(failure);
            }
            let delay = backoff.next_delay(&mut rand::thread_rng());
            tracing::warn!(%failure, "Wrapt did not answer through the link; trying again");
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                _ = stop.changed() => return Ok(()),
            }
        };
        serve_until(
            options,
            core,
            registry,
            reference,
            owner,
            self.record.clone(),
            stop,
        )
        .await
        .map(|_| ())
    }
}

/// The `control` command a paired machine runs in-process: `--provider local --runner <profile>
/// --core-url <core_url> --core-token-file <state>/core-token --machine-key
/// <state>/machine_key --guest-core-url http://<forward-ip>:8081 --docker-host <endpoint>` and
/// the global `--plane`. For a cluster agent: `--provider k8s` over the pod's own namespace,
/// thread image, classes and service account, with the guests' core URL the forward service
/// (`guest_core_url`) and no Docker endpoint.
#[must_use]
pub fn control_command(
    base: &Command,
    settings: &AgentSettings,
    runner: &RunnerFile,
    guest_core_url: &str,
) -> Command {
    control_command_at(base, settings, runner, guest_core_url, &runner.core_url)
}

/// [`control_command`] with the core URL the control plane uses: the runner's `core_url`, or
/// the link's local control forward when the machine has a link (OV4c).
fn control_command_at(
    base: &Command,
    settings: &AgentSettings,
    runner: &RunnerFile,
    guest_core_url: &str,
    core_url: &str,
) -> Command {
    let paths = Paths::new(&settings.state_dir, &settings.runtime_dir);
    let mut control = base.clone();
    control.core_url = Some(core_url.to_owned());
    let mut k8s = K8sOptions::default();
    let provider = match &settings.k8s {
        Some(pod) => {
            control.docker_host = None;
            k8s.k8s_namespace = Some(pod.namespace.clone());
            k8s.k8s_image_stable = Some(pod.thread_image.clone());
            k8s.k8s_service_account.clone_from(&pod.service_account);
            // No class set: an empty one, which leaves the claim's class out so the cluster's
            // default applies. The controller keeps `K8sConfig`'s default (gp3).
            k8s.k8s_storage_class = Some(pod.storage_class.clone().unwrap_or_default());
            k8s.k8s_snapshot_class.clone_from(&pod.snapshot_class);
            k8s.k8s_node_selector = Some(pod.node_selector.clone());
            k8s.k8s_tolerations = Some(pod.tolerations.clone());
            k8s.k8s_runtime = match pod.runtime.as_deref() {
                Some("kata") => Some(RuntimeKind::Kata),
                Some("sysbox") => Some(RuntimeKind::Sysbox),
                _ => None,
            };
            ProviderKind::K8s
        }
        None => {
            control.docker_host = Some(settings.docker_host.clone());
            ProviderKind::Local
        }
    };
    control.command = Scope::Control(Box::new(ControlOptions {
        provider,
        runner: vec![runner.profile.clone()],
        secrets_dir: None,
        k8s: Box::new(k8s),
        runner_agent_scheduling: settings.k8s.is_some(),
        kubeconfig_document: None,
        core_token_file: Some(paths.core_token()),
        machine_key: Some(paths.machine_key()),
        guest_core_url: Some(guest_core_url.to_owned()),
        concurrency: settings.concurrency,
        tunnel_ca_dir: settings.tunnel_ca_dir.clone(),
        tunnel_addr: settings.tunnel_addr.clone(),
        tunnel_server_name: settings.tunnel_server_name.clone(),
        relay_listen: None,
        relay_addr: None,
        repo_url_template: "https://github.com/{repo}.git".into(),
        server_config: None,
        host_key: None,
        rebind_from: None,
        // A paired runner keeps today's lease rules (ADR-0125): the agent names its own
        // incarnation, and no supervisor releases its lease.
        owner_id: None,
        parent_pid: None,
    }));
    control
}

/// Waits until a link is live; `false` when the control plane was told to stop first.
async fn wait_live(
    live: &mut watch::Receiver<Option<RunnerLink>>,
    stop: &mut watch::Receiver<bool>,
) -> bool {
    loop {
        if *stop.borrow() {
            return false;
        }
        if live.borrow().is_some() {
            return true;
        }
        tokio::select! {
            changed = live.changed() => {
                if changed.is_err() {
                    // The link service is gone: wait for the stop.
                    let _ = stop.changed().await;
                    return false;
                }
            }
            _ = stop.changed() => {}
        }
    }
}

/// The next link note of a service that exists; never resolves without one.
async fn next_note(svc: &mut Option<&mut LinkService>) -> Note {
    match svc.as_deref_mut() {
        Some(link) => link.note().await,
        None => std::future::pending().await,
    }
}

/// The claim answer's link as the pairing file keeps it; `None` for a direction we do not know.
fn claim_link(link: &wrapt_threads_api::internal::PairingClaimLink) -> Option<LinkInfo> {
    let direction = match link.direction.as_str() {
        "wrapt_dials" => LinkDirection::WraptDials,
        "runner_dials" => LinkDirection::RunnerDials,
        _ => return None,
    };
    Some(LinkInfo {
        direction,
        wrapt_key: link.wrapt_key.clone(),
    })
}

fn is_unknown_pairing(body: &[u8]) -> bool {
    serde_json::from_slice::<PairingProblem>(body).is_ok_and(|p| p.code == "unknown_pairing")
}

// ---- status and reset ----

/// What `runner status` reports.
#[derive(Clone, Debug)]
pub struct StatusReport {
    state: &'static str,
    fingerprint: Option<String>,
    code: Option<String>,
    code_expires_at: Option<i64>,
    core_url: Option<String>,
    profile: Option<String>,
    link: Option<LinkReport>,
    /// Where Wrapt was before it moved, and when (OV4g).
    moved: Option<state::MovedRecord>,
    /// Waiting for Wrapt to connect with a token (OV4d2).
    wait: Option<WaitFile>,
}

/// The link part of `runner status` (OV4c D8).
#[derive(Clone, Debug)]
struct LinkReport {
    direction: LinkDirection,
    wrapt_fingerprint: String,
    /// What the agent last wrote to `link.json`; `None` when it has not (it is not running).
    file: Option<LinkFile>,
}

impl LinkReport {
    fn direction_text(&self) -> &'static str {
        match self.direction {
            LinkDirection::WraptDials => "Wrapt dials this machine",
            LinkDirection::RunnerDials => "this machine dials Wrapt",
        }
    }

    fn state_text(&self) -> String {
        let when = |since: i64| {
            jiff::Timestamp::from_second(since)
                .map_or_else(|_| since.to_string(), |t| t.to_string())
        };
        let Some(file) = &self.file else {
            return "not running".into();
        };
        match file.state.as_str() {
            "connected" => format!("connected since {}", when(file.since)),
            "refused_update_runner" => "refused: update this runner".into(),
            "refused_update_wrapt" => "refused: update Wrapt".into(),
            "refused_key" => "refused: Wrapt's key does not match".into(),
            "pairing_unknown" => "Wrapt does not know this pairing (retrying)".into(),
            "pairing_ended" => "Wrapt says this pairing ended".into(),
            _ => format!(
                "waiting for Wrapt since {} (threads keep running)",
                when(file.since)
            ),
        }
    }
}

/// Reads the state and runtime directories; `now` (unix seconds) decides whether the code is
/// still valid. Creates nothing.
#[must_use]
pub fn status_report(
    state_dir: &std::path::Path,
    runtime_dir: &std::path::Path,
    now: i64,
) -> StatusReport {
    let paths = Paths::new(state_dir, runtime_dir);
    let fingerprint = std::fs::read_to_string(paths.machine_key_pub())
        .ok()
        .and_then(|line| wrapt_runner_pairing::PublicKey::parse(line.trim()).ok())
        .map(|key| key.fingerprint());
    let runner = state::read_json::<RunnerFile>(&paths.runner());
    let pairing = state::read_json::<PairingFile>(&paths.pairing());
    let mut report = StatusReport {
        state: "unpaired",
        fingerprint,
        code: None,
        code_expires_at: None,
        core_url: None,
        profile: None,
        link: None,
        moved: match (&runner, &pairing) {
            (Some(runner), _) if paths.core_token().exists() => runner.moved.clone(),
            (_, Some(pairing)) => pairing.moved.clone(),
            _ => None,
        },
        wait: None,
    };
    let link_info = match (&runner, &pairing) {
        (Some(runner), _) if paths.core_token().exists() => runner.link.clone(),
        (_, Some(pairing)) => pairing.link.clone(),
        _ => None,
    };
    report.link = link_info.map(|info| LinkReport {
        direction: info.direction,
        wrapt_fingerprint: PeerKey::from_openssh(&info.wrapt_key)
            .map_or_else(|_| "unknown".into(), |key| key.fingerprint()),
        file: state::read_json::<LinkFile>(&paths.link_status()),
    });
    if let (true, Some(runner)) = (paths.core_token().exists(), runner) {
        report.state = "paired";
        report.core_url = Some(runner.core_url);
        report.profile = Some(runner.profile);
    } else if let Some(pairing) = pairing {
        report.state = "waiting for confirmation";
        report.core_url = Some(pairing.core_url);
    } else if let Some(code) = state::read_json::<CodeFile>(&paths.code())
        && code.expires_at > now
    {
        report.code = Some(code.code);
        report.code_expires_at = Some(code.expires_at);
    } else if let Some(wait) = state::read_json::<WaitFile>(&paths.wait_status()) {
        report.state = "waiting for Wrapt";
        report.wait = Some(wait);
    }
    report
}

impl StatusReport {
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = format!("state: {}\n", self.state);
        if let Some(fingerprint) = &self.fingerprint {
            out.push_str(&format!("fingerprint: {fingerprint}\n"));
        }
        if let (Some(code), Some(expires)) = (&self.code, self.code_expires_at) {
            let until = jiff::Timestamp::from_second(expires)
                .map_or_else(|_| expires.to_string(), |t| t.to_string());
            out.push_str(&format!("pairing code: {code} (valid until {until})\n"));
            out.push_str(
                "In Wrapt (Admin, Runners, Add a machine) enter this machine's address and the code, then compare the fingerprint above with the one Wrapt shows.\n",
            );
        } else if let Some(wait) = &self.wait {
            out.push_str(&format!(
                "waiting for Wrapt to connect on port {}\n",
                wait.port
            ));
            out.push_str(&format!("wrapt key: {}\n", wait.wrapt_fingerprint));
            out.push_str(
                "Wrapt dials this machine; an admin then confirms the fingerprint above in Wrapt.\n",
            );
        } else if self.state == "unpaired" {
            out.push_str("no valid pairing code: `runner run` is not running, or the code has expired and a new one is being made\n");
        }
        if self.state == "waiting for confirmation" {
            out.push_str("An admin has to confirm the fingerprint above in Wrapt.\n");
        }
        if let Some(core_url) = self.core_url.as_ref().filter(|u| !u.is_empty()) {
            out.push_str(&format!("core: {core_url}\n"));
        }
        if let Some(link) = &self.link {
            out.push_str(&format!("direction: {}\n", link.direction_text()));
            out.push_str(&format!("wrapt key: {}\n", link.wrapt_fingerprint));
            out.push_str(&format!("link: {}\n", link.state_text()));
            if let Some(moved) = &self.moved {
                let at = jiff::Timestamp::from_second(moved.at)
                    .map_or_else(|_| moved.at.to_string(), |t| t.to_string());
                out.push_str(&format!("moved: from {} at {at}\n", moved.from));
            }
            if link.file.as_ref().is_some_and(|f| f.ports_busy) {
                out.push_str(
                    "the thread ports are in use: stop the SSH tunnel on the computer that runs Wrapt\n",
                );
            }
        }
        if let Some(profile) = &self.profile {
            out.push_str(&format!("profile: {profile}\n"));
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        let mut value = serde_json::json!({"state": self.state});
        let map = value.as_object_mut();
        if let Some(map) = map {
            let mut put = |key: &str, v: Option<&String>| {
                if let Some(v) = v {
                    map.insert(key.into(), serde_json::json!(v));
                }
            };
            put("fingerprint", self.fingerprint.as_ref());
            put("code", self.code.as_ref());
            put("core_url", self.core_url.as_ref());
            put("profile", self.profile.as_ref());
            if let Some(wait) = &self.wait {
                map.insert("wait_port".into(), serde_json::json!(wait.port));
                map.insert(
                    "wrapt_key".into(),
                    serde_json::json!(wait.wrapt_fingerprint),
                );
            }
            if let Some(link) = &self.link {
                map.insert(
                    "direction".into(),
                    serde_json::json!(link.direction.as_str()),
                );
                map.insert(
                    "wrapt_key".into(),
                    serde_json::json!(link.wrapt_fingerprint),
                );
                map.insert("link".into(), serde_json::json!(link.state_text()));
                map.insert(
                    "thread_ports_busy".into(),
                    serde_json::json!(link.file.as_ref().is_some_and(|f| f.ports_busy)),
                );
            }
            if let Some(moved) = &self.moved {
                map.insert("moved_from".into(), serde_json::json!(moved.from));
                map.insert("moved_at".into(), serde_json::json!(moved.at));
            }
            if let Some(expires) = self.code_expires_at {
                map.insert(
                    "code_expires_at".into(),
                    serde_json::json!(
                        jiff::Timestamp::from_second(expires)
                            .map_or_else(|_| expires.to_string(), |t| t.to_string())
                    ),
                );
            }
        }
        value
    }
}

/// `runner pair --reset`: forgets the pairing, the account token and the runner description;
/// the key stays unless `new_key`.
///
/// # Errors
/// A file that exists but cannot be deleted.
pub fn reset(state_dir: &std::path::Path, new_key: bool) -> std::io::Result<()> {
    let paths = Paths::new(state_dir, std::path::Path::new(""));
    state::remove(&paths.pairing())?;
    state::remove(&paths.core_token())?;
    state::remove(&paths.runner())?;
    if new_key {
        state::remove(&paths.machine_key())?;
        state::remove(&paths.machine_key_pub())?;
    }
    Ok(())
}

// ---- the binary's entry ----

/// `runner run`, `runner status` and `runner pair`: output goes to `out`; returns the exit code.
///
/// # Errors
/// See [`run_agent`] and [`reset`].
pub async fn run_cli(cmd: &Command, out: &mut dyn std::io::Write) -> Result<u8, CliError> {
    let Scope::Runner { command } = &cmd.command else {
        return Err(fail("expected a runner command"));
    };
    match command {
        RunnerCommand::Run(_) => {
            let settings = AgentSettings::from_command(cmd)?;
            let (stop, receiver) = watch::channel(false);
            let signal = tokio::spawn(async move {
                use tokio::signal::unix::{SignalKind, signal};
                match signal(SignalKind::terminate()) {
                    Ok(mut term) => {
                        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
                    }
                    Err(_) => {
                        let _ = tokio::signal::ctrl_c().await;
                    }
                }
                stop.send_replace(true);
            });
            let result = run_agent(
                cmd,
                settings,
                AgentTuning::default(),
                connect_docker,
                receiver,
            )
            .await;
            signal.abort();
            result.map(|_| 0)
        }
        RunnerCommand::Status(args) => {
            let now = unix(system_clock()());
            let report = status_report(&args.state_dir, &args.runtime_dir, now);
            if args.json {
                writeln!(out, "{}", report.to_json())?;
            } else {
                write!(out, "{}", report.to_text())?;
            }
            Ok(0)
        }
        RunnerCommand::Pair(args) => {
            reset(&args.state_dir, args.new_key)
                .map_err(|e| fail(format!("could not reset the pairing: {e}")))?;
            writeln!(
                out,
                "this machine's pairing is forgotten{}; start the runner again to pair it",
                if args.new_key {
                    " and its key is deleted"
                } else {
                    ""
                }
            )?;
            Ok(0)
        }
        RunnerCommand::Test { .. } | RunnerCommand::Doctor { .. } => {
            Err(fail("expected a pairing command"))
        }
    }
}

/// The default pairing port, for the installer's firewall rule and the docs.
pub const PAIR_PORT: u16 = DEFAULT_PAIR_PORT;
