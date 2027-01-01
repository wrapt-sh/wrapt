//! Development commands and the `control` loop, with injectable Docker and output for
//! offline tests. `control` drives the `local` provider (development) or the `k8s` provider
//! (production, ADR-0050 amendment of 2026-10-30).

use std::{
    io::Write,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use serde::Serialize;
use wrapt_tunnel_api::{TunnelCa, TunnelIdentity};

use crate::{
    fence::EpochCell,
    k8s::{K8sConfig, KubeClient, RuntimeProfile, config::TolerationConfig},
    local::{
        LocalConfig, LocalProvider,
        config::{DEFAULT_GUEST_CORE_HOST, PlaneContainer, PlaneRole},
        docker::{DockerError, DockerOps},
    },
    provider::*,
    runner::{
        DEFAULT_PROFILE, Defaults, Profile, ProviderSpec, Registry, RunnerError, SecretResolver,
        check::TestReport, provider_spec,
    },
};
use wrapt_threads_api::internal::RunnerProfileView;

#[derive(Clone, Debug)]
pub struct PlaneList(pub Vec<PlaneContainer>);

/// Fixed development plane identities. Empty means no plane during bring-up.
pub fn parse_plane(value: &str) -> Result<Vec<PlaneContainer>, String> {
    if value.is_empty() {
        return Ok(vec![]);
    }
    let mut result: Vec<PlaneContainer> = vec![];
    for name in value.split(',') {
        let (role, aliases): (PlaneRole, &[&str]) = match name {
            "wrapt-egress" => return Err("the egress tier is not in the thread path any more; use workplace-mirror or workplace-tunnel (or an empty value)".into()),
            "workplace-mirror" => (PlaneRole::Mirror, &["mirror"]),
            "workplace-tunnel" => (PlaneRole::Other, &["tunnel"]),
            _ => {
                return Err(format!(
                    "unknown plane container {name:?}; expected workplace-mirror or workplace-tunnel (or an empty value)"
                ));
            }
        };
        if result.iter().any(|plane| plane.name == name) {
            return Err(format!("duplicate plane container {name}"));
        }
        result.push(PlaneContainer {
            name: name.into(),
            role,
            aliases: aliases.iter().map(|s| (*s).into()).collect(),
        });
    }
    Ok(result)
}

pub(crate) fn plane_list(value: &str) -> Result<PlaneList, String> {
    parse_plane(value).map(PlaneList)
}

fn docker_host(value: &str) -> Result<String, String> {
    if value.is_empty() {
        return Err("--docker-host is required (or WRAPT_SANDBOX_DOCKER_HOST); run dev/threads-vm.sh docker-host (Lima) or dev/threads-remote.sh docker-host (remote host) to get the threads host's forwarded socket".into());
    }
    Ok(value.into())
}

/// Accept a DNS name or an IPv4 literal: no port, user info, path or IPv6.
fn guest_core_host(value: &str) -> Result<String, String> {
    let invalid = || {
        format!(
            "guest core host must be a DNS name or IPv4 address without port, user info or path, got {value:?}"
        )
    };
    if value.is_empty() || value.len() > 253 {
        return Err(invalid());
    }
    let value = value.to_ascii_lowercase();
    let label_ok = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    if !value.split('.').all(label_ok) {
        return Err(invalid());
    }
    // The URL parser reads numeric or hex last labels as IPv4 forms
    // (`127.1`, `0x7f.1`); allow them only as a strict dotted quad.
    let last = value.rsplit('.').next().unwrap_or_default();
    let numeric = last.chars().all(|c| c.is_ascii_digit()) || last.starts_with("0x");
    if numeric && value.parse::<std::net::Ipv4Addr>().is_err() {
        return Err(invalid());
    }
    // Guarantee `Url::set_host` accepts it later.
    match reqwest::Url::parse(&format!("http://{value}:8081/")) {
        Ok(url) if url.host_str() == Some(value.as_str()) => Ok(value),
        _ => Err(invalid()),
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NodeSelector(pub Vec<(String, String)>);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Tolerations(pub Vec<TolerationConfig>);

/// `key=value` pairs separated by commas. An empty value means none.
pub fn node_selector(value: &str) -> Result<NodeSelector, String> {
    if value.is_empty() {
        return Ok(NodeSelector(vec![]));
    }
    value
        .split(',')
        .map(|pair| match pair.split_once('=') {
            Some((key, value)) if !key.is_empty() => Ok((key.into(), value.into())),
            _ => Err(format!("node selector entries are key=value, got {pair:?}")),
        })
        .collect::<Result<_, _>>()
        .map(NodeSelector)
}

/// `key=value:Effect` entries (the value is optional: `key:Effect`) separated by commas. An empty
/// value means none.
pub fn tolerations(value: &str) -> Result<Tolerations, String> {
    if value.is_empty() {
        return Ok(Tolerations(vec![]));
    }
    value
        .split(',')
        .map(|entry| {
            let invalid = || format!("tolerations are key=value:Effect, got {entry:?}");
            let (pair, effect) = entry.rsplit_once(':').ok_or_else(invalid)?;
            // `key:Effect` (no `=`) tolerates any value; `key=:Effect` equals the empty value.
            let (key, value, exists) = match pair.split_once('=') {
                Some((key, value)) => (key, value, false),
                None => (pair, "", true),
            };
            if key.is_empty() || !matches!(effect, "NoSchedule" | "PreferNoSchedule" | "NoExecute")
            {
                return Err(invalid());
            }
            Ok(TolerationConfig {
                key: key.into(),
                value: value.into(),
                effect: effect.into(),
                exists,
            })
        })
        .collect::<Result<_, _>>()
        .map(Tolerations)
}

fn image_channel(value: &str) -> Result<ImageChannel, String> {
    match value {
        "stable" => Ok(ImageChannel::Stable),
        "canary" => Ok(ImageChannel::Canary),
        _ => Err("channel must be stable or canary".into()),
    }
}

fn rebind_from(value: &str) -> Result<String, String> {
    match value.strip_prefix(crate::host_key::HOST_PREFIX) {
        Some(rest)
            if !rest.is_empty() && !rest.chars().any(|c| c.is_whitespace() || c.is_control()) =>
        {
            Ok(value.to_owned())
        }
        _ => Err("--rebind-from is a host identity, host:<hostname>".into()),
    }
}

/// `--owner-id`: an incarnation id as [`crate::control::new_owner_id`] makes them, `cp-<uuid>`.
fn owner_id(value: &str) -> Result<String, String> {
    match value.strip_prefix("cp-").map(uuid::Uuid::parse_str) {
        Some(Ok(_)) => Ok(value.to_owned()),
        _ => Err("--owner-id is an incarnation id, cp-<uuid>".into()),
    }
}

fn relay_addr(value: &str) -> Result<String, String> {
    let (host, port) = value
        .rsplit_once(':')
        .ok_or("a relay address is <host>:<port>")?;
    if host.is_empty()
        || host
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '/')
        || port.parse::<u16>().ok().filter(|p| *p != 0).is_none()
    {
        return Err("a relay address is <host>:<port>".into());
    }
    // The listener's certificate carries a DNS SAN only, so guests could not verify an IP.
    if host.starts_with('[') || host.parse::<std::net::IpAddr>().is_ok() {
        return Err("the relay address host must be a DNS name, not an IP address".into());
    }
    Ok(value.into())
}

fn core_url(value: &str) -> Result<String, String> {
    let invalid =
        || "core URL must be an http(s) URL without user info, query or fragment".to_string();
    let rest = value
        .strip_prefix("http://")
        .or_else(|| value.strip_prefix("https://"))
        .ok_or_else(invalid)?;
    if value.chars().any(|c| c.is_whitespace() || c.is_control())
        || value.contains(['?', '#', '\\'])
    {
        return Err(invalid());
    }
    let authority = rest.split('/').next().ok_or_else(invalid)?;
    let (host, port) = if let Some(ipv6) = authority.strip_prefix('[') {
        let (ip, suffix) = ipv6.split_once(']').ok_or_else(invalid)?;
        ip.parse::<std::net::Ipv6Addr>().map_err(|_| invalid())?;
        let port = if suffix.is_empty() {
            None
        } else {
            Some(suffix.strip_prefix(':').ok_or_else(invalid)?)
        };
        (ip, port)
    } else {
        let (host, port) = authority
            .split_once(':')
            .map_or((authority, None), |(host, port)| (host, Some(port)));
        if host.is_empty()
            || !host
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
        {
            return Err(invalid());
        }
        (host, port)
    };
    if host.is_empty()
        || port.is_some_and(|p| {
            p.is_empty() || !p.bytes().all(|c| c.is_ascii_digit()) || p.parse::<u16>().is_err()
        })
    {
        return Err(invalid());
    }
    Ok(value.into())
}

/// Points every argument at the newest spelling of its variable that is set (`WRAPT_X`, then
/// `WORKPLACE_X`, then the pre-rename `HARNESS_X`), with one deprecation warning per old name
/// (ADR-0113, ADR-0124, removed in RN2). The unchanged chart still sets the old names (option
/// (a)). The argument's own `env` name is the canonical one the code declares.
fn with_legacy_env(command: clap::Command) -> clap::Command {
    command
        .mut_args(|arg| {
            let Some(name) = arg.get_env().and_then(|n| n.to_str()).map(str::to_owned) else {
                return arg;
            };
            let Some((position, winner)) = wrapt_core::legacy_env::spellings(&name)
                .into_iter()
                .enumerate()
                .find(|(_, spelling)| std::env::var_os(spelling).is_some())
            else {
                return arg;
            };
            if position > 0 {
                wrapt_core::legacy_env::warn_deprecated(&winner);
            }
            if winner == name {
                arg
            } else {
                // A few static names for the life of the process: clap keeps the name as `&'static`.
                arg.env(&*Box::leak(winner.into_boxed_str()))
            }
        })
        .mut_subcommands(with_legacy_env)
}

#[derive(Clone, Debug, Parser)]
#[command(
    name = "wrapt-sandbox",
    about = "Development sandboxes on the isolated threads VM"
)]
pub struct Command {
    #[arg(long, global = true, env = "WRAPT_SANDBOX_DOCKER_HOST", value_parser = docker_host, help = "Threads host socket; run dev/threads-vm.sh docker-host or dev/threads-remote.sh docker-host")]
    pub docker_host: Option<String>,
    #[arg(
        long,
        global = true,
        env = "WRAPT_SANDBOX_IMAGE_REPOSITORY",
        default_value = "wrapt-thread"
    )]
    pub image_repository: String,
    #[arg(
        long,
        global = true,
        env = "WRAPT_SANDBOX_DOMAIN",
        default_value = "sb.wrapt.example"
    )]
    pub domain: String,
    #[arg(long, global = true, env = "WRAPT_SANDBOX_CORE_URL", value_parser = core_url, help = "Core URL (control: http://127.0.0.1:8081; local guest: http://<--guest-core-host>:8081)")]
    pub core_url: Option<String>,
    #[arg(long, global = true, env = "WRAPT_SANDBOX_GUEST_CORE_HOST", value_parser = guest_core_host, default_value = DEFAULT_GUEST_CORE_HOST, help = "Host threads use to reach the core (Lima: host.lima.internal; remote host: its forward address)")]
    pub guest_core_host: String,
    #[arg(long, global = true, env = "WRAPT_SANDBOX_PLANE", default_value = "workplace-mirror", value_parser = plane_list)]
    pub plane: PlaneList,
    /// Default: 3 for `local`, 60 for `k8s`.
    #[arg(long, global = true, env = "WRAPT_SANDBOX_MAX_RUNNING")]
    pub max_running: Option<u32>,
    /// Default: 6144 for `local`, 65536 for `k8s`.
    #[arg(long, global = true, env = "WRAPT_SANDBOX_THREAD_MEMORY_CAP_MIB")]
    pub thread_memory_cap_mib: Option<u64>,
    #[command(subcommand)]
    pub command: Scope,
}

#[derive(Clone, Debug, Subcommand)]
pub enum Scope {
    /// Converge sandbox desired state from the core, and maintain guest relays.
    Control(Box<ControlOptions>),
    Local {
        #[command(subcommand)]
        command: LocalCommand,
    },
    /// The host-worktree runner's tools (OS4d); they need no Docker host.
    Host {
        #[command(subcommand)]
        command: HostCommand,
    },
    /// Check a runner profile (`test`) or the machine's prerequisites (`doctor`) (OS4b-3).
    Runner {
        #[command(subcommand)]
        command: RunnerCommand,
    },
    /// The root helper of a paired machine that can host Wrapt (OV4g2).
    Home {
        #[command(subcommand)]
        command: crate::home::HomeCommand,
    },
}

/// `runner` subcommands. Both take the same settings as `control`, so the implicit `default`
/// profile and the `--secrets-dir` mean the same thing here.
#[derive(Clone, Debug, Subcommand)]
pub enum RunnerCommand {
    /// Reach a profile's backend and report what was found: references, reachability, identity
    /// and capabilities. Creates nothing unless `--lifecycle`. Exit 1 when a step failed.
    Test {
        /// The profile name; `default` is the one the `--provider` flags build.
        name: String,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
        /// Also claim, attach, detach, terminate and delete a probe machine and workspace,
        /// then check that nothing of it remains.
        #[arg(long)]
        lifecycle: bool,
        #[command(flatten)]
        options: Box<ControlOptions>,
    },
    /// Check the local prerequisites of the profiles this machine would serve (exit 1 when
    /// something is missing). The host section is the `host doctor` report.
    Doctor {
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
        /// The server configuration file whose `[runners.host]` section is checked.
        #[arg(long, value_name = "FILE")]
        config: Option<PathBuf>,
        #[command(flatten)]
        options: Box<ControlOptions>,
    },
    /// Run this machine as a paired thread runner (OV4b): show a one-time pairing code (or
    /// claim a pairing token), wait for an admin to confirm the key fingerprint, then serve the
    /// profile the core assigns. State lives under `--state-dir`; the code is shown only by
    /// `runner status`.
    Run(Box<RunArgs>),
    /// What this machine is waiting for: its state, the current pairing code while valid, the
    /// key fingerprint and the core and profile it is paired with. Exit 0.
    Status(StatusArgs),
    /// Forget this machine's pairing so it can be paired again.
    Pair(PairArgs),
}

/// `runner run` (OV4b D9). The Docker endpoint (`--docker-host`) and the plane (`--plane`) are
/// the global options.
#[derive(Clone, Debug, clap::Args)]
pub struct RunArgs {
    /// Where the machine key, the pairing and the account token are kept.
    #[arg(long, value_name = "DIR", default_value = "/var/lib/wrapt-runner")]
    pub state_dir: PathBuf,
    /// Where the pairing code file is kept (`runner status` reads it).
    #[arg(long, value_name = "DIR", default_value = "/run/wrapt-runner")]
    pub runtime_dir: PathBuf,
    /// What backs this machine's profile. A paired machine serves only Docker, directly or
    /// through Lima; `host` is not offered.
    #[arg(long, value_enum, default_value_t)]
    pub kind: crate::runner_agent::RunnerKind,
    /// Where the pairing listener binds while the machine is unpaired.
    #[arg(long, default_value = "0.0.0.0:8097")]
    pub pair_listen: std::net::SocketAddr,
    /// The address the two thread forwards bind (the forward interface of the remote host). The
    /// profile tells guests to dial 10.209.255.1, so only that address (or loopback, for local
    /// runs no guest dials) is accepted.
    #[arg(long, default_value = "10.209.255.1")]
    pub forward_ip: std::net::IpAddr,
    /// The core to claim a pairing token at (needed only when a pairing token file exists).
    #[arg(long, value_name = "URL", value_parser = core_url)]
    pub server: Option<String>,
    /// Wait for Wrapt to connect instead of claiming the pairing token: the machine serves the
    /// token form of the pairing handshake on `--pair-listen` and accepts only Wrapt's key
    /// (`<state-dir>/wrapt-key`, or `--wrapt-key-file`). For a server Wrapt creates when it has
    /// no address of its own.
    #[arg(long, conflicts_with = "server")]
    pub wait_for_wrapt: bool,
    /// The file holding Wrapt's public link key (one `ssh-ed25519` line), with
    /// `--wait-for-wrapt`: for `--kind k8s` the chart's mounted Secret key `wrapt-key`; for
    /// Docker it defaults to `<state-dir>/wrapt-key`, written by the installer.
    #[arg(long, value_name = "FILE", requires = "wait_for_wrapt")]
    pub wrapt_key_file: Option<PathBuf>,
    /// The file holding a one-time pairing token, read and never deleted (a Kubernetes Secret
    /// mounted read-only, `--kind k8s`). Without it a token is read from
    /// `<state-dir>/pairing-token` and deleted after the claim.
    #[arg(long, value_name = "FILE")]
    pub pairing_token_file: Option<PathBuf>,
    /// How many sandboxes the control loop works on at once.
    #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u16).range(1..))]
    pub concurrency: u16,
    #[arg(long)]
    pub tunnel_ca_dir: Option<PathBuf>,
    #[arg(long)]
    pub tunnel_addr: Option<String>,
    #[arg(long)]
    pub tunnel_server_name: Option<String>,
}

/// `runner status`.
#[derive(Clone, Debug, clap::Args)]
pub struct StatusArgs {
    #[arg(long, value_name = "DIR", default_value = "/var/lib/wrapt-runner")]
    pub state_dir: PathBuf,
    #[arg(long, value_name = "DIR", default_value = "/run/wrapt-runner")]
    pub runtime_dir: PathBuf,
    /// Print the status as JSON.
    #[arg(long)]
    pub json: bool,
}

/// `runner pair --reset`.
#[derive(Clone, Debug, clap::Args)]
pub struct PairArgs {
    #[arg(long, value_name = "DIR", default_value = "/var/lib/wrapt-runner")]
    pub state_dir: PathBuf,
    /// Forget the pairing and the account token (the key stays unless `--new-key`).
    #[arg(long, required = true)]
    pub reset: bool,
    /// Also delete the machine key: the machine pairs as a new identity.
    #[arg(long)]
    pub new_key: bool,
}

#[derive(Clone, Debug, Subcommand)]
pub enum HostCommand {
    /// Report what the host runner would refuse on this machine and why (exit 1 when
    /// anything would be refused). Creates nothing.
    Doctor {
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
        /// The server configuration file (default: `$WRAPT_CONFIG_DIR/selfhost.toml`,
        /// then `default.toml`).
        #[arg(long, env = "WRAPT_SANDBOX_SERVER_CONFIG")]
        config: Option<PathBuf>,
    },
}

/// The host doctor's report for `config` (default: the server configuration file). Shared by
/// `host doctor` and the host section of `runner doctor`: one implementation.
#[must_use]
pub fn host_doctor_report(config: Option<&std::path::Path>) -> crate::host::doctor::DoctorReport {
    let path = host_server_config_path(config);
    let probe = crate::host::doctor::SystemProbe::for_config_file(&path);
    crate::host::doctor::diagnose(&probe, &path)
}

/// Run `host doctor`: print the report to `out` and return the exit code.
///
/// # Errors
/// [`CliError`] when the report cannot be written.
pub fn run_host(command: &HostCommand, out: &mut dyn std::io::Write) -> Result<u8, CliError> {
    let HostCommand::Doctor { json, config } = command;
    let report = host_doctor_report(config.as_deref());
    let text = if *json {
        let mut t = serde_json::to_string_pretty(&report.to_json()).unwrap_or_default();
        t.push('\n');
        t
    } else {
        report.to_text()
    };
    out.write_all(text.as_bytes())
        .map_err(|e| CliError::Request(format!("cannot write the report: {e}")))?;
    Ok(report.exit_code())
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, clap::ValueEnum)]
pub enum ProviderKind {
    /// Docker on the development threads VM or remote host (ADR-0092).
    #[default]
    Local,
    /// Thread pods in the cluster the process runs in (ADR-0050 amendment).
    K8s,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, clap::ValueEnum)]
pub enum RuntimeKind {
    Sysbox,
    Kata,
}

/// `k8s` provider settings. An unset option takes the `K8sConfig` default.
#[derive(Clone, Debug, Default, clap::Args)]
pub struct K8sOptions {
    /// The threads namespace; the control plane's Role is limited to it.
    #[arg(long, env = "WRAPT_SANDBOX_K8S_NAMESPACE")]
    pub k8s_namespace: Option<String>,
    #[arg(long, env = "WRAPT_SANDBOX_K8S_RUNTIME", value_enum)]
    pub k8s_runtime: Option<RuntimeKind>,
    /// Pinned image of the stable channel, preferably by digest. Required for `k8s`.
    #[arg(long, env = "WRAPT_SANDBOX_K8S_IMAGE_STABLE")]
    pub k8s_image_stable: Option<String>,
    /// Pinned image of the canary channel. Unset: canary claims fail with image missing.
    #[arg(long, env = "WRAPT_SANDBOX_K8S_IMAGE_CANARY")]
    pub k8s_image_canary: Option<String>,
    #[arg(long, env = "WRAPT_SANDBOX_K8S_STORAGE_CLASS")]
    pub k8s_storage_class: Option<String>,
    #[arg(long, env = "WRAPT_SANDBOX_K8S_SNAPSHOT_CLASS")]
    pub k8s_snapshot_class: Option<String>,
    /// The thread pods' ServiceAccount (no token, no Pod Identity).
    #[arg(long, env = "WRAPT_SANDBOX_K8S_SERVICE_ACCOUNT")]
    pub k8s_service_account: Option<String>,
    /// `key=value,...`; an empty value sets none.
    /// DNS domain of the default node selector and toleration labels (default: the compatibility value, see ADR-0121 OS7c).
    #[arg(long, env = "WRAPT_SANDBOX_K8S_LABEL_DOMAIN")]
    pub k8s_label_domain: Option<String>,
    #[arg(long, env = "WRAPT_SANDBOX_K8S_NODE_SELECTOR", value_parser = node_selector)]
    pub k8s_node_selector: Option<NodeSelector>,
    /// `key=value:Effect,...`; an empty value sets none.
    #[arg(long, env = "WRAPT_SANDBOX_K8S_TOLERATIONS", value_parser = tolerations)]
    pub k8s_tolerations: Option<Tolerations>,
    /// The zone reported to the core.
    #[arg(long, env = "WRAPT_SANDBOX_K8S_ZONE")]
    pub k8s_zone: Option<String>,
    #[arg(long, env = "WRAPT_SANDBOX_K8S_THREAD_CPU_CAP")]
    pub k8s_thread_cpu_cap: Option<u32>,
}

#[derive(Clone, Debug, clap::Args)]
pub struct ControlOptions {
    #[arg(long, env = "WRAPT_SANDBOX_PROVIDER", value_enum, default_value_t)]
    pub provider: ProviderKind,
    /// A runner profile this control plane serves; repeat the flag or comma separate the names
    /// (env WRAPT_SANDBOX_RUNNERS). Without it the process serves one implicit profile
    /// `default`, built from `--provider` and its flags. `default` is built from those flags;
    /// every other profile is fetched from the core and built from its kind (`docker` or `k8s`).
    #[arg(long = "runner", env = "WRAPT_SANDBOX_RUNNERS", value_delimiter = ',')]
    pub runner: Vec<String>,
    /// Where `file:` secret references of fetched profiles are read from. A profile names
    /// references (an environment variable or a file here), never values.
    #[arg(long, env = "WRAPT_SANDBOX_SECRETS_DIR")]
    pub secrets_dir: Option<PathBuf>,
    #[command(flatten)]
    pub k8s: Box<K8sOptions>,
    /// Set only by the paired-cluster runner agent: fetched Kubernetes profiles take
    /// `--k8s-node-selector` and `--k8s-tolerations` from this process.
    #[arg(long, hide = true)]
    pub runner_agent_scheduling: bool,
    /// A kubeconfig document for the Kubernetes profiles this process serves, for the runner
    /// agent's tests; unset, a profile uses the pod's own service account (or the kubeconfig it
    /// names). Never a flag, never logged.
    #[arg(skip)]
    pub kubeconfig_document: Option<secrecy::SecretString>,
    /// Without it, the token comes from WRAPT_SANDBOX_CORE_TOKEN.
    #[arg(long, env = "WRAPT_SANDBOX_CORE_TOKEN_FILE")]
    pub core_token_file: Option<PathBuf>,
    /// The key of a paired machine (OpenSSH Ed25519 private key, OV4b). With it every request
    /// to the core also carries a `Wrapt-Runner-Proof` over the method and the path and query as
    /// sent; the bearer token stays. A paired runner's account only works with the proof.
    #[arg(long, env = "WRAPT_SANDBOX_MACHINE_KEY")]
    pub machine_key: Option<PathBuf>,
    /// The core URL written into the guest start document: what threads on this machine dial
    /// (a paired runner: its forward, `http://10.209.255.1:8081`). It is independent of
    /// `--core-url`, which is where this control plane dials. Order of precedence: the profile's
    /// `guest_core_url` setting, then this option, then today's derivation (`--core-url` with a
    /// loopback host rewritten to `--guest-core-host`, or `http://<--guest-core-host>:8081`).
    #[arg(long, env = "WRAPT_SANDBOX_GUEST_CORE_URL", value_parser = core_url)]
    pub guest_core_url: Option<String>,
    #[arg(long, env = "WRAPT_SANDBOX_CONCURRENCY", default_value_t=4, value_parser=clap::value_parser!(u16).range(1..))]
    pub concurrency: u16,
    #[arg(long, env = "WRAPT_SANDBOX_TUNNEL_CA_DIR")]
    pub tunnel_ca_dir: Option<PathBuf>,
    #[arg(long, env = "WRAPT_SANDBOX_TUNNEL_ADDR")]
    pub tunnel_addr: Option<String>,
    #[arg(long, env = "WRAPT_SANDBOX_TUNNEL_SERVER_NAME")]
    pub tunnel_server_name: Option<String>,
    /// Listen address of the dial-out guest relay (OS4c); needs `--tunnel-ca-dir` and `--relay-addr`.
    #[arg(long, env = "WRAPT_SANDBOX_RELAY_LISTEN")]
    pub relay_listen: Option<std::net::SocketAddr>,
    /// `host:port` a dial-out guest connects to (reaches `--relay-listen`); the host is the
    /// server name in the relay certificate.
    #[arg(long, env = "WRAPT_SANDBOX_RELAY_ADDR", value_parser = relay_addr)]
    pub relay_addr: Option<String>,
    #[arg(long, default_value = "https://github.com/{repo}.git")]
    pub repo_url_template: String,
    /// The server configuration file whose `[runners.host]` section enables and shapes the
    /// host runner (OS4d). Without it: `$WRAPT_CONFIG_DIR/selfhost.toml`, then
    /// `default.toml` (the directory defaults to `./config`). An unreadable or absent file
    /// means the host runner is disabled.
    #[arg(long, env = "WRAPT_SANDBOX_SERVER_CONFIG")]
    pub server_config: Option<PathBuf>,
    /// An Ed25519 key in OpenSSH format, created `0600` on first use (OV3). With it a host
    /// profile's backend identity is `host-key:SHA256:<fingerprint>` instead of
    /// `host:<hostname>`.
    #[arg(long, env = "WRAPT_SANDBOX_HOST_KEY")]
    pub host_key: Option<PathBuf>,
    /// The identity the core recorded before the key identity, `host:<hostname>`. When the core
    /// refuses the key identity, the controller announces this one, takes the lease and asks for
    /// the one rebind (OV3). Without it a changed identity stays final.
    #[arg(long, env = "WRAPT_SANDBOX_REBIND_FROM", requires = "host_key", value_parser = rebind_from)]
    pub rebind_from: Option<String>,
    /// The incarnation id this process polls, announces and fetches secrets as (`cp-<uuid>`),
    /// instead of a random one. The managed runner's supervisor gives a fresh one at every start
    /// and records it, so that it can release the lease once this process is proven gone
    /// (ADR-0117 §5, amendment 2026-12-10). Never reuse one: a restart is a new incarnation.
    #[arg(long, env = "WRAPT_SANDBOX_OWNER_ID", value_parser = owner_id)]
    pub owner_id: Option<String>,
    /// The process that started this control plane. Once this process's parent is no longer it
    /// (that process died and this one was re-parented), the control plane stops as on SIGTERM:
    /// each worker finishes its in-flight provider call, then the process exits. The managed
    /// runner's supervisor passes its own pid, so a controller never outlives its server.
    #[arg(long, env = "WRAPT_SANDBOX_PARENT_PID", value_parser = clap::value_parser!(u32).range(2..))]
    pub parent_pid: Option<u32>,
}

#[derive(Clone, Debug, Subcommand)]
pub enum LocalCommand {
    Doctor,
    Start {
        #[arg(long)]
        sandbox: SandboxId,
        #[arg(long)]
        thread: Option<ThreadKey>,
        #[arg(long, default_value = "4x16")]
        size: Size,
        #[arg(long, default_value = "stable", value_parser = image_channel)]
        channel: ImageChannel,
        /// Issue this machine's tunnel credentials from a development CA directory.
        #[arg(long)]
        tunnel_ca: Option<PathBuf>,
    },
    Suspend {
        #[arg(long)]
        sandbox: SandboxId,
    },
    Resume {
        #[arg(long)]
        sandbox: SandboxId,
        /// Issue fresh tunnel credentials for the resumed machine incarnation.
        #[arg(long)]
        tunnel_ca: Option<PathBuf>,
    },
    Destroy {
        #[arg(long)]
        sandbox: SandboxId,
        #[arg(long)]
        yes: bool,
    },
    List,
}

impl Command {
    /// The provider `control` drives; local subcommands always use Docker.
    pub fn provider(&self) -> ProviderKind {
        match &self.command {
            Scope::Control(options) => options.provider,
            Scope::Local { .. } => ProviderKind::Local,
            // No provider is built; anything but `Local` keeps the Docker host optional.
            Scope::Host { .. } | Scope::Home { .. } => ProviderKind::K8s,
            // `test default` follows the flags; every other profile comes from the core, and
            // the doctor reports a missing Docker host instead of refusing to start.
            Scope::Runner {
                command: RunnerCommand::Test { name, options, .. },
            } if name == crate::runner::DEFAULT_PROFILE => options.provider,
            Scope::Runner { .. } => ProviderKind::K8s,
        }
    }

    /// The `control` settings of `control` and of the `runner` checks.
    pub fn control_options(&self) -> Option<&ControlOptions> {
        match &self.command {
            Scope::Control(options) => Some(options),
            Scope::Runner {
                command: RunnerCommand::Test { options, .. } | RunnerCommand::Doctor { options, .. },
            } => Some(options),
            Scope::Runner { .. }
            | Scope::Local { .. }
            | Scope::Host { .. }
            | Scope::Home { .. } => None,
        }
    }

    /// The profiles `control` serves: the repeated `--runner` names, or the implicit `default`.
    pub fn runner_names(&self) -> Vec<String> {
        match &self.command {
            Scope::Runner {
                command: RunnerCommand::Test { name, .. },
            } => vec![name.clone()],
            _ => match self.control_options() {
                Some(options) if !options.runner.is_empty() => {
                    options.runner.iter().map(|n| n.trim().to_owned()).collect()
                }
                _ => vec![crate::runner::DEFAULT_PROFILE.to_owned()],
            },
        }
    }

    /// Whether the `--provider` flags build a profile: `default` is among the served profiles.
    pub fn serves_default(&self) -> bool {
        self.runner_names()
            .iter()
            .any(|n| n == crate::runner::DEFAULT_PROFILE)
    }

    pub fn validate(&self) -> Result<(), CliError> {
        let names = self.runner_names();
        for (i, name) in names.iter().enumerate() {
            if !crate::runner::valid_name(name) {
                return Err(CliError::Request(format!(
                    "runner profile {name:?} is not a valid name (lowercase letters, digits and '-')"
                )));
            }
            if names[..i].contains(name) {
                return Err(CliError::Request(format!(
                    "runner profile {name:?} is named twice"
                )));
            }
        }
        if self.provider() == ProviderKind::Local && self.serves_default() {
            docker_host(self.docker_host.as_deref().unwrap_or_default())
                .map_err(CliError::Request)?;
        }
        if let Scope::Control(options) = &self.command
            && (options.relay_listen.is_some() || options.relay_addr.is_some())
            && (options.tunnel_ca_dir.is_none()
                || options.relay_listen.is_none()
                || options.relay_addr.is_none())
        {
            return Err(CliError::Request(
                "--relay-listen and --relay-addr go together and need --tunnel-ca-dir".into(),
            ));
        }
        if matches!(
            &self.command,
            Scope::Local {
                command: LocalCommand::Destroy { yes: false, .. }
            }
        ) {
            return Err(CliError::Request(
                "destroy deletes the sandbox's workspace and snapshots; pass --yes".into(),
            ));
        }
        Ok(())
    }

    /// Validate the required global after clap has propagated options through
    /// subcommands. Required global arguments are not supported by clap.
    pub fn try_parse_from<I, T>(args: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        let matches =
            with_legacy_env(<Self as CommandFactory>::command()).try_get_matches_from(args)?;
        let command = <Self as FromArgMatches>::from_arg_matches(&matches)?;
        if command.docker_host.is_none()
            && command.provider() == ProviderKind::Local
            && command.serves_default()
        {
            return Err(clap::Error::raw(
                clap::error::ErrorKind::MissingRequiredArgument,
                "--docker-host is required (or WRAPT_SANDBOX_DOCKER_HOST); run dev/threads-vm.sh docker-host (Lima) or dev/threads-remote.sh docker-host (remote host)",
            ));
        }
        Ok(command)
    }

    pub fn control_core_url(&self) -> String {
        let provider = self
            .control_options()
            .map_or(self.provider(), |o| o.provider);
        match (&self.core_url, provider) {
            (Some(url), _) => url.clone(),
            (None, ProviderKind::Local) => "http://127.0.0.1:8081".into(),
            (None, ProviderKind::K8s) => K8sConfig::default().core_url,
        }
    }

    /// The `k8s` provider's configuration. Thread pods reach the core at the same URL as the
    /// control plane: both run in the cluster.
    pub fn k8s_config(&self) -> Result<K8sConfig, CliError> {
        let Some(options) = self.control_options() else {
            return Err(CliError::Request(
                "the k8s provider is only used by control".into(),
            ));
        };
        let o = &options.k8s;
        let mut config = K8sConfig {
            image_repository: self.image_repository.clone(),
            core_url: self.control_core_url(),
            threadd_tunnel_addr: options.tunnel_addr.clone(),
            threadd_tunnel_server_name: options.tunnel_server_name.clone(),
            ..K8sConfig::default()
        };
        let stable = o.k8s_image_stable.clone().filter(|i| !i.is_empty()).ok_or_else(|| {
            CliError::Request(
                "the k8s provider needs a pinned stable image: --k8s-image-stable (or WRAPT_SANDBOX_K8S_IMAGE_STABLE)".into(),
            )
        })?;
        config.images.insert(ImageChannel::Stable, stable);
        if let Some(canary) = o.k8s_image_canary.clone().filter(|i| !i.is_empty()) {
            config.images.insert(ImageChannel::Canary, canary);
        }
        if let Some(v) = &o.k8s_namespace {
            config.namespace.clone_from(v);
        }
        match o.k8s_runtime {
            Some(RuntimeKind::Sysbox) => config.runtime = RuntimeProfile::sysbox(),
            Some(RuntimeKind::Kata) => config.runtime = RuntimeProfile::kata(),
            None => {}
        }
        if let Some(v) = &o.k8s_storage_class {
            config.storage_class.clone_from(v);
        }
        if let Some(v) = &o.k8s_snapshot_class {
            config.snapshot_class = Some(v.clone()).filter(|v| !v.is_empty());
        }
        if let Some(v) = &o.k8s_service_account {
            config.service_account.clone_from(v);
        }
        if let Some(url) = &options.guest_core_url {
            config.core_url.clone_from(url);
        }
        if let Some(v) = &o.k8s_label_domain {
            config.set_label_domain(v);
        }
        if let Some(v) = &o.k8s_node_selector {
            config.node_selector = v.0.iter().cloned().collect();
        }
        if let Some(v) = &o.k8s_tolerations {
            config.tolerations.clone_from(&v.0);
        }
        if let Some(v) = &o.k8s_zone {
            config.zone.clone_from(v);
        }
        if let Some(v) = o.k8s_thread_cpu_cap {
            config.thread_cpu_cap = v;
        }
        if let Some(v) = self.max_running {
            config.max_running = v;
        }
        if let Some(v) = self.thread_memory_cap_mib {
            config.thread_memory_cap_mib = v;
        }
        config.validate()?;
        Ok(config)
    }

    /// What a profile fetched from the core builds on: this process's image repository, core
    /// endpoint, tunnel and plane flags. The profile's own `config` overrides them.
    pub fn profile_defaults(&self, ssh_user_ca: Option<String>) -> Defaults {
        let mut local = self.local_config();
        local.ssh_user_ca.clone_from(&ssh_user_ca);
        let (tunnel_addr, tunnel_server_name) = self.control_options().map_or((None, None), |o| {
            (o.tunnel_addr.clone(), o.tunnel_server_name.clone())
        });
        let mut k8s = K8sConfig {
            image_repository: self.image_repository.clone(),
            core_url: self
                .core_url
                .clone()
                .unwrap_or_else(|| K8sConfig::default().core_url),
            threadd_tunnel_addr: tunnel_addr,
            threadd_tunnel_server_name: tunnel_server_name,
            ssh_user_ca,
            ..K8sConfig::default()
        };
        if let Scope::Control(o) = &self.command
            && let Some(domain) = o.k8s.k8s_label_domain.as_deref().filter(|d| !d.is_empty())
        {
            k8s.set_label_domain(domain);
        }
        if let Scope::Control(o) = &self.command {
            // Thread pods dial the guest address (a cluster agent's forward service), not Wrapt.
            if let Some(url) = &o.guest_core_url {
                k8s.core_url.clone_from(url);
            }
            if let Some(account) = o
                .k8s
                .k8s_service_account
                .as_deref()
                .filter(|a| !a.is_empty())
            {
                k8s.service_account = account.to_owned();
            }
        }
        if let Scope::Control(o) = &self.command
            && o.runner_agent_scheduling
        {
            // Only the paired-cluster agent hands its scheduling to fetched profiles; a plain
            // controller's flags reach its implicit profile only, as before.
            if let Some(selector) = &o.k8s.k8s_node_selector {
                k8s.node_selector = selector.0.iter().cloned().collect();
            }
            if let Some(tolerations) = &o.k8s.k8s_tolerations {
                k8s.tolerations.clone_from(&tolerations.0);
            }
        }
        let guest_core_url_set = self
            .control_options()
            .is_some_and(|o| o.guest_core_url.is_some());
        Defaults {
            local,
            k8s,
            guest_core_url_set,
        }
    }

    pub fn local_config(&self) -> LocalConfig {
        let mut config = LocalConfig {
            image_repository: self.image_repository.clone(),
            domain: self.domain.clone(),
            core_url: self
                .core_url
                .clone()
                .unwrap_or_else(|| format!("http://{}:8081", self.guest_core_host)),
            plane: self.plane.0.clone(),
            ..LocalConfig::default()
        };
        if let Some(v) = self.max_running {
            config.max_running = v;
        }
        if let Some(v) = self.thread_memory_cap_mib {
            config.thread_memory_cap_mib = v;
        }
        if let Some(options) = self.control_options() {
            config.threadd_tunnel_addr = options.tunnel_addr.clone();
            config.threadd_tunnel_server_name = options.tunnel_server_name.clone();
            if let Some(url) = &options.guest_core_url {
                // Where guests dial is its own setting, independent of the controller's upstream.
                config.core_url.clone_from(url);
                return config;
            }
            // The controller runs on the Mac; a guest's loopback is its own
            // container. Preserve the port and path through the guest core host.
            if let Ok(mut url) = reqwest::Url::parse(&config.core_url)
                && matches!(
                    url.host_str(),
                    Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
                )
            {
                // The value parser guarantees the host is accepted.
                let rewritten = url.set_host(Some(&self.guest_core_host));
                debug_assert!(rewritten.is_ok());
                if rewritten.is_ok() {
                    config.core_url = url.to_string();
                }
            }
        }
        config
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CliError {
    #[error(transparent)]
    Sandbox(#[from] SandboxError),
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error("could not write command output: {0}")]
    Output(#[from] std::io::Error),
    #[error("could not encode command output: {0}")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Runner(#[from] RunnerError),
    #[error("{0}")]
    Request(String),
    /// Wrapt could not be reached (a transport failure, not an answer): a linked runner waits
    /// for its link and tries again; every other caller treats it like [`CliError::Request`].
    #[error("{0}")]
    CoreUnreachable(String),
    /// Wrapt refused the machine's signed request, most likely for its clock (RS3 D3). It is
    /// transient: a runner agent says so and tries again until the clock is right; every other
    /// caller treats it like [`CliError::Request`]. `clock_offset_secs` is Wrapt's time minus
    /// this machine's (negative: this machine is ahead), when Wrapt's answer gave its time.
    #[error("{message}")]
    ClockRefused {
        message: String,
        clock_offset_secs: Option<i64>,
    },
}

impl CliError {
    /// The error for a refused proof, from the core client's own message.
    fn clock_refused(cause: crate::control::core_client::CoreError) -> Option<Self> {
        match cause {
            crate::control::core_client::CoreError::ProofRefused { clock_offset_secs } => {
                Some(Self::ClockRefused {
                    message: cause.to_string(),
                    clock_offset_secs,
                })
            }
            _ => None,
        }
    }
}

fn write_json(out: &mut (dyn Write + Send), value: &impl Serialize) -> Result<(), CliError> {
    serde_json::to_writer(&mut *out, value)?;
    writeln!(out)?;
    Ok(())
}

fn token(sandbox: &SandboxId, suffix: &str) -> Result<ClientToken, SandboxError> {
    let id = sandbox.as_str();
    if id.len() + suffix.len() <= 64 {
        return format!("{id}{suffix}").parse();
    }
    // FNV-1a has a stable definition across Rust releases and CLI processes.
    let hash = id.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    let prefix = &id[..64 - suffix.len() - 17];
    format!("{prefix}-{hash:016x}{suffix}").parse()
}

fn machine_token(sandbox: &SandboxId, daemon_time: &str) -> Result<ClientToken, CliError> {
    static LAST: AtomicU64 = AtomicU64::new(0);
    // Use the daemon clock, like snapshot metadata, without introducing a
    // platform-core dependency for this outside binary (ADR-0001/0002).
    let timestamp: jiff::Timestamp = daemon_time
        .parse()
        .map_err(|_| CliError::Request("Docker info has no valid system time".into()))?;
    let now = u64::try_from(timestamp.as_second())
        .map_err(|_| CliError::Request("Docker clock is before the Unix epoch".into()))?;
    // Distinct attempts in the same CLI process (including offline tests) must
    // not reuse a claim token when they happen within one clock tick.
    let previous = LAST
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
            Some(now.max(last.saturating_add(1)))
        })
        .map_err(|_| CliError::Request("could not allocate launch token".into()))?;
    Ok(token(
        sandbox,
        &format!("-m{}", now.max(previous.saturating_add(1))),
    )?)
}

async fn launch<D: DockerOps + 'static>(
    provider: &LocalProvider<D>,
    sandbox: SandboxId,
    launch: LaunchSettings,
    workspace: Option<Workspace>,
    daemon_time: &str,
    tunnel_ca: Option<&TunnelCa>,
) -> Result<(Machine, Workspace), CliError> {
    if tunnel_ca.is_some() && launch.thread.is_none() {
        return Err(CliError::Request("--tunnel-ca requires a thread key; use local start --thread TH-… (resume reuses the workspace's thread)".into()));
    }
    let machine = provider
        .claim(&ClaimRequest {
            token: machine_token(&sandbox, daemon_time)?,
            sandbox: sandbox.clone(),
            launch: launch.clone(),
            zone: workspace.as_ref().map(|ws| ws.zone.clone()),
        })
        .await?;
    let result = async {
        let workspace = match workspace {
            Some(ws) => ws,
            None => {
                provider
                    .create_workspace(&WorkspaceRequest {
                        token: token(&sandbox, "-ws")?,
                        sandbox,
                        size_gb: 60,
                        zone: machine.zone.clone(),
                        launch,
                        from: None,
                    })
                    .await?
            }
        };
        let attached = provider.attach(&machine, &workspace.id).await?;
        if let Some(ca) = tunnel_ca {
            // Reuse the daemon clock already used for local lifecycle metadata.
            let now = daemon_time
                .parse()
                .map_err(|_| CliError::Request("Docker info has no valid system time".into()))?;
            deliver_tunnel_credentials(provider, &attached, ca, now).await?;
        }
        Ok((attached, workspace))
    }
    .await;
    if result.is_err() {
        // A failed start must release capacity; retain any workspace for resume.
        provider.terminate(&machine).await?;
    }
    result
}

async fn deliver_tunnel_credentials<D: DockerOps + 'static>(
    provider: &LocalProvider<D>,
    machine: &Machine,
    ca: &TunnelCa,
    now: jiff::Timestamp,
) -> Result<(), CliError> {
    let thread = machine.launch.thread.as_ref().ok_or_else(|| {
        CliError::Request(
            "--tunnel-ca requires a thread key in the machine's launch settings".into(),
        )
    })?;
    let identity = TunnelIdentity::new(
        machine.sandbox.to_string(),
        thread.to_string(),
        machine.id.to_string(),
    )
    .map_err(|error| CliError::Request(format!("could not identify tunnel machine: {error}")))?;
    let issued = ca.issue_client(&identity, now).map_err(|error| {
        CliError::Request(format!("could not issue tunnel certificate: {error}"))
    })?;
    // Root threadd reads all three owner-only files from /run's tmpfs. Put the
    // certificate last; no key or certificate is placed in Docker configuration.
    for (path, contents) in [
        ("/run/wrapt/tunnel/ca.pem", ca.cert_pem()),
        ("/run/wrapt/tunnel/key.pem", issued.key_pem),
        ("/run/wrapt/tunnel/cert.pem", issued.cert_pem),
    ] {
        provider
            .put_runtime_file(
                machine,
                RuntimeFile::new(
                    path.parse()?,
                    RuntimeOwner::Root,
                    0o600,
                    contents.into_bytes().into(),
                )?,
            )
            .await?;
    }
    Ok(())
}

/// Execute with a shared transport. Cloning a transport preserves Docker state;
/// the doctor probes it after the same identity check as lifecycle commands.
pub async fn run<D: DockerOps + Clone + 'static>(
    cmd: Command,
    docker: D,
    out: &mut (dyn Write + Send),
) -> Result<(), CliError> {
    cmd.validate()?;
    let Scope::Local { command } = &cmd.command else {
        if cmd.provider() == ProviderKind::K8s {
            return run_k8s_control(cmd).await;
        }
        return run_control(cmd, docker).await;
    };
    let tunnel_ca = match command {
        LocalCommand::Start { tunnel_ca, .. } | LocalCommand::Resume { tunnel_ca, .. } => {
            tunnel_ca.as_ref()
        }
        _ => None,
    }
    .map(|dir| {
        TunnelCa::load_dir(dir).map_err(|error| {
            CliError::Request(format!(
                "could not load tunnel CA from {}: {error}",
                dir.display()
            ))
        })
    })
    .transpose()?;
    let config = cmd.local_config();
    let provider = LocalProvider::connect(config.clone(), docker.clone()).await?;
    let Scope::Local { command } = cmd.command else {
        return Err(CliError::Request("expected local command".into()));
    };
    match command {
        LocalCommand::Doctor => {
            let info = docker.info().await?;
            let mut missing = false;
            let mut plane = vec![];
            for entry in &config.plane {
                let state = docker.inspect_container(&entry.name).await?;
                let present = state.is_some();
                let running = state.is_some_and(|state| state.running);
                missing |= !running;
                plane.push(
                    serde_json::json!({"name":entry.name,"present":present,"running":running}),
                );
            }
            let mut images = vec![];
            for channel in [ImageChannel::Stable, ImageChannel::Canary] {
                let reference = format!("{}:{channel}", config.image_repository);
                let id = docker.image_id(&reference).await?;
                missing |= id.is_none();
                images.push(
                    serde_json::json!({"reference":reference,"present":id.is_some(),"id":id}),
                );
            }
            write_json(
                out,
                &serde_json::json!({"server_version":info.server_version,"cpus":info.ncpu,"memory_bytes":info.mem_total_bytes,"capabilities":provider.capabilities(),"plane":plane,"images":images}),
            )?;
            if missing {
                return Err(CliError::Request("doctor found missing images or unavailable plane containers; run dev/threads-vm.sh plane-up and build-image (or build-standin)".into()));
            }
        }
        LocalCommand::List => write_json(out, &provider.inventory().await?)?,
        LocalCommand::Start {
            sandbox,
            thread,
            size,
            channel,
            tunnel_ca: _,
        } => {
            if provider
                .inventory()
                .await?
                .workspaces
                .iter()
                .any(|ws| ws.sandbox == sandbox)
            {
                return Err(CliError::Request(format!(
                    "workspace for {sandbox} already exists; use resume"
                )));
            }
            let (machine, workspace) = launch(
                &provider,
                sandbox,
                LaunchSettings {
                    size,
                    channel,
                    thread,
                },
                None,
                &docker.info().await?.system_time,
                tunnel_ca.as_ref(),
            )
            .await?;
            write_json(
                out,
                &serde_json::json!({"machine":machine,"workspace":workspace}),
            )?;
        }
        LocalCommand::Resume {
            sandbox,
            tunnel_ca: _,
        } => {
            let mut workspaces = provider
                .inventory()
                .await?
                .workspaces
                .into_iter()
                .filter(|ws| ws.sandbox == sandbox);
            let workspace: Workspace = workspaces
                .next()
                .ok_or_else(|| {
                    CliError::Request(format!("workspace for {sandbox} not found; use start"))
                })?
                .into();
            if workspaces.next().is_some() {
                return Err(CliError::Request(format!(
                    "multiple workspaces for {sandbox}; refusing ambiguous resume"
                )));
            }
            let (machine, workspace) = launch(
                &provider,
                sandbox,
                workspace.launch.clone(),
                Some(workspace),
                &docker.info().await?.system_time,
                tunnel_ca.as_ref(),
            )
            .await?;
            write_json(
                out,
                &serde_json::json!({"machine":machine,"workspace":workspace}),
            )?;
        }
        LocalCommand::Suspend { sandbox } => {
            let inventory = provider.inventory().await?;
            let mut detached = vec![];
            let mut terminated = vec![];
            for entry in inventory
                .machines
                .into_iter()
                .filter(|m| m.sandbox == sandbox)
            {
                let workspace = entry.attached_workspace.clone();
                let machine: Machine = entry.into();
                if let Some(ws) = workspace {
                    provider.detach(&machine, &ws).await?;
                    detached.push(machine.id.clone());
                }
                provider.terminate(&machine).await?;
                terminated.push(machine.id);
            }
            write_json(
                out,
                &serde_json::json!({"sandbox":sandbox,"detached":detached,"terminated":terminated}),
            )?;
        }
        LocalCommand::Destroy { sandbox, yes } => {
            debug_assert!(yes, "destroy confirmation checked before connecting");
            let inventory = provider.inventory().await?;
            let mut terminated = vec![];
            let mut snapshots = vec![];
            let mut workspaces = vec![];
            for entry in inventory
                .machines
                .into_iter()
                .filter(|m| m.sandbox == sandbox)
            {
                let machine: Machine = entry.into();
                provider.terminate(&machine).await?;
                terminated.push(machine.id);
            }
            for snapshot in inventory
                .snapshots
                .into_iter()
                .filter(|s| s.sandbox == sandbox)
            {
                provider.delete_snapshot(&snapshot.id).await?;
                snapshots.push(snapshot.id);
            }
            for workspace in inventory
                .workspaces
                .into_iter()
                .filter(|ws| ws.sandbox == sandbox)
            {
                provider.delete_workspace(&workspace.id).await?;
                workspaces.push(workspace.id);
            }
            write_json(
                out,
                &serde_json::json!({"sandbox":sandbox,"terminated":terminated,"deleted_snapshots":snapshots,"deleted_workspaces":workspaces}),
            )?;
        }
    }
    Ok(())
}

/// The Docker profile `name` over `docker`: its provider, fenced by its own epoch cell, and the
/// daemon's clock to seed the control clock. The backend identity is the daemon's id.
pub(crate) async fn docker_profile<D: DockerOps + Clone + 'static>(
    name: &str,
    config: LocalConfig,
    docker: D,
) -> Result<(Profile, jiff::Timestamp), CliError> {
    let info = docker.info().await?;
    let time = info
        .system_time
        .parse()
        .map_err(|_| CliError::Request("Docker info has no valid system time".into()))?;
    if info.id.is_empty() {
        return Err(CliError::Request(
            "the Docker daemon reports no id, so the runner profile has no backend identity".into(),
        ));
    }
    let epoch = EpochCell::new();
    let provider = Arc::new(
        LocalProvider::connect(config, docker)
            .await?
            .with_epoch(epoch.clone()),
    );
    let profile = Profile::new(
        name,
        "docker",
        provider.clone(),
        provider,
        format!("docker:{}", info.id),
    )
    .with_epoch(epoch);
    Ok((profile, time))
}

/// The Kubernetes profile `name`: the in-cluster client or the kubeconfig the profile names.
pub(crate) async fn k8s_profile(
    name: &str,
    config: K8sConfig,
    kubeconfig: Option<&crate::runner::build::Kubeconfig>,
    context: Option<&str>,
) -> Result<(Profile, jiff::Timestamp), CliError> {
    let document = kubeconfig.map(|k| k.document(name)).transpose()?;
    let (kube, endpoint) = KubeClient::connect_with(
        document.as_ref().map(secrecy::ExposeSecret::expose_secret),
        context,
        &config.namespace,
    )
    .await
    .map_err(|e| CliError::Request(e.to_string()))?;
    let identity = crate::k8s::backend_identity(&kube, &endpoint, &config.namespace).await;
    let time = kube
        .server_time()
        .await
        .map_err(|e| CliError::Request(e.to_string()))?;
    let epoch = EpochCell::new();
    let provider = Arc::new(crate::k8s::K8sProvider::new(config, kube)?.with_epoch(epoch.clone()));
    let profile = Profile::new(
        name,
        "k8s",
        provider.clone(),
        provider,
        format!("k8s:{identity}"),
    )
    .with_epoch(epoch);
    Ok((profile, time))
}

/// The server configuration file: `explicit`, else `$WRAPT_CONFIG_DIR/selfhost.toml`,
/// else `default.toml` in the same directory (`./config` without the variable).
#[must_use]
pub fn host_server_config_path(explicit: Option<&std::path::Path>) -> PathBuf {
    host_server_config_path_from(explicit, |n| std::env::var_os(n))
}

/// [`host_server_config_path`] over the environment reader `get`; the configuration directory
/// variable is read newest spelling first (ADR-0124).
#[must_use]
pub fn host_server_config_path_from(
    explicit: Option<&std::path::Path>,
    get: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> PathBuf {
    if let Some(path) = explicit {
        return path.to_path_buf();
    }
    let dir = wrapt_core::legacy_env::lookup("WRAPT_CONFIG_DIR", get)
        .map_or_else(|| PathBuf::from("./config"), PathBuf::from);
    let selfhost = dir.join("selfhost.toml");
    if selfhost.is_file() {
        selfhost
    } else {
        dir.join("default.toml")
    }
}

/// The server's data directory, which the host runner protects: `WRAPT_DATA_DIR` or a newer
/// or older spelling of it, read from `get` (ADR-0124).
#[must_use]
pub fn data_dir_from(get: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    wrapt_core::legacy_env::lookup("WRAPT_DATA_DIR", get).map(PathBuf::from)
}

/// The host runner's settings: the `[runners.host]` section of `server_config` (fail closed:
/// absent means disabled) with the profile's own `root` and `toolchain_dir` where it names them.
/// The server's own configuration directory and secrets directory are what prohibition 3
/// protects.
fn host_settings(
    server_config: &std::path::Path,
    root: Option<PathBuf>,
    toolchain_dir: Option<PathBuf>,
    core_url: &str,
    options: &ControlOptions,
) -> crate::host::HostSettings {
    let mut config = crate::host::config::HostConfig::load_with_process_env(server_config);
    if root.is_some() {
        config.root = root;
    }
    if toolchain_dir.is_some() {
        config.toolchain_dir = toolchain_dir;
    }
    let protected = crate::host::policy::ProtectedPaths {
        config_dir: server_config.parent().map(std::path::Path::to_path_buf),
        data_dir: data_dir_from(|n| std::env::var_os(n)),
        env_file: std::env::current_dir().ok().map(|d| d.join(".env")),
        secrets_dir: options.secrets_dir.clone(),
        extra: crate::host::policy::ProtectedPaths::extra_from(
            std::env::var_os("WRAPT_PROTECTED_DIRS").as_deref(),
        ),
    };
    let mut settings = crate::host::HostSettings::from_environment(config, protected);
    settings.core_url = core_url.to_owned();
    settings.tunnel_addr.clone_from(&options.tunnel_addr);
    settings
        .tunnel_server_name
        .clone_from(&options.tunnel_server_name);
    settings.console_tunnel = options.console_tunnel();
    settings
        .repo_url_template
        .clone_from(&options.repo_url_template);
    settings
}

/// The host profile `name`. It builds even when the server file does not enable the runner:
/// the provider refuses every claim then, which is how an unconfigured host profile fails
/// closed. Its backend identity is `host:<hostname>`, or `host-key:SHA256:<fingerprint>` with
/// `--host-key` (OV3).
fn host_profile(
    name: &str,
    settings: crate::host::HostSettings,
    host_key: Option<&std::path::Path>,
) -> Result<(Profile, jiff::Timestamp), CliError> {
    let epoch = EpochCell::new();
    let provider = crate::host::HostProvider::new(settings).with_epoch(epoch.clone());
    let identity = match host_key {
        Some(path) => crate::host_key::identity(path).map_err(CliError::Request)?,
        None => crate::host_key::hostname_identity(),
    };
    let provider = Arc::new(provider);
    let profile = Profile::new(name, "host", provider.clone(), provider.clone(), identity)
        .with_epoch(epoch)
        .with_context(provider);
    // The host has no daemon or API server whose clock to follow: its own wall clock is the
    // reference (the one allowed call site, ADR-0001).
    let now = wrapt_core::time::Clock::now(&wrapt_core::time::SystemClock);
    Ok((profile, now.as_jiff()))
}

async fn run_control<D: DockerOps + Clone + 'static>(
    cmd: Command,
    docker: D,
) -> Result<(), CliError> {
    let Scope::Control(options) = &cmd.command else {
        return Err(CliError::Request("expected control command".into()));
    };
    let core = control_core(&cmd, None)?;
    let mut config = cmd.local_config();
    config.ssh_user_ca = core
        .ssh_ca()
        .await
        .map_err(|e| CliError::Request(e.to_string()))?;
    let (profile, time) = docker_profile(DEFAULT_PROFILE, config, docker).await?;
    serve(
        options,
        core,
        Registry::single_default(profile),
        time,
        options.incarnation(),
    )
    .await
}

/// `control` with the `k8s` provider: the in-cluster client (the control plane's
/// ServiceAccount), or the local kubeconfig outside a cluster.
pub async fn run_k8s_control(cmd: Command) -> Result<(), CliError> {
    cmd.validate()?;
    let Scope::Control(options) = &cmd.command else {
        return Err(CliError::Request("expected control command".into()));
    };
    let mut config = cmd.k8s_config()?;
    let core = control_core(&cmd, None)?;
    config.ssh_user_ca = core
        .ssh_ca()
        .await
        .map_err(|e| CliError::Request(e.to_string()))?;
    let (profile, time) = k8s_profile(DEFAULT_PROFILE, config, None, None).await?;
    serve(
        options,
        core,
        Registry::single_default(profile),
        time,
        options.incarnation(),
    )
    .await
}

/// Builds the profile `name` exactly as `control` serves it: `default` from the `--provider`
/// flags (no core configuration), every other profile from the `view` the core returned, its
/// secret references resolved here. `connect` opens a Docker daemon at a host string; the
/// binary passes the real client and tests pass a fake. Shared by `control` and `runner test`
/// so that both see the same profile.
///
/// # Errors
/// A setting that cannot be built, a reference that does not resolve or a backend that cannot
/// be reached.
pub async fn build_profile<D, F, Fut>(
    cmd: &Command,
    name: &str,
    view: Option<&RunnerProfileView>,
    secrets: &SecretResolver,
    ssh_user_ca: Option<String>,
    connect: F,
) -> Result<(Profile, jiff::Timestamp), CliError>
where
    D: DockerOps + Clone + 'static,
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<D, DockerError>>,
{
    let options = cmd
        .control_options()
        .ok_or_else(|| CliError::Request("expected control settings".into()))?;
    if name == DEFAULT_PROFILE {
        return match cmd.provider() {
            ProviderKind::K8s => {
                let mut config = cmd.k8s_config()?;
                config.ssh_user_ca = ssh_user_ca;
                k8s_profile(name, config, None, None).await
            }
            ProviderKind::Local => {
                let host = cmd.docker_host.as_deref().ok_or_else(|| {
                    CliError::Request(
                        "--docker-host is required; run dev/threads-vm.sh docker-host".into(),
                    )
                })?;
                let mut config = cmd.local_config();
                config.ssh_user_ca = ssh_user_ca;
                docker_profile(name, config, connect(host.to_owned()).await?).await
            }
        };
    }
    let view = view.ok_or_else(|| {
        CliError::Request(format!(
            "runner profile {name:?} needs the core's description of it"
        ))
    })?;
    let defaults = cmd.profile_defaults(ssh_user_ca);
    match provider_spec(view, &defaults, secrets)? {
        ProviderSpec::Docker { host, config } => {
            use secrecy::ExposeSecret;
            let docker = connect(host.expose_secret().to_owned()).await?;
            docker_profile(name, *config, docker).await
        }
        ProviderSpec::K8s {
            config,
            kubeconfig,
            context,
        } => {
            // The runner agent's in-cluster mode serves its profile with the pod's own account
            // unless a test hands it a kubeconfig document.
            let kubeconfig = kubeconfig.or_else(|| {
                options
                    .kubeconfig_document
                    .clone()
                    .map(crate::runner::build::Kubeconfig::Secret)
            });
            k8s_profile(name, *config, kubeconfig.as_ref(), context.as_deref()).await
        }
        ProviderSpec::Host {
            root,
            toolchain_dir,
            repo_token,
        } => {
            let server_config = host_server_config_path(options.server_config.as_deref());
            let mut settings = host_settings(
                &server_config,
                root,
                toolchain_dir,
                &cmd.control_core_url(),
                options,
            );
            settings.repo_token = repo_token;
            host_profile(name, settings, options.host_key.as_deref())
        }
    }
}

pub(crate) async fn connect_docker(
    host: String,
) -> Result<crate::local::BollardDocker, DockerError> {
    crate::local::BollardDocker::connect(&host).await
}

/// The `store:` references of `view` fetched through the core with `owner` (the incarnation id the
/// poll will use, so a restarted process is served and the route never takes the lease), each
/// once. Returns `secrets` with the values added, and the references that could not be fetched
/// with the status-level cause; no value is ever in either.
pub async fn prefetch_store_secrets(
    core: &crate::control::core_client::CoreClient,
    view: &RunnerProfileView,
    owner: Option<&str>,
    secrets: &SecretResolver,
) -> (
    SecretResolver,
    Vec<(String, crate::control::core_client::CoreError)>,
) {
    use crate::control::core_client::CoreError;
    let mut names = std::collections::BTreeSet::new();
    if let Some(refs) = view.secret_refs.as_object() {
        names.extend(
            refs.values()
                .filter_map(serde_json::Value::as_str)
                .filter_map(|r| r.strip_prefix("store:")),
        );
    }
    let mut resolver = secrets.clone();
    let mut failed = Vec::new();
    for name in names {
        let reference = format!("store:{name}");
        if name.is_empty() {
            failed.push((reference, CoreError::NotFound));
            continue;
        }
        match core.runner_secret(&view.name, name, owner).await {
            Ok(value) => resolver = resolver.with_store_value(name, value),
            Err(cause) => failed.push((reference, cause)),
        }
    }
    (resolver, failed)
}

/// Builds the profiles `--runner` names, in the order that never needs a lease: fetch the
/// profile, prefetch its `store:` secrets with `owner`, build the provider (the caller announces
/// and polls afterwards, with the same `owner`).
///
/// # Errors
/// A profile that cannot be fetched or built, or a `store:` secret the core does not deliver
/// (`RunnerError::SecretFetch`, naming the profile and the reference only).
pub async fn build_served_profiles<D, F, Fut>(
    cmd: &Command,
    core: &crate::control::core_client::CoreClient,
    secrets: &SecretResolver,
    owner: &str,
    connect: F,
) -> Result<(Registry, jiff::Timestamp), CliError>
where
    D: DockerOps + Clone + 'static,
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<D, DockerError>>,
{
    build_served_profiles_with(cmd, core, secrets, owner, connect, |delay| async move {
        tokio::time::sleep(delay).await;
        true
    })
    .await
}

/// [`build_served_profiles`] with the wait injected: `sleep` is asked to wait for a delay and
/// answers `false` to stop waiting.
///
/// # Errors
/// As [`build_served_profiles`].
pub async fn build_served_profiles_with<D, F, Fut, S, SFut>(
    cmd: &Command,
    core: &crate::control::core_client::CoreClient,
    secrets: &SecretResolver,
    owner: &str,
    connect: F,
    sleep: S,
) -> Result<(Registry, jiff::Timestamp), CliError>
where
    D: DockerOps + Clone + 'static,
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<D, DockerError>>,
    S: Fn(std::time::Duration) -> SFut,
    SFut: std::future::Future<Output = bool>,
{
    use crate::control::core_client::CoreError;
    let unreachable_or = |cause: &CoreError, message: String| {
        if let Some(refused) = CliError::clock_refused(*cause) {
            refused
        } else if *cause == CoreError::Transport {
            CliError::CoreUnreachable(message)
        } else {
            CliError::Request(message)
        }
    };
    let ssh_user_ca = core
        .ssh_ca()
        .await
        .map_err(|e| unreachable_or(&e, e.to_string()))?;
    let mut registry = Registry::new();
    let mut reference = None;
    // Adopted by another machine (OV4b) or unpaired (OV4e): left out, so a restart still serves
    // the others.
    let mut unbound = false;
    let mut retired: Vec<String> = Vec::new();
    'profiles: for name in cmd.runner_names() {
        let mut resolver = secrets.clone();
        let view = if name == DEFAULT_PROFILE {
            None
        } else {
            let view = match core.runner(&name).await {
                Ok(view) => view,
                // Adopted by another machine since this controller last ran: the running loop
                // drops such a profile and serves the others; so does a restart.
                Err(CoreError::RunnerNotBound) => {
                    tracing::warn!(profile = %name, "the core says this machine is not bound to this runner profile; not serving it");
                    unbound = true;
                    continue 'profiles;
                }
                Err(CoreError::RunnerRetired) => {
                    tracing::warn!("runner {name} was unpaired; not serving it");
                    retired.push(name);
                    continue 'profiles;
                }
                Err(e) => {
                    return Err(unreachable_or(
                        &e,
                        format!("could not fetch runner profile {name:?}: {e}"),
                    ));
                }
            };
            let mut attempt = 0_u32;
            resolver = loop {
                let (with_store, failed) =
                    prefetch_store_secrets(core, &view, Some(owner), secrets).await;
                let Some((reference, cause)) = failed
                    .iter()
                    .find(|(_, c)| *c != crate::control::core_client::CoreError::RunnerOwned)
                    .or_else(|| failed.first())
                    .cloned()
                else {
                    break with_store;
                };
                if let Some(refused) = CliError::clock_refused(cause) {
                    return Err(refused);
                }
                if cause == CoreError::RunnerNotBound {
                    tracing::warn!(profile = %name, "the core says this machine is not bound to this runner profile; not serving it");
                    unbound = true;
                    continue 'profiles;
                }
                if cause == CoreError::RunnerRetired {
                    tracing::warn!("runner {name} was unpaired; not serving it");
                    retired.push(name);
                    continue 'profiles;
                }
                // Only `runner_owned` is waited out: the previous incarnation's lease (a new
                // process has a new owner id) is protected until it lapses. The route never
                // takes the lease, so waiting keeps the fencing; anything else is fatal.
                if cause == crate::control::core_client::CoreError::RunnerOwned {
                    attempt += 1;
                    tracing::warn!(
                        profile = %name,
                        "the previous control plane's lease on this profile is still held; waiting to fetch its secrets"
                    );
                    if sleep(crate::control::worker::backoff(attempt)).await {
                        continue;
                    }
                }
                return Err(RunnerError::SecretFetch {
                    profile: name,
                    reference,
                    cause,
                }
                .into());
            };
            Some(view)
        };
        let (profile, time) = build_profile(
            cmd,
            &name,
            view.as_ref(),
            &resolver,
            ssh_user_ca.clone(),
            &connect,
        )
        .await?;
        reference.get_or_insert(time);
        registry.insert(profile)?;
    }
    let Some(reference) = reference else {
        return Err(CliError::Request(if unbound {
            "the core says this machine is no longer bound to any runner profile it served; stopping"
                .into()
        } else if retired.is_empty() {
            "no runner profile to serve".into()
        } else {
            format!(
                "runner {} was unpaired; no runner is left to serve",
                retired.join(", ")
            )
        }));
    };
    Ok((registry, reference))
}

/// `control` over every profile `--runner` names (OS4b): `default` from the `--provider` flags,
/// the others fetched from the core and built from their kind. With no `--runner` this is the
/// single implicit `default`, exactly as before.
pub async fn run_control_plane(cmd: Command) -> Result<(), CliError> {
    cmd.validate()?;
    let Scope::Control(options) = &cmd.command else {
        return Err(CliError::Request("expected control command".into()));
    };
    let core = control_core(&cmd, None)?;
    let secrets = SecretResolver::new(options.secrets_dir.clone());
    // One incarnation id for the secret prefetch and for the poll that follows.
    let owner = options.incarnation();
    let (registry, reference) =
        build_served_profiles(&cmd, &core, &secrets, &owner, connect_docker).await?;
    serve(options, core, registry, reference, owner).await
}

/// `runner test` and `runner doctor`: print the report to `out` and return the exit code.
///
/// # Errors
/// [`CliError`] when the command is invalid or the report cannot be written.
pub async fn run_runner(cmd: &Command, out: &mut dyn Write) -> Result<u8, CliError> {
    let Scope::Runner { command } = &cmd.command else {
        return Err(CliError::Request("expected a runner command".into()));
    };
    if matches!(
        command,
        RunnerCommand::Run(_) | RunnerCommand::Status(_) | RunnerCommand::Pair(_)
    ) {
        return crate::runner_agent::run_cli(cmd, out).await;
    }
    let options = cmd
        .control_options()
        .ok_or_else(|| CliError::Request("expected control settings".into()))?;
    let secrets = SecretResolver::new(options.secrets_dir.clone());
    let core = control_core(cmd, None);
    match command {
        RunnerCommand::Test {
            name,
            json,
            lifecycle,
            ..
        } => {
            let report = match &core {
                Ok(core) => {
                    let ssh_ca = core.ssh_ca().await.ok().flatten();
                    let view = match core.runner(name).await {
                        Ok(view) => Ok(Some(view)),
                        // The implicit `default` may not be recorded yet; it needs no row.
                        Err(_) if name == DEFAULT_PROFILE => Ok(None),
                        Err(e) => Err(e.to_string()),
                    };
                    run_test(cmd, name, view, Some(core), &secrets, ssh_ca, *lifecycle).await
                }
                Err(e) if name == DEFAULT_PROFILE => {
                    let _ = e;
                    run_test(cmd, name, Ok(None), None, &secrets, None, *lifecycle).await
                }
                Err(e) => {
                    run_test(
                        cmd,
                        name,
                        Err(e.to_string()),
                        None,
                        &secrets,
                        None,
                        *lifecycle,
                    )
                    .await
                }
            };
            write_report(out, *json, &report.to_json(), &report.to_text())?;
            Ok(report.exit_code())
        }
        RunnerCommand::Doctor { json, config, .. } => {
            let report = run_doctor(cmd, options, config.as_deref(), core.ok(), &secrets).await;
            write_report(out, *json, &report.to_json(), &report.to_text())?;
            Ok(report.exit_code())
        }
        RunnerCommand::Run(_) | RunnerCommand::Status(_) | RunnerCommand::Pair(_) => {
            Err(CliError::Request("expected a runner check".into()))
        }
    }
}

fn write_report(
    out: &mut dyn Write,
    json: bool,
    value: &serde_json::Value,
    text: &str,
) -> Result<(), CliError> {
    let rendered = if json {
        let mut t = serde_json::to_string_pretty(value)?;
        t.push('\n');
        t
    } else {
        text.to_owned()
    };
    out.write_all(rendered.as_bytes())?;
    Ok(())
}

/// One `runner test`: fetch (done by the caller), resolve, connect, then the checks. A step
/// before the profile exists that fails ends the report with that step.
async fn run_test(
    cmd: &Command,
    name: &str,
    view: Result<Option<RunnerProfileView>, String>,
    core: Option<&crate::control::core_client::CoreClient>,
    secrets: &SecretResolver,
    ssh_user_ca: Option<String>,
    lifecycle: bool,
) -> TestReport {
    use crate::runner::check::{Step, TestOptions, check_references, test_profile};
    let early = |step: Step, kind: &str| {
        let mut report = TestReport::new(name, kind);
        report.steps.push(step);
        report
    };
    let view = match view {
        Ok(view) => view,
        Err(why) => {
            return early(
                Step::fail(
                    "profile",
                    format!(
                        "The core did not return runner profile {name:?}: {}.",
                        why.trim_end_matches('.')
                    ),
                    "Check the profile name (`wrapt runner list`), --core-url and the core token.",
                ),
                "unknown",
            );
        }
    };
    let kind = view
        .as_ref()
        .map_or("default", |v| v.kind.as_str())
        .to_owned();
    // `store:` values come from the core; with no owner the read needs no lease, and a profile
    // held by a running control plane is reported as such.
    let fetched;
    let mut secrets = secrets;
    if let (Some(view), Some(core)) = (&view, core) {
        let (resolver, failed) = prefetch_store_secrets(core, view, None, secrets).await;
        if let Some((reference, cause)) = failed.first() {
            return early(
                Step::fail(
                    "resolve",
                    format!(
                        "The core did not deliver `{reference}`: {}.",
                        store_cause(*cause)
                    ),
                    "Set the secret with `wrapt runner secret set`, check the profile's reference, or run the check while no other control plane holds the profile.",
                ),
                &kind,
            );
        }
        fetched = resolver;
        secrets = &fetched;
    }
    if let Some(view) = &view {
        let step = check_references(view, secrets);
        if step.status == crate::runner::check::StepStatus::Fail {
            return early(step, &kind);
        }
    }
    let built = build_profile(
        cmd,
        name,
        view.as_ref(),
        secrets,
        ssh_user_ca,
        connect_docker,
    )
    .await;
    match built {
        Ok((profile, _time)) => {
            test_profile(
                &profile,
                view.as_ref(),
                secrets,
                &TestOptions {
                    lifecycle,
                    ..TestOptions::default()
                },
            )
            .await
        }
        Err(e) => early(
            Step::fail(
                "reach",
                format!(
                    "The backend could not be set up: {}.",
                    e.to_string()
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .trim_end_matches('.')
                ),
                "Check the profile's settings and that the Docker daemon or cluster is running; `runner doctor` checks the local prerequisites.",
            ),
            &kind,
        ),
    }
}

/// Plain words for why the core did not deliver a `store:` secret.
fn store_cause(cause: crate::control::core_client::CoreError) -> &'static str {
    use crate::control::core_client::CoreError;
    match cause {
        CoreError::NotFound => "the profile does not reference it, or it is not set",
        CoreError::RunnerOwned => "another control plane holds this profile",
        CoreError::Http(403) => "this token may not read runner secrets",
        _ => "the core could not be reached or answered unexpectedly",
    }
}

/// The profiles the doctor looks at and what each needs here.
async fn run_doctor(
    cmd: &Command,
    options: &ControlOptions,
    config: Option<&std::path::Path>,
    core: Option<crate::control::core_client::CoreClient>,
    secrets: &SecretResolver,
) -> crate::runner::check::DoctorReport {
    use crate::runner::build::Kubeconfig;
    use crate::runner::check::{
        DoctorInput, HostCheck, ProfileSetup, Setup, SystemPrereqProbe, doctor_prerequisites,
    };
    // The profiles `control` would serve: the repeated `--runner` names, else the implicit
    // `default`, which `control` builds (and refuses) whatever the provider flags say.
    let names: Vec<String> = cmd.runner_names();
    let mut profiles = Vec::new();
    // Whether a host profile names a `repo_token` reference (the doctor's credentials note).
    let mut repo_token = false;
    for name in names {
        if name == DEFAULT_PROFILE {
            let (kind, setup) = match options.provider {
                ProviderKind::K8s => (
                    "k8s",
                    cmd.k8s_config()
                        .map_err(|e| e.to_string())
                        .map(|c| Setup::K8s {
                            namespace: c.namespace,
                            kubeconfig: None,
                            kubeconfig_from_secret: false,
                            context: None,
                        }),
                ),
                ProviderKind::Local => (
                    "docker",
                    cmd.docker_host
                        .clone()
                        .map(|h| Setup::Docker { host: h.into() })
                        .ok_or_else(|| "no Docker host is set (--docker-host)".to_owned()),
                ),
            };
            profiles.push(ProfileSetup {
                name,
                kind: kind.into(),
                refs: Vec::new(),
                resolver: None,
                setup,
            });
            continue;
        }
        let fetched = match &core {
            Some(core) => core.runner(&name).await.map_err(|e| e.to_string()),
            None => Err("there is no core token, so the profile cannot be fetched".to_owned()),
        };
        profiles.push(match fetched {
            Err(why) => ProfileSetup {
                name,
                kind: "unknown".into(),
                refs: Vec::new(),
                resolver: None,
                setup: Err(format!(
                    "The profile could not be fetched from the core: {why}"
                )),
            },
            Ok(view) => {
                repo_token |= view.kind == "host" && view.secret_refs.get("repo_token").is_some();
                let refs = view
                    .secret_refs
                    .as_object()
                    .map(|o| {
                        o.values()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                let defaults = cmd.profile_defaults(None);
                // The doctor reads without an owner: it needs no lease, and a profile held by a
                // running control plane then reports that as the reason.
                let resolver = match &core {
                    Some(core) => prefetch_store_secrets(core, &view, None, secrets).await.0,
                    None => secrets.clone(),
                };
                let setup = provider_spec(&view, &defaults, &resolver)
                    .map(|spec| match spec {
                        ProviderSpec::Docker { host, .. } => Setup::Docker { host },
                        ProviderSpec::K8s {
                            config,
                            kubeconfig,
                            context,
                        } => Setup::K8s {
                            namespace: config.namespace,
                            context,
                            kubeconfig_from_secret: matches!(
                                kubeconfig,
                                Some(Kubeconfig::Secret(_))
                            ),
                            kubeconfig: match kubeconfig {
                                Some(Kubeconfig::Path(p)) => Some(p),
                                _ => None,
                            },
                        },
                        ProviderSpec::Host { .. } => Setup::Host,
                    })
                    .map_err(|e| e.to_string());
                ProfileSetup {
                    name,
                    kind: view.kind,
                    refs,
                    resolver: Some(resolver),
                    setup,
                }
            }
        });
    }
    let path = host_server_config_path(config.or(options.server_config.as_deref()));
    let host_selected = profiles.iter().any(|p| p.kind == "host");
    let host_enabled = crate::host::config::HostConfig::load_with_process_env(&path).enabled;
    let host = if host_enabled || host_selected {
        let mut report = host_doctor_report(Some(&path));
        if repo_token {
            report.note_repo_token_configured();
        }
        HostCheck::Report(Box::new(report))
    } else {
        HostCheck::Skipped(
            "No host runner is configured (`[runners.host]` is absent or disabled), so it is not checked.".into(),
        )
    };
    let input = DoctorInput {
        token_file: options.core_token_file.clone(),
        secrets_dir: options.secrets_dir.clone(),
        profiles,
        host,
    };
    doctor_prerequisites(&SystemPrereqProbe, secrets, &input).await
}

pub(crate) fn control_core(
    cmd: &Command,
    clock: Option<wrapt_runner_pairing::server::Clock>,
) -> Result<crate::control::core_client::CoreClient, CliError> {
    use crate::control::core_client::CoreClient;
    let Some(options) = cmd.control_options() else {
        return Err(CliError::Request("expected control command".into()));
    };
    let token = CoreClient::load_token(options.core_token_file.as_deref())
        .map_err(|e| CliError::Request(e.to_string()))?;
    let mut core = CoreClient::new(&cmd.control_core_url(), token)
        .map_err(|e| CliError::Request(e.to_string()))?;
    if let Some(path) = &options.machine_key {
        if !path.exists() {
            return Err(CliError::Request(
                "the machine key does not exist; pair this machine first (runner run)".into(),
            ));
        }
        let key = wrapt_runner_pairing::MachineKey::load_or_create(path)
            .map_err(|e| CliError::Request(format!("the machine key could not be read: {e}")))?;
        core = core.with_machine_key(Arc::new(key));
    }
    if let Some(clock) = clock {
        core = core.with_clock(clock);
    }
    Ok(core)
}

impl ControlOptions {
    /// Whether this control plane asks the core for tunnel identities (OV4c D9): it runs as a
    /// **paired runner** (it has a machine key, so the core knows it) and holds no tunnel CA
    /// directory. A plain control plane without `--tunnel-ca-dir` keeps no tunnel; with the
    /// directory the local CA path is unchanged.
    #[must_use]
    pub fn tunnel_from_core(&self) -> bool {
        self.tunnel_ca_dir.is_none() && self.machine_key.is_some()
    }

    /// Whether this control plane's machines get a console tunnel (LC1): an address, and
    /// identities from the local CA or (paired) from the core. The host runner announces a
    /// console only then.
    #[must_use]
    pub fn console_tunnel(&self) -> bool {
        self.tunnel_addr.is_some() && (self.tunnel_ca_dir.is_some() || self.tunnel_from_core())
    }

    /// This process's incarnation id: `--owner-id` when the starter gave one, else a fresh one
    /// (a restart is a new owner).
    #[must_use]
    pub fn incarnation(&self) -> String {
        self.owner_id
            .clone()
            .unwrap_or_else(crate::control::new_owner_id)
    }
}

/// Resolves once `parent_id()` is no longer `expected`, checked at once and then every `every`:
/// the process that started this one died, and this one was re-parented (`--parent-pid`).
pub async fn parent_gone(expected: u32, parent_id: impl Fn() -> u32, every: std::time::Duration) {
    loop {
        if parent_id() != expected {
            return;
        }
        tokio::time::sleep(every).await;
    }
}

/// [`parent_gone`] over this process's real parent; never resolves without `--parent-pid`.
async fn watch_parent(expected: Option<u32>) {
    #[cfg(unix)]
    if let Some(expected) = expected {
        parent_gone(
            expected,
            std::os::unix::process::parent_id,
            std::time::Duration::from_secs(1),
        )
        .await;
        tracing::warn!(
            parent = expected,
            "the process that started this control plane is gone; stopping as on SIGTERM"
        );
        return;
    }
    let _ = expected;
    std::future::pending::<()>().await;
}

async fn serve(
    options: &ControlOptions,
    core: crate::control::core_client::CoreClient,
    registry: Registry,
    reference_time: jiff::Timestamp,
    owner: String,
) -> Result<(), CliError> {
    let (stop, receiver) = tokio::sync::watch::channel(false);
    let parent = options.parent_pid;
    let signal = tokio::spawn(async move {
        let signalled = async {
            #[cfg(unix)]
            {
                use tokio::signal::unix::{SignalKind, signal};
                match signal(SignalKind::terminate()) {
                    Ok(mut term) => {
                        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
                    }
                    Err(_) => {
                        let _ = tokio::signal::ctrl_c().await;
                    }
                }
            }
            #[cfg(not(unix))]
            {
                let _ = tokio::signal::ctrl_c().await;
            }
        };
        // A parent that is gone stops the control plane exactly as SIGTERM does.
        tokio::select! { () = signalled => {}, () = watch_parent(parent) => {} }
        stop.send_replace(true);
    });
    let result = serve_until(
        options,
        core,
        registry,
        reference_time,
        owner,
        None,
        receiver,
    )
    .await;
    signal.abort();
    result.map(|_| ())
}

/// The control loop of [`serve`] with the stop signal supplied by the caller (the runner agent
/// stops it with its own, and gives its record of the provider calls). Returns why the loop ended.
///
/// # Errors
/// A configuration problem, or the control plane has no profile left to serve (the core says
/// this account is no longer bound to any of them).
pub(crate) async fn serve_until(
    options: &ControlOptions,
    core: crate::control::core_client::CoreClient,
    registry: Registry,
    reference_time: jiff::Timestamp,
    owner: String,
    record: Option<Arc<crate::runner::calls::CallRecord>>,
    receiver: tokio::sync::watch::Receiver<bool>,
) -> Result<crate::control::ControlEnd, CliError> {
    use crate::control::{ControlClock, Controller, worker::WorkerOptions};
    let tunnel_ca = options
        .tunnel_ca_dir
        .as_ref()
        .map(|dir| {
            TunnelCa::load_dir(dir)
                .map(Arc::new)
                .map_err(|_| CliError::Request("could not load tunnel CA directory".into()))
        })
        .transpose()?;
    let relay_stop = tokio_util::sync::CancellationToken::new();
    let mut relay_task = None;
    let mut dial_out = None;
    if let (Some(listen), Some(addr), Some(ca)) = (
        options.relay_listen,
        options.relay_addr.as_ref(),
        tunnel_ca.as_ref(),
    ) {
        use crate::control::dial_out::{
            DialOut, DialOutLink, RelayEndpoint, RelayListenerConfig, RelayRegistry,
        };
        let server_name = addr
            .rsplit_once(':')
            .map_or(addr.as_str(), |(host, _)| host)
            .trim_matches(['[', ']'])
            .to_string();
        let listener = tokio::net::TcpListener::bind(listen)
            .await
            .map_err(|_| CliError::Request("could not bind the dial-out relay address".into()))?;
        let registry = RelayRegistry::new(256);
        relay_task = Some(tokio::spawn(crate::control::dial_out::serve(
            listener,
            ca.clone(),
            registry.clone(),
            RelayListenerConfig::new(server_name.clone()),
            crate::control::ControlClock::new(reference_time),
            relay_stop.clone(),
        )));
        dial_out = Some(DialOut {
            link: Arc::new(DialOutLink::new(
                registry,
                std::time::Duration::from_secs(10),
            )),
            endpoint: RelayEndpoint {
                addr: addr.clone(),
                server_name,
            },
        });
    }
    let mut controller = Controller::with_registry(
        registry,
        core,
        WorkerOptions {
            // A paired machine (it has a machine key) with no local CA asks the core for each
            // sandbox's identity (OV4c D9); a plain control plane without a CA keeps no tunnel.
            tunnel_from_core: tunnel_ca.is_none() && options.tunnel_from_core(),
            tunnel_ca,
            repo_url_template: options.repo_url_template.clone(),
        },
        usize::from(options.concurrency),
    )
    .map_err(|e| CliError::Request(e.to_string()))?
    .with_owner(owner)
    .with_record(record)
    .with_clock(ControlClock::new(reference_time));
    if let Some(dial_out) = dial_out {
        controller = controller.with_dial_out(dial_out);
    }
    if let Some(from) = &options.rebind_from {
        controller = controller.with_rebind_from(from.clone());
    }
    let served = controller.serve(receiver).await;
    relay_stop.cancel();
    if let Some(task) = relay_task {
        let _ = task.await;
    }
    // Every runner this process served was unpaired or adopted by another machine: a clear
    // error and a non-zero exit.
    served
        .map(|()| crate::control::ControlEnd::Stopped)
        .map_err(|e| CliError::Request(e.to_string()))
}
