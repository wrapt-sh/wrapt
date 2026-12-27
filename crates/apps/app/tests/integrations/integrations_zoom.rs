//! The Zoom connector through the composed app and the fake Zoom API on loopback (CC1b G3,
//! ADR-0015, D7): startup ensure of the configured organization connection, the recordings
//! stream and its event, `ZoomRecordings` and the catalog. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;

use futures_util::StreamExt as _;
use serde_json::Value;
use sqlx::Row;
use support::integrations::{Api, borrowed, master_key};
use support::{TOM, session_cx};
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_core::time::Clock;
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::zoom::ZoomRecordingRead;
use wrapt_integrations_zoom::fake::{FakeZoom, Fixtures, generated_media};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const SYNCED: &str = "integrations.zoom_recording.synced";
const CATALOG: &str = "/api/v1/integrations/catalog";
const STD_1: &str = "std-20261027-AAA==";
const STD_0: &str = "/std-20261020//BBB==";
const DEMO: &str = "dem-20261026-CCC==";

fn settings(fake: &FakeZoom, key: &str) -> Vec<(String, String)> {
    let pair = |k: &str, v: &str| (k.to_owned(), v.to_owned());
    vec![
        pair("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", key),
        pair("WRAPT__INTEGRATIONS__ZOOM__ACCOUNT_ID", &fake.account_id()),
        pair("WRAPT__INTEGRATIONS__ZOOM__CLIENT_ID", &fake.client_id()),
        pair(
            "WRAPT__INTEGRATIONS__ZOOM__CLIENT_SECRET",
            &fake.client_secret(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__ZOOM__BASE_URL",
            fake.base_url().as_str(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__ZOOM__OAUTH_URL",
            fake.oauth_url().as_str(),
        ),
        pair("WRAPT__INTEGRATIONS__ZOOM__BACKFILL_DAYS", "30"),
    ]
}

/// The app on the fake's time, with the startup ensure run (it enqueues the backfill).
async fn configured(fake: &FakeZoom) -> Api {
    let api = Api::new(&borrowed(&settings(fake, &master_key()))).await;
    api.t.clock.set(fake.now());
    ensure(api).await
}

async fn ensure(api: Api) -> Api {
    let svc = &api.t.app.platform.integrations;
    svc.ensure_configured(&svc.system_cx()).await.unwrap();
    api
}

async fn drain(api: &Api) {
    drain_until_idle(
        &api.t.app.jobs,
        api.t.test.db(),
        DrainOptions::new().with_clock(api.t.clock.clone()),
    )
    .await
    .unwrap();
}

async fn status(api: &Api) -> String {
    sqlx::query_scalar("SELECT status FROM integrations.connection WHERE provider = 'zoom'")
        .fetch_one(api.t.test.admin())
        .await
        .unwrap()
}

/// `(meeting_uuid, payload, acl)` of the synced events, oldest first.
async fn synced(api: &Api) -> Vec<(String, Value, Value)> {
    sqlx::query("SELECT payload, acl FROM events.outbox WHERE type = $1 ORDER BY id")
        .bind(SYNCED)
        .fetch_all(api.t.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| {
            let payload: Value = r.get("payload");
            (
                payload["meeting_uuid"].as_str().unwrap().to_owned(),
                payload,
                r.get("acl"),
            )
        })
        .collect()
}

#[tokio::test]
async fn configured_zoom_connection_syncs_recordings_and_emits_events() {
    let fake = FakeZoom::start(Fixtures::load_default()).await;
    let api = Box::pin(configured(&fake)).await;
    assert_eq!(status(&api).await, "active");
    let row = sqlx::query(
        "SELECT external_account_id, scope_kind FROM integrations.connection WHERE provider = 'zoom'",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        row.get::<String, _>("external_account_id"),
        fake.account_id()
    );
    assert_eq!(row.get::<String, _>("scope_kind"), "org");
    // The client secret is a server secret: no stored credential holds it.
    let credentials: Vec<String> = sqlx::query_scalar(
        "SELECT kind FROM integrations.credential WHERE connection_id = (SELECT id FROM integrations.connection WHERE provider = 'zoom')",
    )
    .fetch_all(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(credentials, ["app_installation"]);

    drain(&api).await;
    let events = synced(&api).await;
    let uuids: BTreeSet<String> = events.iter().map(|(u, ..)| u.clone()).collect();
    assert_eq!(
        uuids,
        BTreeSet::from([STD_1.to_owned(), STD_0.to_owned(), DEMO.to_owned()])
    );
    assert_eq!(events.len(), uuids.len(), "one event per instance");
    let secrets_and_people = {
        let mut v = fake.topics();
        v.extend(fake.personal_strings());
        v.push(fake.client_secret());
        v
    };
    for (_, payload, acl) in &events {
        assert_eq!(acl["visibility"], "org", "{acl}");
        let mut fields: Vec<&str> = payload
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        fields.sort_unstable();
        assert_eq!(
            fields,
            [
                "connection_id",
                "files",
                "meeting_id",
                "meeting_uuid",
                "start_time"
            ]
        );
        let text = payload.to_string();
        for word in &secrets_and_people {
            assert!(!text.contains(word.as_str()), "{word} in {text}");
        }
    }
}

#[tokio::test]
async fn zoom_recordings_reads_and_streams_files_as_system() {
    let fake = FakeZoom::start(Fixtures::load_default()).await;
    let api = Box::pin(configured(&fake)).await;
    let recordings = api.t.app.platform.zoom_recordings();
    let system = Ctx::system("test", api.t.clock.clone());

    let ZoomRecordingRead::Found(meta) = recordings.recording(&system, STD_0).await.unwrap() else {
        panic!("found");
    };
    assert_eq!(meta.meeting_id, 81_000_000_001);
    assert_eq!(
        recordings.recording(&system, "no-such-uuid").await.unwrap(),
        ZoomRecordingRead::NotFound
    );
    assert_eq!(
        recordings
            .meeting_in_account(&system, 82_000_000_002)
            .await
            .unwrap(),
        Some(true)
    );

    let mut stream = recordings
        .download(&system, STD_1, "f-std-1-video")
        .await
        .unwrap();
    let mut bytes = Vec::new();
    let mut chunks = 0;
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk.unwrap());
        chunks += 1;
    }
    assert_eq!(bytes, generated_media(65536));
    assert!(chunks > 1, "streamed in pieces");
    assert!(
        fake.cdn_requests().iter().all(|r| !r.authorization),
        "the token never reaches the CDN"
    );

    // A member is not the system.
    let member = session_cx(&api.t, TOM, Role::Member, 0);
    assert!(matches!(
        recordings.recording(&member, STD_1).await,
        Err(IntegrationsError::Forbidden)
    ));
}

#[tokio::test]
async fn refused_app_credentials_move_the_connection_to_needs_reauth() {
    let fake = FakeZoom::start(Fixtures::load_default()).await;
    let api = Box::pin(configured(&fake)).await;
    drain(&api).await;
    assert_eq!(status(&api).await, "active");

    // Zoom stops accepting the app and the stored token: the next poll re-mints and is refused.
    fake.revoke_app();
    fake.expire_tokens();
    let later = jiff::SignedDuration::from_secs(16 * 60);
    api.t.clock.advance(later);
    fake.set_now(Clock::now(&*api.t.clock));
    api.t.app.platform.integrations.run_poll().await.unwrap();
    drain(&api).await;
    assert_eq!(status(&api).await, "needs_reauth");
}

#[tokio::test]
async fn zoom_recordings_not_configured_without_the_app() {
    let api = Api::new(&[]).await;
    let system = Ctx::system("test", api.t.clock.clone());
    let recordings = api.t.app.platform.zoom_recordings();
    assert_eq!(
        recordings.recording(&system, STD_1).await.unwrap(),
        ZoomRecordingRead::NotConfigured
    );
    assert!(matches!(
        recordings.download(&system, STD_1, "f").await,
        Err(IntegrationsError::ProviderUnavailable)
    ));
    assert_eq!(
        recordings.meeting_in_account(&system, 1).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn catalog_lists_zoom() {
    let fake = FakeZoom::start(Fixtures::load_default()).await;
    // On the app's own clock: the signed-in sessions stay valid for the HTTP calls.
    let api = Box::pin(ensure(
        Api::new(&borrowed(&settings(&fake, &master_key()))).await,
    ))
    .await;
    let catalog = api
        .check(Some(&api.maya), "GET", CATALOG, CATALOG, None, 200)
        .await;
    let entry = catalog
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "zoom")
        .unwrap_or_else(|| panic!("no zoom in {catalog}"));
    assert_eq!(entry["name"], "Zoom");
    assert_eq!(entry["configured"], true);
    assert_eq!(entry["streams"], serde_json::json!(["zoom_recording"]));
    assert_eq!(entry["auth_mode"], "app_installation");

    // Without the app's credentials Zoom is listed but not configured, and nothing is declared.
    let key = master_key();
    let bare = Api::new(&[("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", key.as_str())]).await;
    let catalog = bare
        .check(Some(&bare.maya), "GET", CATALOG, CATALOG, None, 200)
        .await;
    let entry = catalog
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "zoom")
        .unwrap();
    assert_eq!(entry["configured"], false);
    let svc = &bare.t.app.platform.integrations;
    let report = svc.ensure_configured(&svc.system_cx()).await.unwrap();
    assert!(report.connected.is_empty());
}
