//! The socket as the connection sees it (KR8 plan section 5, "Transport").
//!
//! A connection runs over a [`WsRead`] (a stream of [`WsMessage`]) and a [`WsWrite`] (a sink of
//! [`WsMessage`]), so the protocol is tested in memory and the HTTP adapter (G4) maps axum's
//! WebSocket onto the same pair (`futures_util::StreamExt::split`, then `map` and `with`).
//!
//! The adapter owns the WebSocket close handshake: a received `Close` is answered by the
//! underlying library (tungstenite does it while the stream is polled), and a `Close` this
//! crate writes ends the socket.

use futures_util::{Sink, Stream};

/// One WebSocket message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsMessage {
    /// A text message (every protocol frame is one).
    Text(String),
    /// A binary message (refused with `1003`).
    Binary(Vec<u8>),
    /// A WebSocket ping.
    Ping(Vec<u8>),
    /// A WebSocket pong.
    Pong(Vec<u8>),
    /// A close message: the code and reason, when present.
    Close(Option<(u16, String)>),
}

/// The socket failed (the peer vanished, a protocol violation below this crate).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("transport error: {0}")]
pub struct TransportError(pub String);

/// What a connection reads from: messages in arrival order, `None` at the end.
pub trait WsRead: Stream<Item = Result<WsMessage, TransportError>> + Send + Unpin {}

impl<T> WsRead for T where T: Stream<Item = Result<WsMessage, TransportError>> + Send + Unpin {}

/// What a connection writes to.
pub trait WsWrite: Sink<WsMessage, Error = TransportError> + Send + Unpin {}

impl<T> WsWrite for T where T: Sink<WsMessage, Error = TransportError> + Send + Unpin {}

/// An in-memory socket for tests: [`memory::pair`] gives the server's two halves and the
/// client's end.
#[cfg(any(test, feature = "testing"))]
pub mod memory {
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use futures_util::{Sink, Stream};
    use tokio::sync::mpsc;

    use super::{TransportError, WsMessage};

    /// The server's read half.
    #[derive(Debug)]
    pub struct MemoryRead(mpsc::UnboundedReceiver<Result<WsMessage, TransportError>>);

    /// The server's write half.
    #[derive(Debug)]
    pub struct MemoryWrite(mpsc::UnboundedSender<WsMessage>);

    /// The client's end: what it sends is read by the server, and what the server writes
    /// arrives on `rx`.
    #[derive(Debug)]
    pub struct MemoryClient {
        /// Messages to the server (an `Err` simulates a transport failure; dropping it ends
        /// the stream).
        pub tx: mpsc::UnboundedSender<Result<WsMessage, TransportError>>,
        /// Messages from the server.
        pub rx: mpsc::UnboundedReceiver<WsMessage>,
    }

    /// A connected in-memory socket.
    #[must_use]
    pub fn pair() -> (MemoryRead, MemoryWrite, MemoryClient) {
        let (to_server, from_client) = mpsc::unbounded_channel();
        let (to_client, from_server) = mpsc::unbounded_channel();
        (
            MemoryRead(from_client),
            MemoryWrite(to_client),
            MemoryClient {
                tx: to_server,
                rx: from_server,
            },
        )
    }

    impl Stream for MemoryRead {
        type Item = Result<WsMessage, TransportError>;

        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            self.0.poll_recv(cx)
        }
    }

    impl Sink<WsMessage> for MemoryWrite {
        type Error = TransportError;

        fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn start_send(self: Pin<&mut Self>, item: WsMessage) -> Result<(), Self::Error> {
            self.0
                .send(item)
                .map_err(|_| TransportError("the client is gone".to_owned()))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
    }
}
