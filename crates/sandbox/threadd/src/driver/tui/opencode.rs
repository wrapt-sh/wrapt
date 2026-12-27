//! The agent driver behind OpenCode's terminal (OS5c-2 D1): it owns OpenCode's server, says how the
//! terminal is started, reports what happens in it, and closes the server in the end.
use super::super::{ConsoleDriver, Escalation, Prepared, process};
use crate::{Error, Settings, agent, credentials::Environment, protocol::ThreadBinding, seat};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
    time::Instant,
};

/// How OpenCode's terminal starts. Its environment has the password of the driver's guard, and no
/// secret of the account.
#[derive(Deserialize)]
pub(super) struct Terminal {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// A folder of its own: OpenCode's terminal loads plugins from the one it starts in.
    pub cwd: std::path::PathBuf,
}

pub(super) struct Helper {
    process: process::Process,
    forward: JoinHandle<()>,
    state: watch::Receiver<State>,
}
#[derive(Clone, Copy)]
struct State {
    busy: bool,
    /// When `busy` last changed.
    since: Instant,
    ended: bool,
}

/// What [`open`] starts the driver with; it is the same as for the chat.
pub(super) struct Open<'a> {
    pub settings: &'a Settings,
    pub agent: &'a agent::Handle,
    pub binding: ThreadBinding,
    pub activation: Option<seat::Activation>,
    pub secrets: Environment,
    pub resumed: bool,
    pub driver: ConsoleDriver,
    pub timers: &'a super::super::Config,
    pub timeout: Duration,
}

/// Start the driver and wait until the terminal may start. Dropping the helper ends the driver.
pub(super) async fn open(open: Open<'_>) -> Result<(Helper, Terminal), Error> {
    let not_opened = |why: &str| Error::ConsoleNotOpened(why.to_owned());
    let prepared = Prepared {
        binding: open.binding,
        activation: open.activation,
        environment: open.secrets,
        start: open.driver.start,
        resumed: open.resumed,
    };
    let (_cancel, cancelled) = watch::channel(false);
    let spawned = process::spawn(open.settings, open.agent, prepared, open.timers, cancelled)
        .await
        .map_err(|error| not_opened(&error.to_string()))?;
    let (notices, received) = mpsc::channel(512);
    let (process, _) = process::supervise(0, spawned, notices, open.timers.clone());
    let (state, view) = watch::channel(State {
        busy: false,
        since: Instant::now(),
        ended: false,
    });
    let (ready, opened) = oneshot::channel();
    let forward = tokio::spawn(forward(received, open.driver.lines, state, ready));
    let helper = Helper {
        process,
        forward,
        state: view,
    };
    match tokio::time::timeout(open.timeout, opened).await {
        Ok(Ok(Ok(terminal))) => Ok((helper, terminal)),
        Ok(Ok(Err(why))) => {
            helper.close().await;
            Err(not_opened(&why))
        }
        _ => {
            helper.close().await;
            Err(not_opened("OpenCode did not start its console"))
        }
    }
}

/// Hand the driver's lines on, and keep its state.
async fn forward(
    mut notices: mpsc::Receiver<process::Notice>,
    lines: mpsc::UnboundedSender<Value>,
    state: watch::Sender<State>,
    ready: oneshot::Sender<Result<Terminal, String>>,
) {
    let mut ready = Some(ready);
    while let Some(notice) = notices.recv().await {
        let process::Notice::Line(_, line) = notice else {
            let process::Notice::Exit(_, report) = notice else {
                continue;
            };
            if report.escalation != Escalation::None {
                tracing::warn!("OpenCode's console driver did not stop in time");
            }
            if !report.expected && ready.is_none() {
                let _ = lines.send(json!({"t":"error","code":"console_ended"}));
            }
            break;
        };
        match line["t"].as_str() {
            Some("console") => {
                if let (Some(ready), Ok(terminal)) = (ready.take(), serde_json::from_value(line)) {
                    let _ = ready.send(Ok(terminal));
                }
                continue;
            }
            // The driver's own words, made safe there (`safeMessage`).
            Some("error") if ready.is_some() => {
                if matches!(
                    line["code"].as_str(),
                    Some("console_failed" | "agent_unavailable")
                ) && let Some(ready) = ready.take()
                {
                    let _ = ready.send(Err(line["message"].as_str().unwrap_or_default().into()));
                }
                continue;
            }
            Some("state") => {
                if let Some(busy) = line["busy"].as_bool() {
                    state.send_modify(|s| {
                        s.busy = busy;
                        s.since = Instant::now();
                    });
                }
            }
            _ => {}
        }
        let _ = lines.send(line);
    }
    state.send_modify(|s| s.ended = true);
}

impl Helper {
    /// The agent has not worked for `quiet`.
    pub fn idle(&self, quiet: Duration) -> bool {
        let state = *self.state.borrow();
        !state.busy && state.since.elapsed() >= quiet
    }
    /// The driver ended by itself, so OpenCode's server has too.
    pub fn ended(&self) -> bool {
        self.state.borrow().ended
    }
    pub fn interrupt(&self) {
        let _ = self.process.send(json!({"t":"interrupt"}));
    }
    /// Ask the driver to finish, and wait until it has ended and its last lines are handed on.
    pub async fn close(self) {
        self.process.stop();
        let _ = self.process.task.await;
        let _ = self.forward.await;
    }
}
