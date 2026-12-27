use super::registry::Entry;
use bytes::Bytes;
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use wrapt_tunnel_api::proto::{self, StreamKind, control_msg};

pub(super) const SEGMENT_BYTES: usize = 16 * 1024;
const QUEUE_SEGMENTS: usize = 16;

/// A terminal stream outcome that can distinguish transport loss from ordinary EOF.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum StreamError {
    /// The authenticated tunnel was replaced, disconnected or lost authorization.
    #[error("tunnel_closed")]
    TunnelClosed,
    /// The local stream handle closed, or its Data RPC ended without an End/StreamExit.
    #[error("stream_closed")]
    Closed,
    /// A malformed Data message was received.
    #[error("stream_protocol_error")]
    Protocol,
}

pub(super) struct StreamSlot {
    pub kind: StreamKind,
    pub input: Mutex<Option<mpsc::Receiver<Bytes>>>,
    pub output: mpsc::Sender<Bytes>,
    pub exit: watch::Sender<Option<Result<i32, StreamError>>>,
    pub stop: CancellationToken,
    /// The window threadd last said this PTY stream's viewer shows (`Selected`).
    pub selected: watch::Sender<Option<String>>,
}
impl StreamSlot {
    pub fn finish(&self, result: Result<i32, StreamError>) {
        self.exit.send_if_modified(|value| {
            if value.is_some() {
                false
            } else {
                *value = Some(result);
                true
            }
        });
        self.stop.cancel();
    }
    pub fn error(&self) -> StreamError {
        match *self.exit.borrow() {
            Some(Err(error)) => error,
            _ => StreamError::Closed,
        }
    }
}

struct Lease {
    id: u64,
    entry: Weak<Entry>,
    slot: Arc<StreamSlot>,
}
impl Drop for Lease {
    fn drop(&mut self) {
        if self.slot.stop.is_cancelled() {
            return;
        }
        if let Some(entry) = self.entry.upgrade() {
            let _ = entry.close_stream(self.id);
        }
    }
}

/// Cloneable bounded byte sender. Large writes are split into at most 16 KiB segments.
/// A blocked send affects only this logical stream, and is cancelled on tunnel/stream closure.
#[derive(Clone)]
pub struct StreamSender {
    tx: mpsc::Sender<Bytes>,
    lease: Arc<Lease>,
}
impl StreamSender {
    /// Queues bytes for threadd, applying per-stream backpressure.
    /// # Errors
    /// Stream closure, including the distinct `TunnelClosed` outcome.
    pub async fn send(&self, bytes: Bytes) -> Result<(), StreamError> {
        for segment in bytes.chunks(SEGMENT_BYTES) {
            tokio::select! {biased;
                ()=self.lease.slot.stop.cancelled()=>return Err(self.lease.slot.error()),
                result=self.tx.send(Bytes::copy_from_slice(segment))=>result.map_err(|_|self.lease.slot.error())?,
            }
        }
        Ok(())
    }
}

/// Independently bounded bytes received from threadd. Queued output drains before an exit.
pub struct StreamReceiver {
    rx: mpsc::Receiver<Bytes>,
    lease: Arc<Lease>,
}
impl StreamReceiver {
    /// Receives the next bytes, `None` on normal exit, or a typed stream/tunnel failure.
    /// # Errors
    /// A stream or tunnel failure, after any already-buffered bytes have drained.
    pub async fn recv(&mut self) -> Result<Option<Bytes>, StreamError> {
        if let Ok(bytes) = self.rx.try_recv() {
            return Ok(Some(bytes));
        }
        tokio::select! {biased;
            bytes=self.rx.recv()=>match bytes {Some(bytes)=>Ok(Some(bytes)),None=>self.terminal()},
            ()=self.lease.slot.stop.cancelled()=>self.terminal(),
        }
    }
    fn terminal(&self) -> Result<Option<Bytes>, StreamError> {
        match *self.lease.slot.exit.borrow() {
            Some(Ok(_)) => Ok(None),
            Some(Err(error)) => Err(error),
            None => Err(StreamError::Closed),
        }
    }
}

/// Cloneable control and exit handle; does not require a borrow of either byte half.
#[derive(Clone)]
pub struct StreamControl {
    lease: Arc<Lease>,
}
impl StreamControl {
    /// Logical gateway-assigned id (always below `1 << 63`).
    #[must_use]
    pub fn id(&self) -> u64 {
        self.lease.id
    }
    fn emit(&self, msg: control_msg::Msg) -> Result<(), StreamError> {
        if self.lease.slot.stop.is_cancelled() {
            return Err(self.lease.slot.error());
        }
        self.lease
            .entry
            .upgrade()
            .ok_or(StreamError::TunnelClosed)?
            .emit(msg)
    }
    /// Resizes this stream's PTY only.
    /// # Errors
    /// Stream or tunnel closure.
    pub fn resize(&self, cols: u32, rows: u32) -> Result<(), StreamError> {
        self.emit(control_msg::Msg::Resize(proto::Resize {
            stream_id: self.id(),
            cols,
            rows,
        }))
    }
    /// Selects this viewer's tmux window.
    /// # Errors
    /// Stream or tunnel closure.
    pub fn select_window(&self, name: &str) -> Result<(), StreamError> {
        self.emit(control_msg::Msg::SelectWindow(proto::SelectWindow {
            stream_id: self.id(),
            name: name.into(),
        }))
    }
    /// Asks threadd for a new shell window for this viewer (interactive viewers only).
    /// # Errors
    /// Stream or tunnel closure.
    pub fn open_window(&self) -> Result<(), StreamError> {
        self.emit(control_msg::Msg::OpenWindow(proto::OpenWindow {
            stream_id: self.id(),
        }))
    }
    /// Asks threadd to close a window (interactive viewers only; threadd checks the name).
    /// # Errors
    /// Stream or tunnel closure.
    pub fn close_window(&self, name: &str) -> Result<(), StreamError> {
        self.emit(control_msg::Msg::CloseWindow(proto::CloseWindow {
            stream_id: self.id(),
            name: name.into(),
        }))
    }
    /// Follows the window threadd says this viewer shows (`None` until it says one).
    #[must_use]
    pub fn selected(&self) -> watch::Receiver<Option<String>> {
        self.lease.slot.selected.subscribe()
    }
    /// Closes the local stream and sends CloseStream to threadd. Idempotent after exit.
    /// # Errors
    /// Tunnel closure while sending the command.
    pub fn close(&self) -> Result<(), StreamError> {
        if self.lease.slot.stop.is_cancelled() {
            return Ok(());
        }
        self.lease
            .entry
            .upgrade()
            .ok_or(StreamError::TunnelClosed)?
            .close_stream(self.id())
    }
    /// The terminal code or distinguishable failure, if already known.
    #[must_use]
    pub fn exit_code(&self) -> Option<Result<i32, StreamError>> {
        *self.lease.slot.exit.borrow()
    }
    /// Subscribes to the terminal outcome independently of byte consumption.
    #[must_use]
    pub fn exit(&self) -> watch::Receiver<Option<Result<i32, StreamError>>> {
        self.lease.slot.exit.subscribe()
    }
    /// Waits for either End, StreamExit, local closure or tunnel closure.
    /// # Errors
    /// A stream/tunnel failure.
    pub async fn wait_exit(&self) -> Result<i32, StreamError> {
        let mut exit = self.exit();
        loop {
            if let Some(result) = *exit.borrow_and_update() {
                return result;
            }
            if exit.changed().await.is_err() {
                return Err(StreamError::TunnelClosed);
            }
        }
    }
}

/// A logical tunnel stream. Move `sender` and `receiver` into independent tasks and clone
/// `control()` before splitting. Dropping the last byte/control handle closes the stream.
pub struct TunnelStream {
    /// Bounded bytes toward threadd.
    pub sender: StreamSender,
    /// Bounded bytes from threadd.
    pub receiver: StreamReceiver,
    control: StreamControl,
}
impl TunnelStream {
    pub(super) fn new(id: u64, entry: &Arc<Entry>, kind: StreamKind) -> (Arc<StreamSlot>, Self) {
        let (tx, input) = mpsc::channel(QUEUE_SEGMENTS);
        let (output, rx) = mpsc::channel(QUEUE_SEGMENTS);
        let (exit, _) = watch::channel(None);
        let (selected, _) = watch::channel(None);
        let slot = Arc::new(StreamSlot {
            kind,
            input: Mutex::new(Some(input)),
            output,
            exit,
            stop: CancellationToken::new(),
            selected,
        });
        let lease = Arc::new(Lease {
            id,
            entry: Arc::downgrade(entry),
            slot: slot.clone(),
        });
        (
            slot,
            Self {
                sender: StreamSender {
                    tx,
                    lease: lease.clone(),
                },
                receiver: StreamReceiver {
                    rx,
                    lease: lease.clone(),
                },
                control: StreamControl { lease },
            },
        )
    }
    /// Clones this stream's control and exit handle.
    #[must_use]
    pub fn control(&self) -> StreamControl {
        self.control.clone()
    }
    /// Gateway-assigned stream id.
    #[must_use]
    pub fn id(&self) -> u64 {
        self.control.id()
    }
    /// Resizes this viewer's PTY.
    /// # Errors
    /// Stream or tunnel closure.
    pub fn resize(&self, cols: u32, rows: u32) -> Result<(), StreamError> {
        self.control.resize(cols, rows)
    }
    /// Selects this viewer's window.
    /// # Errors
    /// Stream or tunnel closure.
    pub fn select_window(&self, name: &str) -> Result<(), StreamError> {
        self.control.select_window(name)
    }
    /// Closes this logical stream.
    /// # Errors
    /// Tunnel closure while sending CloseStream.
    pub fn close(&self) -> Result<(), StreamError> {
        self.control.close()
    }
    /// Current terminal code or typed failure.
    #[must_use]
    pub fn exit_code(&self) -> Option<Result<i32, StreamError>> {
        self.control.exit_code()
    }
    /// Waits for this stream's terminal outcome.
    /// # Errors
    /// Stream or tunnel failure.
    pub async fn wait_exit(&self) -> Result<i32, StreamError> {
        self.control.wait_exit().await
    }
}
