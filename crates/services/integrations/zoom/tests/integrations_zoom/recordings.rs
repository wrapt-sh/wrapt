//! `ZoomRecordings` (CC1b D7) against the fake Zoom and its CDN.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use futures_util::StreamExt as _;
use support::{DEMO, PROCESSING, Rig, STD_0, STD_1, ts};
use wrapt_core::principal::PrincipalKind;
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::domain::ZoomRecordings as _;
use wrapt_integrations_api::zoom::ZoomRecordingRead;
use wrapt_integrations_zoom::fake::{FileSeed, RecordingSeed, generated_media};

async fn collect(
    stream: wrapt_integrations_api::ByteStream,
) -> (Vec<u8>, usize, Option<std::io::Error>) {
    let mut stream = stream;
    let mut bytes = Vec::new();
    let mut chunks = 0;
    while let Some(next) = stream.next().await {
        match next {
            Ok(chunk) => {
                chunks += 1;
                bytes.extend_from_slice(&chunk);
            }
            Err(error) => return (bytes, chunks, Some(error)),
        }
    }
    (bytes, chunks, None)
}

#[tokio::test]
async fn recording_reads_the_instance_without_topic_or_host() {
    let rig = Rig::new().await;
    let cx = rig.system_cx();
    let ZoomRecordingRead::Found(meta) = rig.connector.recording(&cx, STD_1).await.unwrap() else {
        panic!("found");
    };
    assert_eq!(meta.meeting_uuid, STD_1);
    assert_eq!(meta.meeting_id, 81_000_000_001);
    assert_eq!(meta.start_time, ts("2026-10-27T09:00:00Z"));
    assert_eq!(meta.duration_min, 30);
    assert_eq!(meta.files.len(), 3);
    let video = meta.files.iter().find(|f| f.file_type == "MP4").unwrap();
    assert_eq!(video.id, "f-std-1-video");
    assert_eq!(video.status, "completed");
    assert_eq!(video.file_size, 65536);
    assert_eq!(
        video.recording_type.as_deref(),
        Some("shared_screen_with_speaker_view")
    );
    assert_eq!(video.recording_end, Some(ts("2026-10-27T09:29:50Z")));
    let debug = format!("{meta:?}");
    for word in rig
        .fake
        .topics()
        .iter()
        .chain(rig.fake.personal_strings().iter())
    {
        assert!(!debug.contains(word.as_str()), "{word}");
    }
    assert_eq!(
        rig.connector.recording(&cx, "no-such-uuid").await.unwrap(),
        ZoomRecordingRead::NotFound
    );
    let processing = rig.connector.recording(&cx, PROCESSING).await.unwrap();
    let ZoomRecordingRead::Found(processing) = processing else {
        panic!("found");
    };
    assert!(processing.files.iter().any(|f| f.status == "processing"));
}

#[tokio::test]
async fn recording_double_encodes_uuid() {
    let rig = Rig::new().await;
    let cx = rig.system_cx();
    // Starts with `/` and contains `//`: encoded twice.
    assert!(matches!(
        rig.connector.recording(&cx, STD_0).await.unwrap(),
        ZoomRecordingRead::Found(_)
    ));
    // A `/` in the middle: encoded once.
    let start = ts("2026-10-25T08:00:00Z");
    rig.fake.add_recording(RecordingSeed {
        host_id: "u-ada".to_owned(),
        topic: "Fictional Slash".to_owned(),
        meeting_id: 87_000_000_007,
        uuid: "mid/slash==".to_owned(),
        start,
        duration_min: 5,
        files: vec![FileSeed::mp4("f-mid", "completed", start, start)],
    });
    assert!(matches!(
        rig.connector.recording(&cx, "mid/slash==").await.unwrap(),
        ZoomRecordingRead::Found(_)
    ));
    // A plain UUID: as it is.
    assert!(matches!(
        rig.connector.recording(&cx, STD_1).await.unwrap(),
        ZoomRecordingRead::Found(_)
    ));
    let paths: Vec<String> = rig
        .fake
        .requests_to("/v2/meetings/")
        .into_iter()
        .map(|r| r.path)
        .collect();
    assert_eq!(
        paths,
        [
            "/v2/meetings/%252Fstd-20261020%252F%252FBBB%253D%253D/recordings",
            "/v2/meetings/mid%2Fslash==/recordings",
            "/v2/meetings/std-20261027-AAA==/recordings",
        ]
    );
}

#[tokio::test]
async fn download_streams_and_follows_redirect_without_leaking_authorization() {
    let rig = Rig::new().await;
    let cx = rig.system_cx();
    let stream = rig
        .connector
        .download(&cx, STD_1, "f-std-1-video")
        .await
        .unwrap();
    let (bytes, chunks, error) = collect(stream).await;
    assert!(error.is_none());
    assert_eq!(bytes, generated_media(65536));
    assert!(
        chunks > 1,
        "the body arrives in pieces, not as one buffer: {chunks}"
    );

    // The API saw the bearer token on the download route; the CDN, on another port, saw none.
    let api = rig.fake.requests_to("/rec/download/");
    assert_eq!(api.len(), 1);
    assert_eq!(api[0].bearer.as_deref(), Some("fake-zoom-token-1"));
    let cdn = rig.fake.cdn_requests();
    assert_eq!(cdn.len(), 1);
    assert!(cdn[0].path.starts_with("/media/f-std-1-video"));
    assert!(
        !cdn[0].authorization,
        "the token must not follow a redirect to another host"
    );
    // The fresh download URL was read from the recording first.
    assert!(!rig.fake.requests_to("/v2/meetings/").is_empty());
}

#[tokio::test]
async fn download_mid_stream_failure_is_an_error() {
    let rig = Rig::new().await;
    let cx = rig.system_cx();
    rig.fake.fail_download_mid_stream();
    let stream = rig
        .connector
        .download(&cx, STD_1, "f-std-1-video")
        .await
        .unwrap();
    let (bytes, chunks, error) = collect(stream).await;
    assert!((1..8).contains(&chunks), "{chunks}");
    assert!(bytes.len() < 65536);
    assert!(
        error.is_some(),
        "the broken body is an error, not a short file"
    );
}

#[tokio::test]
async fn download_refuses_redirects_to_plain_http_hosts_and_unfinished_files() {
    let rig = Rig::new().await;
    let cx = rig.system_cx();
    rig.fake
        .set_download_redirect(Some("http://download.example/media/x".to_owned()));
    let error = rig
        .connector
        .download(&cx, STD_1, "f-std-1-video")
        .await
        .err()
        .expect("refused");
    assert_eq!(
        error,
        IntegrationsError::ProviderRejected("redirect_refused".to_owned())
    );
    assert!(rig.fake.cdn_requests().is_empty());
    rig.fake.set_download_redirect(None);

    // A file Zoom is still processing is not available yet; an unknown file or recording is gone.
    let error = rig
        .connector
        .download(&cx, PROCESSING, "f-pro-1-video")
        .await
        .err()
        .expect("not ready");
    assert_eq!(error, IntegrationsError::ProviderUnavailable);
    assert_eq!(
        rig.connector
            .download(&cx, STD_1, "no-such-file")
            .await
            .err()
            .expect("gone"),
        IntegrationsError::NotFound
    );
    assert_eq!(
        rig.connector
            .download(&cx, "no-such-uuid", "f")
            .await
            .err()
            .expect("gone"),
        IntegrationsError::NotFound
    );
}

#[tokio::test]
async fn download_remints_once_after_a_401() {
    let rig = Rig::new().await;
    let cx = rig.system_cx();
    let first = rig.connector.recording(&cx, DEMO).await.unwrap();
    assert!(matches!(first, ZoomRecordingRead::Found(_)));
    rig.fake.expire_tokens();
    let stream = rig
        .connector
        .download(&cx, DEMO, "f-dem-1-part1")
        .await
        .unwrap();
    let (bytes, _, error) = collect(stream).await;
    assert!(error.is_none());
    assert_eq!(bytes.len(), 40960);
    assert_eq!(rig.fake.tokens_minted(), 2);
}

#[tokio::test]
async fn meeting_in_account_maps_200_404_and_errors() {
    let rig = Rig::new().await;
    let cx = rig.system_cx();
    assert_eq!(
        rig.connector
            .meeting_in_account(&cx, 81_000_000_001)
            .await
            .unwrap(),
        Some(true)
    );
    assert_eq!(
        rig.connector
            .meeting_in_account(&cx, 99_999_999_999)
            .await
            .unwrap(),
        Some(false),
        "404 with code 3001"
    );
    rig.fake.fail_next(503);
    assert_eq!(
        rig.connector
            .meeting_in_account(&cx, 81_000_000_001)
            .await
            .unwrap(),
        None
    );
    rig.fake.fail_next(400);
    assert_eq!(
        rig.connector
            .meeting_in_account(&cx, 81_000_000_001)
            .await
            .unwrap(),
        None,
        "another refusal says nothing about ownership"
    );
    rig.fake.rate_limit_next(1);
    assert_eq!(
        rig.connector
            .meeting_in_account(&cx, 81_000_000_001)
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn only_system_callers_read_and_a_missing_connection_is_unavailable() {
    let rig = Rig::new().await;
    for kind in [PrincipalKind::Session, PrincipalKind::Agent] {
        let cx = rig.cx_of(kind);
        assert_eq!(
            rig.connector.recording(&cx, STD_1).await.unwrap_err(),
            IntegrationsError::Forbidden
        );
        assert!(matches!(
            rig.connector.download(&cx, STD_1, "f").await,
            Err(IntegrationsError::Forbidden)
        ));
        assert_eq!(
            rig.connector.meeting_in_account(&cx, 1).await.unwrap_err(),
            IntegrationsError::Forbidden
        );
    }
    let service = rig.cx_of(PrincipalKind::ServiceAccount);
    assert!(matches!(
        rig.connector.recording(&service, STD_1).await.unwrap(),
        ZoomRecordingRead::Found(_)
    ));
    *rig.host.conn.lock().unwrap() = None;
    assert_eq!(
        rig.connector
            .recording(&rig.system_cx(), STD_1)
            .await
            .unwrap_err(),
        IntegrationsError::ProviderUnavailable
    );
}

#[tokio::test]
async fn a_refused_app_is_provider_rejected_and_rate_limits_are_unavailable() {
    let rig = Rig::new().await;
    let cx = rig.system_cx();
    rig.fake.rate_limit_next(3);
    assert_eq!(
        rig.connector.recording(&cx, STD_1).await.unwrap_err(),
        IntegrationsError::ProviderUnavailable
    );
    rig.fake.revoke_app();
    rig.fake.expire_tokens();
    let error = rig.connector.recording(&cx, STD_1).await.unwrap_err();
    assert!(
        matches!(error, IntegrationsError::ProviderRejected(_)),
        "{error:?}"
    );
}
