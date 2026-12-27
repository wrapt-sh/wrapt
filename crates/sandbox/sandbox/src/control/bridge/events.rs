use super::{
    operations::{Requests, completed},
    runtime::Output,
};
use crate::control::{core_client::CoreError, worker::backoff};
use serde_json::json;
use std::time::Duration;
use tokio::{
    sync::mpsc,
    time::{Instant, sleep, timeout_at},
};
use wrapt_threads_api::internal::{EventBatch, NewEvent};

pub(super) struct Queued {
    pub generation: u64,
    pub at: Instant,
    pub event: NewEvent,
}

pub(super) async fn run(requests: Requests, mut events: mpsc::UnboundedReceiver<Queued>) {
    let mut pending = None;
    loop {
        let first = match pending.take() {
            Some(event) => event,
            None => {
                let Some(event) = events.recv().await else {
                    return;
                };
                event
            }
        };
        let generation = first.generation;
        let deadline = first.at + Duration::from_millis(50);
        let mut batch = EventBatch {
            epoch: requests.core.epoch(),
            generation,
            events: vec![first.event],
        };
        let mut bytes = serde_json::to_vec(&batch).map_or(usize::MAX, |v| v.len());
        while batch.events.len() < 100 {
            let next = match events.try_recv() {
                Ok(next) => next,
                Err(mpsc::error::TryRecvError::Disconnected) => break,
                Err(mpsc::error::TryRecvError::Empty) => {
                    let Ok(Some(next)) = timeout_at(deadline, events.recv()).await else {
                        break;
                    };
                    next
                }
            };
            let next_bytes = serde_json::to_vec(&next.event).map_or(usize::MAX, |v| v.len());
            let combined = bytes.saturating_add(next_bytes).saturating_add(1);
            if next.generation != generation || next.at > deadline || combined > 1024 * 1024 {
                pending = Some(next);
                break;
            }
            bytes = combined;
            batch.events.push(next.event);
        }
        // threadd advances its outbox cursor on send, and resends on reconnect.
        // Keep transient ingest failures in this session until durable delivery.
        let mut failures = 0_u32;
        let result = loop {
            match requests.core.events(&requests.sandbox, &batch).await {
                Err(error) if error.retryable() && error != CoreError::ScrubPending => {
                    failures = failures.saturating_add(1);
                    sleep(backoff(failures)).await;
                }
                result => break result,
            }
        };
        if completed(&result) {
            let ids = batch.events.iter().map(|e| e.event_id).collect::<Vec<_>>();
            requests
                .push(Output::Message(json!({"t":"delivered","event_ids":ids})))
                .await;
        } else if matches!(
            result,
            Err(CoreError::StaleGeneration | CoreError::StaleEpoch)
        ) {
            requests.stale(generation).await;
        }
    }
}
