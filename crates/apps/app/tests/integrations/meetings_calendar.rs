//! Meetings and the calendar through the composed app (CC2a G6): SV3b's per-person Google
//! connector against its fake, CC1's Granola fake, the Meetings consumers, jobs and Inbox
//! prompt. Needs `WRAPT_TEST_DATABASE_URL`. Neither Google nor Granola is contacted.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::collections::BTreeMap;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use sqlx::Row;
use support::integrations::{Api, Session, borrowed, master_key};
use support::{TOM, body_text, send};
use wrapt_core::time::Clock as _;
use wrapt_integrations_google::fake::{FakeGoogle, Fixtures as GoogleFixtures};
use wrapt_integrations_granola::fake::{FakeGranola, Fixtures as GranolaFixtures, ids};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const CONNECT: &str = "/api/v1/integrations/connections:connect";
const REDIRECT: &str = "http://localhost:5173/api/v1/integrations/oauth/callback";
const EVENT: &str = "evt_weekly_sync_20261012";

fn settings(granola: &FakeGranola, google: &FakeGoogle) -> Vec<(String, String)> {
    let pair = |k: &str, v: String| (k.to_owned(), v);
    vec![
        pair("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", master_key()),
        pair(
            "WRAPT__INTEGRATIONS__GRANOLA__BASE_URL",
            granola.base_url().to_string(),
        ),
        pair("WRAPT__INTEGRATIONS__GRANOLA__API_KEY", granola.api_key()),
        pair(
            "WRAPT__INTEGRATIONS__GRANOLA__FOLDER_ID",
            ids::WRAPT_FOLDER.to_owned(),
        ),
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
    ]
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

/// A member connects Google end to end against the fake.
async fn connect_google(api: &Api, who: &Session) {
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
}

/// Jobs, events, jobs, events: the connectors' syncs, the Meetings consumers and the jobs they
/// enqueue, until quiet.
async fn settle(api: &Api) {
    // Until a whole round does no work (at most 20 rounds): a fixed round count was not enough
    // under load, when one round's jobs and events had not yet produced the next round's.
    for _ in 0..20 {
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

/// The weekly sync of the Granola fixtures as Google shows it on Maya's calendar.
fn google_weekly_sync() -> Value {
    json!({
        "kind": "calendar#event", "etag": "\"weekly-1\"", "id": EVENT, "status": "confirmed",
        "created": "2026-10-01T08:00:00Z", "updated": "2026-10-10T08:00:00Z",
        "summary": "Weekly sync",
        "organizer": {"email": "maya@wrapt.example", "displayName": "Maya Example", "self": true},
        "creator": {"email": "maya@wrapt.example", "self": true},
        "iCalUID": "weekly-sync@google.example", "sequence": 0,
        "start": {"dateTime": "2026-10-12T09:00:00Z", "timeZone": "UTC"},
        "end": {"dateTime": "2026-10-12T09:30:00Z", "timeZone": "UTC"},
        "eventType": "default",
        "attendees": [
            {"email": "maya@wrapt.example", "responseStatus": "accepted", "self": true, "organizer": true},
            {"email": "tom@wrapt.example", "responseStatus": "accepted"},
            {"email": "ben@wrapt.example", "responseStatus": "accepted"},
            {"email": "cho@wrapt.example", "responseStatus": "needsAction"}
        ],
        "hangoutLink": "https://meet.google.com/wkl-ysyn-cxx",
        "conferenceData": {"conferenceId": "wkl-ysyn-cxx",
            "conferenceSolution": {"key": {"type": "hangoutsMeet"}, "name": "Google Meet"},
            "entryPoints": [{"entryPointType": "video", "uri": "https://meet.google.com/wkl-ysyn-cxx",
                             "meetingCode": "wkl-ysyn-cxx"}]},
        "transparency": "opaque"
    })
}

struct World {
    api: Api,
    granola: FakeGranola,
    google: FakeGoogle,
}

async fn world() -> World {
    let granola = FakeGranola::start(GranolaFixtures::load_default()).await;
    let google = FakeGoogle::start(GoogleFixtures::calendar()).await;
    let s = settings(&granola, &google);
    let api = Api::new(&borrowed(&s)).await;
    google.set_now(api.t.clock.now());
    google.add_event(google_weekly_sync());
    World {
        api,
        granola,
        google,
    }
}

async fn meeting_of_event(api: &Api) -> Option<sqlx::postgres::PgRow> {
    sqlx::query("SELECT * FROM meetings.meeting WHERE source_event_id = $1 AND merged_into IS NULL")
        .bind(EVENT)
        .fetch_optional(api.t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_calendar_event_makes_a_meeting_and_a_granola_note_joins_it() {
    let w = world().await;
    let api = &w.api;
    connect_google(api, &api.maya).await;
    settle(api).await;

    // One event, one meeting from the calendar: Meet conference, the organiser's title, people.
    let m = meeting_of_event(api)
        .await
        .expect("the calendar event made a meeting");
    let id: uuid::Uuid = m.get("id");
    assert_eq!(m.get::<String, _>("created_from"), "calendar");
    assert_eq!(m.get::<String, _>("platform"), "meet");
    assert_eq!(
        m.get::<Option<String>, _>("conference_key").as_deref(),
        Some("meet:wkl-ysyn-cxx")
    );
    assert_eq!(m.get::<String, _>("title"), "Weekly sync");
    assert_eq!(
        m.get::<String, _>("status"),
        "awaiting_notes",
        "it is over by the clock"
    );
    let people: i64 =
        sqlx::query_scalar("SELECT count(*) FROM meetings.participant WHERE meeting_id = $1")
            .bind(id)
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(people, 4);
    let none: i64 =
        sqlx::query_scalar("SELECT count(*) FROM meetings.capture WHERE meeting_id = $1")
            .bind(id)
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(none, 0);
    // The join URL is not kept anywhere in Meetings' tables or events.
    let leaked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.outbox WHERE type LIKE 'meetings.%' AND payload::text LIKE '%meet.google.com%'",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(leaked, 0);

    // Granola's note of the same event joins it: still one meeting, now with a capture.
    let svc = &api.t.app.platform.integrations;
    svc.ensure_configured(&svc.system_cx()).await.unwrap();
    settle(api).await;
    let m = meeting_of_event(api).await.unwrap();
    assert_eq!(
        m.get::<uuid::Uuid, _>("id"),
        id,
        "the note joined the calendar's meeting"
    );
    assert_eq!(m.get::<String, _>("created_from"), "calendar");
    assert_eq!(m.get::<String, _>("status"), "imported");
    let capture: String =
        sqlx::query_scalar("SELECT provider_ref FROM meetings.capture WHERE meeting_id = $1")
            .bind(id)
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(capture, ids::WEEKLY_1);
    let all: i64 =
        sqlx::query_scalar("SELECT count(*) FROM meetings.meeting WHERE source_event_id = $1")
            .bind(EVENT)
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(all, 1);
    // Calendar-first: the event was cached, so the note was classified at once and processed.
    assert_ne!(
        m.get::<String, _>("insights_state"),
        "awaiting_classification"
    );
    let _ = &w.granola;
    let _ = &w.google;
}

#[tokio::test]
async fn the_connect_prompt_reaches_an_unconnected_invitee_and_ends_when_they_connect() {
    let w = world().await;
    let api = &w.api;
    connect_google(api, &api.maya).await;
    settle(api).await;
    let svc = &api.t.app.platform.integrations;
    svc.ensure_configured(&svc.system_cx()).await.unwrap();
    settle(api).await;

    let items = |state: &'static str| {
        let admin = api.t.test.admin().clone();
        async move {
            sqlx::query_as::<_, (uuid::Uuid, String)>(
                "SELECT recipient_id, state FROM shell.inbox_item \
                 WHERE type_id = 'meetings.connect_calendar' AND state = $1",
            )
            .bind(state)
            .fetch_all(&admin)
            .await
            .unwrap()
        }
    };
    let open = items("open").await;
    // Tom is invited and imported with the meeting but has no Google connection; Maya has one.
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0].0, TOM.as_uuid());

    connect_google(api, &api.tom).await;
    settle(api).await;
    assert!(
        items("open").await.is_empty(),
        "the item ends when Tom connects"
    );
    let resolved: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM shell.inbox_item WHERE type_id = 'meetings.connect_calendar' AND state <> 'open'",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(resolved, 1);
}
