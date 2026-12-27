//! Packaged playback end to end through the composed app (CC3 G2): a fake Google serves a Meet
//! recording, `meetings.fetch_recording` stores it, `meetings.package_recording` packages it
//! through Files with the scripted `FakeToolchain` (no ffmpeg anywhere), `GET
//! /api/v1/meetings/{key}/media` returns the manifest, and the grant URLs are served by the
//! app's media origin until they expire, are revoked or are tampered with. Needs
//! `WRAPT_TEST_DATABASE_URL`. Nothing leaves the machine and the media bytes are generated.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_lines,
    dead_code
)]

use crate::support;

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use sqlx::Row;
use support::integrations::{Api, Session, master_key, session};
use support::spec::Spec;
use support::{
    MAYA, TOM, TestApp, body_text, config, grant_platform_roles, http_app, load_fixture_people,
    send,
};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_files::FilesConfig;
use wrapt_files::media::fake::FakeToolchain;
use wrapt_files::store::memory::MemoryStore;
use wrapt_integrations_google::fake::{FakeGoogle, Fixtures as GoogleFixtures, MeetRecordingSeed};
use wrapt_integrations_zoom::fake::{FakeZoom, Fixtures as ZoomFixtures};
use wrapt_jobs::{Generation, JobDraft};
use wrapt_testkit::TestDb;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const CONNECT: &str = "/api/v1/integrations/connections:connect";
const REDIRECT: &str = "http://localhost:5173/api/v1/integrations/oauth/callback";
const MEET_CODE: &str = "kqw-hdmf-pzr";
const MEET_EVENT: &str = "evt-recorded-meet";
const ZOOM_EVENT: &str = "evt-recorded-zoom";
const ZOOM_NUMBER: i64 = 81_000_000_001;
const MEET_SCOPE: &str = "https://www.googleapis.com/auth/meetings.space.readonly";
const DRIVE_SCOPE: &str = "https://www.googleapis.com/auth/drive.meet.readonly";

struct World {
    api: Api,
    google: FakeGoogle,
    zoom: FakeZoom,
    files: Arc<MemoryStore>,
}

fn settings(google: &FakeGoogle, zoom: &FakeZoom) -> Vec<(String, String)> {
    let pair = |k: &str, v: String| (k.to_owned(), v);
    vec![
        pair("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", master_key()),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__CLIENT_ID",
            google.client_id().to_owned(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__CLIENT_SECRET",
            google.client_secret().to_owned(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__API_BASE_URL",
            google.api_base_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__MEET_BASE_URL",
            google.base_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__DRIVE_BASE_URL",
            google.base_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__AUTH_URL",
            google.auth_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__TOKEN_URL",
            google.token_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__REVOKE_URL",
            google.revoke_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__USERINFO_URL",
            google.userinfo_url().to_string(),
        ),
        pair("WRAPT__INTEGRATIONS__ZOOM__ACCOUNT_ID", zoom.account_id()),
        pair("WRAPT__INTEGRATIONS__ZOOM__CLIENT_ID", zoom.client_id()),
        pair(
            "WRAPT__INTEGRATIONS__ZOOM__CLIENT_SECRET",
            zoom.client_secret(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__ZOOM__BASE_URL",
            zoom.base_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__ZOOM__OAUTH_URL",
            zoom.oauth_url().to_string(),
        ),
        pair("WRAPT__INTEGRATIONS__ZOOM__BACKFILL_DAYS", "30".to_owned()),
    ]
}

/// A calendar event of Maya's: the conference link `link`, the Meet details when it is a Meet.
fn event(id: &str, start: &str, end: &str, link: &str, meet: bool) -> Value {
    let mut e = json!({
        "kind": "calendar#event", "etag": format!("\"{id}-1\""), "id": id, "status": "confirmed",
        "created": "2026-10-20T08:00:00Z", "updated": "2026-10-20T08:00:00Z",
        "summary": "Fictional recorded sync",
        "organizer": {"email": "maya@wrapt.example", "displayName": "Maya Example", "self": true},
        "creator": {"email": "maya@wrapt.example", "self": true},
        "iCalUID": format!("{id}@google.example"), "sequence": 0,
        "start": {"dateTime": start, "timeZone": "UTC"},
        "end": {"dateTime": end, "timeZone": "UTC"},
        "eventType": "default",
        "attendees": [
            {"email": "maya@wrapt.example", "responseStatus": "accepted", "self": true, "organizer": true},
            {"email": "tom@wrapt.example", "responseStatus": "accepted"},
            {"email": "pat@northwind.example", "responseStatus": "accepted"}
        ],
        "transparency": "opaque"
    });
    if meet {
        e["hangoutLink"] = json!(link);
        e["conferenceData"] = json!({
            "conferenceId": MEET_CODE,
            "conferenceSolution": {"key": {"type": "hangoutsMeet"}, "name": "Google Meet"},
            "entryPoints": [{"entryPointType": "video", "uri": link, "meetingCode": MEET_CODE}]
        });
    } else {
        e["location"] = json!(link);
    }
    e
}

async fn world() -> World {
    let google = FakeGoogle::start(GoogleFixtures::calendar()).await;
    let zoom = FakeZoom::start(ZoomFixtures::load_default()).await;
    let s = settings(&google, &zoom);
    let pairs: Vec<(&str, &str)> = s.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();

    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, &pairs);
    let clock = wrapt_testkit::manual_clock();
    clock.set(zoom.now());
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let files = Arc::new(MemoryStore::new());
    let app = Box::pin(build_with(
        cfg,
        ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(&test).await),
            clock: Some(dyn_clock),
            files: Some((files.clone(), FilesConfig::new("hns-test"))),
            media_toolchain: Some(FakeToolchain::new()),
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    let t = TestApp { test, app, clock };
    load_fixture_people(&t).await;
    let cx = Ctx::system("meetings.recordings.test", t.clock.clone());
    t.app
        .jobs
        .sync(&t.app.platform.db, &cx, Generation(1))
        .await
        .unwrap();
    t.app
        .platform
        .graph
        .sync_registry(&t.app.platform.db, &cx)
        .await
        .unwrap();
    let http = http_app(&t);
    let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    let maya = session(&t, &http, MAYA).await;
    let tom = session(&t, &http, TOM).await;
    let api = Api {
        t,
        app: http,
        spec,
        maya,
        tom,
    };
    google.set_now(api.t.clock.now());

    // A Meet and a Zoom meeting, an hour or so after the Zoom fixture's standup, and the
    // recordings the providers hold for them.
    google.add_event(event(
        MEET_EVENT,
        "2026-10-27T11:00:00Z",
        "2026-10-27T11:30:00Z",
        &format!("https://meet.google.com/{MEET_CODE}"),
        true,
    ));
    google.add_event(event(
        ZOOM_EVENT,
        "2026-10-27T09:00:00Z",
        "2026-10-27T09:30:00Z",
        &format!("https://wrapt.zoom.us/j/{ZOOM_NUMBER}"),
        false,
    ));
    let mut seed = MeetRecordingSeed::new(
        "cr-e2e",
        "rec-e2e",
        "2026-10-27T11:00:30Z",
        "2026-10-27T11:29:30Z",
    );
    seed.meeting_code = Some(MEET_CODE.to_owned());
    seed.size = 30_000;
    google.add_meet_recording(seed);
    World {
        api,
        google,
        zoom,
        files,
    }
}

async fn navigate(api: &Api, who: &Session, uri: &str) -> (u16, Option<String>) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header(header::COOKIE, &who.cookie)
        .body(Body::empty())
        .unwrap();
    let res = send(&api.app, req, None).await;
    let status = res.status().as_u16();
    let location = res
        .headers()
        .get(header::LOCATION)
        .map(|v| v.to_str().unwrap().to_owned());
    let _ = body_text(res).await;
    (status, location)
}

/// A member connects Google end to end against the fake; the connection's id.
async fn connect_google(api: &Api, who: &Session) -> String {
    let started = api
        .check(
            Some(who),
            "POST",
            CONNECT,
            CONNECT,
            Some(&json!({"provider": "google", "scope_kind": "user"})),
            202,
        )
        .await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let res = client
        .get(started["authorize_url"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    let to = res
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let url = url::Url::parse(&to).unwrap();
    assert!(to.starts_with(REDIRECT), "{to}");
    let callback = format!("{}?{}", url.path(), url.query().unwrap_or_default());
    let (status, location) = navigate(api, who, &callback).await;
    assert_eq!(status, 303);
    let q: BTreeMap<String, String> =
        url::Url::parse(&format!("http://app.example{}", location.unwrap()))
            .unwrap()
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
    assert_eq!(q["oauth"], "connected");
    q["connection"].clone()
}

/// Jobs, events, jobs, events until a whole round does no work (the clock does not move).
async fn settle(api: &Api) {
    for _ in 0..40 {
        let jobs = drain_until_idle(&api.t.app.jobs, api.t.test.db(), DrainOptions::new())
            .await
            .unwrap();
        let events = wrapt_testkit::events::drain(&api.t.app.platform.events, api.t.test.db())
            .await
            .unwrap();
        let handled: u64 = events.handled.values().map(|n| u64::from(*n)).sum();
        if jobs.completed + jobs.retried + jobs.snoozed + jobs.discarded == 0 && handled == 0 {
            return;
        }
    }
}

/// Queues one run of a Meetings job.
async fn run_job(api: &Api, kind: &str) {
    let cx = Ctx::system("meetings.recordings.test", api.t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(&api.t.app.platform.db, wrapt_meetings::SCHEMA, &cx)
        .await
        .unwrap();
    api.t
        .app
        .jobs
        .enqueue(&mut tx, JobDraft::new(kind, &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    settle(api).await;
}

async fn meeting_of(api: &Api, key: &str) -> (uuid::Uuid, String) {
    let row = sqlx::query(
        "SELECT id, number FROM meetings.meeting WHERE conference_key = $1 AND merged_into IS NULL",
    )
    .bind(key)
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    (row.get("id"), format!("M-{}", row.get::<i64, _>("number")))
}

async fn get(api: &Api, uri: &str) -> (u16, String) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    let res = send(&api.app, req, None).await;
    (res.status().as_u16(), body_text(res).await)
}

/// Maya connects Google, the sweep places the recording, and everything settles: the Meet
/// recording is stored and packaged. Returns the meeting key.
async fn packaged_meet(w: &World) -> (uuid::Uuid, String) {
    let api = &w.api;
    let svc = &api.t.app.platform.integrations;
    svc.ensure_configured(&svc.system_cx()).await.unwrap();
    connect_google(api, &api.maya).await;
    settle(api).await;
    run_job(api, wrapt_meetings::RECORDINGS_SWEEP_KIND).await;
    run_job(api, wrapt_meetings::RECORDINGS_SWEEP_KIND).await;
    let (id, key) = meeting_of(api, &format!("meet:{MEET_CODE}")).await;
    let state: String = sqlx::query_scalar(
        "SELECT package_state FROM meetings.recording WHERE meeting_id = $1 AND status = 'stored'",
    )
    .bind(id)
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(state, "ready");
    (id, key)
}

#[tokio::test]
async fn a_stored_recording_is_packaged_and_played_through_grants() {
    let w = world().await;
    let api = &w.api;
    let (id, key) = packaged_meet(&w).await;

    // The bundle is a second object under the same owner, beside the raw original.
    let bundles: Vec<String> = sqlx::query_scalar(
        "SELECT key FROM files.object WHERE status = 'ready' AND key LIKE $1 ORDER BY key",
    )
    .bind(format!("meetings/meeting/{id}/media/v1/%"))
    .fetch_all(api.t.test.admin())
    .await
    .unwrap();
    assert!(!bundles.is_empty(), "the packaged bundle is stored");

    // The manifest, validated against the OpenAPI document.
    let manifest_uri = format!("/api/v1/meetings/{key}/media");
    let manifest = api
        .check(
            Some(&api.maya),
            "GET",
            "/api/v1/meetings/{key}/media",
            &manifest_uri,
            None,
            200,
        )
        .await;
    assert_eq!(manifest["ref"], key.as_str());
    assert_eq!(manifest["status"]["video"], "ready");
    let part = &manifest["parts"][0];
    assert_eq!(part["offset_ms"], 0);
    let hls = part["hls"].as_str().unwrap().to_owned();
    assert!(
        hls.starts_with("/api/v1/media/g/") && hls.ends_with("/master.m3u8"),
        "{hls}"
    );

    // The master playlist answers through the grant, with no cookie.
    let (status, playlist) = get(api, &hls).await;
    assert_eq!(status, 200, "{playlist}");
    assert!(playlist.starts_with("#EXTM3U"), "{playlist}");

    // The captions and the timeline answer for the owner too.
    let captions = part["captions"][0]["url"].as_str().unwrap().to_owned();
    let req = Request::builder()
        .method("GET")
        .uri(&captions)
        .header(header::COOKIE, &api.maya.cookie)
        .body(Body::empty())
        .unwrap();
    let res = send(&api.app, req, None).await;
    assert_eq!(res.status().as_u16(), 200);
    assert!(
        res.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/vtt")
    );
    assert!(body_text(res).await.starts_with("WEBVTT"));
    api.check(
        Some(&api.maya),
        "GET",
        "/api/v1/meetings/{key}/media/timeline.json",
        &format!("/api/v1/meetings/{key}/media/timeline.json"),
        None,
        200,
    )
    .await;

    // A person who cannot see the meeting gets 404, and nobody without a session gets in.
    let (status, _, _) = api
        .call_with(
            Some(&api.tom),
            "GET",
            "/api/v1/meetings/M-999/media",
            None,
            &[],
        )
        .await;
    assert_eq!(status, 404);
    let (status, _, _) = api.call_with(None, "GET", &manifest_uri, None, &[]).await;
    assert_eq!(status, 401);

    // A tampered token, and a token of another prefix asked for a path outside its own, are
    // refused.
    let token_end = hls.trim_end_matches("/master.m3u8");
    let mut tampered = token_end.to_owned();
    let last = tampered.pop().unwrap();
    tampered.push(if last == 'a' { 'b' } else { 'a' });
    let (status, _) = get(api, &format!("{tampered}/master.m3u8")).await;
    assert_eq!(status, 403);
    let (status, _) = get(api, &format!("{token_end}/../../x/master.m3u8")).await;
    assert!(matches!(status, 400 | 403 | 404), "{status}");

    // After four hours the grant has expired.
    api.t
        .clock
        .advance(jiff::SignedDuration::from_hours(4) + jiff::SignedDuration::from_mins(1));
    let (status, _) = get(api, &hls).await;
    assert_eq!(status, 403, "expired");
}

#[tokio::test]
async fn making_the_meeting_private_ends_the_grants_already_issued() {
    let w = world().await;
    let api = &w.api;
    let (_, key) = packaged_meet(&w).await;
    let manifest = api
        .call_with(
            Some(&api.maya),
            "GET",
            &format!("/api/v1/meetings/{key}/media"),
            None,
            &[],
        )
        .await
        .1;
    let hls = manifest["parts"][0]["hls"].as_str().unwrap().to_owned();
    let (status, _) = get(api, &hls).await;
    assert_eq!(status, 200);

    let (status, body, _) = api
        .call_with(
            Some(&api.maya),
            "PATCH",
            &format!("/api/v1/meetings/{key}"),
            Some(&json!({"visibility": "private"})),
            &[],
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let (status, _) = get(api, &hls).await;
    assert_eq!(status, 403, "the earlier URL stopped working at once");
}
