use super::{
    operations::{Requests, retry},
    runtime::Output,
};
use crate::control::core_client::CoreError;
use serde_json::json;
use tokio::sync::mpsc;
use wrapt_threads_api::{ThreadAgent, internal::SessionArchivePart};

const PART_BYTES: usize = 768 * 1024;
const MAX_BASE64: usize = (32 * 1024 * 1024_usize).div_ceil(3) * 4;

/// Each id has one queue. Forward parts in relay order, without assembling content.
pub(super) async fn upload(
    requests: Requests,
    mut parts: mpsc::UnboundedReceiver<SessionArchivePart>,
) {
    let mut failed = false;
    while let Some(part) = parts.recv().await {
        if failed && part.part != 0 {
            continue;
        }
        failed = false;
        let complete = match retry(|| requests.core.archive_part(&requests.sandbox, &part)).await {
            Ok(ack) => ack.complete,
            Err(CoreError::Replayed { .. }) => part.part.checked_add(1) == Some(part.parts),
            Err(_) => {
                failed = true;
                requests
                    .push(Output::Message(
                        json!({"t":"archive_ack","id":part.archive_id,"result":"failed"}),
                    ))
                    .await;
                continue;
            }
        };
        if complete {
            requests
                .push(Output::Message(
                    json!({"t":"archive_ack","id":part.archive_id,"result":"stored"}),
                ))
                .await;
        }
    }
}

pub(super) async fn restore(requests: Requests, agent: ThreadAgent, session_id: String) {
    let response = retry(|| {
        requests
            .core
            .session_archive(&requests.sandbox, &session_id)
    })
    .await;
    let reason = match response {
        Ok(archive)
            if !archive.content_b64.is_empty()
                && archive.content_b64.is_ascii()
                && archive.content_b64.len() <= MAX_BASE64 =>
        {
            let parts = archive.content_b64.len().div_ceil(PART_BYTES);
            for part in 0..parts {
                let start = part * PART_BYTES;
                let end = (start + PART_BYTES).min(archive.content_b64.len());
                requests.push(Output::Message(json!({"t":"restore_session","agent":archive.agent,"session_id":archive.session_id,"path":archive.path,"sha256":archive.sha256,"part":part,"parts":parts,"content_b64":&archive.content_b64[start..end]}))).await;
            }
            return;
        }
        Err(CoreError::NotFound) => "none",
        _ => "failed",
    };
    requests.push(Output::Message(json!({"t":"restore_unavailable","agent":agent,"session_id":session_id,"reason":reason}))).await;
}
