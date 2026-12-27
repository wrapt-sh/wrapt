use super::{ResponseStream, TunnelRegistry, registry::Entry};
use crate::core::CoreError;
use bytes::Bytes;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Status, Streaming};
use uuid::Uuid;
use wrapt_console_api::dto::{RecordingComplete, RecordingRegister, RecordingState};
use wrapt_tunnel_api::proto::{self, Chunk, RecordingMeta, chunk, control_msg};

const MAX_RECORDING_BYTES: usize = 4 * 1024 * 1024;

pub(super) fn serve(
    registry: TunnelRegistry,
    entry: Arc<Entry>,
    metadata: RecordingMeta,
    incoming: Streaming<Chunk>,
) -> ResponseStream<Chunk> {
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(async move {
        let result = tokio::select! {
            ()=entry.stop.cancelled()=>{let _=tx.send(Err(Status::unavailable("tunnel_closed"))).await;return;}
            result=forward(&registry,&entry,&metadata,incoming)=>result,
        };
        let ok = result.is_ok();
        let retry = matches!(
            result,
            Err(CoreError::Unavailable | CoreError::InvalidResponse)
        );
        if !retry && let Err(error) = result {
            tracing::warn!(recording_id = %metadata.recording_id, seq = metadata.seq, reason = %error, "recording rejected permanently");
        }
        let _ = entry.emit(control_msg::Msg::RecordingAck(proto::RecordingAck {
            recording_id: metadata.recording_id,
            seq: metadata.seq,
            ok,
            retry,
        }));
        let _ = tx
            .send(Ok(Chunk {
                msg: Some(chunk::Msg::End(proto::End {
                    code: i32::from(!ok),
                })),
            }))
            .await;
    });
    Box::pin(ReceiverStream::new(rx))
}

async fn forward(
    registry: &TunnelRegistry,
    entry: &Entry,
    metadata: &RecordingMeta,
    mut incoming: Streaming<Chunk>,
) -> Result<(), CoreError> {
    let rejected = CoreError::Other(400);
    if metadata.thread_key != entry.identity.thread_key {
        return Err(rejected);
    }
    let recording_id = Uuid::parse_str(&metadata.recording_id).map_err(|_| rejected)?;
    let started_at =
        jiff::Timestamp::from_millisecond(metadata.started_at_unix_ms).map_err(|_| rejected)?;
    let ended_at =
        jiff::Timestamp::from_millisecond(metadata.ended_at_unix_ms).map_err(|_| rejected)?;
    let mut bytes = Vec::new();
    loop {
        match incoming
            .message()
            .await
            .map_err(|_| CoreError::Unavailable)?
            .and_then(|chunk| chunk.msg)
        {
            Some(chunk::Msg::Data(data)) => {
                if data.len() > MAX_RECORDING_BYTES
                    || bytes.len().saturating_add(data.len()) > MAX_RECORDING_BYTES
                {
                    return Err(rejected);
                }
                bytes.extend_from_slice(&data);
            }
            Some(chunk::Msg::End(proto::End { code: 0 })) => break,
            _ => return Err(rejected),
        }
    }
    let digest = Sha256::digest(&bytes);
    if digest[..] != metadata.sha256[..] {
        return Err(rejected);
    }
    let request = RecordingRegister {
        recording_id,
        thread_key: entry.identity.thread_key.clone(),
        sandbox_id: entry.identity.sandbox_id.clone(),
        machine_id: entry.identity.machine_id.clone(),
        window: metadata.window.clone(),
        pane: metadata.pane.clone(),
        seq: metadata.seq,
        started_at,
        ended_at,
        bytes: bytes.len() as u64,
        sha256: format!("{digest:x}"),
    };
    let response = registry.core().register_recording(&request).await?;
    if response.state == RecordingState::Ready {
        return Ok(());
    }
    let url = response.upload_url.ok_or(CoreError::InvalidResponse)?;
    let staging_key = response.staging_key.ok_or(CoreError::InvalidResponse)?;
    registry.core().upload(&url, Bytes::from(bytes)).await?;
    let completed = registry
        .core()
        .complete_recording(
            recording_id,
            metadata.seq,
            &RecordingComplete { staging_key },
        )
        .await?;
    if completed.state == RecordingState::Ready {
        Ok(())
    } else {
        Err(CoreError::InvalidResponse)
    }
}
