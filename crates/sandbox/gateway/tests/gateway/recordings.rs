#![allow(clippy::unwrap_used)]
use crate::common;

use common::*;
use sha2::{Digest, Sha256};
use tokio_stream::wrappers::ReceiverStream;
use wrapt_tunnel_api::proto::{self, Chunk, StreamKind, chunk, control_msg};

fn meta(bytes: &[u8]) -> proto::RecordingMeta {
    let now = wrapt_gateway::now().as_millisecond();
    proto::RecordingMeta {
        recording_id: uuid::Uuid::now_v7().to_string(),
        thread_key: "TH-1".into(),
        window: "shell".into(),
        pane: "%1".into(),
        seq: 0,
        started_at_unix_ms: now,
        ended_at_unix_ms: now,
        sha256: Sha256::digest(bytes).to_vec(),
        width: 80,
        height: 24,
    }
}

async fn recording(
    peer: &mut Peer,
    metadata: proto::RecordingMeta,
    bytes: &[u8],
) -> (proto::RecordingAck, i32) {
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    tx.send(Chunk {
        msg: Some(chunk::Msg::Open(proto::Open {
            stream_id: (1 << 63) | 1,
            kind: StreamKind::Recording.into(),
            recording: Some(metadata),
        })),
    })
    .await
    .unwrap();
    let mut response = peer
        .client
        .data(ReceiverStream::new(rx))
        .await
        .unwrap()
        .into_inner();
    for part in bytes.chunks(16384) {
        if tx
            .send(Chunk {
                msg: Some(chunk::Msg::Data(part.to_vec())),
            })
            .await
            .is_err()
        {
            break;
        }
    }
    let _ = tx
        .send(Chunk {
            msg: Some(chunk::Msg::End(proto::End { code: 0 })),
        })
        .await;
    let end = tokio::time::timeout(std::time::Duration::from_secs(20), response.message())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let Some(chunk::Msg::End(end)) = end.msg else {
        panic!("End required");
    };
    let control_msg::Msg::RecordingAck(ack) = peer.next().await else {
        panic!("ack required");
    };
    (ack, end.code)
}

#[tokio::test]
async fn ready_recording_is_acknowledged_without_upload() {
    let f = Fixture::new().await;
    let mut peer = f.connect().await;
    let bytes = b"fictional gzipped chunk";
    let metadata = meta(bytes);
    let (ack, code) = recording(&mut peer, metadata.clone(), bytes).await;
    assert!(ack.ok);
    assert!(!ack.retry);
    assert_eq!(code, 0);
    assert_eq!(ack.recording_id, metadata.recording_id);
    assert!(f.core.requests("/upload").is_empty());
    assert!(f.core.requests(":complete").is_empty());
    let r = &f.core.requests("/recordings")[0];
    assert_eq!(r.json["bytes"], bytes.len());
    assert_eq!(r.json["sha256"], format!("{:x}", Sha256::digest(bytes)));
    assert_eq!(r.json["sandbox_id"], "th-1");
    assert_eq!(r.json["machine_id"], "machine-1");
    assert_eq!(r.json["thread_key"], "TH-1");
    f.running.shutdown().await;
}

#[tokio::test]
async fn pending_recording_uploads_exact_bytes_without_bearer_then_completes() {
    let f = Fixture::new().await;
    *f.core.state.pending.lock().unwrap() = true;
    let mut peer = f.connect().await;
    let bytes = vec![19_u8; 40000];
    let (ack, code) = recording(&mut peer, meta(&bytes), &bytes).await;
    assert!(ack.ok);
    assert_eq!(code, 0);
    let uploads = f.core.requests("/upload");
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].method, "PUT");
    assert_eq!(uploads[0].bytes, bytes);
    assert!(!uploads[0].headers.contains_key("authorization"));
    let complete = f.core.requests(":complete");
    assert_eq!(complete.len(), 1);
    assert_eq!(complete[0].json["staging_key"], STAGING_OBJECT);
    let seen = f.core.requests("");
    assert!(
        seen.iter().position(|r| r.path == "/upload").unwrap()
            < seen
                .iter()
                .position(|r| r.path.ends_with(":complete"))
                .unwrap()
    );
    f.running.shutdown().await;
}

#[tokio::test]
async fn recording_unavailable_retries_but_conflict_and_other_4xx_do_not() {
    let f = Fixture::new().await;
    let mut peer = f.connect().await;
    for (status, retry) in [(503, true), (409, false), (403, false)] {
        f.core.status("/api/internal/console/recordings", status);
        let (ack, code) = recording(&mut peer, meta(b"chunk"), b"chunk").await;
        assert!(!ack.ok);
        assert_eq!(ack.retry, retry);
        assert_ne!(code, 0);
    }
    f.running.shutdown().await;
}

#[tokio::test]
async fn digest_mismatch_and_thread_spoof_are_refused_without_core_call() {
    let f = Fixture::new().await;
    let mut peer = f.connect().await;
    let bad = meta(b"original");
    let (ack, code) = recording(&mut peer, bad, b"different").await;
    assert!(!ack.ok);
    assert!(!ack.retry);
    assert_ne!(code, 0);
    let mut spoof = meta(b"chunk");
    spoof.thread_key = "TH-2".into();
    let (ack, code) = recording(&mut peer, spoof, b"chunk").await;
    assert!(!ack.ok);
    assert!(!ack.retry);
    assert_ne!(code, 0);
    assert!(f.core.requests("/recordings").is_empty());
    f.running.shutdown().await;
}

#[tokio::test]
async fn recording_over_four_mib_is_refused_without_core_call() {
    let f = Fixture::new().await;
    let mut peer = f.connect().await;
    let bytes = vec![1; 4 * 1024 * 1024 + 1];
    let (ack, code) = recording(&mut peer, meta(&bytes), &bytes).await;
    assert!(!ack.ok);
    assert!(!ack.retry);
    assert_ne!(code, 0);
    assert!(f.core.requests("/recordings").is_empty());
    f.running.shutdown().await;
}

#[tokio::test]
async fn unregistered_certificate_cannot_upload_recordings() {
    let f = Fixture::new().await;
    let mut client = f.client(&identity()).await;
    let result = client
        .data(tokio_stream::iter([Chunk {
            msg: Some(chunk::Msg::Open(proto::Open {
                stream_id: 1 << 63,
                kind: StreamKind::Recording.into(),
                recording: Some(meta(b"chunk")),
            })),
        }]))
        .await;
    assert!(result.is_err());
    assert!(f.core.requests("/recordings").is_empty());
    f.running.shutdown().await;
}

#[tokio::test]
async fn upload_and_complete_failures_preserve_retry_semantics() {
    let f = Fixture::new().await;
    *f.core.state.pending.lock().unwrap() = true;
    let mut peer = f.connect().await;
    f.core.status("/upload", 503);
    let (ack, code) = recording(&mut peer, meta(b"chunk"), b"chunk").await;
    assert!(!ack.ok);
    assert!(ack.retry);
    assert_ne!(code, 0);
    assert!(f.core.requests(":complete").is_empty());
    f.core.state.overrides.lock().unwrap().remove("/upload");
    let metadata = meta(b"chunk");
    f.core.status(
        &format!(
            "/api/internal/console/recordings/{}/0:complete",
            metadata.recording_id
        ),
        409,
    );
    let (ack, code) = recording(&mut peer, metadata, b"chunk").await;
    assert!(!ack.ok);
    assert!(!ack.retry);
    assert_ne!(code, 0);
    f.running.shutdown().await;
}

#[tokio::test]
async fn recording_network_failure_is_retryable() {
    let f = Fixture::new().await;
    let mut peer = f.connect().await;
    f.core.down();
    let (ack, code) = recording(&mut peer, meta(b"chunk"), b"chunk").await;
    assert!(!ack.ok);
    assert!(ack.retry);
    assert_ne!(code, 0);
    f.running.shutdown().await;
}
