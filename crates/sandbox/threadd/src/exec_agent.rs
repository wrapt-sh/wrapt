//! One-use, thirty-second capabilities for native TUI exec. Secrets travel only on threadd.sock.

use crate::{
    Error,
    socket::{self, LineReader},
};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};
use tokio::{io::BufReader, net::UnixStream, time::Instant};

/// Secret-bearing launch specification. Deliberately does not implement Debug.
pub struct ExecSpec {
    /// Native executable followed by its literal arguments (no shell).
    pub argv: Vec<String>,
    /// The entire clean process environment, never logged or persisted.
    pub env: BTreeMap<String, SecretString>,
    /// Agent workspace.
    pub cwd: PathBuf,
}
impl ExecSpec {
    pub(crate) fn wire(&self) -> Value {
        let env: BTreeMap<_, _> = self
            .env
            .iter()
            .filter(|(key, _)| key.as_str() != "WRAPT_TOKEN")
            .map(|(key, value)| (key, value.expose_secret()))
            .collect();
        json!({"t":"exec_agent","argv":self.argv,"env":env,"cwd":self.cwd})
    }
}

/// In-memory capability store. Taking a ticket atomically consumes it, including on write failure.
#[derive(Default)]
pub struct Tickets(Mutex<BTreeMap<String, (Instant, ExecSpec)>>);
impl Tickets {
    /// Issue a random capability, valid for thirty seconds. No secret is encoded in it.
    ///
    /// # Errors
    /// Returns an error if system randomness is unavailable or the bounded store is full.
    pub fn issue(&self, mut spec: ExecSpec) -> Result<String, Error> {
        spec.env.remove("WRAPT_TOKEN");
        let mut tickets = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        tickets.retain(|_, (until, _)| *until > Instant::now());
        if tickets.len() >= 16 {
            return Err(Error::Message("exec-agent ticket capacity reached".into()));
        }
        let mut bytes = [0_u8; 32];
        getrandom::fill(&mut bytes)
            .map_err(|_| Error::Message("exec-agent ticket unavailable".into()))?;
        let ticket = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        tickets.insert(
            ticket.clone(),
            (Instant::now() + Duration::from_secs(30), spec),
        );
        Ok(ticket)
    }
    /// Consume once; invalid, expired and previously consumed tickets are indistinguishable.
    pub fn take(&self, ticket: &str) -> Option<ExecSpec> {
        let mut tickets = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        tickets.retain(|_, (until, _)| *until > Instant::now());
        tickets.remove(ticket).map(|(_, spec)| spec)
    }
    /// Invalidate a launch that was cancelled or stopped before exec-agent connected.
    pub fn revoke(&self, ticket: &str) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(ticket);
    }
    /// Drop pending launch secrets when the binding is replaced or the service stops.
    pub fn clear(&self) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

/// Redeem a ticket over the group-accessible agent socket. The seat is absent from the request.
///
/// # Errors
/// Returns a generic, credential-free failure on refusal, malformed replies or timeout.
pub async fn fetch(run_dir: &Path, ticket: &str) -> Result<ExecSpec, Error> {
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        let mut stream = UnixStream::connect(run_dir.join("threadd.sock")).await?;
        socket::write_json(&mut stream, &json!({"t":"exec_agent","ticket":ticket})).await?;
        let bytes = LineReader::new(BufReader::new(stream))
            .next_line()
            .await?
            .ok_or_else(|| std::io::Error::other("refused"))?;
        #[derive(serde::Deserialize)]
        struct Reply {
            argv: Vec<String>,
            env: BTreeMap<String, String>,
            cwd: PathBuf,
        }
        let reply: Reply =
            serde_json::from_slice(&bytes).map_err(|_| std::io::Error::other("refused"))?;
        if reply.argv.is_empty() || reply.argv[0].is_empty() {
            return Err(std::io::Error::other("refused"));
        }
        Ok::<_, std::io::Error>(ExecSpec {
            argv: reply.argv,
            env: reply
                .env
                .into_iter()
                .filter(|(key, _)| key != "WRAPT_TOKEN")
                .map(|(k, v)| (k, SecretString::from(v)))
                .collect(),
            cwd: reply.cwd,
        })
    })
    .await;
    result
        .map_err(|_| Error::Message("exec-agent request failed".into()))?
        .map_err(|_| Error::Message("exec-agent ticket refused".into()))
}

/// CLI entry: redeem, drop the socket/runtime, then replace this process while retaining the TTY.
///
/// # Errors
/// Returns a generic failure; an exec failure never renders the environment or argv.
pub fn run(run_dir: &Path, ticket: &str) -> Result<(), Error> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let spec = runtime.block_on(fetch(run_dir, ticket))?;
    drop(runtime);
    let mut command = std::process::Command::new(&spec.argv[0]);
    command
        .args(&spec.argv[1..])
        .current_dir(&spec.cwd)
        .env_clear();
    // These are terminal metadata from tmux, never an inherited credential or daemon setting.
    for key in ["TERM", "COLORTERM", "TMUX", "TMUX_PANE"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    for (key, value) in &spec.env {
        if key != "WRAPT_TOKEN" {
            command.env(key, value.expose_secret());
        }
    }
    let _error = command.exec();
    Err(Error::Message(
        "exec-agent could not execute the agent".into(),
    ))
}
