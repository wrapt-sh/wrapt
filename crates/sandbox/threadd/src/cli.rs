//! Daemon flags and the AG1 image's temporary hook/credential contract.

use std::io::Write;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

/// The threadd command line. Compatibility commands are dispatched before clap.
#[derive(Debug, Parser)]
#[command(name = "wrapt-threadd")]
pub struct Cli {
    /// The long-running daemon command.
    #[command(subcommand)]
    pub command: Command,
}

/// Daemon commands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Connect the thread's persistent tmux session to the console gateway.
    Serve(Box<Settings>),
    /// Copy JSON lines between stdio and the root-only control socket.
    Relay(RelaySettings),
    /// Redeem a one-use native-agent launch capability and exec on this TTY.
    ExecAgent(ExecAgentSettings),
    /// Agent window placeholder; Enter requests console ownership.
    AgentWindow(RelaySettings),
}

/// Native agent launch flags. Tickets carry no credential material.
#[derive(Debug, Clone, Args)]
pub struct ExecAgentSettings {
    /// One-use, thirty-second capability issued by threadd.
    pub ticket: String,
    /// Agent runtime directory.
    #[arg(long, default_value = "/run/wrapt/threadd")]
    pub run_dir: PathBuf,
}

/// Relay CLI flags; the control plane runs this command as root through docker exec.
#[derive(Debug, Clone, Args)]
pub struct RelaySettings {
    /// Agent runtime directory.
    #[arg(long, default_value = "/run/wrapt/threadd")]
    pub run_dir: PathBuf,
}

/// Runtime settings; identity is always taken from the client certificate.
#[derive(Debug, Clone, Args)]
pub struct Settings {
    /// Gateway tunnel endpoint (host:port, without a URL scheme).
    #[arg(long, default_value = "tunnel.sb.wrapt.example:443")]
    pub tunnel_addr: String,
    /// TLS server name; defaults to the host part of the endpoint.
    #[arg(long)]
    pub tunnel_server_name: Option<String>,
    /// Directory containing ca.pem, cert.pem and key.pem.
    #[arg(long, default_value = "/run/wrapt/tunnel")]
    pub cert_dir: PathBuf,
    /// Private tmux server socket.
    #[arg(long, default_value = "/run/wrapt/tmux.sock")]
    pub tmux_socket: PathBuf,
    /// Initial directory for the thread's windows.
    #[arg(long, default_value = "/data/workspace")]
    pub workdir: PathBuf,
    /// Runtime directory for recording FIFOs and the unacknowledged tmpfs spool.
    #[arg(long, default_value = "/run/wrapt/threadd")]
    pub run_dir: PathBuf,
    /// Persistent home/workspace root for binding files.
    #[arg(long, default_value = "/data")]
    pub data_root: PathBuf,
    /// Public, secret-filtered binding file used by hooks.
    #[arg(long, default_value = "/run/wrapt/thread.json")]
    pub thread_json: PathBuf,
    /// Group allowed to use threadd.sock; a name from /etc/group or numeric test override.
    #[arg(long, default_value = "dev")]
    pub socket_group: String,
    /// Settings delivered at boot; re-read on tunnel startup and reconnect.
    #[arg(long, default_value = "/etc/wrapt/threadd.json")]
    pub tunnel_config: PathBuf,
    /// Codex subscription credential on tmpfs, behind the image's auth.json symlink.
    #[arg(long, default_value = "/run/wrapt/codex-auth/auth.json")]
    pub codex_auth_path: PathBuf,
    /// A host runner's memory-backed directory of shared Codex logins (ADR-0054, 2026-12-09):
    /// with it, `--codex-auth-path` links to one `auth.json` per login that every thread of the
    /// runner holding that login uses. It must exist; threadd never creates it. Absent in VMs.
    #[arg(long)]
    pub codex_auth_shared_dir: Option<PathBuf>,
    /// Atomically refreshed credentials environment file on tmpfs.
    #[arg(long, default_value = "/run/wrapt/agent-credentials.env")]
    pub credentials_file: PathBuf,
    /// The image's baked environment base (PATH, toolchain variables, locale; ADR-0051), the
    /// base of /etc/environment. Every agent process starts from all of its keys; agent.env,
    /// threadd's dev identity and the secrets are layered on top, in that order.
    #[arg(long, default_value = "/etc/wrapt/environment.base")]
    pub environment_base_file: PathBuf,
    /// Agent endpoints, applied after boot and read at each MCP request.
    #[arg(long, default_value = "/etc/wrapt/agent.env")]
    pub agent_env_file: PathBuf,
    /// Headless driver argv, split on whitespace (no shell or expansion).
    #[arg(
        long,
        default_value = "node --disable-warning=ExperimentalWarning /opt/wrapt/agent-driver/src/main.ts"
    )]
    pub driver_command: String,
    /// Real Claude executable (bypasses the interactive shell shim).
    #[arg(long, default_value = "/usr/local/bin/claude")]
    pub claude_binary: PathBuf,
    /// Real Codex executable (bypasses the interactive shell shim).
    #[arg(long, default_value = "/usr/local/bin/codex")]
    pub codex_binary: PathBuf,
    /// This binary inside the image, used by tmux.
    #[arg(long, default_value = "/usr/local/bin/wrapt-threadd")]
    pub threadd_binary: PathBuf,
    /// Claude Code's managed skills directory (ADR-0051); bundled skills are checked here.
    #[arg(long, default_value = "/etc/claude-code/.claude/skills")]
    pub claude_skills_dir: PathBuf,
    /// The image's local Claude Code plugin marketplace; plugins bundle skills too.
    #[arg(long, default_value = "/opt/wrapt/plugins")]
    pub claude_plugins_dir: PathBuf,
    /// Codex's managed skills directory (ADR-0051); linked into the dev user's `~/.agents/skills`.
    #[arg(long, default_value = "/etc/codex/skills")]
    pub codex_skills_dir: PathBuf,
    /// Where library skills are installed for Claude Code (ADR-0094). Default: the dev user's
    /// `<data-root>/home/.claude/skills`.
    #[arg(long)]
    pub claude_library_skills_dir: Option<PathBuf>,
    /// Where library skills are installed for Codex (ADR-0094). Default: the dev user's
    /// `<data-root>/home/.agents/skills`.
    #[arg(long)]
    pub codex_library_skills_dir: Option<PathBuf>,
    /// Loopback-only MCP forwarder, independent of the tunnel.
    #[arg(long, default_value = "127.0.0.1:874")]
    pub mcp_listen: std::net::SocketAddr,
    /// Loopback sshd port (overridable for tests).
    #[arg(long, default_value_t = 22)]
    pub ssh_port: u16,
    /// Run every tmux command through setpriv as this user (Linux root defaults to dev).
    #[arg(long)]
    pub tmux_user: Option<String>,
    /// Dial out to the control plane's relay (relay.json in the certificate directory) instead
    /// of waiting for it to reach the control socket (ADR-0117, OS4c).
    #[arg(long, default_value_t = false)]
    pub dial_out: bool,
    /// The repositories are already checked out as git worktrees: no clone, no fetch and no
    /// GitHub credential wait in the repository step (ADR-0117, OS4c).
    #[arg(long, default_value_t = false)]
    pub repositories_present: bool,
    /// Serve only terminal (`pty`) streams over the tunnel: `ssh` and `tcp` streams are refused
    /// before anything is dialled. The host runner sets it, because loopback there is the
    /// person's own computer (ADR-0117, LC1).
    #[arg(long, default_value_t = false)]
    pub pty_only: bool,
    /// Prepare the thread's own agent home for the console's native TUIs as the image does
    /// (Claude's onboarding and workspace trust, Claude's hooks for the console, Codex's
    /// workspace trust and policy): the host runner has no image (ADR-0117, LC1).
    #[arg(long, default_value_t = false)]
    pub seed_agent_home: bool,
    /// Why this computer's Claude Code cannot run a thread (the host runner found no copy that can
    /// be kept out of the person's own setup): Claude is refused with this text (ADR-0118,
    /// amendment 2026-12-20).
    #[arg(long)]
    pub claude_unusable: Option<String>,
    /// The recording spool's cap in MiB (default the shared 64 MiB). The host runner lowers it:
    /// its memory volume also holds the credentials and the sockets (ADR-0117, LC1).
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub recording_spool_mib: Option<u32>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            tunnel_addr: "tunnel.sb.wrapt.example:443".into(),
            tunnel_server_name: None,
            cert_dir: "/run/wrapt/tunnel".into(),
            tmux_socket: "/run/wrapt/tmux.sock".into(),
            workdir: "/data/workspace".into(),
            run_dir: "/run/wrapt/threadd".into(),
            data_root: "/data".into(),
            thread_json: "/run/wrapt/thread.json".into(),
            socket_group: "dev".into(),
            tunnel_config: "/etc/wrapt/threadd.json".into(),
            codex_auth_path: "/run/wrapt/codex-auth/auth.json".into(),
            codex_auth_shared_dir: None,
            credentials_file: "/run/wrapt/agent-credentials.env".into(),
            environment_base_file: "/etc/wrapt/environment.base".into(),
            agent_env_file: "/etc/wrapt/agent.env".into(),
            driver_command:
                "node --disable-warning=ExperimentalWarning /opt/wrapt/agent-driver/src/main.ts"
                    .into(),
            claude_binary: "/usr/local/bin/claude".into(),
            codex_binary: "/usr/local/bin/codex".into(),
            threadd_binary: "/usr/local/bin/wrapt-threadd".into(),
            claude_skills_dir: "/etc/claude-code/.claude/skills".into(),
            claude_plugins_dir: "/opt/wrapt/plugins".into(),
            codex_skills_dir: "/etc/codex/skills".into(),
            claude_library_skills_dir: None,
            codex_library_skills_dir: None,
            mcp_listen: std::net::SocketAddr::from(([127, 0, 0, 1], 874)),
            ssh_port: 22,
            tmux_user: None,
            dial_out: false,
            repositories_present: false,
            pty_only: false,
            seed_agent_home: false,
            claude_unusable: None,
            recording_spool_mib: None,
        }
    }
}

impl Settings {
    /// The console's Claude settings file (threadd's hooks), when the home is seeded
    /// (`--seed-agent-home`).
    #[must_use]
    pub fn claude_console_settings(&self) -> Option<PathBuf> {
        crate::host_home::console_settings_path(self)
    }

    /// Where listening ports are discovered for previews; `None` with `--pty-only` (the host
    /// runner): its ports are the person's own services and its tunnel carries terminals only.
    #[must_use]
    pub fn port_discovery_root(&self) -> Option<PathBuf> {
        (!self.pty_only).then(|| PathBuf::from("/proc"))
    }
}

impl Settings {
    pub(crate) fn resolve_tunnel(&self) -> Result<Self, crate::Error> {
        #[derive(serde::Deserialize)]
        struct Config {
            tunnel_addr: Option<String>,
            tunnel_server_name: Option<String>,
        }
        let mut settings = self.clone();
        match std::fs::read(&self.tunnel_config) {
            Ok(bytes) => {
                let config: Config = serde_json::from_slice(&bytes)
                    .map_err(|_| crate::Error::Message("invalid tunnel configuration".into()))?;
                if let Some(addr) = config.tunnel_addr {
                    settings.tunnel_addr = addr;
                }
                if let Some(name) = config.tunnel_server_name {
                    settings.tunnel_server_name = Some(name);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        Ok(settings)
    }

    /// The name verified against the tunnel server certificate, including IPv6 endpoints.
    ///
    /// # Errors
    /// Returns an error for an empty name or an endpoint without a valid port.
    pub fn server_name(&self) -> Result<String, crate::Error> {
        let (host, port) = self
            .tunnel_addr
            .rsplit_once(':')
            .ok_or_else(|| crate::Error::Message("tunnel address must be host:port".into()))?;
        if host.is_empty() || host.contains('/') || !port.parse::<u16>().is_ok_and(|p| p != 0) {
            return Err(crate::Error::Message("invalid tunnel address".into()));
        }
        let host = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host);
        let name = self.tunnel_server_name.as_deref().unwrap_or(host);
        if name.is_empty() {
            return Err(crate::Error::Message("empty tunnel server name".into()));
        }
        Ok(name.to_owned())
    }
}

/// Dispatches the image's compatibility commands. Returns false for serve/help (clap handles
/// those). Hooks intentionally ignore every I/O failure and never initialize telemetry.
#[must_use]
pub fn compatibility(args: &[String]) -> bool {
    let command = args.first().map_or("", String::as_str);
    match command {
        "serve" | "relay" | "exec-agent" | "agent-window" | "--help" | "-h" => return false,
        "--version" | "version" => {
            let _ = writeln!(std::io::stdout(), "{}", env!("CARGO_PKG_VERSION"));
        }
        "git-credential" => git_credential(args),
        "hook" => {
            crate::hooks::run(args);
        }
        _ => {
            let _ = writeln!(
                std::io::stderr(),
                "wrapt-threadd: unknown command {command}"
            );
        }
    }
    true
}

/// Overrides the GitHub credential file's location (tests; the image uses the default).
const GITHUB_FILE_ENV: &str = "WRAPT_THREADD_GITHUB_CREDENTIAL";

/// `git-credential <op>` (SV3 D21): git's credential-helper protocol. `get` for `https` and
/// `github.com` with an unexpired token in the tmpfs credential file prints the token as the
/// password of `x-access-token`; every other request prints nothing, so git tries anonymously
/// (public repositories still clone). `store` and `erase` consume their input and do nothing.
/// Never logs or prints anything else, and always succeeds.
fn git_credential(args: &[String]) {
    use std::io::Read;
    let mut input = Vec::new();
    let _ = std::io::stdin()
        .lock()
        .take(64 * 1024)
        .read_to_end(&mut input);
    if args.get(1).map(String::as_str) != Some("get") {
        return;
    }
    let file = wrapt_core::legacy_env::var_os(GITHUB_FILE_ENV).map_or_else(
        || {
            crate::secret_file::github_path(std::path::Path::new(
                "/run/wrapt/agent-credentials.env",
            ))
        },
        PathBuf::from,
    );
    let Ok(file) = std::fs::read(file) else {
        return;
    };
    let (answer, notice) = github_answer(&String::from_utf8_lossy(&input), &file, crate::now());
    if let Some(notice) = notice {
        let _ = std::io::stderr().write_all(notice.as_bytes());
    }
    if let Some(answer) = answer {
        let _ = std::io::stdout().write_all(answer.as_bytes());
    }
}

/// The helper's reply (stdout) and notice (stderr) for git's `input` and the credential file's
/// bytes. Credential selection and the notice are separate: a valid token is returned even when
/// the file lists read-only public repositories (D3), and the notice is printed whenever the
/// list is non-empty for a `https` `github.com` request. The notice never carries the token.
fn github_answer(
    input: &str,
    file: &[u8],
    now: jiff::Timestamp,
) -> (Option<String>, Option<String>) {
    let (mut protocol, mut host) = (None, None);
    for line in input.lines() {
        match line.split_once('=') {
            Some(("protocol", value)) => protocol = Some(value),
            Some(("host", value)) => host = Some(value),
            _ => {}
        }
    }
    if protocol != Some("https") || host != Some("github.com") {
        return (None, None);
    }
    #[derive(serde::Deserialize)]
    struct File {
        token: String,
        expires_at: jiff::Timestamp,
        #[serde(default)]
        public_read_only: Vec<String>,
    }
    let Ok(file) = serde_json::from_slice::<File>(file) else {
        return (None, None);
    };
    let answer = (file.expires_at > now
        && !file.token.is_empty()
        && !file.token.contains(['\n', '\r', '\0']))
    .then(|| format!("username=x-access-token\npassword={}\n", file.token));
    let notice = (!file.public_read_only.is_empty()).then(|| {
        let names: Vec<&str> = file
            .public_read_only
            .iter()
            .map(String::as_str)
            .filter(|n| !n.contains(['\n', '\r', '\0']))
            .collect();
        format!(
            "wrapt: this thread's grant carries restricted data, so GitHub writes to public repositories are blocked (read-only: {})\n",
            names.join(", ")
        )
    });
    (answer, notice)
}

/// Parses Linux's real uid without libc/unsafe; absent /proc (macOS) means no default user switch.
#[must_use]
pub fn user_from_status(status: &str) -> Option<&'static str> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|uids| uids.split_whitespace().next())
        .filter(|uid| *uid == "0")
        .map(|_| "dev")
}
