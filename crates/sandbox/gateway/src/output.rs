//! A byte-bounded per-viewer outbox. Its producer never awaits a WebSocket write.
use crate::lock;
use axum::extract::ws::Message;
use bytes::{Bytes, BytesMut};
use std::{collections::VecDeque, sync::Mutex};
use tokio::{
    sync::Notify,
    time::{Instant, Interval},
};
use tokio_util::sync::CancellationToken;
use wrapt_console_api::frames::GatewayFrame;
use wrapt_tunnel_api::timing::{OUTPUT_BATCH_BYTES, OUTPUT_BATCH_INTERVAL, VIEWER_BUFFER_BYTES};

#[derive(Default)]
struct Queue {
    data: VecDeque<Bytes>,
    bytes: usize,
    since: Option<Instant>,
    controls: VecDeque<Message>,
    mode: Option<Message>,
    catching_up: bool,
    status: Option<Message>,
    ending: Option<(Option<GatewayFrame>, bool)>,
    recovering: bool,
}
#[derive(Default)]
pub(crate) struct Outbox {
    queue: Mutex<Queue>,
    ready: Notify,
    space: Notify,
    control_space: Notify,
    pub urgent: CancellationToken,
}
pub(crate) enum Outgoing {
    Message(Message),
    End(Option<GatewayFrame>),
}
impl Outbox {
    /// Returns false on overflow: the reader stops until the session reattaches a fresh PTY.
    pub fn push(&self, bytes: Bytes) -> bool {
        if bytes.is_empty() {
            return true;
        }
        let mut q = lock(&self.queue);
        if q.recovering || q.ending.is_some() {
            return false;
        }
        if q.bytes + bytes.len() > VIEWER_BUFFER_BYTES {
            q.data.clear();
            q.bytes = 0;
            q.since = None;
            q.recovering = true;
            return false;
        }
        q.since.get_or_insert_with(Instant::now);
        q.bytes += bytes.len();
        q.data.push_back(bytes);
        drop(q);
        self.ready.notify_one();
        true
    }
    pub fn frame(&self, frame: &GatewayFrame) {
        if matches!(frame, GatewayFrame::Mode { .. }) {
            lock(&self.queue).mode = Some(message(frame));
            self.ready.notify_one();
        } else {
            self.control(message(frame));
        }
    }
    /// SSH bytes use backpressure, since reattaching cannot reconstruct an SSH byte stream.
    pub async fn push_lossless(&self, bytes: Bytes) -> bool {
        loop {
            let space = self.space.notified();
            {
                let mut q = lock(&self.queue);
                if q.ending.is_some() {
                    return false;
                }
                if q.bytes + bytes.len() <= VIEWER_BUFFER_BYTES {
                    if !bytes.is_empty() {
                        q.since.get_or_insert_with(Instant::now);
                        q.bytes += bytes.len();
                        q.data.push_back(bytes);
                    }
                    drop(q);
                    self.ready.notify_one();
                    return true;
                }
            }
            space.await;
        }
    }
    pub fn control(&self, message: Message) {
        let mut q = lock(&self.queue);
        // JSON/WS ping floods cannot create an unbounded secondary queue.
        if q.controls.len() < 32 {
            q.controls.push_back(message);
        }
        drop(q);
        self.ready.notify_one();
    }
    pub fn has_control_space(&self) -> bool {
        lock(&self.queue).controls.len() < 32
    }
    pub async fn wait_control_space(&self) {
        loop {
            let space = self.control_space.notified();
            if self.has_control_space() {
                return;
            }
            space.await;
        }
    }
    pub fn status(&self, frame: &GatewayFrame) {
        lock(&self.queue).status = Some(message(frame));
        self.ready.notify_one();
    }
    pub fn reattach(&self, catching_up: bool) {
        let mut q = lock(&self.queue);
        q.data.clear();
        q.bytes = 0;
        q.since = None;
        q.recovering = false;
        if catching_up {
            q.catching_up = true;
        }
        drop(q);
        self.ready.notify_one();
    }
    pub fn finish(&self, frame: Option<GatewayFrame>, drain: bool) {
        let mut q = lock(&self.queue);
        // An urgent close (revocation/restart) supersedes an ordinary PTY exit.
        if q.ending.as_ref().is_some_and(|(_, drain)| !drain) {
            return;
        }
        if !drain {
            q.data.clear();
            q.bytes = 0;
            q.controls.clear();
            q.status = None;
            q.mode = None;
            q.catching_up = false;
        }
        q.ending = Some((frame, drain));
        drop(q);
        if !drain {
            self.urgent.cancel();
        }
        self.ready.notify_one();
        self.space.notify_one();
    }
    pub fn take_end(&self) -> Option<GatewayFrame> {
        lock(&self.queue).ending.take().and_then(|(frame, _)| frame)
    }
    pub async fn next(&self) -> Outgoing {
        loop {
            let ready = self.ready.notified();
            let deadline = {
                let mut q = lock(&self.queue);
                if q.ending.as_ref().is_some_and(|(_, drain)| !drain) {
                    return Outgoing::End(q.ending.take().and_then(|(frame, _)| frame));
                }
                if let Some(message) = q.mode.take() {
                    return Outgoing::Message(message);
                }
                if q.catching_up {
                    q.catching_up = false;
                    return Outgoing::Message(message(&GatewayFrame::CatchingUp));
                }
                if let Some(message) = q.controls.pop_front() {
                    self.control_space.notify_one();
                    return Outgoing::Message(message);
                }
                if let Some(message) = q.status.take() {
                    return Outgoing::Message(message);
                }
                let deadline = q.since.map(|since| since + OUTPUT_BATCH_INTERVAL);
                if q.bytes > 0
                    && (q.bytes >= OUTPUT_BATCH_BYTES
                        || q.ending.is_some()
                        || deadline.is_some_and(|d| d <= Instant::now()))
                {
                    let count = q.bytes.min(OUTPUT_BATCH_BYTES);
                    let mut batch = BytesMut::with_capacity(count);
                    while batch.len() < count {
                        let Some(mut bytes) = q.data.pop_front() else {
                            break;
                        };
                        let size = bytes.len().min(count - batch.len());
                        batch.extend_from_slice(&bytes.split_to(size));
                        if !bytes.is_empty() {
                            q.data.push_front(bytes);
                        }
                    }
                    q.bytes -= batch.len();
                    if q.bytes == 0 {
                        q.since = None;
                    }
                    self.space.notify_one();
                    return Outgoing::Message(Message::Binary(batch.freeze()));
                }
                if q.bytes == 0 && q.ending.is_some() {
                    return Outgoing::End(q.ending.take().and_then(|(frame, _)| frame));
                }
                deadline
            };
            tokio::select! {
                ()=ready=>{},
                ()=async {if let Some(deadline)=deadline {tokio::time::sleep_until(deadline).await;}else{std::future::pending::<()>().await;}}=>{}
            }
        }
    }
}
pub(crate) fn message(frame: &GatewayFrame) -> Message {
    // GatewayFrame contains only infallibly serializable strings, integers and enums.
    Message::Text(serde_json::to_string(frame).unwrap_or_default().into())
}

/// What the socket sends next. A ping that is due goes before output that waits: a program that
/// prints without end must not stop the pings, by whose answers a proxy or a server in between
/// knows that the browser is still there.
pub(crate) async fn next_or_ping(outbox: &Outbox, ping: &mut Interval) -> Outgoing {
    tokio::select! {biased;
        _ = ping.tick() => Outgoing::Message(Message::Ping(Bytes::new())),
        outgoing = outbox.next() => outgoing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test(start_paused = true)]
    async fn a_due_ping_goes_before_output_that_waits() {
        let outbox = Outbox::default();
        let every = Duration::from_secs(30);
        let mut ping = tokio::time::interval_at(Instant::now() + every, every);
        assert!(outbox.push(Bytes::from(vec![b'x'; 4 * OUTPUT_BATCH_BYTES])));
        assert!(matches!(
            next_or_ping(&outbox, &mut ping).await,
            Outgoing::Message(Message::Binary(_))
        ));
        tokio::time::advance(every).await;
        assert!(matches!(
            next_or_ping(&outbox, &mut ping).await,
            Outgoing::Message(Message::Ping(_))
        ));
        assert!(matches!(
            next_or_ping(&outbox, &mut ping).await,
            Outgoing::Message(Message::Binary(_))
        ));
    }
}
