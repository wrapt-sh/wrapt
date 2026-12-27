//! `GoogleMeetRecordings`: Drive file metadata and the streamed download (CC1b D6).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::sync::Arc;

use async_trait::async_trait;
use futures_util::StreamExt as _;
use serde_json::Value;
use support::*;
use wrapt_core::Ctx;
use wrapt_integrations_api::domain::GoogleMeetRecordings;
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_integrations_api::error::IntegrationsError;
use wrapt_integrations_api::meet::{DriveFileMeta, DriveFileRead};
use wrapt_integrations_api::sdk::{ConnCtx, ConnSelector, ConnectionInfo, Host};
use wrapt_integrations_google::fake::{MeetRecordingSeed, generated_media};

struct FakeHost {
    ctx: ConnCtx,
}

#[async_trait]
impl Host for FakeHost {
    async fn conn_ctx(
        &self,
        _cx: &Ctx,
        _provider: &str,
        selector: ConnSelector,
    ) -> Result<Option<ConnCtx>, IntegrationsError> {
        Ok(match selector {
            ConnSelector::Id(id) if id == self.ctx.connection.id => Some(self.ctx.clone()),
            _ => None,
        })
    }

    async fn active_connections(
        &self,
        _cx: &Ctx,
        _provider: &str,
    ) -> Result<Vec<ConnectionInfo>, IntegrationsError> {
        Ok(vec![self.ctx.connection.clone()])
    }

    async fn update_metadata(
        &self,
        _cx: &Ctx,
        _id: ConnectionId,
        _metadata: Value,
    ) -> Result<(), IntegrationsError> {
        Ok(())
    }
}

async fn setup() -> (World, Arc<dyn GoogleMeetRecordings>) {
    let w = World::meet().await;
    let cx = w.conn_ctx_at("2026-11-02T09:00:00Z");
    w.connector.bind_host(Arc::new(FakeHost { ctx: cx }));
    let drive = w.connector.meet_recordings();
    (w, drive)
}

fn seed(w: &World, record: &str, recording: &str, size: usize) {
    let mut s = MeetRecordingSeed::new(
        record,
        recording,
        "2026-11-01T10:00:00Z",
        "2026-11-01T10:30:00Z",
    );
    s.size = size;
    w.fake.add_meet_recording(s);
}

#[tokio::test]
async fn drive_file_maps_404_403_and_metadata() {
    let (w, drive) = setup().await;
    seed(&w, "cr-1", "rec-1", 4096);
    let found = drive
        .drive_file(&w.ctx(), w.conn_id, "file-rec-1")
        .await
        .unwrap();
    let DriveFileRead::Found(DriveFileMeta {
        size,
        mime_type,
        md5,
        duration_ms,
        trashed,
    }) = found
    else {
        panic!("{found:?}");
    };
    assert_eq!(size, Some(4096));
    assert_eq!(mime_type, "video/mp4");
    assert!(md5.is_some());
    assert_eq!(duration_ms, Some(1_680_000));
    assert!(!trashed);

    let call = w
        .fake
        .requests_to("/drive/v3/files/file-rec-1")
        .pop()
        .unwrap();
    let q = call.query_pairs();
    assert_eq!(q.get("supportsAllDrives").map(String::as_str), Some("true"));
    let fields = q.get("fields").unwrap();
    assert!(
        !fields.contains("name"),
        "the file name is never requested: {fields}"
    );
    assert!(call.authorized);

    assert_eq!(
        drive
            .drive_file(&w.ctx(), w.conn_id, "file-missing")
            .await
            .unwrap(),
        DriveFileRead::NotFound
    );
    w.fake.set_drive_file_forbidden("file-rec-1");
    assert_eq!(
        drive
            .drive_file(&w.ctx(), w.conn_id, "file-rec-1")
            .await
            .unwrap(),
        DriveFileRead::Forbidden
    );
    seed(&w, "cr-2", "rec-2", 100);
    w.fake.set_drive_file_trashed("file-rec-2");
    let DriveFileRead::Found(meta) = drive
        .drive_file(&w.ctx(), w.conn_id, "file-rec-2")
        .await
        .unwrap()
    else {
        panic!()
    };
    assert!(meta.trashed);
    assert!(w.gate.keys().iter().all(|(k, _)| k == "google:drive"));
}

#[tokio::test]
async fn drive_file_is_for_system_callers_and_known_connections() {
    let (w, drive) = setup().await;
    let user = wrapt_core::id::UserId::new();
    let member = Ctx::builder(
        wrapt_core::actor::Actor::User { user_id: user },
        wrapt_core::principal::Principal::new(
            user,
            wrapt_core::principal::Role::Member,
            wrapt_core::principal::PrincipalKind::Session,
        ),
        w.clock.clone(),
    )
    .build()
    .unwrap();
    assert!(matches!(
        drive.drive_file(&member, w.conn_id, "f").await,
        Err(IntegrationsError::Forbidden)
    ));
    assert!(matches!(
        drive.drive_file(&w.ctx(), ConnectionId::new(), "f").await,
        Err(IntegrationsError::NotFound)
    ));
}

#[tokio::test]
async fn drive_download_streams_chunks_without_buffering() {
    let (w, drive) = setup().await;
    seed(&w, "cr-1", "rec-1", 80 * 1024);
    let mut stream = drive
        .download(&w.ctx(), w.conn_id, "file-rec-1")
        .await
        .unwrap();
    let first = stream.next().await.expect("a chunk").unwrap();
    assert!(!first.is_empty());
    let (sent, total) = w.fake.download_progress();
    assert!(
        sent < total,
        "the first chunk arrived while the fake was still writing ({sent} of {total} chunks)"
    );
    let mut all = first.to_vec();
    while let Some(chunk) = stream.next().await {
        all.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(all, generated_media(80 * 1024));
    assert_eq!(&all[4..8], b"ftyp");
    let call = w
        .fake
        .requests_to("/drive/v3/files/file-rec-1")
        .pop()
        .unwrap();
    assert_eq!(
        call.query_pairs().get("alt").map(String::as_str),
        Some("media")
    );
    assert_eq!(
        call.query_pairs()
            .get("supportsAllDrives")
            .map(String::as_str),
        Some("true")
    );
}

#[tokio::test]
async fn drive_download_mid_stream_failure_is_an_error() {
    let (w, drive) = setup().await;
    seed(&w, "cr-1", "rec-1", 80 * 1024);
    w.fake.fail_download_mid_stream();
    let mut stream = drive
        .download(&w.ctx(), w.conn_id, "file-rec-1")
        .await
        .unwrap();
    let mut got = 0_usize;
    let mut error = None;
    while let Some(item) = stream.next().await {
        match item {
            Ok(chunk) => got += chunk.len(),
            Err(e) => {
                error = Some(e);
                break;
            }
        }
    }
    assert!(
        error.is_some(),
        "the broken body surfaces as an io error after {got} bytes"
    );
    assert!(got < 80 * 1024);
    assert!(
        stream.next().await.is_none(),
        "the stream ends after the error"
    );
}

#[tokio::test]
async fn drive_download_retries_once_on_401_and_maps_errors() {
    let (w, drive) = setup().await;
    seed(&w, "cr-1", "rec-1", 2048);
    *w.tokens.current.lock().unwrap() = "ya29.stale".to_owned();
    *w.tokens.after_reject.lock().unwrap() = Some(w.fake.issue_access_token());
    let mut stream = drive
        .download(&w.ctx(), w.conn_id, "file-rec-1")
        .await
        .unwrap();
    let mut n = 0;
    while let Some(c) = stream.next().await {
        n += c.unwrap().len();
    }
    assert_eq!(n, 2048);
    assert_eq!(w.tokens.rejected(), ["ya29.stale".to_owned()]);

    assert!(matches!(
        drive.download(&w.ctx(), w.conn_id, "file-missing").await,
        Err(IntegrationsError::NotFound)
    ));
    w.fake.set_drive_file_forbidden("file-rec-1");
    assert!(matches!(
        drive.download(&w.ctx(), w.conn_id, "file-rec-1").await,
        Err(IntegrationsError::ProviderRejected(code)) if code == "forbidden"
    ));
    w.fake.fail_next(1, 503);
    assert!(matches!(
        drive.download(&w.ctx(), w.conn_id, "file-rec-1").await,
        Err(IntegrationsError::ProviderUnavailable)
    ));
}
