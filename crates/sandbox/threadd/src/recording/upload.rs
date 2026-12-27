//! Spool replay. A stream's End is transport completion; only RecordingAck is durable storage.

use std::time::Duration;
use std::{
    collections::BTreeMap,
    ops::Bound::{Excluded, Unbounded},
};

use tokio::sync::{broadcast, watch};
use wrapt_tunnel_api::proto::RecordingAck;

use super::{RecorderHandle, SpoolChunk};
use crate::{Error, TunnelHandle, cancelled};

const RETRY_DELAY: Duration = Duration::from_millis(250);
const ACK_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) async fn run(
    handle: RecorderHandle,
    tunnel: TunnelHandle,
    mut stop: watch::Receiver<bool>,
) {
    let mut acks = tunnel.subscribe_recording_acks();
    let mut previous = String::new();
    loop {
        if *stop.borrow() {
            return;
        }
        while let Ok(ack) = acks.try_recv() {
            acknowledge(&handle, &ack).await;
        }
        // One head chunk per recording preserves header/sequence ordering. Advancing the
        // cursor even after a timeout or transient failure gives every other recording
        // a turn, without dropping unacknowledged evidence or changing retry backoff.
        let mut recordings = BTreeMap::new();
        for chunk in handle.pending().await {
            recordings
                .entry(chunk.meta.recording_id.clone())
                .or_insert(chunk);
        }
        let chunk = recordings
            .range((Excluded(previous.clone()), Unbounded))
            .next()
            .or_else(|| recordings.first_key_value())
            .map(|(_, chunk)| chunk.clone());
        if let Some(chunk) = chunk.filter(|_| tunnel.is_connected()) {
            previous.clone_from(&chunk.meta.recording_id);
            attempt(&handle, &tunnel, chunk, &mut acks, &mut stop).await;
        }
        tokio::select! {
            () = cancelled(&mut stop) => return,
            () = tokio::time::sleep(RETRY_DELAY) => {},
            () = handle.changed.notified() => {},
            Ok(ack) = acks.recv() => acknowledge(&handle, &ack).await,
        }
    }
}

async fn attempt(
    handle: &RecorderHandle,
    tunnel: &TunnelHandle,
    chunk: SpoolChunk,
    acks: &mut broadcast::Receiver<RecordingAck>,
    stop: &mut watch::Receiver<bool>,
) {
    let transfer = send(tunnel, &chunk);
    tokio::pin!(transfer);
    let deadline = tokio::time::sleep(ACK_TIMEOUT);
    tokio::pin!(deadline);
    let mut ended = false;
    loop {
        tokio::select! {
            () = cancelled(stop) => return,
            () = &mut deadline => return,
            result = &mut transfer, if !ended => {
                match result {
                    Ok(()) => ended = true,
                    Err(error) => { tracing::debug!(%error, "recording upload will retry"); return; }
                }
            }
            ack = acks.recv() => match ack {
                Ok(ack) => {
                    acknowledge(handle, &ack).await;
                    if ack.recording_id == chunk.meta.recording_id && ack.seq == chunk.meta.seq { return; }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => return,
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    }
}

async fn acknowledge(handle: &RecorderHandle, ack: &RecordingAck) {
    if let Err(error) = handle.engine.lock().await.acknowledge(ack) {
        tracing::error!(%error, "cannot apply recording acknowledgement to spool");
    }
    handle.changed.notify_waiters();
}

async fn send(tunnel: &TunnelHandle, chunk: &SpoolChunk) -> Result<(), Error> {
    let bytes = tokio::fs::read(&chunk.path).await?;
    let mut stream = tunnel.open_recording(chunk.meta.clone()).await?;
    for bytes in bytes.chunks(32 * 1024) {
        stream.write(bytes.to_vec()).await?;
    }
    stream.finish(0).await
}
