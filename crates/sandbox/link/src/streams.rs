//! Streams (D3): the kinds, Wrapt's policy and the byte stream of one HTTP/2 stream.

use std::{
    io,
    pin::Pin,
    task::{Context, Poll, ready},
};

use bytes::{Buf, Bytes};
use h2::{Reason, RecvStream, SendStream};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// What a stream carries; the h2 `POST` path names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamKind {
    /// The runner's control plane calls.
    Control,
    /// A thread's connection to the core.
    ThreadCore,
    /// The console tunnel.
    Console,
    /// Wrapt's requests to the machine's agent (link version 3): inside this stream the runner
    /// is an HTTP/2 server and Wrapt the HTTP/2 client (see [`crate::agent`]).
    Agent,
}

impl StreamKind {
    /// The request path.
    #[must_use]
    pub fn path(self) -> &'static str {
        match self {
            Self::Control => "/control",
            Self::ThreadCore => "/thread-core",
            Self::Console => "/console",
            Self::Agent => "/agent",
        }
    }

    /// The kind a request path names.
    #[must_use]
    pub fn from_path(path: &str) -> Option<Self> {
        match path {
            "/control" => Some(Self::Control),
            "/thread-core" => Some(Self::ThreadCore),
            "/console" => Some(Self::Console),
            "/agent" => Some(Self::Agent),
            _ => None,
        }
    }
}

/// Any duplex byte stream the link can move.
pub trait LinkIo: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + ?Sized> LinkIo for T {}

/// Wrapt's side of the stream routing: what a pairing may open and where each kind goes.
#[async_trait::async_trait]
pub trait StreamPolicy: Send + Sync + 'static {
    /// Whether `kind` may open now. Evaluated at each stream's opening.
    fn allow(&self, kind: StreamKind) -> bool;

    /// Connects the target of `kind`.
    ///
    /// # Errors
    /// The target cannot be reached; the stream is answered `503`.
    async fn connect(&self, kind: StreamKind) -> io::Result<Box<dyn LinkIo>>;
}

/// Why a stream could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    /// Wrapt refused the kind (`403`).
    #[error("the stream kind is not allowed")]
    Forbidden,
    /// Wrapt could not reach the target (`503`).
    #[error("the target is unavailable")]
    Unavailable,
    /// The link is gone.
    #[error("the link is closed")]
    Closed,
    /// The negotiated link version is too old for this kind (`Agent` needs version 3).
    #[error("the link version does not support this stream kind")]
    VersionTooOld,
    /// Any other answer.
    #[error("unexpected answer {0}")]
    Unexpected(u16),
}

/// The bytes of one stream, both ways. Shutdown ends our half (`END_STREAM`); dropping it
/// before both halves ended resets the stream.
pub struct LinkStream {
    recv: RecvStream,
    send: SendStream<Bytes>,
    pending: Bytes,
    send_done: bool,
}

impl LinkStream {
    pub(crate) fn new(recv: RecvStream, send: SendStream<Bytes>) -> Self {
        Self {
            recv,
            send,
            pending: Bytes::new(),
            send_done: false,
        }
    }
}

fn io_error(error: &h2::Error) -> io::Error {
    if error.is_reset() {
        io::Error::new(io::ErrorKind::ConnectionReset, error.to_string())
    } else if error.is_io() {
        io::Error::new(io::ErrorKind::BrokenPipe, error.to_string())
    } else {
        io::Error::other(error.to_string())
    }
}

impl AsyncRead for LinkStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        loop {
            if !this.pending.is_empty() {
                let n = this.pending.len().min(buf.remaining());
                buf.put_slice(&this.pending[..n]);
                this.pending.advance(n);
                return Poll::Ready(Ok(()));
            }
            match ready!(this.recv.poll_data(cx)) {
                Some(Ok(chunk)) => {
                    let _ = this.recv.flow_control().release_capacity(chunk.len());
                    this.pending = chunk;
                }
                Some(Err(error)) => {
                    // A reset with NO_ERROR is the peer finishing early: end of stream.
                    if error.reason() == Some(Reason::NO_ERROR) {
                        return Poll::Ready(Ok(()));
                    }
                    return Poll::Ready(Err(io_error(&error)));
                }
                None => return Poll::Ready(Ok(())),
            }
        }
    }
}

impl AsyncWrite for LinkStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        if this.send_done {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        this.send.reserve_capacity(buf.len());
        match ready!(this.send.poll_capacity(cx)) {
            Some(Ok(0)) => {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
            Some(Ok(capacity)) => {
                let n = capacity.min(buf.len());
                this.send
                    .send_data(Bytes::copy_from_slice(&buf[..n]), false)
                    .map_err(|e| io_error(&e))?;
                Poll::Ready(Ok(n))
            }
            Some(Err(error)) => Poll::Ready(Err(io_error(&error))),
            None => Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if !this.send_done {
            this.send_done = true;
            this.send
                .send_data(Bytes::new(), true)
                .map_err(|e| io_error(&e))?;
        }
        Poll::Ready(Ok(()))
    }
}
