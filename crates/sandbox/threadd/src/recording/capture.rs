//! One safe FIFO and output reader per tmux pane. Uploads never hold up FIFO reads.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::sync::{Mutex, Notify, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::{Config, Recorder, SpoolChunk, upload};
use crate::{Error, Pane, State, TunnelHandle, cancelled, tmux::Tmux};

/// Cloneable AG6c integration: markers and output activity use the daemon's actual recorder.
#[derive(Clone)]
pub struct RecorderHandle {
    pub(super) engine: Arc<Mutex<Recorder>>,
    pub(super) changed: Arc<Notify>,
    redactor: crate::redact::Redactor,
}

impl RecorderHandle {
    /// Marks one pane or all panes, for driver switches and approvals.
    ///
    /// # Errors
    /// Returns an unknown-pane or spool I/O error.
    pub async fn mark(&self, pane: Option<&str>, label: &str) -> Result<(), Error> {
        self.engine.lock().await.mark(pane, label)?;
        self.changed.notify_waiters();
        Ok(())
    }

    /// Last pane output in monotonic time, for idle detection. Input and markers do not count.
    pub async fn last_activity(&self, pane: &str) -> Option<Instant> {
        self.engine.lock().await.last_activity(pane)
    }

    /// Requests an immediate chunk boundary without ending recordings.
    ///
    /// # Errors
    /// Returns a spool I/O error.
    pub async fn flush(&self) -> Result<(), Error> {
        self.engine.lock().await.flush()?;
        self.changed.notify_waiters();
        Ok(())
    }

    /// Snapshot of chunks pending upload, excluding retained permanent rejections.
    pub async fn pending(&self) -> Vec<SpoolChunk> {
        self.engine.lock().await.pending()
    }
}

pub(crate) struct Service {
    pub handle: RecorderHandle,
    stop: watch::Sender<bool>,
    capture: Option<JoinHandle<()>>,
    upload: JoinHandle<()>,
}

impl Service {
    pub async fn start(
        config: Config,
        thread: &str,
        tmux: Tmux,
        state: State,
        tunnel: TunnelHandle,
        stopping: watch::Receiver<bool>,
        redactor: crate::redact::Redactor,
    ) -> Result<Self, Error> {
        tokio::fs::create_dir_all(config.run_dir.join("rec")).await?;
        let handle = RecorderHandle {
            engine: Arc::new(Mutex::new(Recorder::new(thread, config.clone())?)),
            changed: Arc::new(Notify::new()),
            redactor,
        };
        let (stop, mut stopped) = watch::channel(false);
        let mut changes = state.subscribe_pane_changes();
        let mut captures = BTreeMap::new();
        reconcile(
            &state.panes(),
            &mut captures,
            &tmux,
            &handle,
            &config.run_dir,
        )
        .await?;
        let uploader = tokio::spawn(upload::run(handle.clone(), tunnel, stopping));
        let capture_handle = handle.clone();
        let capture = tokio::spawn(async move {
            let mut flush =
                tokio::time::interval(config.chunk_interval.min(Duration::from_millis(100)));
            let mut sizes = tokio::time::interval(Duration::from_secs(2));
            flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            sizes.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    () = cancelled(&mut stopped) => break,
                    _ = flush.tick() => {
                        if let Err(error) = capture_handle.engine.lock().await.tick() { tracing::error!(%error, "cannot flush recording timer"); }
                        capture_handle.changed.notify_waiters();
                        continue;
                    }
                    _ = changes.recv() => {},
                    _ = sizes.tick() => {
                        if let Ok((windows, panes)) = tmux.snapshot().await { state.update(&windows, panes); }
                    }
                }
                if let Err(error) = reconcile(
                    &state.panes(),
                    &mut captures,
                    &tmux,
                    &capture_handle,
                    &config.run_dir,
                )
                .await
                {
                    tracing::warn!(%error, "cannot reconcile pane recorders");
                }
            }
            for capture in captures.values() {
                let _ = capture.stop.send(true);
            }
            for (_, capture) in captures {
                capture.finish().await;
            }
            if let Err(error) = capture_handle.engine.lock().await.finish() {
                tracing::error!(%error, "cannot finish recordings");
            }
            capture_handle.changed.notify_waiters();
        });
        Ok(Self {
            handle,
            stop,
            capture: Some(capture),
            upload: uploader,
        })
    }

    pub async fn shutdown(&mut self) {
        let _ = self.stop.send(true);
        if let Some(capture) = self.capture.take() {
            let _ = capture.await;
        }
        let waiting = async {
            loop {
                let changed = self.handle.changed.notified();
                if self.handle.pending().await.is_empty() {
                    break;
                }
                changed.await;
            }
        };
        if tokio::time::timeout(Duration::from_secs(10), waiting)
            .await
            .is_err()
        {
            tracing::warn!(
                "recording shutdown ack deadline reached; unacknowledged spool retained"
            );
        }
        self.upload.abort();
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        self.upload.abort();
    }
}

struct Capture {
    stop: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl Capture {
    async fn start(
        tmux: Tmux,
        pane: &Pane,
        handle: RecorderHandle,
        dir: &Path,
    ) -> Result<Self, Error> {
        let fifo = dir.join("rec").join(format!(
            "{}-{}.fifo",
            pane.id.trim_start_matches('%'),
            uuid::Uuid::new_v4()
        ));
        let output = tokio::process::Command::new("mkfifo")
            .args(["-m", "600"])
            .arg(&fifo)
            .output()
            .await?;
        if !output.status.success() {
            return Err(Error::Message("cannot create recording FIFO".into()));
        }
        let started = Self::pipe(tmux, pane, handle, &fifo).await;
        if started.is_err() {
            // Nothing reads or writes it now; left behind it would stay on the run directory's
            // volume (a RAM disk on a Mac), one more on every retry.
            let _ = tokio::fs::remove_file(&fifo).await;
        }
        started
    }

    /// Reads `fifo` and has tmux write `pane`'s output to it.
    async fn pipe(
        tmux: Tmux,
        pane: &Pane,
        handle: RecorderHandle,
        fifo: &Path,
    ) -> Result<Self, Error> {
        if let Some(user) = tmux.user() {
            let status = tokio::process::Command::new("chown")
                .arg(user)
                .arg(fifo)
                .status()
                .await?;
            if !status.success() {
                return Err(Error::Message(
                    "cannot give tmux user its recording FIFO".into(),
                ));
            }
        }
        // A child reader makes opening and cancelling a FIFO portable without unsafe, libc or
        // an indefinitely blocked tokio filesystem worker. kill_on_drop owns only this child.
        let mut reader = tokio::process::Command::new("cat")
            .arg(fifo)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdout = reader
            .stdout
            .take()
            .ok_or_else(|| Error::Message("missing FIFO reader stdout".into()))?;
        let command = format!(
            "exec cat >> '{}'",
            fifo.to_string_lossy().replace('\'', "'\\''")
        );
        tmux.run(["pipe-pane", "-o", "-t", &pane.id, &command])
            .await?;
        let pane = pane.id.clone();
        let fifo = fifo.to_owned();
        let (stop, mut stopped) = watch::channel(false);
        let task = tokio::spawn(async move {
            let mut bytes = [0_u8; 16 * 1024];
            loop {
                let count = tokio::select! {
                    () = cancelled(&mut stopped) => {
                        let _ = tmux.run(["pipe-pane", "-t", &pane]).await;
                        let drain = async {
                            while let Ok(count) = stdout.read(&mut bytes).await {
                                if count == 0 { break; }
                                record(&handle, &pane, &bytes[..count]).await;
                            }
                        };
                        let _ = tokio::time::timeout(Duration::from_secs(2), drain).await;
                        break;
                    }
                    count = stdout.read(&mut bytes) => count,
                };
                match count {
                    Ok(0) => break,
                    Ok(count) => record(&handle, &pane, &bytes[..count]).await,
                    Err(error) => {
                        tracing::warn!(%error, %pane, "recording FIFO read failed");
                        break;
                    }
                }
            }
            let _ = reader.kill().await;
            let _ = reader.wait().await;
            let _ = tokio::fs::remove_file(fifo).await;
        });
        Ok(Self {
            stop,
            task: Some(task),
        })
    }

    async fn finish(mut self) {
        let _ = self.stop.send(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

async fn record(handle: &RecorderHandle, pane: &str, bytes: &[u8]) {
    // Credential values never enter a chunk: the console is recorded for months (F2-1).
    let bytes = handle.redactor.redact_bytes(bytes);
    if let Err(error) = handle.engine.lock().await.output(pane, &bytes) {
        tracing::error!(%error, %pane, "cannot spool pane output");
    }
    handle.changed.notify_waiters();
}

async fn reconcile(
    panes: &[Pane],
    captures: &mut BTreeMap<String, Capture>,
    tmux: &Tmux,
    handle: &RecorderHandle,
    dir: &Path,
) -> Result<(), Error> {
    let removed: Vec<_> = captures
        .iter()
        .filter(|(id, capture)| {
            !panes.iter().any(|p| &p.id == *id)
                || capture.task.as_ref().is_some_and(JoinHandle::is_finished)
        })
        .map(|(id, _)| id.clone())
        .collect();
    for id in removed {
        if let Some(capture) = captures.remove(&id) {
            capture.finish().await;
        }
        handle.engine.lock().await.remove_pane(&id)?;
    }
    for pane in panes {
        if captures.contains_key(&pane.id) {
            handle.engine.lock().await.update_pane(pane.clone())?;
        } else if !exited(tmux, &pane.id).await {
            handle.engine.lock().await.add_pane(pane.clone())?;
            match Capture::start(tmux.clone(), pane, handle.clone(), dir).await {
                Ok(capture) => {
                    captures.insert(pane.id.clone(), capture);
                }
                Err(error) => {
                    handle.engine.lock().await.remove_pane(&pane.id)?;
                    return Err(error);
                }
            }
        }
    }
    handle.changed.notify_waiters();
    Ok(())
}

/// Whether tmux keeps `pane` after its process exited (`remain-on-exit`, as the agent window of an
/// agent without a console): it writes nothing and `pipe-pane` refuses it, so it gets no recorder
/// until it is respawned. A pane tmux no longer knows counts as exited; the next scan drops it.
async fn exited(tmux: &Tmux, pane: &str) -> bool {
    tmux.run(["display-message", "-p", "-t", pane, "#{pane_dead}"])
        .await
        .ok()
        .is_none_or(|dead| dead.trim() == "1")
}
