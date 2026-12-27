//! `wrapt runner remote setup` (plan OS4g, ADR-0092 amendment, ADR-0117 section 3): probe a spare
//! server over SSH, provision it when it is not yet (only with `--yes`) and add a `docker` runner
//! profile for the forwarded socket.
//!
//! Every ssh call is `ssh -o BatchMode=yes [-F FILE] -o ConnectTimeout=15 ALIAS ...`, so nothing
//! ever prompts and nothing reaches any host but the alias. The probe changes nothing. The
//! provisioning scripts are the dev ones (`dev/threads-remote/`), streamed over `sudo -n bash -s`
//! exactly as `dev/threads-remote.sh provision --yes` does. Tunnels are not started here.

use std::collections::BTreeMap;
use std::path::Path;

use clap::{Args, Subcommand};
use serde_json::{Map, Value, json};

use crate::Env;
use crate::exit::CliError;
use crate::http::Client;
use crate::runner_profiles::valid_name;
use crate::runner_setup::{Steps, ensure_profile, exec, one_line, valid_ports};

/// The provisioning script (a byte copy of `dev/threads-remote/provision.sh`; a test compares them).
const PROVISION: &str = include_str!("../assets/provision.sh");
/// The host guard (a byte copy of `dev/threads-remote/host-guard.sh`).
const GUARD: &str = include_str!("../assets/remote-host-guard.sh");

/// The read-only probe, streamed to `sh -s`: `key=value` lines. Every command reads `/dev/null`,
/// so none of them can swallow the script that is being read from stdin.
const PROBE: &str = r#"R=/etc/wrapt/threads-remote.conf
G=/etc/wrapt/threads-remote.guard
if [ -r /etc/os-release ]; then . /etc/os-release; fi
echo "os_id=${ID-}"
echo "os_version=${VERSION_ID-}"
if [ -d /run/systemd/system ]; then echo systemd=yes; else echo systemd=no; fi
echo "arch=$(dpkg --print-architecture 2>/dev/null </dev/null || uname -m)"
DOCKER_STATE=$(systemctl is-active docker.service 2>/dev/null </dev/null)
echo "docker=$DOCKER_STATE"
if sudo -n true 2>/dev/null </dev/null; then
  echo sudo=yes
  if [ "$DOCKER_STATE" = active ]; then
    echo "labels=$(sudo -n docker info --format '{{json .Labels}}' 2>/dev/null </dev/null | tr -d '\n')"
    echo "runtimes=$(sudo -n docker info --format '{{json .Runtimes}}' 2>/dev/null </dev/null | tr -d '\n')"
  fi
else
  echo sudo=no
fi
if [ -r "$R" ]; then
  echo record=yes
  sed -n 's/^FORWARD_IP=/forward_ip=/p;s/^PORTS=/ports=/p' "$R"
else
  echo record=no
fi
if [ -r "$G" ]; then
  echo guard_marker=yes
  sed -n 's/^FORWARD_IP=/guard_forward_ip=/p;s/^PORTS=/guard_ports=/p' "$G"
else
  echo guard_marker=no
fi
echo "guard_enabled=$(systemctl is-enabled wrapt-host-guard.service 2>/dev/null </dev/null)"
echo "guard_active=$(systemctl is-active wrapt-host-guard.service 2>/dev/null </dev/null)"
"#;

/// `runner remote` subcommands.
#[derive(Debug, Subcommand)]
pub enum RemoteCommand {
    /// Provision a spare server over SSH and add a `docker` runner profile for it.
    Setup(RemoteSetupArgs),
}

/// Options of `runner remote setup`.
#[derive(Debug, Args)]
pub struct RemoteSetupArgs {
    /// The SSH alias of the host.
    #[arg(value_name = "SSH_ALIAS")]
    pub alias: String,
    /// The runner profile name.
    #[arg(long, default_value = "remote")]
    pub name: String,
    /// Use the Sysbox runtime (the host must already have `sysbox-runc`; nothing is installed).
    #[arg(long)]
    pub sysbox: bool,
    /// Provision the host when it is not provisioned (Docker, sshd limits, ufw, host guard).
    #[arg(long)]
    pub yes: bool,
    /// The private address the host forwards to the control plane.
    #[arg(long, default_value = "10.209.255.1")]
    pub forward_ip: String,
    /// TCP ports the threads may reach on the forward address; may be empty.
    #[arg(long, default_value = "8081,8091", allow_hyphen_values = true)]
    pub ports: String,
    /// An ssh client configuration file (`ssh -F`).
    #[arg(long, value_name = "FILE")]
    pub ssh_config: Option<String>,
    /// Enable the profile (needs `--acknowledge` until the control plane has announced it).
    #[arg(long)]
    pub enable: bool,
    /// With `--enable`: acknowledge that threads of different people share this backend.
    #[arg(long)]
    pub acknowledge: bool,
    /// Print the steps as JSON.
    #[arg(long)]
    pub json: bool,
}

impl RemoteCommand {
    /// Whether `--json` was given.
    #[must_use]
    pub fn json(&self) -> bool {
        match self {
            Self::Setup(args) => args.json,
        }
    }
}

/// An SSH alias: letters, digits, `.`, `_` and `-`, starting with a letter or digit.
fn valid_alias(alias: &str) -> Result<&str, CliError> {
    let ok = !alias.is_empty()
        && alias.len() <= 255
        && alias.starts_with(|c: char| c.is_ascii_alphanumeric())
        && alias
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        Ok(alias)
    } else {
        Err(CliError::usage(
            "the SSH alias is letters, digits, `.`, `_` and `-`, not starting with a dash",
        ))
    }
}

/// A dotted private IPv4 address in 10/8, 172.16/12 or 192.168/16 outside the Docker pool
/// 10.210.0.0/16 (the rules of `provision.sh`).
fn valid_forward_ip(ip: &str) -> Result<&str, CliError> {
    let octets: Option<Vec<u32>> = ip
        .split('.')
        .map(|o| {
            let canonical = o == "0" || (!o.starts_with('0') && !o.is_empty());
            (canonical && o.len() <= 3 && o.bytes().all(|b| b.is_ascii_digit()))
                .then(|| o.parse::<u32>().ok().filter(|n| *n <= 255))
                .flatten()
        })
        .collect();
    let Some(o) = octets.filter(|o| o.len() == 4) else {
        return Err(CliError::usage(
            "--forward-ip must be a dotted IPv4 address",
        ));
    };
    if o[0] == 10 {
        if o[1] == 210 {
            return Err(CliError::usage(
                "--forward-ip must be outside the Docker pool 10.210.0.0/16",
            ));
        }
    } else if !((o[0] == 172 && (16..=31).contains(&o[1])) || (o[0] == 192 && o[1] == 168)) {
        return Err(CliError::usage(
            "--forward-ip must be a private address in 10.0.0.0/8, 172.16.0.0/12 or 192.168.0.0/16",
        ));
    }
    Ok(ip)
}

/// The ports as the host records them: no leading zeros, no duplicates, comma-separated.
fn normalized_ports(ports: &str) -> Result<String, CliError> {
    let ports = valid_ports(ports)?;
    let mut seen: Vec<u32> = Vec::new();
    if !ports.is_empty() {
        for part in ports.split(',') {
            let n: u32 = part.parse().unwrap_or(0);
            if seen.contains(&n) {
                return Err(CliError::usage(format!("--ports has {n} twice")));
            }
            seen.push(n);
        }
    }
    Ok(seen
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(","))
}

/// `<state dir>/<alias>/docker.sock`, the socket `dev/threads-remote.sh docker-host` prints.
fn socket_path(env: &Env, alias: &str) -> Result<String, CliError> {
    let root = match env.var("WRAPT_THREADS_REMOTE_STATE_DIR") {
        Some(dir) if !dir.is_empty() => dir.to_owned(),
        _ => {
            let home = env.var("HOME").filter(|h| !h.is_empty()).ok_or_else(|| {
                CliError::failure(
                    "HOME or WRAPT_THREADS_REMOTE_STATE_DIR is required for the socket path",
                )
            })?;
            format!("{home}/.workplace/threads-remote")
        }
    };
    if !Path::new(&root).is_absolute() {
        return Err(CliError::failure(
            "WRAPT_THREADS_REMOTE_STATE_DIR must be an absolute path",
        ));
    }
    let socket = format!("{}/{alias}/docker.sock", root.trim_end_matches('/'));
    if socket.len() > 100 {
        return Err(CliError::failure(format!(
            "the socket path is {} bytes, over the 100-byte limit: {socket}. Set a shorter WRAPT_THREADS_REMOTE_STATE_DIR",
            socket.len()
        )));
    }
    Ok(socket)
}

/// What the probe printed.
#[derive(Debug)]
struct Probe(BTreeMap<String, String>);

impl Probe {
    fn parse(text: &str) -> Self {
        Self(
            text.lines()
                .filter_map(|l| l.split_once('='))
                .map(|(k, v)| (k.to_owned(), v.trim().to_owned()))
                .collect(),
        )
    }

    fn get(&self, key: &str) -> &str {
        self.0.get(key).map_or("", String::as_str)
    }

    /// The first missing prerequisite, as a refusal message.
    fn refusal(&self, alias: &str) -> Option<String> {
        if self.get("os_id") != "ubuntu" || self.get("os_version") != "24.04" {
            return Some(format!(
                "the host {alias} must run Ubuntu 24.04 (found {} {})",
                or_unknown(self.get("os_id")),
                or_unknown(self.get("os_version"))
            ));
        }
        if self.get("systemd") != "yes" {
            return Some(format!("the host {alias} must use systemd as its init"));
        }
        if !matches!(self.get("arch"), "amd64" | "arm64") {
            return Some(format!(
                "the host {alias} has an unsupported architecture ({}); amd64 or arm64 is required",
                or_unknown(self.get("arch"))
            ));
        }
        if self.get("sudo") != "yes" {
            return Some(format!(
                "the SSH user on {alias} needs passwordless sudo (`sudo -n true` failed)"
            ));
        }
        None
    }

    /// Docker active with the label, the record complete and equal to the request, the guard
    /// enabled and active, and the guard marker (written after the guard restarted) equal to the
    /// request, so an older active guard after an interrupted change does not count.
    fn provisioned(&self, forward_ip: &str, ports: &str) -> bool {
        self.get("docker") == "active"
            && self.get("labels").contains("harness.threads-vm=true")
            && self.get("record") == "yes"
            && self.0.contains_key("forward_ip")
            && self.0.contains_key("ports")
            && self.get("forward_ip") == forward_ip
            && self.get("ports") == ports
            && self.get("guard_marker") == "yes"
            && self.0.contains_key("guard_forward_ip")
            && self.0.contains_key("guard_ports")
            && self.get("guard_forward_ip") == forward_ip
            && self.get("guard_ports") == ports
            && self.get("guard_enabled") == "enabled"
            && self.get("guard_active") == "active"
    }

    fn has_sysbox(&self) -> bool {
        serde_json::from_str::<Value>(self.get("runtimes"))
            .ok()
            .and_then(|v| v.as_object().map(|m| m.contains_key("sysbox-runc")))
            .unwrap_or(false)
    }
}

fn or_unknown(text: &str) -> &str {
    if text.is_empty() { "unknown" } else { text }
}

/// One ssh call to the alias. A failure is an error with the first words of its stderr.
async fn ssh(
    binary: &str,
    config: Option<&str>,
    alias: &str,
    command: &[&str],
    stdin: &str,
    what: &str,
) -> Result<String, CliError> {
    let mut args: Vec<&str> = vec!["-o", "BatchMode=yes"];
    if let Some(file) = config {
        args.extend(["-F", file]);
    }
    args.extend(["-o", "ConnectTimeout=15", alias]);
    args.extend_from_slice(command);
    let ran = exec(binary, &args, Some(stdin.as_bytes())).await?;
    if ran.ok {
        Ok(ran.stdout)
    } else {
        Err(CliError::failure(format!(
            "{what} failed: {}",
            one_line(&ran.stderr)
        )))
    }
}

/// A word safe to paste into a shell.
fn quoted(word: &str) -> String {
    if !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./:@,+=-".contains(&b))
    {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// Runs the command.
///
/// # Errors
/// [`CliError`] for a bad argument, a refused prerequisite, a failed ssh call or the server's
/// answer; exit 1 with the hint `rerun with --yes` for a host that needs provisioning.
pub async fn run(
    command: &RemoteCommand,
    env: &Env,
    client: &Client,
    steps: &mut Steps,
) -> Result<(), CliError> {
    let RemoteCommand::Setup(args) = command;
    let alias = valid_alias(&args.alias)?;
    let profile = valid_name(&args.name)?;
    let forward_ip = valid_forward_ip(&args.forward_ip)?;
    let ports = normalized_ports(&args.ports)?;
    if args.acknowledge && !args.enable {
        return Err(CliError::usage("--acknowledge goes with --enable"));
    }
    let socket = socket_path(env, alias)?;
    let binary = env.var("WRAPT_SSH").unwrap_or("ssh");
    let config = args.ssh_config.as_deref();
    let ports_word = if ports.is_empty() {
        "''".to_owned()
    } else {
        ports.clone()
    };

    let probe = |what: &'static str| async move {
        ssh(binary, config, alias, &["sh", "-s"], PROBE, what)
            .await
            .map(|text| Probe::parse(&text))
    };
    let mut state = probe("the host probe").await?;
    steps.push("probe", "ok");
    if let Some(refusal) = state.refusal(alias) {
        return Err(CliError::failure(refusal));
    }

    if state.provisioned(forward_ip, &ports) {
        steps.push("provision", "unchanged");
    } else if !args.yes {
        steps.push("provision", "needed (nothing was changed)");
        steps.push(
            "would install",
            "Docker Engine at a pinned version, labelled harness.threads-vm=true, never on TCP",
        );
        steps.push(
            "would limit",
            &format!(
                "sshd (key login only, forwards only to {forward_ip}) and ufw (deny incoming except ssh and the thread network to {forward_ip})"
            ),
        );
        steps.push(
            "would start",
            "the host guard (nftables rules for thread traffic) and record the settings in /etc/wrapt/threads-remote.conf",
        );
        return Err(CliError::with_exit(
            1,
            "cli_error",
            format!("the host {alias} is not provisioned for thread containers"),
            Some("rerun with --yes to provision it"),
        ));
    } else {
        for (script, what) in [
            (PROVISION, "provisioning the host"),
            (GUARD, "applying the host guard"),
        ] {
            ssh(
                binary,
                config,
                alias,
                &["sudo", "-n", "bash", "-s", "--", forward_ip, &ports_word],
                script,
                what,
            )
            .await?;
        }
        state = probe("the second host probe").await?;
        if !state.provisioned(forward_ip, &ports) {
            return Err(CliError::failure(format!(
                "the host {alias} is not provisioned after provisioning (Docker, the label, the record or the host guard is missing); no runner profile was created"
            )));
        }
        steps.push("provision", "done");
    }

    if args.sysbox {
        if !state.has_sysbox() {
            return Err(CliError::failure(format!(
                "the Docker daemon on {alias} does not list the sysbox-runc runtime; install Sysbox there first (nothing is installed by this command)"
            )));
        }
        steps.push("sysbox", "available");
    }

    let mut settings = Map::new();
    settings.insert("host".to_owned(), json!(format!("unix://{socket}")));
    settings.insert("guest_core_host".to_owned(), json!(forward_ip));
    if args.sysbox {
        settings.insert("runtime".to_owned(), json!("sysbox"));
    }
    let ensured = ensure_profile(
        client,
        profile,
        "docker",
        &settings,
        args.enable,
        args.acknowledge,
    )
    .await?;
    steps.push("profile", ensured.profile);
    if let Some(enable) = ensured.enable {
        steps.push("enable", enable);
    }

    let mut env_words = vec![format!("WRAPT_THREADS_REMOTE_HOST={}", quoted(alias))];
    if forward_ip != "10.209.255.1" {
        env_words.push(format!("WRAPT_THREADS_REMOTE_FORWARD_IP={forward_ip}"));
    }
    if ports != "8081,8091" {
        env_words.push(format!("WRAPT_THREADS_REMOTE_PORTS={}", quoted(&ports)));
    }
    if let Some(file) = config {
        env_words.push(format!("WRAPT_THREADS_REMOTE_SSH_CONFIG={}", quoted(file)));
    }
    let tunnels = format!(
        "start the tunnels with `{} dev/threads-remote.sh tunnels up` (they keep the socket {socket} alive)",
        env_words.join(" ")
    );
    steps.next(if args.enable {
        format!(
            "{tunnels}; threads can then use runner {profile}; make it the default with `wrapt runner set-default {profile}`"
        )
    } else if args.sysbox {
        format!(
            "{tunnels}; then start the control plane with --runner {profile} so it announces the profile, then `wrapt runner enable {profile}`"
        )
    } else {
        format!(
            "{tunnels}; then `wrapt runner enable {profile} --acknowledge` (a remote Docker profile is shared by every thread on it)"
        )
    });
    Ok(())
}
