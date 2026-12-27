//! Certificate-bound tunnels and the browser/preview stream multiplexer.
//!
//! `TunnelRegistry::open_stream` checks the caller's core-authorized machine, allocates a
//! low-bit id, and returns bounded byte halves immediately. The matching threadd Data RPC
//! attaches later. Each Data RPC has its own reader/queue and HTTP/2 flow control; neither a
//! stalled reader nor a core request runs in the control-message loop. See `README.md` for
//! the G6b/G7 integration contract.

pub(crate) mod listener;
mod recordings;
mod registry;
mod service;
mod streams;

pub use registry::{OpenError, Timings, TunnelRegistry, TunnelSnapshot};
pub use service::TunnelService;
pub use streams::{StreamControl, StreamError, StreamReceiver, StreamSender, TunnelStream};

use futures_util::Stream;
use std::pin::Pin;

pub(crate) type ResponseStream<T> = Pin<Box<dyn Stream<Item = Result<T, tonic::Status>> + Send>>;
