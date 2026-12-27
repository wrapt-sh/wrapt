//! Transport for the control plane's JSON-lines relay to the machine's threadd.
//! Message schemas belong to the control loop; this layer only frames UTF-8 lines.

use crate::provider::{Machine, SandboxError};
use futures_util::{Stream, StreamExt};
use std::pin::Pin;
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    sync::mpsc,
};

/// Maximum line length in bytes, excluding its newline delimiter.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;
const CHANNEL_CAPACITY: usize = 16;

#[async_trait::async_trait]
pub trait GuestLink: Send + Sync {
    /// Opens the relay to the machine's threadd: one JSON object per line, both ways.
    async fn open(&self, machine: &Machine) -> Result<GuestSession, SandboxError>;
}

/// Lines exclude the newline delimiter. Dropping all `tx` senders closes guest
/// stdin after queued lines are written, while `rx` can still receive final replies.
/// Guest EOF or a framing/transport error closes `rx` and the sending side.
pub struct GuestSession {
    pub tx: mpsc::Sender<String>,
    pub rx: mpsc::Receiver<String>,
}

impl GuestSession {
    /// Frames a pair of byte streams: `reader` carries the guest's stdout in chunks of any
    /// size, `writer` its stdin. Transport errors are never inspected or logged.
    pub fn from_streams<R, E, W>(reader: R, writer: W) -> Self
    where
        R: Stream<Item = Result<Vec<u8>, E>> + Send + 'static,
        E: Send + 'static,
        W: AsyncWrite + Send + 'static,
    {
        let (tx, outgoing) = mpsc::channel(CHANNEL_CAPACITY);
        let (incoming, rx) = mpsc::channel(CHANNEL_CAPACITY);
        tokio::spawn(async move {
            let read = receive_lines(Box::pin(reader), &incoming);
            let write = send_lines(Box::pin(writer), outgoing);
            tokio::pin!(read, write);
            let result = tokio::select! {
                result = &mut read => result,
                result = &mut write => match result {
                    Ok(()) => tokio::select! {
                        result = &mut read => result,
                        () = incoming.closed() => Ok(()),
                    },
                    Err(error) => Err(error),
                },
                () = incoming.closed() => Ok(()),
            };
            if let Err(reason) = result {
                // Reasons are static metadata; never include a line or an I/O error.
                tracing::error!(reason, "guest relay closed");
            }
        });
        Self { tx, rx }
    }
}

async fn send_lines(
    mut stdin: Pin<Box<dyn AsyncWrite + Send>>,
    mut outgoing: mpsc::Receiver<String>,
) -> Result<(), &'static str> {
    while let Some(line) = outgoing.recv().await {
        if line.len() > MAX_LINE_BYTES {
            return Err("outgoing line exceeds 1 MiB");
        }
        if line.contains('\n') {
            return Err("outgoing line contains a newline");
        }
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|_| "stdin write failed")?;
        stdin
            .write_all(b"\n")
            .await
            .map_err(|_| "stdin write failed")?;
        stdin.flush().await.map_err(|_| "stdin flush failed")?;
    }
    stdin.shutdown().await.map_err(|_| "stdin shutdown failed")
}

async fn receive_lines<E>(
    mut stdout: Pin<Box<dyn Stream<Item = Result<Vec<u8>, E>> + Send>>,
    incoming: &mpsc::Sender<String>,
) -> Result<(), &'static str> {
    let mut pending = Vec::new();
    while let Some(chunk) = stdout.next().await {
        let chunk = chunk.map_err(|_| "stdout read failed")?;
        let mut rest = chunk.as_slice();
        while !rest.is_empty() {
            let newline = rest.iter().position(|byte| *byte == b'\n');
            let length = newline.unwrap_or(rest.len());
            if length > MAX_LINE_BYTES - pending.len() {
                return Err("incoming line exceeds 1 MiB");
            }
            pending.extend_from_slice(&rest[..length]);
            if newline.is_some() {
                deliver_line(std::mem::take(&mut pending), incoming).await?;
                rest = &rest[length + 1..];
            } else {
                break;
            }
        }
    }
    // Match ordinary line readers: EOF also terminates a final unterminated line.
    if !pending.is_empty() {
        deliver_line(pending, incoming).await?;
    }
    Ok(())
}

async fn deliver_line(bytes: Vec<u8>, incoming: &mpsc::Sender<String>) -> Result<(), &'static str> {
    let line = String::from_utf8(bytes).map_err(|_| "incoming line is not UTF-8")?;
    incoming.send(line).await.map_err(|_| "receiver dropped")
}
