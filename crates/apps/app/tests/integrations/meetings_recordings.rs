//! Native Meet and Zoom recordings end to end through the composed app (CC1b G5): a fake
//! Google (calendar, Meet and Drive) and a fake Zoom on loopback, a memory object store and the
//! manual clock. Calendar events make the meetings, the recording streams find the videos, the
//! `meetings.recording_ingest` consumer places them and `meetings.fetch_recording` stores them
//! in the media bucket; consent evidence, the REST fields, the outbox event and the Google
//! reconnect prompt follow. Needs `WRAPT_TEST_DATABASE_URL`. Neither Google nor Zoom is
//! contacted, and the media bytes are generated.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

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
use wrapt_core::time::{Clock, Timestamp};
use wrapt_files::FilesConfig;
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

async fn stored_files(api: &Api, meeting: uuid::Uuid) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT bucket, key FROM files.object \
         WHERE status = 'ready' AND key LIKE $1 ORDER BY key",
    )
    .bind(format!("meetings/meeting/{meeting}/raw/%"))
    .fetch_all(api.t.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn meet_and_zoom_recordings_are_stored_announced_and_documented() {
    let w = world().await;
    let api = &w.api;
    // Zoom is configured from the server configuration at startup.
    let svc = &api.t.app.platform.integrations;
    svc.ensure_configured(&svc.system_cx()).await.unwrap();
    let maya_connection = connect_google(api, &api.maya).await;
    settle(api).await;
    // A recording that was found before its calendar meeting existed is placed by the sweep.
    run_job(api, wrapt_meetings::RECORDINGS_SWEEP_KIND).await;
    run_job(api, wrapt_meetings::RECORDINGS_SWEEP_KIND).await;

    for (conference, source) in [
        (format!("meet:{MEET_CODE}"), "meet_native"),
        (format!("zoom:{ZOOM_NUMBER}"), "zoom_cloud"),
    ] {
        let (id, key) = meeting_of(api, &conference).await;
        let rec = sqlx::query(
            "SELECT id, status, generation, file_id, size_bytes FROM meetings.recording \
             WHERE meeting_id = $1",
        )
        .bind(id)
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
        assert_eq!(rec.get::<String, _>("status"), "stored", "{conference}");
        assert_eq!(rec.get::<i64, _>("generation"), 1);
        assert!(rec.get::<Option<i64>, _>("size_bytes").unwrap() > 0);
        let recording_id: uuid::Uuid = rec.get("id");

        // A ready object in the media bucket, under the meeting's owner prefix.
        let files = stored_files(api, id).await;
        assert_eq!(files.len(), 1, "{conference}: {files:?}");
        let (bucket, object_key) = &files[0];
        assert_eq!(bucket, "hns-test-media");
        let prefix = format!("meetings/meeting/{id}/raw/{recording_id}-g1/");
        assert!(object_key.starts_with(&prefix), "{object_key}");
        assert!(object_key.ends_with("/source.mp4"), "{object_key}");

        // REST: the meeting shows the video, never its bytes or a link to them.
        let detail = api
            .check(
                Some(&api.maya),
                "GET",
                "/api/v1/meetings/{key}",
                &format!("/api/v1/meetings/{key}"),
                None,
                200,
            )
            .await;
        assert_eq!(detail["has_recording"], true, "{conference}");
        let recordings = detail["recordings"].as_array().unwrap();
        assert_eq!(recordings.len(), 1);
        assert_eq!(recordings[0]["status"], "stored");

        // The event announces it, with the meeting's key and no title for a restricted ACL.
        let announced: Vec<Value> = sqlx::query_scalar(
            "SELECT payload FROM events.outbox WHERE type = 'meetings.meeting.recorded' \
             AND payload->>'recording_id' = $1",
        )
        .bind(recording_id.to_string())
        .fetch_all(api.t.test.admin())
        .await
        .unwrap();
        assert_eq!(announced.len(), 1, "{conference}");
        assert_eq!(announced[0]["meeting"], key.as_str());

        // Consent evidence: one notice per known participant, by email.
        let consents: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT subject_ref, purpose, state FROM privacy.consent \
             WHERE source = $1 AND evidence->>'recording_id' = $2 ORDER BY subject_ref",
        )
        .bind(source)
        .bind(recording_id.to_string())
        .fetch_all(api.t.test.admin())
        .await
        .unwrap();
        let people: Vec<&str> = consents.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(
            people,
            [
                "maya@wrapt.example",
                "pat@northwind.example",
                "tom@wrapt.example"
            ],
            "{conference}"
        );
        assert!(
            consents
                .iter()
                .all(|c| c.1 == "meeting_recording" && c.2 == "notice_given")
        );
        let done: Option<Timestamp> =
            sqlx::query_scalar("SELECT consent_recorded_at FROM meetings.recording WHERE id = $1")
                .bind(recording_id)
                .fetch_one(api.t.test.admin())
                .await
                .unwrap();
        assert!(done.is_some(), "{conference}");
    }
    // The sweep run twice did not duplicate a thing.
    let all: i64 = sqlx::query_scalar("SELECT count(*) FROM privacy.consent")
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(all, 6);

    // Maya's connection holds the new scopes: no prompt for her. Tom connects without them
    // (he unticks the permissions), keeps a working calendar, and is asked once to reconnect.
    w.google.deny_meet_scopes();
    let tom_connection = connect_google(api, &api.tom).await;
    settle(api).await;
    let scopes = |id: String| {
        let admin = api.t.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT unnest(granted_scopes) FROM integrations.connection WHERE id = $1",
            )
            .bind(id.parse::<uuid::Uuid>().unwrap())
            .fetch_all(&admin)
            .await
            .unwrap()
        }
    };
    let maya_scopes = scopes(maya_connection).await;
    assert!(
        maya_scopes.iter().any(|s| s == MEET_SCOPE) && maya_scopes.iter().any(|s| s == DRIVE_SCOPE)
    );
    let tom_scopes = scopes(tom_connection).await;
    assert!(
        tom_scopes
            .iter()
            .all(|s| s != MEET_SCOPE && s != DRIVE_SCOPE)
    );

    run_job(api, wrapt_meetings::RECONNECT_GOOGLE_KIND).await;
    run_job(api, wrapt_meetings::RECONNECT_GOOGLE_KIND).await;
    let items: Vec<(uuid::Uuid, String, String)> = sqlx::query_as(
        "SELECT recipient_id, state, title FROM shell.inbox_item \
         WHERE type_id = 'meetings.reconnect_google'",
    )
    .fetch_all(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].0, TOM.as_uuid());
    assert_eq!(items[0].1, "open");
    assert_eq!(
        items[0].2,
        "Reconnect Google to attach your Meet recordings"
    );
    let _ = (&w.zoom, &w.files);
}
