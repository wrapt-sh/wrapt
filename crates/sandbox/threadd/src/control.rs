//! A single restartable tmux control-mode client, independent of the tunnel connection.

use std::process::Stdio;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::watch;
use wrapt_tunnel_api::timing::Backoff;

use crate::{State, cancelled, jitter, tmux::Tmux};

pub(crate) async fn run(tmux: Tmux, state: State, mut stop: watch::Receiver<bool>) {
    let mut backoff = Backoff::new(jitter);
    let mut fallback = false;
    loop {
        if *stop.borrow() {
            return;
        }
        if let Err(error) = tmux.bootstrap().await {
            tracing::warn!(%error, "cannot bootstrap tmux for control client");
        } else {
            let mut cmd = tmux.command();
            cmd.args(["-C", "attach", "-t", &format!("={}", tmux.session())]);
            if !fallback {
                cmd.args(["-f", "no-output,ignore-size"]);
            }
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            match cmd.spawn() {
                Ok(mut child) => {
                    let mut stdin = child.stdin.take();
                    if fallback && let Some(input) = stdin.as_mut() {
                        let _ = input
                            .write_all(b"refresh-client -f no-output,ignore-size\n")
                            .await;
                    }
                    let mut attached = false;
                    if let Some(stdout) = child.stdout.take() {
                        let mut lines = BufReader::new(stdout).lines();
                        loop {
                            let line = tokio::select! {
                                () = cancelled(&mut stop) => {
                                    let _ = child.kill().await;
                                    let _ = child.wait().await;
                                    return;
                                }
                                line = lines.next_line() => line,
                            };
                            let Ok(Some(line)) = line else {
                                break;
                            };
                            if line.starts_with("%exit") {
                                break;
                            }
                            if !attached
                                && (line.starts_with("%session-changed ")
                                    || line.starts_with("%end "))
                            {
                                attached = true;
                                state.attached();
                                backoff.reset();
                            }
                            if is_change(&line) || line.starts_with("%end") {
                                match tmux.snapshot().await {
                                    Ok((windows, panes)) => state.update(&windows, panes),
                                    Err(error) => {
                                        tracing::debug!(%error, "tmux snapshot unavailable");
                                    }
                                }
                            }
                        }
                    }
                    drop(stdin);
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    // tmux 3.2 accepts refresh-client flags even when attach's flags are absent.
                    // A failed first attachment retries without -f, then configures via stdin.
                    if !attached {
                        fallback = true;
                    }
                }
                Err(error) => tracing::warn!(%error, "cannot start tmux control client"),
            }
        }
        tokio::select! {
            () = cancelled(&mut stop) => return,
            () = tokio::time::sleep(backoff.next().unwrap_or_default()) => {}
        }
    }
}

fn is_change(line: &str) -> bool {
    let event = line.split_whitespace().next().unwrap_or_default();
    matches!(
        event,
        "%window-add" | "%window-close" | "%window-renamed" | "%layout-change" | "%session-changed"
    ) || event.starts_with("%unlinked-window-")
}
