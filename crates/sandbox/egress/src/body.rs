//! Streaming helpers: a body wrapper that counts bytes and ends when its exchange is cancelled,
//! and an I/O wrapper that counts a tunnel's bytes.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use bytes::Bytes;
use http_body::{Body, Frame};
use http_body_util::BodyExt;
use http_body_util::combinators::BoxBody;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

use crate::exchange::Exchange;

/// The error type of every body this crate hands to hyper.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
/// The response body type of both listeners.
pub type RespBody = BoxBody<Bytes, BoxError>;

/// The exchange was cancelled while its body was streaming.
#[derive(Debug, thiserror::Error)]
#[error("the exchange was cancelled: policy withdrawn")]
pub struct Cancelled;

/// Which counter a body feeds.
#[derive(Debug, Clone, Copy)]
pub enum Direction {
    /// Bytes sent to the upstream.
    Up,
    /// Bytes received from the upstream.
    Down,
}

/// Wraps a body: counts data bytes into the exchange and fails with [`Cancelled`] once the
/// exchange's token fires. Holds the exchange, so the access record is written when the last
/// body is dropped.
pub struct Tracked {
    inner: Pin<Box<dyn Body<Data = Bytes, Error = BoxError> + Send + Sync>>,
    cancelled: Pin<Box<WaitForCancellationFutureOwned>>,
    exchange: Arc<Exchange>,
    direction: Direction,
}

impl Tracked {
    /// Wraps `body`.
    pub fn new<B>(body: B, exchange: &Arc<Exchange>, direction: Direction) -> Self
    where
        B: Body<Data = Bytes> + Send + Sync + 'static,
        B::Error: Into<BoxError>,
    {
        Self {
            inner: Box::pin(body.map_err(Into::into)),
            cancelled: Box::pin(exchange.token().clone().cancelled_owned()),
            exchange: exchange.clone(),
            direction,
        }
    }

    /// Boxes the body for a response.
    #[must_use]
    pub fn boxed(self) -> RespBody {
        BodyExt::boxed(self)
    }
}

impl Body for Tracked {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        if self.cancelled.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Some(Err(Box::new(Cancelled))));
        }
        let polled = self.inner.as_mut().poll_frame(cx);
        if let Poll::Ready(Some(Ok(frame))) = &polled
            && let Some(data) = frame.data_ref()
        {
            match self.direction {
                Direction::Up => self.exchange.add_up(data.len()),
                Direction::Down => self.exchange.add_down(data.len()),
            }
        }
        polled
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

/// Counts what passes through a tunnel half and stops it when the exchange is cancelled.
pub struct Counted<T> {
    io: T,
    exchange: Arc<Exchange>,
    read_is_up: bool,
    cancelled: Pin<Box<WaitForCancellationFutureOwned>>,
}

impl<T> Counted<T> {
    /// Wraps `io`. `read_is_up` is true for the client side (what is read from it goes upstream).
    pub fn new(io: T, exchange: &Arc<Exchange>, read_is_up: bool) -> Self {
        let token: CancellationToken = exchange.token().clone();
        Self {
            io,
            exchange: exchange.clone(),
            read_is_up,
            cancelled: Box::pin(token.cancelled_owned()),
        }
    }

    fn check(&mut self, cx: &mut Context<'_>) -> Option<io::Error> {
        self.cancelled
            .as_mut()
            .poll(cx)
            .is_ready()
            .then(|| io::Error::new(io::ErrorKind::ConnectionAborted, "policy withdrawn"))
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for Counted<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if let Some(e) = self.check(cx) {
            return Poll::Ready(Err(e));
        }
        let before = buf.filled().len();
        let polled = Pin::new(&mut self.io).poll_read(cx, buf);
        if polled.is_ready() {
            let n = buf.filled().len() - before;
            if self.read_is_up {
                self.exchange.add_up(n);
            } else {
                self.exchange.add_down(n);
            }
        }
        polled
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Counted<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if let Some(e) = self.check(cx) {
            return Poll::Ready(Err(e));
        }
        Pin::new(&mut self.io).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}
