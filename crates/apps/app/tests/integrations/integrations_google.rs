//! The Google per-user calendar connector through the composed app and a fake Google on
//! loopback (SV3b G5, D2, D4, D7, D13, D14): the OAuth start and callback with real sessions,
//! the backfill and incremental syncs into the outbox, the failure and recovery paths, push
//! deliveries and the `GoogleCalendar` read. Needs `WRAPT_TEST_DATABASE_URL`. Google is never
//! contacted: every URL points at the fake.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::collections::BTreeMap;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::integrations::{Api, Session, borrowed, master_key};
use support::realtime::{free_addr, serving_app};
use support::{MAYA, TOM, TestApp, body_text, raw, send};
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::time::Clock as _;
use wrapt_core::time::Timestamp;
use wrapt_integrations::SYNC_KIND;
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_integrations_api::sdk::CredentialKind;
use wrapt_integrations_google::fake::{FakeGoogle, Fixtures, MeetRecordingSeed, generated_media};
use wrapt_jobs::JobDraft;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle, jobs_of_kind};

const CATALOG: &str = "/api/v1/integrations/catalog";
const LIST: &str = "/api/v1/integrations/connections";
const CONNECT: &str = "/api/v1/integrations/connections:connect";
const ITEM_CONNECT: &str = "/api/v1/integrations/connections/{id}:connect";
const ITEM_DISCONNECT: &str = "/api/v1/integrations/connections/{id}:disconnect";
const CALLBACK: &str = "/api/v1/integrations/oauth/callback";
const MEET_SYNCED: &str = "integrations.google_meet_recording.synced";
const SYNCED: &str = "integrations.google_calendar_event.synced";
const RESYNCED: &str = "integrations.google_calendar.resynced";
const CALENDAR_SCOPE: &str = "https://www.googleapis.com/auth/calendar.events.readonly";
const REDIRECT: &str = "http://localhost:5173/api/v1/integrations/oauth/callback";

/// The app with the Google section pointing at a fake Google.
struct World {
    api: Api,
    fake: FakeGoogle,
}

fn google_settings(fake: &FakeGoogle, extra: &[(&str, &str)]) -> Vec<(String, String)> {
    let pair = |k: &str, v: String| (k.to_owned(), v);
    let mut out = vec![
        pair("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", master_key()),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__CLIENT_ID",
            fake.client_id().to_owned(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__CLIENT_SECRET",
            fake.client_secret().to_owned(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__API_BASE_URL",
            fake.api_base_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__MEET_BASE_URL",
            fake.base_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__DRIVE_BASE_URL",
            fake.base_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__AUTH_URL",
            fake.auth_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__TOKEN_URL",
            fake.token_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__REVOKE_URL",
            fake.revoke_url().to_string(),
        ),
        pair(
            "WRAPT__INTEGRATIONS__GOOGLE__USERINFO_URL",
            fake.userinfo_url().to_string(),
        ),
    ];
    out.extend(extra.iter().map(|(k, v)| pair(k, (*v).to_owned())));
    out
}

async fn world_with(extra: &[(&str, &str)]) -> World {
    let fake = FakeGoogle::start(Fixtures::calendar()).await;
    let settings = google_settings(&fake, extra);
    let api = Api::new(&borrowed(&settings)).await;
    // The fake stamps `updated` and channel expirations with its clock: keep it on the app's.
    fake.set_now(api.t.clock.now());
    World { api, fake }
}

async fn world() -> World {
    world_with(&[]).await
}

/// `GET uri` as `who` without following the redirect: the status and the `Location`.
async fn navigate(api: &Api, who: &Session, uri: &str) -> (u16, Option<String>, String) {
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
    (status, location, body_text(res).await)
}

/// Follows the consent URL on the fake (no redirect following): the path and query of the
/// callback it sends the browser to.
async fn consent(authorize_url: &str) -> String {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let res = client.get(authorize_url).send().await.unwrap();
    assert!(res.status().is_redirection(), "{}", res.status());
    let to = res
        .headers()
        .get(header::LOCATION)
        .expect("a Location")
        .to_str()
        .unwrap()
        .to_owned();
    let url = url::Url::parse(&to).unwrap();
    assert_eq!(
        format!("{}://{}{}", url.scheme(), url.authority(), url.path()),
        REDIRECT,
        "the consent returns to the registered redirect URL"
    );
    format!("{}?{}", url.path(), url.query().unwrap_or_default())
}

fn query_of(location: &str) -> BTreeMap<String, String> {
    let url = url::Url::parse(&format!("http://app.example{location}")).unwrap();
    url.query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// Starts a connect (`connection` set: the reconnect of that connection) and returns the
/// callback URL the fake's consent sends the browser to.
async fn start_and_consent(api: &Api, who: &Session, connection: Option<&str>) -> String {
    let started = match connection {
        None => {
            api.check(
                Some(who),
                "POST",
                CONNECT,
                CONNECT,
                Some(&json!({"provider": "google", "scope_kind": "user"})),
                202,
            )
            .await
        }
        Some(id) => {
            api.check(
                Some(who),
                "POST",
                ITEM_CONNECT,
                &format!("{LIST}/{id}:connect"),
                Some(&json!({})),
                202,
            )
            .await
        }
    };
    consent(started["authorize_url"].as_str().expect("authorize_url")).await
}

/// A member connects Google end to end; the connection's id.
async fn connect(w: &World, who: &Session) -> String {
    let callback = start_and_consent(&w.api, who, None).await;
    let (status, location, body) = navigate(&w.api, who, &callback).await;
    assert_eq!(status, 303, "{body}");
    let location = location.unwrap();
    assert!(location.starts_with("/settings/connections?"), "{location}");
    let q = query_of(&location);
    assert_eq!(q["oauth"], "connected", "{location}");
    assert_eq!(q["provider"], "google");
    q["connection"].clone()
}

async fn drain_jobs(t: &TestApp) {
    drain_until_idle(&t.app.jobs, t.test.db(), DrainOptions::new())
        .await
        .unwrap();
}

async fn drain(t: &TestApp) {
    drain_jobs(t).await;
    let report = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db())
        .await
        .unwrap();
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    assert!(report.blocked.is_empty(), "{report:?}");
}

/// Queues a sync of the calendar stream (unique per connection and stream, as the core does).
async fn enqueue_sync(t: &TestApp, id: &str, mode: &str) {
    let svc = &t.app.platform.integrations;
    let cx = svc.system_cx();
    let mut tx = wrapt_db::Tx::begin(svc.db(), wrapt_integrations::SCHEMA, &cx)
        .await
        .unwrap();
    svc.jobs()
        .unwrap()
        .enqueue(
            &mut tx,
            JobDraft::new(
                SYNC_KIND,
                &json!({"connection_id": id, "stream": "google_calendar_event", "mode": mode}),
            )
            .unique_key(&format!("sync:{id}:google_calendar_event")),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn enqueue_stream(t: &TestApp, id: &str, stream: &str, mode: &str) {
    let svc = &t.app.platform.integrations;
    let cx = svc.system_cx();
    let mut tx = wrapt_db::Tx::begin(svc.db(), wrapt_integrations::SCHEMA, &cx)
        .await
        .unwrap();
    svc.jobs()
        .unwrap()
        .enqueue(
            &mut tx,
            JobDraft::new(
                SYNC_KIND,
                &json!({"connection_id": id, "stream": stream, "mode": mode}),
            )
            .unique_key(&format!("sync:{id}:{stream}")),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn status_of(t: &TestApp, id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM integrations.connection WHERE id = $1")
        .bind(id.parse::<uuid::Uuid>().unwrap())
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

async fn payloads(t: &TestApp, event_type: &str) -> Vec<Value> {
    sqlx::query_scalar("SELECT payload FROM events.outbox WHERE type = $1 ORDER BY occurred_at, id")
        .bind(event_type)
        .fetch_all(t.test.admin())
        .await
        .unwrap()
}

/// How many times the outbox carries each event id of `SYNCED`.
async fn synced_counts(t: &TestApp) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for p in payloads(t, SYNCED).await {
        *out.entry(p["event"]["id"].as_str().unwrap().to_owned())
            .or_default() += 1;
    }
    out
}

async fn reauth_items(t: &TestApp, user: UserId) -> Vec<(String, Option<String>)> {
    sqlx::query_as(
        "SELECT state, resolved_reason FROM shell.inbox_item \
         WHERE recipient_id = $1 AND type_id = 'harness.connection_reauth' ORDER BY created_at",
    )
    .bind(user.as_uuid())
    .fetch_all(t.test.admin())
    .await
    .unwrap()
}

/// The newest active refresh token of a connection (compared, never printed).
async fn refresh_token(t: &TestApp, id: &str) -> String {
    use secrecy::ExposeSecret as _;
    let svc = &t.app.platform.integrations;
    let cx = svc.system_cx();
    let mut tx = wrapt_db::Tx::begin(svc.db(), wrapt_integrations::SCHEMA, &cx)
        .await
        .unwrap();
    let secret = svc
        .credentials()
        .newest_active(
            &mut tx,
            ConnectionId::from_uuid(id.parse().unwrap()),
            CredentialKind::OauthRefresh,
            "test",
        )
        .await
        .unwrap()
        .expect("a refresh token");
    tx.rollback().await.unwrap();
    secret.secret.expose_secret().to_owned()
}

#[tokio::test]
async fn connect_google_end_to_end() {
    let w = world().await;
    let (api, t) = (&w.api, &w.api.t);

    // The start: 202 with the consent URL; the authorize request carries PKCE and offline access.
    let started = api
        .check(
            Some(&api.tom),
            "POST",
            CONNECT,
            CONNECT,
            Some(&json!({"provider": "google", "scope_kind": "user"})),
            202,
        )
        .await;
    let authorize = started["authorize_url"].as_str().unwrap().to_owned();
    assert!(started["expires_at"].is_string());
    let callback = consent(&authorize).await;
    let sent = w.fake.authorizations();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].redirect_uri, REDIRECT);
    assert_eq!(sent[0].code_challenge_method, "S256");
    assert_eq!(sent[0].access_type.as_deref(), Some("offline"));
    assert!(sent[0].scope.contains(CALENDAR_SCOPE));

    let (status, location, body) = navigate(api, &api.tom, &callback).await;
    assert_eq!(status, 303, "{body}");
    let location = location.unwrap();
    let q = query_of(&location);
    assert!(location.starts_with("/settings/connections?"), "{location}");
    assert_eq!(q["oauth"], "connected");
    assert_eq!(q["provider"], "google");
    let id = q["connection"].clone();

    // The connection: active, Tom's, named by the account's email, no tokens in the answer.
    let listed = api
        .check(Some(&api.tom), "GET", LIST, LIST, None, 200)
        .await;
    let text = listed.to_string();
    let connection = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id.as_str())
        .expect("the connection is listed");
    assert_eq!(connection["provider"], "google");
    assert_eq!(connection["status"], "active");
    assert_eq!(connection["scope_kind"], "user");
    assert_eq!(connection["owner"]["id"], TOM.to_string());
    assert_eq!(connection["display_name"], w.fake.account_email());
    assert!(
        connection["granted_scopes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s == CALENDAR_SCOPE),
        "{connection}"
    );
    let access_and_refresh = refresh_token(t, &id).await;
    assert!(!text.contains(&access_and_refresh));
    assert!(!text.contains(w.fake.client_secret()));
    // An admin sees every connection (the events stay restricted to the owner, below).
    let seen = api
        .check(Some(&api.maya), "GET", LIST, LIST, None, 200)
        .await;
    assert!(
        seen.as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == id.as_str())
    );

    // The backfill that connecting queued: one event per in-window fixture event, then the marker.
    drain(t).await;
    let counts = synced_counts(t).await;
    for expected in [
        "evt-meet-pipeline",
        "evt-zoom-addon",
        "evt-private-1on1",
        "evt-confidential-board",
        "evt-allday-offsite",
        "evt-big-meeting",
        "evt-weekly-sync",
    ] {
        assert_eq!(counts.get(expected), Some(&1), "{expected}: {counts:?}");
    }
    assert!(
        !counts.contains_key("evt-old-review"),
        "outside the window: {counts:?}"
    );
    assert!(
        counts.values().all(|n| *n == 1),
        "each event once: {counts:?}"
    );
    let resynced = payloads(t, RESYNCED).await;
    assert_eq!(resynced.len(), 1, "{resynced:?}");
    assert_eq!(resynced[0]["connection_id"], id.as_str());
    assert_eq!(
        usize::try_from(resynced[0]["item_count"].as_u64().unwrap()).unwrap(),
        counts.len()
    );
    // The marker comes last in the feed.
    let last: String = sqlx::query_scalar(
        "SELECT type FROM events.outbox WHERE type IN ($1, $2) ORDER BY feed_seq DESC LIMIT 1",
    )
    .bind(SYNCED)
    .bind(RESYNCED)
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(last, RESYNCED);

    // The private and the confidential events are minimised in the stored payload.
    for private in ["evt-private-1on1", "evt-confidential-board"] {
        let stored = payloads(t, SYNCED)
            .await
            .into_iter()
            .find(|p| p["event"]["id"] == private)
            .unwrap();
        let event = &stored["event"];
        assert_eq!(event["minimized"], true, "{private}");
        for member in [
            "summary",
            "description",
            "attendees",
            "location",
            "organizer",
        ] {
            assert!(event.get(member).is_none(), "{private} keeps {member}");
        }
        assert!(event["start"].is_object());
    }
    let open = payloads(t, SYNCED)
        .await
        .into_iter()
        .find(|p| p["event"]["id"] == "evt-meet-pipeline")
        .unwrap();
    assert!(open["event"]["summary"].is_string());
    assert_eq!(open["owner_user_id"], TOM.to_string());
    assert_eq!(open["account_email"], w.fake.account_email());

    // Every event is restricted to the owner.
    let acls: Vec<Value> =
        sqlx::query_scalar("SELECT acl FROM events.outbox WHERE type IN ($1, $2)")
            .bind(SYNCED)
            .bind(RESYNCED)
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    assert!(!acls.is_empty());
    for acl in &acls {
        let text = acl.to_string();
        assert!(text.contains(&TOM.to_string()), "{text}");
        assert!(!text.contains(&MAYA.to_string()), "{text}");
        assert_ne!(acl["visibility"], "org", "{text}");
    }
    // No token reached the outbox.
    let everything: Vec<Value> =
        sqlx::query_scalar("SELECT payload FROM events.outbox WHERE module = 'integrations'")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    assert!(
        !everything
            .iter()
            .any(|p| p.to_string().contains(&access_and_refresh))
    );
}

#[tokio::test]
async fn callback_failures_redirect_with_reasons() {
    let w = world().await;
    let api = &w.api;

    // Another member's session: wrong_user. The state is spent either way.
    let callback = start_and_consent(api, &api.tom, None).await;
    let (status, location, _) = navigate(api, &api.maya, &callback).await;
    assert_eq!(status, 303);
    let q = query_of(&location.unwrap());
    assert_eq!(
        (q["oauth"].as_str(), q["reason"].as_str()),
        ("failed", "wrong_user")
    );
    let (status, location, _) = navigate(api, &api.tom, &callback).await;
    assert_eq!(status, 303);
    assert_eq!(query_of(&location.unwrap())["reason"], "state_invalid");

    // A replayed state after a success.
    let callback = start_and_consent(api, &api.tom, None).await;
    let (_, location, _) = navigate(api, &api.tom, &callback).await;
    assert_eq!(query_of(&location.unwrap())["oauth"], "connected");
    let (status, location, _) = navigate(api, &api.tom, &callback).await;
    assert_eq!(status, 303);
    let location = location.unwrap();
    assert!(location.starts_with("/settings/connections?"), "{location}");
    assert_eq!(query_of(&location)["reason"], "state_invalid");

    // An unknown state.
    let (status, location, _) =
        navigate(api, &api.tom, &format!("{CALLBACK}?state=nope&code=x")).await;
    assert_eq!(status, 303);
    assert_eq!(query_of(&location.unwrap())["reason"], "state_invalid");

    // Consent refused.
    w.fake.deny_consent();
    let callback = start_and_consent(api, &api.tom, None).await;
    let (status, location, _) = navigate(api, &api.tom, &callback).await;
    assert_eq!(status, 303);
    let q = query_of(&location.unwrap());
    assert_eq!(q["oauth"], "failed");
    assert_eq!(q["reason"], "access_denied");
    assert_eq!(q["provider"], "google");

    // The calendar box unticked on Google's granular consent screen.
    let w2 = world().await;
    w2.fake.deny_calendar_scope();
    let callback = start_and_consent(&w2.api, &w2.api.tom, None).await;
    let (status, location, _) = navigate(&w2.api, &w2.api.tom, &callback).await;
    assert_eq!(status, 303);
    assert_eq!(query_of(&location.unwrap())["reason"], "scope_missing");
    let none: i64 = sqlx::query_scalar("SELECT count(*) FROM integrations.connection")
        .fetch_one(w2.api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(none, 0, "no connection without the calendar scope");
    assert_eq!(
        w2.fake.revoked_tokens().len(),
        1,
        "the useless grant is revoked"
    );

    // Without a session the API's 401 applies.
    let req = Request::builder()
        .uri(format!("{CALLBACK}?state=x&code=y"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&api.app, req, None).await.status().as_u16(), 401);
}

/// Google revokes grant-wide, so a reconnect that fails after the code exchange must leave the
/// grant (and the refresh token the existing connection stores) alone.
#[tokio::test]
async fn failed_reconnect_does_not_revoke_the_working_grant() {
    let w = world().await;
    let (api, t) = (&w.api, &w.api.t);
    let id = connect(&w, &api.tom).await;
    drain(t).await;
    let stored = refresh_token(t, &id).await;

    // The reconnect's consent works, then the account lookup fails.
    let callback = start_and_consent(api, &api.tom, Some(&id)).await;
    w.fake.fail_userinfo_next(8, 503);
    let (status, location, body) = navigate(api, &api.tom, &callback).await;
    assert_eq!(status, 303, "{body}");
    let q = query_of(&location.unwrap());
    assert_eq!(q["oauth"], "failed");
    assert!(
        w.fake.revoked_tokens().is_empty(),
        "nothing was revoked at Google: {:?}",
        w.fake.revoked_tokens().len()
    );
    assert_eq!(refresh_token(t, &id).await, stored);

    // The connection still works: a sync that has to refresh succeeds.
    w.fake.expire_access_tokens();
    enqueue_sync(t, &id, "incremental").await;
    drain(t).await;
    assert_eq!(status_of(t, &id).await, "active");
    assert!(reauth_items(t, TOM).await.is_empty());
}

/// A first connect that fails after the exchange still cleans its useless grant up.
#[tokio::test]
async fn failed_first_connect_revokes_the_new_grant() {
    let w = world().await;
    let api = &w.api;
    let callback = start_and_consent(api, &api.tom, None).await;
    w.fake.fail_userinfo_next(8, 503);
    let (status, location, body) = navigate(api, &api.tom, &callback).await;
    assert_eq!(status, 303, "{body}");
    assert_eq!(query_of(&location.unwrap())["oauth"], "failed");
    assert_eq!(w.fake.revoked_tokens().len(), 1, "the new grant is revoked");
}

#[tokio::test]
async fn revoked_grant_needs_reauth_and_inbox_then_reconnect_resolves() {
    let w = world().await;
    let (api, t) = (&w.api, &w.api.t);
    let id = connect(&w, &api.tom).await;
    drain(t).await;
    assert_eq!(status_of(t, &id).await, "active");

    w.fake.revoke_grant();
    w.fake.expire_access_tokens();
    enqueue_sync(t, &id, "incremental").await;
    drain(t).await;
    assert_eq!(status_of(t, &id).await, "needs_reauth");
    let items = reauth_items(t, TOM).await;
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].0, "open");

    // Reconnect through the connection's own :connect, the same row.
    let callback = start_and_consent(api, &api.tom, Some(&id)).await;
    let (status, location, body) = navigate(api, &api.tom, &callback).await;
    assert_eq!(status, 303, "{body}");
    let q = query_of(&location.unwrap());
    assert_eq!(q["oauth"], "connected");
    assert_eq!(q["connection"], id, "the same connection");
    assert_eq!(status_of(t, &id).await, "active");
    drain(t).await;
    let items = reauth_items(t, TOM).await;
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].0, "resolved", "{items:?}");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM integrations.connection")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn calendar_permission_loss_needs_reauth() {
    let w = world().await;
    let (api, t) = (&w.api, &w.api.t);
    let id = connect(&w, &api.tom).await;
    drain(t).await;

    // The refresh and userinfo calls still work; only the calendar answers 403.
    w.fake.revoke_calendar_access();
    enqueue_sync(t, &id, "incremental").await;
    drain(t).await;
    assert_eq!(status_of(t, &id).await, "needs_reauth");
    let items = reauth_items(t, TOM).await;
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].0, "open");

    // The daily re-discovery keeps it there.
    t.app.platform.integrations.run_reconcile().await.unwrap();
    drain(t).await;
    assert_eq!(status_of(t, &id).await, "needs_reauth");
    let items = reauth_items(t, TOM).await;
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].0, "open");
}

fn edit_summary(w: &World, id: &str, summary: &str) {
    w.fake.edit_event(id, |e| e["summary"] = json!(summary));
}

#[tokio::test]
async fn incremental_sync_after_edit_emits_one_event() {
    let w = world().await;
    let t = &w.api.t;
    let id = connect(&w, &w.api.tom).await;
    drain(t).await;
    let before = synced_counts(t).await;
    let total: usize = before.values().sum();

    edit_summary(&w, "evt-zoom-addon", "Renamed at Google");
    enqueue_sync(t, &id, "incremental").await;
    drain(t).await;
    let after = synced_counts(t).await;
    assert_eq!(after.values().sum::<usize>(), total + 1, "{after:?}");
    assert_eq!(after["evt-zoom-addon"], 2);
    let newest = payloads(t, SYNCED)
        .await
        .into_iter()
        .rev()
        .find(|p| p["event"]["id"] == "evt-zoom-addon")
        .unwrap();
    assert_eq!(newest["event"]["summary"], "Renamed at Google");
    assert_eq!(payloads(t, RESYNCED).await.len(), 1, "no new marker");
}

#[tokio::test]
async fn reconcile_or_backfill_absorbed_by_queued_or_running_poll_loses_nothing() {
    let w = world().await;
    let t = &w.api.t;
    let id = connect(&w, &w.api.tom).await;
    drain(t).await;
    let before = synced_counts(t).await;

    // A poll is queued; a change lands at Google; the daily reconcile's enqueue is absorbed by
    // the queued job's unique key.
    enqueue_sync(t, &id, "incremental").await;
    edit_summary(&w, "evt-meet-pipeline", "Changed while the poll was queued");
    t.app.platform.integrations.run_reconcile().await.unwrap();
    let queued = jobs_of_kind(&t.app.jobs, t.test.db(), SYNC_KIND)
        .await
        .unwrap()
        .into_iter()
        .filter(|j| matches!(j.state, wrapt_jobs::JobState::Available))
        .count();
    // One job for each of the connector's two streams (the calendar and Meet recordings);
    // the calendar's was already queued, so the reconcile added no second one for it.
    assert_eq!(queued, 2, "one sync job for each stream");
    drain(t).await;
    let after = synced_counts(t).await;
    assert_eq!(after["evt-meet-pipeline"], before["evt-meet-pipeline"] + 1);
    assert_eq!(
        after.values().sum::<usize>(),
        before.values().sum::<usize>() + 1,
        "the change is emitted once, nothing else"
    );

    // The same for a change made after the reconcile read: the next poll has it.
    edit_summary(&w, "evt-meet-pipeline", "Changed again");
    enqueue_sync(t, &id, "incremental").await;
    drain(t).await;
    assert_eq!(
        synced_counts(t).await["evt-meet-pipeline"],
        before["evt-meet-pipeline"] + 2
    );
}

/// Moves the app's and the fake's clocks on together.
fn advance(w: &World, secs: i64) {
    w.api.t.clock.advance(jiff::SignedDuration::from_secs(secs));
    w.fake.set_now(w.api.t.clock.now());
}

/// The `events.list` calls the fake has seen (watch and stop calls excluded).
fn list_calls(w: &World) -> usize {
    w.fake
        .requests()
        .iter()
        .filter(|r| r.path == "/calendar/v3/calendars/primary/events")
        .count()
}

#[tokio::test]
async fn poll_picks_up_hot_calendar_every_two_minutes() {
    // (a) a cold calendar: the app's clock is far from every fixture event, so the window read
    // leaves no hot window and the stream is polled every ten minutes.
    let w = world().await;
    let t = &w.api.t;
    let _id = connect(&w, &w.api.tom).await;
    drain(t).await;
    let after_first = list_calls(&w);
    assert!(after_first > 0);

    advance(&w, 3 * 60);
    t.app.platform.integrations.run_poll().await.unwrap();
    drain(t).await;
    assert_eq!(
        list_calls(&w),
        after_first,
        "cold: not polled after 3 minutes"
    );

    advance(&w, 7 * 60);
    t.app.platform.integrations.run_poll().await.unwrap();
    drain(t).await;
    let after_ten = list_calls(&w);
    assert!(after_ten > after_first, "cold: polled after 10 minutes");

    // (b) a hot calendar: a call starts in 20 minutes, so the first sync records a window
    // `[start - 30 min, end]` that covers now, and the stream is polled every two minutes.
    let w = world().await;
    let start = w.api.t.clock.now().as_jiff() + jiff::SignedDuration::from_mins(20);
    let end = start + jiff::SignedDuration::from_mins(30);
    w.fake.add_event(json!({
        "kind": "calendar#event",
        "id": "evt-hot-call",
        "status": "confirmed",
        "summary": "Call in twenty minutes",
        "start": {"dateTime": start.to_string(), "timeZone": "UTC"},
        "end": {"dateTime": end.to_string(), "timeZone": "UTC"},
        "iCalUID": "evt-hot-call@google.example",
        "organizer": {"email": "maya@wrapt.example", "self": true},
    }));
    let t = &w.api.t;
    let _id = connect(&w, &w.api.tom).await;
    drain(t).await;
    let after_first = list_calls(&w);

    advance(&w, 60);
    t.app.platform.integrations.run_poll().await.unwrap();
    drain(t).await;
    assert_eq!(
        list_calls(&w),
        after_first,
        "hot: not polled after 1 minute"
    );

    advance(&w, 60);
    t.app.platform.integrations.run_poll().await.unwrap();
    drain(t).await;
    assert!(list_calls(&w) > after_first, "hot: polled after 2 minutes");
}

#[tokio::test]
async fn resync_after_410_emits_marker_after_items() {
    let w = world().await;
    let t = &w.api.t;
    let id = connect(&w, &w.api.tom).await;
    drain(t).await;
    let floor: i64 = sqlx::query_scalar("SELECT coalesce(max(feed_seq), 0) FROM events.outbox")
        .fetch_one(t.test.admin())
        .await
        .unwrap();

    w.fake.expire_sync_tokens();
    enqueue_sync(t, &id, "incremental").await;
    drain(t).await;
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT type, payload FROM events.outbox \
         WHERE feed_seq > $1 AND type IN ($2, $3) ORDER BY feed_seq",
    )
    .bind(floor)
    .bind(SYNCED)
    .bind(RESYNCED)
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    let (marker, items) = rows.split_last().expect("a resync");
    assert_eq!(marker.0, RESYNCED, "the marker is last");
    assert!(!items.is_empty());
    let listing = marker.1["listing_id"].clone();
    assert!(listing.is_string());
    for (kind, payload) in items {
        assert_eq!(kind, SYNCED);
        assert_eq!(payload["listing_id"], listing, "same listing");
    }
    assert_eq!(
        usize::try_from(marker.1["item_count"].as_u64().unwrap()).unwrap(),
        items.len()
    );
}

#[tokio::test]
async fn disconnect_revokes_at_google() {
    let w = world().await;
    let (api, t) = (&w.api, &w.api.t);
    let id = connect(&w, &api.tom).await;
    drain(t).await;
    let refresh = refresh_token(t, &id).await;

    let uri = format!("{LIST}/{id}:disconnect");
    let revoked = api
        .check(
            Some(&api.tom),
            "POST",
            ITEM_DISCONNECT,
            &uri,
            Some(&json!({})),
            200,
        )
        .await;
    assert_eq!(revoked["status"], "revoked");
    assert!(
        w.fake.revoked_tokens().contains(&refresh),
        "the refresh token was revoked at Google"
    );
    assert_eq!(status_of(t, &id).await, "revoked");
}

#[tokio::test]
async fn push_delivery_enqueues_incremental_sync() {
    let (listen, hooks) = (free_addr(), free_addr());
    let (listen_s, hooks_s) = (listen.to_string(), hooks.to_string());
    let w = world_with(&[
        ("WRAPT__SERVER__LISTEN", listen_s.as_str()),
        ("WRAPT__SERVER__HOOKS_LISTEN", hooks_s.as_str()),
        (
            "WRAPT__INTEGRATIONS__GOOGLE__PUSH_BASE_URL",
            "https://hooks.example",
        ),
    ])
    .await;
    let (api, t) = (&w.api, &w.api.t);
    let id = connect(&w, &api.tom).await;
    drain(t).await;
    // The backfill created a channel at Google with the connection's secret as its token.
    let watches = w.fake.watches();
    assert_eq!(watches.len(), 1, "{watches:?}");
    let secret = watches[0]["token"].as_str().unwrap().to_owned();
    let channel = watches[0]["id"].as_str().unwrap().to_owned();
    assert!(
        watches[0]["address"]
            .as_str()
            .unwrap()
            .starts_with("https://hooks.example/v1/google/")
    );
    let listed = api
        .check(Some(&api.maya), "GET", LIST, LIST, None, 200)
        .await;
    let path = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id.as_str())
        .unwrap()["webhook_path"]
        .as_str()
        .expect("a webhook path")
        .to_owned();
    assert!(path.starts_with("/v1/google/"), "{path}");

    let headers = |token: &str, number: &str| -> Vec<(String, String)> {
        vec![
            ("X-Goog-Channel-ID".to_owned(), channel.clone()),
            ("X-Goog-Channel-Token".to_owned(), token.to_owned()),
            ("X-Goog-Resource-State".to_owned(), "exists".to_owned()),
            ("X-Goog-Message-Number".to_owned(), number.to_owned()),
            ("X-Goog-Resource-ID".to_owned(), "resource-1".to_owned()),
        ]
    };
    let mut answers = Vec::new();
    serving_app(
        &t.app,
        listen,
        false,
        Duration::from_millis(50),
        |_| async {
            for (token, number) in [(secret.as_str(), "1"), ("not-the-secret", "2")] {
                let h = headers(token, number);
                let borrowed: Vec<(&str, &str)> =
                    h.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                answers.push(raw(hooks, "POST", &path, &borrowed, "").await);
            }
        },
    )
    .await;
    let statuses: Vec<u16> = answers.iter().map(|a| a.status).collect();
    assert_eq!(statuses, [202, 401], "{answers:?}");
    assert!(!answers[1].body.contains(&secret));

    // Processing the stored delivery queues one incremental sync for the stream.
    let delivery: uuid::Uuid = sqlx::query_scalar(
        "SELECT id FROM integrations.webhook_delivery WHERE provider = 'google'",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    t.app
        .platform
        .integrations
        .process_delivery(delivery, 1, 10)
        .await
        .unwrap();
    let jobs = jobs_of_kind(&t.app.jobs, t.test.db(), SYNC_KIND)
        .await
        .unwrap();
    let pending: Vec<_> = jobs
        .iter()
        .filter(|j| matches!(j.state, wrapt_jobs::JobState::Available))
        .collect();
    assert_eq!(pending.len(), 1, "{jobs:?}");
    assert_eq!(pending[0].args["mode"], "incremental");
    assert_eq!(pending[0].args["stream"], "google_calendar_event");
    assert_eq!(pending[0].args["connection_id"], id.as_str());
}

#[tokio::test]
async fn catalog_lists_google_configured_and_unconfigured() {
    let w = world().await;
    let api = &w.api;
    for who in [&api.maya, &api.tom] {
        let catalog = api
            .check(Some(who), "GET", CATALOG, CATALOG, None, 200)
            .await;
        let google = catalog
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == "google")
            .expect("google is listed");
        assert_eq!(google["name"], "Google Calendar");
        assert_eq!(google["auth_mode"], "oauth2");
        assert_eq!(google["scope_kinds"], json!(["user"]));
        assert_eq!(
            google["streams"],
            json!(["google_calendar_event", "google_meet_recording"])
        );
        assert_eq!(google["configured"], true);
        assert!(!google.to_string().contains(w.fake.client_secret()));
    }
    // Without a client the provider is listed, not configured.
    let bare = Api::new(&[(
        "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY",
        master_key().as_str(),
    )])
    .await;
    let catalog = bare
        .check(Some(&bare.tom), "GET", CATALOG, CATALOG, None, 200)
        .await;
    let google = catalog
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "google")
        .expect("google is listed");
    assert_eq!(google["configured"], false);
    assert_eq!(google["auth_mode"], "oauth2");
}

#[tokio::test]
async fn connect_unconfigured_google_is_409_provider_not_configured() {
    let bare = Api::new(&[(
        "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY",
        master_key().as_str(),
    )])
    .await;
    let refused = bare
        .check(
            Some(&bare.tom),
            "POST",
            CONNECT,
            CONNECT,
            Some(&json!({"provider": "google", "scope_kind": "user"})),
            409,
        )
        .await;
    assert_eq!(refused["reason"], "provider_not_configured", "{refused}");
}

#[tokio::test]
async fn google_calendar_instances_as_system() {
    let w = world().await;
    let t = &w.api.t;
    let id = connect(&w, &w.api.tom).await;
    drain(t).await;
    let calendar = t.app.platform.google_calendar();
    let cx = Ctx::system("test", t.clock.clone());
    let min: Timestamp = "2026-11-01T00:00:00Z".parse().unwrap();
    let max: Timestamp = "2026-12-01T00:00:00Z".parse().unwrap();
    let got = calendar
        .instances(
            &cx,
            ConnectionId::from_uuid(id.parse().unwrap()),
            "evt-weekly-sync",
            min,
            max,
        )
        .await
        .unwrap();
    let ids: Vec<&str> = got.iter().map(|e| e.id.as_str()).collect();
    assert!(
        ids.contains(&"evt-weekly-sync_20261109T150000Z"),
        "the November instances: {ids:?}"
    );
    assert!(got.len() >= 4, "{ids:?}");
    assert!(got.iter().all(|e| e.id.starts_with("evt-weekly-sync")));

    // A person (not system) is refused.
    let tom = support::session_cx(t, TOM, wrapt_core::principal::Role::Member, 0);
    let refused = calendar
        .instances(
            &tom,
            ConnectionId::from_uuid(id.parse().unwrap()),
            "evt-weekly-sync",
            min,
            max,
        )
        .await;
    assert!(
        matches!(refused, Err(IntegrationsError::Forbidden)),
        "{refused:?}"
    );
}

#[tokio::test]
async fn google_calendar_not_configured_stand_in() {
    let bare = Api::new(&[(
        "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY",
        master_key().as_str(),
    )])
    .await;
    let t = &bare.t;
    let cx = Ctx::system("test", t.clock.clone());
    let min: Timestamp = "2026-11-01T00:00:00Z".parse().unwrap();
    let max: Timestamp = "2026-12-01T00:00:00Z".parse().unwrap();
    let got = t
        .app
        .platform
        .google_calendar()
        .instances(&cx, ConnectionId::new(), "evt-weekly-sync", min, max)
        .await;
    assert!(
        matches!(got, Err(IntegrationsError::ProviderUnavailable)),
        "{got:?}"
    );
}

/// An hour-old conference with one generated recording, in the app's time.
fn seed_recording(w: &World) {
    let now = w.api.t.clock.now().as_jiff();
    let end = now - jiff::SignedDuration::from_hours(1);
    let start = end - jiff::SignedDuration::from_mins(30);
    let mut seed =
        MeetRecordingSeed::new("cr-app", "rec-app", &start.to_string(), &end.to_string());
    seed.size = 20_000;
    w.fake.add_meet_recording(seed);
}

#[tokio::test]
async fn meet_recording_flows_from_the_stream_to_the_domain_trait() {
    use futures_util::StreamExt as _;
    use wrapt_integrations_api::meet::DriveFileRead;

    let w = world().await;
    let t = &w.api.t;
    seed_recording(&w);
    let id = connect(&w, &w.api.tom).await;
    drain(t).await;

    let events = payloads(t, MEET_SYNCED).await;
    assert_eq!(events.len(), 1, "{events:?}");
    let recording = &events[0]["recording"];
    assert_eq!(
        recording["name"],
        "conferenceRecords/cr-app/recordings/rec-app"
    );
    assert_eq!(recording["drive_file_id"], "file-rec-app");
    assert_eq!(recording["meeting_code"], "abc-cr-app");
    assert_eq!(events[0]["connection_id"], id);
    let scopes: Vec<String> = sqlx::query_scalar(
        "SELECT unnest(granted_scopes) FROM integrations.connection WHERE id = $1",
    )
    .bind(id.parse::<uuid::Uuid>().unwrap())
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    assert!(
        scopes
            .iter()
            .any(|s| s.ends_with("/meetings.space.readonly")),
        "{scopes:?}"
    );
    assert!(
        scopes.iter().any(|s| s.ends_with("/drive.meet.readonly")),
        "{scopes:?}"
    );

    // The same recording again is not emitted twice.
    enqueue_stream(t, &id, "google_meet_recording", "reconcile").await;
    drain(t).await;
    assert_eq!(payloads(t, MEET_SYNCED).await.len(), 1);

    // Meetings' side: metadata and bytes through the accessor.
    let svc = &t.app.platform.integrations;
    let cx = svc.system_cx();
    let meet = t.app.platform.google_meet_recordings();
    let conn = ConnectionId::from_uuid(id.parse().unwrap());
    let DriveFileRead::Found(meta) = meet.drive_file(&cx, conn, "file-rec-app").await.unwrap()
    else {
        panic!("the file is found");
    };
    assert_eq!(meta.size, Some(20_000));
    let mut stream = meet.download(&cx, conn, "file-rec-app").await.unwrap();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(bytes, generated_media(20_000));
}

#[tokio::test]
async fn connection_without_meet_scopes_stays_active_and_emits_no_recordings() {
    let w = world().await;
    let t = &w.api.t;
    seed_recording(&w);
    w.fake.deny_meet_scopes();
    let id = connect(&w, &w.api.tom).await;
    drain(t).await;
    assert_eq!(status_of(t, &id).await, "active");
    assert!(payloads(t, MEET_SYNCED).await.is_empty());
    assert!(
        w.fake.requests_to("/v2").is_empty(),
        "no Meet call without the scopes"
    );
    assert!(
        !payloads(t, SYNCED).await.is_empty(),
        "the calendar still syncs"
    );
    let scopes: Vec<String> = sqlx::query_scalar(
        "SELECT unnest(granted_scopes) FROM integrations.connection WHERE id = $1",
    )
    .bind(id.parse::<uuid::Uuid>().unwrap())
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    assert!(scopes.iter().all(|s| !s.contains("meet")), "{scopes:?}");
}

// ---------------------------------------------------------------- email feature (ML1a)

const GMAIL_SEND: &str = "https://www.googleapis.com/auth/gmail.send";

/// `:connect` with `features` and `return_to`; the callback URL the fake's consent sends the
/// browser to.
async fn start_email(
    api: &Api,
    who: &Session,
    connection: Option<&str>,
    return_to: Option<&str>,
) -> String {
    let mut body = json!({"features": ["email"]});
    if let Some(to) = return_to {
        body["return_to"] = json!(to);
    }
    let started = match connection {
        None => {
            body["provider"] = json!("google");
            body["scope_kind"] = json!("user");
            api.check(Some(who), "POST", CONNECT, CONNECT, Some(&body), 202)
                .await
        }
        Some(id) => {
            api.check(
                Some(who),
                "POST",
                ITEM_CONNECT,
                &format!("{LIST}/{id}:connect"),
                Some(&body),
                202,
            )
            .await
        }
    };
    consent(started["authorize_url"].as_str().expect("authorize_url")).await
}

async fn connection_json(api: &Api, who: &Session, id: &str) -> Value {
    let listed = api.check(Some(who), "GET", LIST, LIST, None, 200).await;
    listed
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .cloned()
        .expect("the connection is listed")
}

async fn consents(t: &TestApp) -> Vec<(String, String, String, String, Value)> {
    sqlx::query_as(
        "SELECT subject_ref, purpose, state, source, evidence FROM privacy.consent \
         ORDER BY recorded_at",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn email_feature_end_to_end_enabled() {
    let w = world().await;
    let (api, t) = (&w.api, &w.api.t);
    let callback = start_email(api, &api.tom, None, Some("/crm/people/P-12")).await;
    let sent = w.fake.authorizations();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0].scope.split(' ').any(|s| s == GMAIL_SEND),
        "{}",
        sent[0].scope
    );
    assert!(sent[0].scope.contains(CALENDAR_SCOPE));
    assert_eq!(sent[0].include_granted_scopes.as_deref(), Some("true"));
    assert_eq!(sent[0].access_type.as_deref(), Some("offline"));
    assert_eq!(sent[0].prompt.as_deref(), Some("consent"));
    assert_eq!(sent[0].code_challenge_method, "S256");

    let (status, location, body) = navigate(api, &api.tom, &callback).await;
    assert_eq!(status, 303, "{body}");
    let location = location.unwrap();
    assert!(location.starts_with("/crm/people/P-12?"), "{location}");
    let q = query_of(&location);
    assert_eq!(q["oauth"], "connected");
    assert_eq!(q["provider"], "google");
    assert_eq!(q["email"], "enabled");
    let id = q["connection"].clone();

    let connection = connection_json(api, &api.tom, &id).await;
    assert_eq!(connection["status"], "active");
    assert_eq!(connection["email"], json!({"state": "enabled"}));
    assert!(
        connection["granted_scopes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s == GMAIL_SEND)
    );

    // The ADR-0019 consent record and the audit entry carry the scope and the time.
    let rows = consents(t).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let (subject, purpose, state, source, evidence) = &rows[0];
    assert_eq!(subject, &w.fake.account_email().to_lowercase());
    assert_eq!((purpose.as_str(), state.as_str()), ("mail_send", "granted"));
    assert_eq!(source, "integrations.oauth");
    assert_eq!(evidence["scopes"], json!([GMAIL_SEND]));
    assert_eq!(evidence["connection_id"], id);
    assert!(evidence["granted_at"].is_string());
    let audit: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'integrations.mail_send.granted' \
         AND details -> 'scopes' = $1::jsonb",
    )
    .bind(json!(["gmail.send"]).to_string())
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(audit, 1);
}

#[tokio::test]
async fn email_feature_declined_keeps_the_connection_active_and_records_nothing() {
    let w = world().await;
    let (api, t) = (&w.api, &w.api.t);
    w.fake.deny_gmail_scope();
    let callback = start_email(api, &api.tom, None, None).await;
    let (status, location, body) = navigate(api, &api.tom, &callback).await;
    assert_eq!(status, 303, "{body}");
    let location = location.unwrap();
    // No return_to: the old default screen.
    assert!(location.starts_with("/settings/connections?"), "{location}");
    let q = query_of(&location);
    assert_eq!(q["oauth"], "connected");
    assert_eq!(q["email"], "declined");
    let id = q["connection"].clone();
    assert_eq!(status_of(t, &id).await, "active");
    let connection = connection_json(api, &api.tom, &id).await;
    assert_eq!(connection["email"], json!({"state": "not_enabled"}));
    assert!(consents(t).await.is_empty());
}

#[tokio::test]
async fn a_plain_connect_has_no_email_parameter_and_not_enabled_state() {
    let w = world().await;
    let api = &w.api;
    let callback = start_and_consent(api, &api.tom, None).await;
    let (_, location, _) = navigate(api, &api.tom, &callback).await;
    let q = query_of(&location.unwrap());
    assert!(!q.contains_key("email"), "{q:?}");
    let connection = connection_json(api, &api.tom, &q["connection"]).await;
    assert_eq!(connection["email"], json!({"state": "not_enabled"}));
    assert_eq!(w.fake.authorizations()[0].include_granted_scopes, None);
}

#[tokio::test]
async fn the_incremental_consent_enables_email_on_an_existing_connection() {
    let w = world().await;
    let (api, t) = (&w.api, &w.api.t);
    let id = connect(&w, &api.tom).await;
    assert_eq!(
        connection_json(api, &api.tom, &id).await["email"],
        json!({"state": "not_enabled"})
    );
    let callback = start_email(api, &api.tom, Some(&id), Some("/settings/connections")).await;
    let (status, location, body) = navigate(api, &api.tom, &callback).await;
    assert_eq!(status, 303, "{body}");
    let q = query_of(&location.unwrap());
    assert_eq!(
        (q["email"].as_str(), q["connection"].as_str()),
        ("enabled", id.as_str())
    );
    let connection = connection_json(api, &api.tom, &id).await;
    assert_eq!(connection["email"], json!({"state": "enabled"}));
    // The calendar and Meet scopes of the first grant are still there.
    let scopes: Vec<&str> = connection["granted_scopes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap())
        .collect();
    assert!(
        scopes.contains(&CALENDAR_SCOPE) && scopes.contains(&GMAIL_SEND),
        "{scopes:?}"
    );
    assert_eq!(status_of(t, &id).await, "active");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM integrations.connection")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1, "the same row");
}

#[tokio::test]
async fn a_different_google_account_on_the_email_reconnect_is_account_mismatch() {
    let w = world().await;
    let api = &w.api;
    let id = connect(&w, &api.tom).await;
    w.fake
        .switch_account("110000000000000009999", "someone.else@wrapt.example");
    let callback = start_email(api, &api.tom, Some(&id), None).await;
    let (status, location, _) = navigate(api, &api.tom, &callback).await;
    assert_eq!(status, 303);
    let q = query_of(&location.unwrap());
    assert_eq!(
        (q["oauth"].as_str(), q["reason"].as_str()),
        ("failed", "account_mismatch")
    );
    assert!(consents(&api.t).await.is_empty());
}

#[tokio::test]
async fn return_to_off_the_allow_list_and_unknown_features_are_422() {
    let w = world().await;
    let api = &w.api;
    for bad in [
        "https://evil.example/x",
        "//evil.example",
        "/crm//x",
        "/elsewhere",
        "/crm",
    ] {
        let body = json!({"provider": "google", "scope_kind": "user",
                          "features": ["email"], "return_to": bad});
        let problem = api
            .check(Some(&api.tom), "POST", CONNECT, CONNECT, Some(&body), 422)
            .await;
        assert_eq!(problem["reason"], "return_to_invalid", "{bad}: {problem}");
    }
    let body = json!({"provider": "google", "scope_kind": "user", "features": ["calendar_write"]});
    let problem = api
        .check(Some(&api.tom), "POST", CONNECT, CONNECT, Some(&body), 422)
        .await;
    assert_eq!(problem["reason"], "unsupported_feature");
    // `features` is a closed list; a made-up member is refused before anything starts.
    assert!(w.fake.authorizations().is_empty());
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM integrations.oauth_state")
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn needs_reauth_wins_over_a_stored_gmail_scope() {
    let w = world().await;
    let (api, t) = (&w.api, &w.api.t);
    let callback = start_email(api, &api.tom, None, None).await;
    let (_, location, _) = navigate(api, &api.tom, &callback).await;
    let id = query_of(&location.unwrap())["connection"].clone();
    drain(t).await;
    assert_eq!(
        connection_json(api, &api.tom, &id).await["email"],
        json!({"state": "enabled"})
    );

    w.fake.revoke_grant();
    w.fake.expire_access_tokens();
    enqueue_sync(t, &id, "incremental").await;
    drain(t).await;
    assert_eq!(status_of(t, &id).await, "needs_reauth");
    let connection = connection_json(api, &api.tom, &id).await;
    assert!(
        connection["granted_scopes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s == GMAIL_SEND)
    );
    assert_eq!(connection["email"], json!({"state": "reconnect_needed"}));
}

#[tokio::test]
async fn a_refresh_that_drops_gmail_send_turns_the_email_state_off() {
    let w = world().await;
    let (api, t) = (&w.api, &w.api.t);
    let callback = start_email(api, &api.tom, None, None).await;
    let (_, location, _) = navigate(api, &api.tom, &callback).await;
    let id = query_of(&location.unwrap())["connection"].clone();
    drain(t).await;
    assert_eq!(
        connection_json(api, &api.tom, &id).await["email"],
        json!({"state": "enabled"})
    );

    // The person removes gmail.send at Google; the next token response no longer lists it.
    w.fake.revoke_gmail_scope();
    w.fake.expire_access_tokens();
    enqueue_sync(t, &id, "incremental").await;
    drain(t).await;
    assert_eq!(status_of(t, &id).await, "active");
    let connection = connection_json(api, &api.tom, &id).await;
    assert_eq!(connection["email"], json!({"state": "not_enabled"}));
    let scopes = connection["granted_scopes"].as_array().unwrap();
    assert!(!scopes.iter().any(|s| s == GMAIL_SEND), "{scopes:?}");
    assert!(scopes.iter().any(|s| s == CALENDAR_SCOPE), "{scopes:?}");
}

#[tokio::test]
async fn the_callback_merges_its_outcome_into_the_return_to_query_and_fragment() {
    for (return_to, path, fragment, kept) in [
        (
            "/inbox/review?item=PC-4",
            "/inbox/review",
            None,
            Some(("item", "PC-4")),
        ),
        (
            "/crm/people/P-1#notes",
            "/crm/people/P-1",
            Some("notes"),
            None,
        ),
        (
            "/inbox/review?item=PC-4#top",
            "/inbox/review",
            Some("top"),
            Some(("item", "PC-4")),
        ),
        ("/crm/people/P-2", "/crm/people/P-2", None, None),
    ] {
        let w = world().await;
        let api = &w.api;
        let callback = start_email(api, &api.tom, None, Some(return_to)).await;
        let (status, location, body) = navigate(api, &api.tom, &callback).await;
        assert_eq!(status, 303, "{body}");
        let location = location.unwrap();
        let (before_fragment, got_fragment) = match location.split_once('#') {
            Some((head, tail)) => (head, Some(tail)),
            None => (location.as_str(), None),
        };
        assert_eq!(got_fragment, fragment, "{location}");
        let (got_path, _) = before_fragment.split_once('?').expect("a query");
        assert_eq!(got_path, path, "{location}");
        assert_eq!(before_fragment.matches('?').count(), 1, "{location}");
        let q = query_of(before_fragment);
        assert_eq!(q["oauth"], "connected", "{location}");
        assert_eq!(q["provider"], "google", "{location}");
        assert_eq!(q["email"], "enabled", "{location}");
        assert!(q.contains_key("connection"), "{location}");
        if let Some((name, value)) = kept {
            assert_eq!(q[name], value, "{location}");
        }
    }
}
