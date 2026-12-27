//! Child ownership, a clean dev environment and bounded stop escalation.

use std::{collections::BTreeMap, process::Stdio};

use secrecy::ExposeSecret;
use serde_json::{Value, json};
use tokio::{
    process::{Child, Command},
    sync::{mpsc, watch},
    time::Instant,
};

use super::{Config, Escalation, Prepared, StartError, StopReport};
use crate::{Settings, agent, credentials::Environment, socket};

pub(super) struct Spawned {
    pub child: Child,
    pub connection: agent::DriverConnection,
    pub prepared: Prepared,
}

pub(super) enum Notice {
    Line(u64, Value),
    Exit(u64, StopReport),
}

pub(super) struct Process {
    commands: mpsc::Sender<Value>,
    stop: watch::Sender<bool>,
    pub task: tokio::task::JoinHandle<()>,
}

impl Process {
    pub fn send(&self, value: Value) -> Result<(), Value> {
        self.commands
            .try_send(value)
            .map_err(tokio::sync::mpsc::error::TrySendError::into_inner)
    }
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }
}

pub(super) async fn spawn(
    settings: &Settings,
    agent: &agent::Handle,
    prepared: Prepared,
    config: &Config,
    mut cancelled: watch::Receiver<bool>,
) -> Result<Spawned, StartError> {
    if *cancelled.borrow() {
        return Err(StartError::Cancelled);
    }
    let mut random = [0_u8; 32];
    getrandom::fill(&mut random).map_err(|_| StartError::Spawn)?;
    let nonce: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let expected = agent.expect_driver(nonce.clone());
    let argv: Vec<_> = settings.driver_command.split_whitespace().collect();
    let (program, args) = argv.split_first().ok_or(StartError::Spawn)?;
    let mut command = dev_command(program)?;
    command
        .args(args)
        .current_dir(settings.data_root.join("workspace"))
        .env_clear()
        .envs(base_environment(settings).map_err(|_| StartError::Environment)?)
        .env("WRAPT_DRIVER_NONCE", nonce)
        .env(
            "WRAPT_THREADD_SOCKET",
            settings.run_dir.join("threadd.sock"),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    secret_environment(&mut command, &prepared.environment);
    let mut child = command.spawn().map_err(|_| StartError::Spawn)?;
    let result = tokio::time::timeout(config.hello_timeout, async {
        tokio::select! {
            ()=crate::cancelled(&mut cancelled)=>Err(StartError::Cancelled),
            connection = expected => connection.map_err(|_| StartError::Handshake),
            _ = child.wait() => Err(StartError::Handshake),
        }
    })
    .await;
    let mut connection = match result {
        Ok(Ok(connection)) if connection.hello.get("agent") == Some(&Value::Null) => connection,
        other => {
            // Reap only our child. kill_on_drop also covers cancellation of the startup task.
            let _ = child.kill().await;
            return Err(match other {
                Err(_) => StartError::HelloTimeout,
                Ok(Err(error)) => error,
                _ => StartError::Handshake,
            });
        }
    };
    let written = tokio::select! {
        ()=crate::cancelled(&mut cancelled)=>false,
        result=tokio::time::timeout(config.write_timeout, socket::write_json(&mut connection.writer, &prepared.start))=>result.is_ok_and(|r|r.is_ok()),
    };
    if !written {
        let _ = child.kill().await;
        return Err(if *cancelled.borrow() {
            StartError::Cancelled
        } else {
            StartError::Handshake
        });
    }
    Ok(Spawned {
        child,
        connection,
        prepared,
    })
}

pub(super) fn supervise(
    id: u64,
    spawned: Spawned,
    notices: mpsc::Sender<Notice>,
    config: Config,
) -> (Process, Prepared) {
    let Spawned {
        child,
        connection,
        prepared,
    } = spawned;
    let (commands, rx) = mpsc::channel(128);
    let (stop, stopping) = watch::channel(false);
    let task = tokio::spawn(run(id, child, connection, rx, stopping, notices, config));
    (
        Process {
            commands,
            stop,
            task,
        },
        prepared,
    )
}

fn secret_environment(command: &mut Command, environment: &Environment) {
    for (key, value) in environment {
        if *key != "WRAPT_TOKEN" {
            command.env(key, value.expose_secret());
        }
    }
}

/// PATH when neither the image's base nor agent.env sets one (tests, non-image hosts).
const FALLBACK_PATH: &str = "/usr/local/bin:/usr/local/sbin:/usr/bin:/bin:/usr/sbin:/sbin";

/// The non-secret environment of every process threadd starts from an empty environment (the
/// driver and the agent it starts, the native console agent, setup and git). Layers, later wins:
/// 1. the image's baked base (`/etc/wrapt/environment.base`: PATH, toolchain variables such as
///    MISE_DATA_DIR, locale; ADR-0051), so the mise shims find the image's installed toolchains;
/// 2. the start contract's agent.env (Wrapt endpoints, telemetry);
/// 3. threadd's dev identity and agent homes, which its archive and restore depend on.
///
/// Secrets are added by the caller, after all three. WRAPT_TOKEN never passes.
fn base_environment(settings: &Settings) -> std::io::Result<BTreeMap<String, String>> {
    base_environment_tagged(settings, wrapt_core::legacy_env::var("WRAPT_SANDBOX_ID"))
}

/// [`base_environment`] with the sandbox tag given: the host runner (OS4d) starts threadd with
/// `WRAPT_SANDBOX_ID` set and finds every process of the sandbox by it when it stops one,
/// so the agent's environment carries it on. Inside an image there is no such variable.
fn base_environment_tagged(
    settings: &Settings,
    sandbox_id: Option<String>,
) -> std::io::Result<BTreeMap<String, String>> {
    let mut environment = BTreeMap::new();
    read_environment(&settings.environment_base_file, &mut environment)?;
    read_environment(&settings.agent_env_file, &mut environment)?;
    environment
        .entry("PATH".into())
        .or_insert_with(|| FALLBACK_PATH.into());
    let home = settings.data_root.join("home");
    for (key, value) in [
        ("HOME", home.to_string_lossy().into_owned()),
        ("USER", "dev".into()),
        ("LOGNAME", "dev".into()),
        ("SHELL", dev_shell()),
        (
            "CLAUDE_CONFIG_DIR",
            home.join(".claude").to_string_lossy().into_owned(),
        ),
        (
            "CODEX_HOME",
            home.join(".codex").to_string_lossy().into_owned(),
        ),
    ] {
        environment.insert(key.into(), value);
    }
    // The loopback MCP forwarder this daemon serves (127.0.0.1:874 in the image, a free port per
    // sandbox on the host runner): an agent wired by its driver (OpenCode, ADR-0118 OS5c-1) is
    // pointed here; the forwarder adds the rotating bearer, so the agent never holds it.
    if settings.mcp_listen.port() != 0 {
        environment.insert(
            "WRAPT_MCP_LOCAL_URL".into(),
            format!("http://{}/mcp", settings.mcp_listen),
        );
    }
    environment.remove("WRAPT_TOKEN");
    if let Some(id) = sandbox_id.filter(|id| !id.is_empty() && !id.contains(['\n', '\0'])) {
        environment.insert("WRAPT_SANDBOX_ID".into(), id);
    }
    Ok(environment)
}

/// Reads `NAME=value` lines (comments and blank lines skipped) into `environment`. Values are
/// literal; one pair of matching surrounding quotes is removed, as pam_env and systemd do
/// (environment.base writes `PATH="..."`). A missing file adds nothing.
fn read_environment(
    path: &std::path::Path,
    environment: &mut BTreeMap<String, String>,
) -> std::io::Result<()> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| std::io::Error::other("invalid agent environment"))?;
        if key.is_empty()
            || !key
                .bytes()
                .enumerate()
                .all(|(i, c)| c.is_ascii_alphabetic() || c == b'_' || i > 0 && c.is_ascii_digit())
            || value.contains('\0')
        {
            return Err(std::io::Error::other("invalid agent environment"));
        }
        environment.insert(key.into(), unquote(value).into());
    }
    Ok(())
}

fn unquote(value: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(inner) = value
            .strip_prefix(quote)
            .and_then(|v| v.strip_suffix(quote))
        {
            return inner;
        }
    }
    value
}

/// The dev account's login shell from /etc/passwd; /bin/bash (the image's) when there is none.
fn dev_shell() -> String {
    std::fs::read_to_string("/etc/passwd")
        .ok()
        .and_then(|passwd| {
            passwd.lines().find_map(|line| {
                let fields: Vec<_> = line.split(':').collect();
                (fields.len() == 7 && fields[0] == "dev" && fields[6].starts_with('/'))
                    .then(|| fields[6].to_owned())
            })
        })
        .unwrap_or_else(|| "/bin/bash".into())
}

pub(crate) fn dev_command(program: &str) -> Result<Command, StartError> {
    dev_std_command(program).map(Command::from)
}

/// The blocking twin of [`dev_command`], for code that is not async.
pub(crate) fn dev_std_command(program: &str) -> Result<std::process::Command, StartError> {
    if let Some((uid, gid)) = socket::dev_owner().map_err(|_| StartError::Environment)? {
        let groups = supplementary_groups(
            &std::fs::read_to_string("/etc/group").map_err(|_| StartError::Environment)?,
            gid,
        );
        // std CommandExt::groups is still unstable in Rust 1.99. The image already uses
        // util-linux setpriv for tmux. It execs the child with these exact account-file ids,
        // preserves its PID, and avoids libc/unsafe or a dependency/toolchain change.
        let mut command = std::process::Command::new("/usr/bin/setpriv");
        command.args([
            "--reuid",
            &uid.to_string(),
            "--regid",
            &gid.to_string(),
            "--groups",
            &groups
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(","),
            "--",
            program,
        ]);
        return Ok(command);
    }
    Ok(std::process::Command::new(program))
}

fn supplementary_groups(database: &str, primary: u32) -> Vec<u32> {
    let mut groups = vec![primary];
    for line in database.lines() {
        let fields: Vec<_> = line.split(':').collect();
        if let [_, _, gid, members] = fields.as_slice()
            && members.split(',').any(|member| member == "dev")
            && let Ok(gid) = gid.parse()
            && !groups.contains(&gid)
        {
            groups.push(gid);
        }
    }
    groups
}

async fn signal_term(child: &mut Child) {
    if child.try_wait().ok().flatten().is_some() {
        return;
    }
    if let Some(pid) = child.id() {
        // No libc/unsafe, process-group signals or PID discovery. The unreaped child owns
        // this PID until Child::wait, so another process cannot reuse it here.
        let _ = Command::new("/bin/kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
}

async fn run(
    id: u64,
    mut child: Child,
    mut connection: agent::DriverConnection,
    mut commands: mpsc::Receiver<Value>,
    mut stopping: watch::Receiver<bool>,
    notices: mpsc::Sender<Notice>,
    config: Config,
) {
    let mut expected = false;
    let mut stopped = false;
    let mut reading = true;
    let mut escalation = Escalation::None;
    let mut deadline = None;
    loop {
        tokio::select! {
            biased;
            _ = crate::cancelled(&mut stopping), if !expected => {
                expected=true;
                deadline=Some(Instant::now()+config.stop_timeout);
                let _=tokio::time::timeout(config.write_timeout,socket::write_json(&mut connection.writer,&json!({"t":"stop"}))).await;
            },
            status = child.wait() => {
                // The OS can report exit while the final session/events/stopped lines are
                // still buffered in the Unix socket. Drain them before publishing Exit.
                if reading {
                    let _=tokio::time::timeout(config.write_timeout,async {
                        while let Ok(Some(bytes))=connection.reader.next_line().await {
                            if let Ok(value)=serde_json::from_slice::<Value>(&bytes){
                                if value["t"]=="stopped" {stopped=true;}
                                if notices.send(Notice::Line(id,value)).await.is_err(){break;}
                            }
                        }
                    }).await;
                }
                let report=StopReport{expected,clean:stopped,escalation,success:status.is_ok()};
                let _=notices.send(Notice::Exit(id,report)).await;
                return;
            },
            ()=wait_until(deadline) => {
                match escalation {
                    Escalation::None=>{signal_term(&mut child).await;escalation=Escalation::Term;deadline=Some(Instant::now()+config.term_timeout);},
                    Escalation::Term=>{let _=child.start_kill();escalation=Escalation::Kill;deadline=None;},
                    Escalation::Kill=>deadline=None,
                }
            },
            line=connection.reader.next_line(), if reading => match line {
                Ok(Some(bytes)) => match serde_json::from_slice::<Value>(&bytes) {
                    Ok(v)=>{
                        if v["t"]=="stopped" {stopped=true;}
                        if notices.send(Notice::Line(id,v)).await.is_err() {
                            // Owner disappeared; still reap our child through the same escalation.
                            expected=true;deadline=Some(Instant::now());reading=false;
                        }
                    },
                    Err(_)=>tracing::warn!("malformed driver message ignored"),
                },
                _=>{reading=false;if deadline.is_none(){deadline=Some(Instant::now()+config.stop_timeout);}},
            },
            command=commands.recv(), if !expected => match command {
                Some(command)=>{
                    if !tokio::time::timeout(config.write_timeout,socket::write_json(&mut connection.writer,&command)).await.is_ok_and(|r|r.is_ok()) {
                        reading=false;deadline=Some(Instant::now());
                    }
                },
                None=>{expected=true;deadline=Some(Instant::now());},
            },
        }
    }
}

pub(super) async fn wait_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Public non-secret agent environment ([`base_environment`]), also used by the TUI launcher,
/// setup scripts and git.
pub(crate) fn public_environment(
    settings: &Settings,
) -> Result<BTreeMap<String, String>, StartError> {
    base_environment(settings).map_err(|_| StartError::Environment)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn the_sandbox_tag_reaches_the_agent_environment_and_nothing_else_does() {
        // OS4d amendment M7: the host runner finds leftover processes by this tag.
        let settings = Settings {
            environment_base_file: "/nonexistent/environment.base".into(),
            agent_env_file: "/nonexistent/agent.env".into(),
            data_root: "/tmp/wrapt-test-root".into(),
            ..Settings::default()
        };
        let with = base_environment_tagged(&settings, Some("th-7".to_owned())).unwrap();
        assert_eq!(
            with.get("WRAPT_SANDBOX_ID").map(String::as_str),
            Some("th-7")
        );
        let without = base_environment_tagged(&settings, None).unwrap();
        assert!(!without.contains_key("WRAPT_SANDBOX_ID"));
        // The tag is not a way to smuggle other variables through.
        assert!(!with.contains_key("WRAPT_TOKEN"));
    }

    #[test]
    fn the_agent_environment_names_the_mcp_forwarder_it_listens_on() {
        // ADR-0118 OS5c-1: OpenCode's driver points its MCP client here (a free port per sandbox
        // on the host runner); a test listener on port 0 has no fixed address to name.
        let mut settings = Settings {
            environment_base_file: "/nonexistent/environment.base".into(),
            agent_env_file: "/nonexistent/agent.env".into(),
            data_root: "/tmp/wrapt-test-root".into(),
            mcp_listen: "127.0.0.1:40123".parse().unwrap(),
            ..Settings::default()
        };
        let env = base_environment_tagged(&settings, None).unwrap();
        assert_eq!(
            env.get("WRAPT_MCP_LOCAL_URL").map(String::as_str),
            Some("http://127.0.0.1:40123/mcp")
        );
        settings.mcp_listen = "127.0.0.1:0".parse().unwrap();
        let env = base_environment_tagged(&settings, None).unwrap();
        assert!(!env.contains_key("WRAPT_MCP_LOCAL_URL"));
    }

    #[test]
    fn supplementary_membership_includes_primary_and_only_dev() {
        assert_eq!(
            super::supplementary_groups(
                "dev:x:1000:\ndocker:x:999:dev,other\nother:x:12:someone\nduplicate:x:1000:dev",
                1000
            ),
            [1000, 999]
        );
    }
}
