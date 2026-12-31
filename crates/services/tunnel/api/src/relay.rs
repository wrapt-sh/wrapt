//! Adapters for the dial-out guest relay (`GuestRelay.Attach`, ADR-0117 OS4c): the relay's JSON
//! lines ride in `Chunk::data` over a gRPC stream instead of a process's stdio.

use std::{
    io,
    pin::Pin,
    task::{Context, Poll, ready},
};

use futures_util::{Stream, StreamExt};
use tokio::{io::AsyncWrite, sync::mpsc};
use tokio_util::sync::PollSender;
use tonic::Status;

use crate::proto::{Chunk, End, chunk};

/// A channel item that can carry a [`Chunk`]: the client side sends bare chunks and the server
/// side sends `Result<Chunk, Status>`.
#[wrapt_core::contract(in_process = "a conversion inside the relay")]
pub trait ChunkItem: Send + 'static {
    /// Wraps a chunk.
    fn from_chunk(chunk: Chunk) -> Self;
}

impl ChunkItem for Chunk {
    fn from_chunk(chunk: Chunk) -> Self {
        chunk
    }
}

impl ChunkItem for Result<Chunk, Status> {
    fn from_chunk(chunk: Chunk) -> Self {
        Ok(chunk)
    }
}

/// An `AsyncWrite` that sends each write as one `Chunk::data` into a bounded channel, so a slow
/// peer applies backpressure. `shutdown` sends `End` and closes the channel.
pub struct ChunkWriter<T: ChunkItem> {
    sender: PollSender<T>,
    ended: bool,
}

impl<T: ChunkItem> ChunkWriter<T> {
    /// Wraps the sending half of a (bounded) channel.
    #[must_use]
    pub fn new(sender: mpsc::Sender<T>) -> Self {
        Self {
            sender: PollSender::new(sender),
            ended: false,
        }
    }
}

fn closed() -> io::Error {
    io::Error::from(io::ErrorKind::BrokenPipe)
}

impl<T: ChunkItem> AsyncWrite for ChunkWriter<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let this = &mut *self;
        if this.ended {
            return Poll::Ready(Err(closed()));
        }
        ready!(this.sender.poll_reserve(cx)).map_err(|_| closed())?;
        this.sender
            .send_item(T::from_chunk(Chunk {
                msg: Some(chunk::Msg::Data(buf.to_vec())),
            }))
            .map_err(|_| closed())?;
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if !this.ended {
            ready!(this.sender.poll_reserve(cx)).map_err(|_| closed())?;
            this.sender
                .send_item(T::from_chunk(Chunk {
                    msg: Some(chunk::Msg::End(End { code: 0 })),
                }))
                .map_err(|_| closed())?;
            this.ended = true;
        }
        this.sender.close();
        Poll::Ready(Ok(()))
    }
}

/// Turns a stream of chunks (a tonic `Streaming<Chunk>`) into the byte chunks that
/// `GuestSession::from_streams` takes. `Open` chunks are skipped; `End` or EOF ends the stream
/// and a transport error is yielded once and ends it.
pub fn data_stream<S>(chunks: S) -> impl Stream<Item = Result<Vec<u8>, Status>> + Send + 'static
where
    S: Stream<Item = Result<Chunk, Status>> + Send + 'static,
{
    let mut failed = false;
    chunks
        .take_while(move |item| {
            let keep = !failed
                && !matches!(
                    item,
                    Ok(Chunk {
                        msg: Some(chunk::Msg::End(_))
                    })
                );
            failed |= item.is_err();
            std::future::ready(keep)
        })
        .filter_map(|item| {
            std::future::ready(match item {
                Ok(Chunk {
                    msg: Some(chunk::Msg::Data(bytes)),
                }) => Some(Ok(bytes)),
                Ok(_) => None,
                Err(status) => Some(Err(status)),
            })
        })
}
