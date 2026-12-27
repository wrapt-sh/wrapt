//! Blocking PTY I/O. Each viewer has separate bounded input/output queues and a grouped session.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use portable_pty::{MasterPty, PtySize};
use tokio::sync::{mpsc, watch};

use crate::{Error, tmux::Tmux};

pub(crate) struct Viewer {
    pub input: mpsc::Sender<Vec<u8>>,
    pub output: mpsc::Receiver<Vec<u8>>,
    pub exit: watch::Receiver<Option<i32>>,
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
    cancel: std::sync::mpsc::Sender<()>,
}

impl Viewer {
    pub async fn spawn(
        tmux: &Tmux,
        session: &str,
        cols: u32,
        rows: u32,
        read_only: bool,
    ) -> Result<Self, Error> {
        let size = size(cols, rows)?;
        let argv = tmux.command_argv();
        let session = session.to_owned();
        tokio::task::spawn_blocking(move || {
            let pair = portable_pty::native_pty_system()
                .openpty(size)
                .map_err(pty_error)?;
            let mut cmd = portable_pty::CommandBuilder::new(&argv[0]);
            cmd.args(&argv[1..]);
            cmd.args(["attach", "-t", &format!("={session}")]);
            if read_only {
                cmd.args(["-r", "-f", "ignore-size"]);
            }
            // No `destroy-unattached` here: tmux 3.4 segfaults when the server destroys the grouped
            // session of a client that is still detaching, which kills every session of the
            // thread. The stream's owner removes the viewer session (`Tmux::kill_viewer`) when
            // the stream ends: after this attach process has exited on a normal detach or exit;
            // on cancellation, right after signalling the worker, without waiting for the exit.
            cmd.env("TERM", "xterm-256color");
            cmd.env_remove("TMUX");
            let mut reader = pair.master.try_clone_reader().map_err(pty_error)?;
            let mut writer = pair.master.take_writer().map_err(pty_error)?;
            let mut child = pair.slave.spawn_command(cmd).map_err(pty_error)?;
            let (cancel, cancelled) = std::sync::mpsc::channel();
            drop(pair.slave);
            let (input, mut input_rx) = mpsc::channel::<Vec<u8>>(16);
            let (output_tx, output) = mpsc::channel(16);
            let (exit_tx, exit) = watch::channel(None);
            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            let (exited_tx, exited_rx) = std::sync::mpsc::channel();
            tokio::task::spawn_blocking(move || {
                let mut bytes = [0_u8; 16384];
                let mut ready = Some(ready_tx);
                loop {
                    match reader.read(&mut bytes) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            // tmux's first redraw follows terminal initialization. Input
                            // written before that can be echoed or flushed by the PTY's
                            // initial canonical mode before tmux switches it to raw mode.
                            if let Some(ready) = ready.take() {
                                let _ = ready.send(());
                            }
                            if output_tx.blocking_send(bytes[..n].to_vec()).is_err() {
                                break;
                            }
                        }
                    }
                }
            });
            tokio::task::spawn_blocking(move || {
                if ready_rx.recv().is_ok() {
                    while let Some(bytes) = input_rx.blocking_recv() {
                        if writer.write_all(&bytes).is_err() {
                            break;
                        }
                    }
                }
                // portable-pty's Unix writer sends newline + VEOF on Drop. Keep it
                // until the attach process is reaped so disconnect never forwards
                // Ctrl-D into the shared pane and exits the user's shell.
                let _ = exited_rx.recv();
            });
            tokio::task::spawn_blocking(move || {
                // This worker owns both signalling and reaping. A cloned PID-based killer
                // could otherwise signal a reused PID after the wait worker reaped tmux.
                let status = loop {
                    match child.try_wait() {
                        Ok(Some(status)) => break Ok(status),
                        Err(error) => break Err(error),
                        Ok(None) => {}
                    }
                    match cancelled.recv_timeout(std::time::Duration::from_millis(50)) {
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                            let _ = child.kill();
                            break child.wait();
                        }
                    }
                };
                let code = status.map_or(1, |s| i32::try_from(s.exit_code()).unwrap_or(1));
                let _ = exit_tx.send(Some(code));
                let _ = exited_tx.send(());
            });
            Ok(Self {
                input,
                output,
                exit,
                master: Arc::new(Mutex::new(pair.master)),
                cancel,
            })
        })
        .await?
    }

    pub async fn resize(&self, cols: u32, rows: u32) -> Result<(), Error> {
        let size = size(cols, rows)?;
        let master = self.master.clone();
        tokio::task::spawn_blocking(move || {
            master
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .resize(size)
                .map_err(pty_error)
        })
        .await?
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        // Only our attach process, never the tmux server or a pane process. Closing output and
        // input queues releases blocking_send/blocking_recv when a Data call stalls or cancels.
        let _ = self.cancel.send(());
    }
}

fn size(cols: u32, rows: u32) -> Result<PtySize, Error> {
    let cols = u16::try_from(cols).ok().filter(|n| *n > 0);
    let rows = u16::try_from(rows).ok().filter(|n| *n > 0);
    match (cols, rows) {
        (Some(cols), Some(rows)) => Ok(PtySize {
            cols,
            rows,
            pixel_width: 0,
            pixel_height: 0,
        }),
        _ => Err(Error::Message("PTY dimensions must be in 1..=65535".into())),
    }
}

fn pty_error(error: impl std::fmt::Display) -> Error {
    Error::Message(format!("PTY: {error}"))
}
