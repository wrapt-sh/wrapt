//! The fake Google proves itself before any connector test relies on it (plan D15).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use support::{REDIRECT, get, post_form, post_json, s256};
use url::Url;
use wrapt_integrations_google::fake::{FakeGoogle, Fixtures, GmailFailure};

async fn fake() -> FakeGoogle {
    FakeGoogle::start(Fixtures::calendar()).await
}

fn authorize_url(fake: &FakeGoogle, state: &str, challenge: &str) -> String {
    let mut url = fake.auth_url();
    url.query_pairs_mut()
        .append_pair("client_id", fake.client_id())
        .append_pair("redirect_uri", REDIRECT)
        .append_pair("response_type", "code")
        .append_pair(
            "scope",
            "openid email https://www.googleapis.com/auth/calendar.events.readonly",
        )
        .append_pair("state", state)
        .append_pair("code_challenge", challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent");
    url.to_string()
}

fn query_of(location: &str, key: &str) -> Option<String> {
    Url::parse(location)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

async fn code_for(fake: &FakeGoogle, verifier: &str) -> String {
    let reply = get(&authorize_url(fake, "s", &s256(verifier)), None).await;
    assert_eq!(reply.status, 302);
    query_of(&reply.header("location").unwrap(), "code").unwrap()
}

async fn exchange(fake: &FakeGoogle, code: &str, verifier: &str) -> support::Answer {
    post_form(
        fake.token_url().as_str(),
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("code_verifier", verifier),
            ("redirect_uri", REDIRECT),
            ("client_id", fake.client_id()),
            ("client_secret", fake.client_secret()),
        ],
        None,
    )
    .await
}

async fn tokens(fake: &FakeGoogle) -> Value {
    let verifier = "v".repeat(50);
    let code = code_for(fake, &verifier).await;
    let reply = exchange(fake, &code, &verifier).await;
    assert_eq!(reply.status, 200);
    reply.json()
}

fn events_url(fake: &FakeGoogle, query: &[(&str, &str)]) -> String {
    let mut url = fake.api_base_url();
    url.set_path("/calendar/v3/calendars/primary/events");
    url.query_pairs_mut().extend_pairs(query);
    url.to_string()
}

fn ids(page: &Value) -> Vec<String> {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn authorize_records_the_challenge_and_redirects_with_a_code() {
    let fake = fake().await;
    let reply = get(&authorize_url(&fake, "state-42", "challenge-abc"), None).await;
    assert_eq!(reply.status, 302);
    let location = reply.header("location").unwrap();
    assert!(location.starts_with(REDIRECT), "{location}");
    assert_eq!(query_of(&location, "state").as_deref(), Some("state-42"));
    assert!(query_of(&location, "code").is_some());
    let seen = fake.authorizations();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].code_challenge, "challenge-abc");
    assert_eq!(seen[0].code_challenge_method, "S256");
    assert_eq!(seen[0].access_type.as_deref(), Some("offline"));
    assert_eq!(seen[0].prompt.as_deref(), Some("consent"));
}

#[tokio::test]
async fn authorize_refuses_unknown_clients_and_unregistered_redirects() {
    let fake = fake().await;
    let url = authorize_url(&fake, "s", "c").replace(fake.client_id(), "someone-else");
    assert_eq!(get(&url, None).await.status, 400);
    fake.register_redirect("http://localhost:9/other");
    assert_eq!(get(&authorize_url(&fake, "s", "c"), None).await.status, 400);
}

#[tokio::test]
async fn deny_consent_redirects_with_access_denied_and_the_state() {
    let fake = fake().await;
    fake.deny_consent();
    let reply = get(&authorize_url(&fake, "state-7", "c"), None).await;
    assert_eq!(reply.status, 302);
    let location = reply.header("location").unwrap();
    assert_eq!(
        query_of(&location, "error").as_deref(),
        Some("access_denied")
    );
    assert_eq!(query_of(&location, "state").as_deref(), Some("state-7"));
    assert!(query_of(&location, "code").is_none());
}

#[tokio::test]
async fn token_endpoint_checks_pkce_redirect_and_client_and_codes_are_single_use() {
    let fake = fake().await;
    let verifier = "p".repeat(60);

    let code = code_for(&fake, &verifier).await;
    let wrong_verifier = exchange(&fake, &code, &"q".repeat(60)).await;
    assert_eq!(wrong_verifier.status, 400);
    assert_eq!(wrong_verifier.json()["error"], "invalid_grant");

    let code = code_for(&fake, &verifier).await;
    let wrong_redirect = post_form(
        fake.token_url().as_str(),
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("code_verifier", &verifier),
            ("redirect_uri", "http://localhost:1/x"),
            ("client_id", fake.client_id()),
            ("client_secret", fake.client_secret()),
        ],
        None,
    )
    .await;
    assert_eq!(wrong_redirect.json()["error"], "invalid_grant");

    let code = code_for(&fake, &verifier).await;
    let wrong_secret = post_form(
        fake.token_url().as_str(),
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("code_verifier", &verifier),
            ("redirect_uri", REDIRECT),
            ("client_id", fake.client_id()),
            ("client_secret", "nope"),
        ],
        None,
    )
    .await;
    assert_eq!(wrong_secret.status, 401);
    assert_eq!(wrong_secret.json()["error"], "invalid_client");

    let code = code_for(&fake, &verifier).await;
    let good = exchange(&fake, &code, &verifier).await;
    assert_eq!(good.status, 200);
    let body = good.json();
    assert!(body["access_token"].as_str().unwrap().len() > 8);
    assert!(body["refresh_token"].as_str().unwrap().len() > 8);
    assert_eq!(body["expires_in"], 3599);
    assert_eq!(body["token_type"], "Bearer");
    assert!(body.get("id_token").is_none());
    let scope = body["scope"].as_str().unwrap();
    assert!(scope.contains("calendar.events.readonly") && scope.contains("openid"));

    let replay = exchange(&fake, &code, &verifier).await;
    assert_eq!(replay.json()["error"], "invalid_grant");
}

#[tokio::test]
async fn deny_calendar_scope_narrows_the_granted_scope_and_the_calendar_answers_403() {
    let fake = fake().await;
    fake.deny_calendar_scope();
    let body = tokens(&fake).await;
    assert!(!body["scope"].as_str().unwrap().contains("calendar"));
    let access = body["access_token"].as_str().unwrap();
    let reply = get(&events_url(&fake, &[]), Some(access)).await;
    assert_eq!(reply.status, 403);
    assert_eq!(
        reply.json()["error"]["errors"][0]["reason"],
        "insufficientPermissions"
    );
    // userinfo still works with that token
    assert_eq!(
        get(fake.userinfo_url().as_str(), Some(access)).await.status,
        200
    );
}

#[tokio::test]
async fn refresh_issues_a_new_access_token_then_invalid_grant_after_revoke_grant() {
    let fake = fake().await;
    let first = tokens(&fake).await;
    let refresh = first["refresh_token"].as_str().unwrap().to_owned();
    let form = |refresh: &str| {
        vec![
            ("grant_type", "refresh_token".to_owned()),
            ("refresh_token", refresh.to_owned()),
            ("client_id", fake.client_id().to_owned()),
            ("client_secret", fake.client_secret().to_owned()),
        ]
    };
    let call = |pairs: Vec<(&'static str, String)>| {
        let url = fake.token_url();
        async move {
            let refs: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (*k, v.as_str())).collect();
            post_form(url.as_str(), &refs, None).await
        }
    };
    let reply = call(form(&refresh)).await;
    assert_eq!(reply.status, 200);
    let body = reply.json();
    assert_ne!(body["access_token"], first["access_token"]);
    assert!(
        body.get("refresh_token").is_none(),
        "no rotation by default"
    );
    assert_eq!(body["expires_in"], 3599);

    fake.revoke_grant();
    let reply = call(form(&refresh)).await;
    assert_eq!(reply.status, 400);
    assert_eq!(reply.json()["error"], "invalid_grant");
    // the old access token no longer works either
    let old = first["access_token"].as_str().unwrap();
    assert_eq!(
        get(fake.userinfo_url().as_str(), Some(old)).await.status,
        401
    );
    // a new consent works again
    assert!(tokens(&fake).await["access_token"].is_string());
}

#[tokio::test]
async fn refresh_can_rotate_the_refresh_token() {
    let fake = fake().await;
    let first = tokens(&fake).await;
    fake.rotate_refresh_tokens(true);
    let reply = post_form(
        fake.token_url().as_str(),
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", first["refresh_token"].as_str().unwrap()),
            ("client_id", fake.client_id()),
            ("client_secret", fake.client_secret()),
        ],
        None,
    )
    .await;
    let rotated = reply.json();
    assert_ne!(rotated["refresh_token"], first["refresh_token"]);
    assert!(rotated["refresh_token"].is_string());
}

#[tokio::test]
async fn userinfo_needs_a_valid_bearer_token_and_describes_the_fixture_account() {
    let fake = fake().await;
    assert_eq!(get(fake.userinfo_url().as_str(), None).await.status, 401);
    assert_eq!(
        get(fake.userinfo_url().as_str(), Some("bogus"))
            .await
            .status,
        401
    );
    let token = fake.issue_access_token();
    let reply = get(fake.userinfo_url().as_str(), Some(&token)).await;
    assert_eq!(reply.status, 200);
    let body = reply.json();
    assert_eq!(body["sub"], "110000000000000000001");
    assert_eq!(body["email"], "maya@wrapt.example");
    assert_eq!(body["email_verified"], true);
    fake.expire_access_tokens();
    assert_eq!(
        get(fake.userinfo_url().as_str(), Some(&token)).await.status,
        401
    );
}

#[tokio::test]
async fn revoke_ends_the_token_and_an_unknown_token_is_invalid_token() {
    let fake = fake().await;
    let body = tokens(&fake).await;
    let refresh = body["refresh_token"].as_str().unwrap();
    let reply = post_form(fake.revoke_url().as_str(), &[("token", refresh)], None).await;
    assert_eq!(reply.status, 200);
    assert_eq!(fake.revoked_tokens(), vec![refresh.to_owned()]);
    let again = post_form(fake.revoke_url().as_str(), &[("token", refresh)], None).await;
    assert_eq!(again.status, 400);
    assert_eq!(again.json()["error"], "invalid_token");
    // its access token is gone too
    let access = body["access_token"].as_str().unwrap();
    assert_eq!(
        get(fake.userinfo_url().as_str(), Some(access)).await.status,
        401
    );
}

#[tokio::test]
async fn full_listing_pages_with_opaque_tokens_and_ends_with_a_sync_token() {
    let fake = fake().await;
    let token = fake.issue_access_token();
    let total = fake.events().len();
    let mut seen = Vec::new();
    let mut page_token: Option<String> = None;
    let mut pages = 0;
    let sync_token = loop {
        let mut query = vec![
            ("maxResults", "5"),
            ("showDeleted", "true"),
            ("singleEvents", "false"),
        ];
        let pt;
        if let Some(t) = &page_token {
            pt = t.clone();
            query.push(("pageToken", &pt));
        }
        let reply = get(&events_url(&fake, &query), Some(&token)).await;
        assert_eq!(reply.status, 200);
        let page = reply.json();
        pages += 1;
        seen.extend(ids(&page));
        match page["nextPageToken"].as_str() {
            Some(next) => {
                assert!(page.get("nextSyncToken").is_none());
                page_token = Some(next.to_owned());
            }
            None => {
                break page["nextSyncToken"]
                    .as_str()
                    .expect("a sync token")
                    .to_owned();
            }
        }
    };
    assert_eq!(seen.len(), total);
    assert!(pages >= 3);
    assert!(!sync_token.is_empty());
    assert!(
        seen.contains(&"evt-weekly-sync_20261116T150000Z".to_owned()),
        "tombstones listed with showDeleted"
    );
    // without showDeleted the cancelled entry is left out
    let reply = get(&events_url(&fake, &[("maxResults", "250")]), Some(&token)).await;
    assert!(!ids(&reply.json()).contains(&"evt-weekly-sync_20261116T150000Z".to_owned()));
}

#[tokio::test]
async fn sync_token_returns_only_changes_edits_additions_and_cancellations() {
    let fake = fake().await;
    let token = fake.issue_access_token();
    let first = get(
        &events_url(&fake, &[("maxResults", "250"), ("showDeleted", "true")]),
        Some(&token),
    )
    .await
    .json();
    let sync = first["nextSyncToken"].as_str().unwrap().to_owned();

    let quiet = get(
        &events_url(&fake, &[("syncToken", &sync), ("showDeleted", "true")]),
        Some(&token),
    )
    .await
    .json();
    assert!(ids(&quiet).is_empty());
    let sync = quiet["nextSyncToken"].as_str().unwrap().to_owned();

    fake.edit_event("evt-soon-call", |e| {
        e["summary"] = json!("Standup (renamed)");
    });
    fake.add_event(json!({
        "id": "evt-new", "status": "confirmed", "summary": "New thing",
        "start": {"dateTime": "2026-11-20T10:00:00Z"}, "end": {"dateTime": "2026-11-20T11:00:00Z"}
    }));
    fake.cancel_event("evt-zoom-pasted");
    let changed = get(
        &events_url(&fake, &[("syncToken", &sync), ("showDeleted", "true")]),
        Some(&token),
    )
    .await
    .json();
    assert_eq!(
        ids(&changed),
        vec!["evt-soon-call", "evt-new", "evt-zoom-pasted"]
    );
    let items = changed["items"].as_array().unwrap();
    assert_eq!(items[0]["summary"], "Standup (renamed)");
    assert_eq!(items[2]["status"], "cancelled");
    assert!(
        items[2].get("start").is_some(),
        "a cancelled entry may keep its dates"
    );
    let sync = changed["nextSyncToken"].as_str().unwrap().to_owned();

    fake.delete_event_tombstone_without_dates("evt-meet-pipeline");
    let tomb = get(&events_url(&fake, &[("syncToken", &sync)]), Some(&token))
        .await
        .json();
    assert_eq!(
        tomb["items"],
        json!([{"id": "evt-meet-pipeline", "status": "cancelled"}])
    );
}

#[tokio::test]
async fn sync_tokens_are_gone_410_after_expire_sync_tokens() {
    let fake = fake().await;
    let token = fake.issue_access_token();
    let first = get(&events_url(&fake, &[]), Some(&token)).await.json();
    let sync = first["nextSyncToken"].as_str().unwrap().to_owned();
    fake.expire_sync_tokens();
    let reply = get(&events_url(&fake, &[("syncToken", &sync)]), Some(&token)).await;
    assert_eq!(reply.status, 410);
    assert_eq!(
        reply.json()["error"]["errors"][0]["reason"],
        "fullSyncRequired"
    );
    // a fresh full listing hands out a token that works
    let fresh = get(&events_url(&fake, &[]), Some(&token)).await.json();
    let sync = fresh["nextSyncToken"].as_str().unwrap().to_owned();
    assert_eq!(
        get(&events_url(&fake, &[("syncToken", &sync)]), Some(&token))
            .await
            .status,
        200
    );
    // a made-up token is gone as well
    assert_eq!(
        get(
            &events_url(&fake, &[("syncToken", "garbage")]),
            Some(&token)
        )
        .await
        .status,
        410
    );
}

#[tokio::test]
async fn window_query_expands_the_weekly_series_with_the_moved_and_cancelled_instances() {
    let fake = fake().await;
    let token = fake.issue_access_token();
    let window = |min: &str, max: &str, deleted: &str| {
        events_url(
            &fake,
            &[
                ("singleEvents", "true"),
                ("timeMin", min),
                ("timeMax", max),
                ("showDeleted", deleted),
                ("maxResults", "250"),
                ("orderBy", "startTime"),
            ],
        )
    };
    // 2026-11-02 .. 2026-11-23 holds Mondays 2, 9 (moved to 16:00) and 16 (cancelled), 23 is out.
    let reply = get(
        &window("2026-11-02T00:00:00Z", "2026-11-23T00:00:00Z", "false"),
        Some(&token),
    )
    .await;
    assert_eq!(reply.status, 200);
    let page = reply.json();
    let series: Vec<&Value> = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["recurringEventId"] == "evt-weekly-sync")
        .collect();
    let starts: Vec<&str> = series
        .iter()
        .map(|e| e["start"]["dateTime"].as_str().unwrap())
        .collect();
    assert_eq!(starts, vec!["2026-11-02T15:00:00Z", "2026-11-09T16:00:00Z"]);
    assert_eq!(series[0]["id"], "evt-weekly-sync_20261102T150000Z");
    assert!(
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e.get("recurrence").is_none())
    );
    assert!(
        !ids(&page).contains(&"evt-weekly-sync".to_owned()),
        "the master is replaced by its instances"
    );
    assert!(ids(&page).contains(&"evt-soon-call".to_owned()));
    assert!(!ids(&page).contains(&"evt-old-review".to_owned()));
    assert!(page.get("nextSyncToken").is_none());

    let with_deleted = get(
        &window("2026-11-02T00:00:00Z", "2026-11-23T00:00:00Z", "true"),
        Some(&token),
    )
    .await
    .json();
    assert!(ids(&with_deleted).contains(&"evt-weekly-sync_20261116T150000Z".to_owned()));

    // a narrow window around the next 40 minutes
    let narrow = get(
        &window("2026-11-02T09:00:00Z", "2026-11-02T09:40:00Z", "false"),
        Some(&token),
    )
    .await
    .json();
    assert_eq!(ids(&narrow), vec!["evt-soon-call"]);
}

#[tokio::test]
async fn instances_endpoint_lists_one_series() {
    let fake = fake().await;
    let token = fake.issue_access_token();
    let mut url = fake.api_base_url();
    url.set_path("/calendar/v3/calendars/primary/events/evt-weekly-sync/instances");
    url.query_pairs_mut()
        .append_pair("timeMin", "2026-11-01T00:00:00Z")
        .append_pair("timeMax", "2026-11-30T00:00:00Z")
        .append_pair("showDeleted", "true");
    let page = get(url.as_str(), Some(&token)).await.json();
    let got = ids(&page);
    assert!(got.contains(&"evt-weekly-sync_20261102T150000Z".to_owned()));
    assert!(
        got.contains(&"evt-weekly-sync_20261109T150000Z".to_owned()),
        "the moved instance keeps its id"
    );
    assert!(
        got.contains(&"evt-weekly-sync_20261116T150000Z".to_owned()),
        "cancelled shown with showDeleted"
    );
    assert!(!got.contains(&"evt-weekly-sync_20261130T150000Z".to_owned()));
    let mut missing = fake.api_base_url();
    missing.set_path("/calendar/v3/calendars/primary/events/nope/instances");
    assert_eq!(get(missing.as_str(), Some(&token)).await.status, 404);
}

#[tokio::test]
async fn watch_records_the_request_and_stop_records_the_channel() {
    let fake = fake().await;
    let token = fake.issue_access_token();
    let mut watch = fake.api_base_url();
    watch.set_path("/calendar/v3/calendars/primary/events/watch");
    let body = json!({"id": "chan-1", "type": "web_hook", "address": "https://hooks.example/v1/google/abc", "token": "secret-x", "params": {"ttl": "604800"}});
    assert_eq!(post_json(watch.as_str(), &body, None).await.status, 401);
    let reply = post_json(watch.as_str(), &body, Some(&token)).await;
    assert_eq!(reply.status, 200);
    let answer = reply.json();
    assert_eq!(answer["id"], "chan-1");
    assert!(answer["resourceId"].is_string());
    assert!(
        answer["expiration"]
            .as_str()
            .unwrap()
            .parse::<i64>()
            .unwrap()
            > 0
    );
    assert_eq!(fake.watches(), vec![body]);

    let mut stop = fake.api_base_url();
    stop.set_path("/calendar/v3/channels/stop");
    let stopped = json!({"id": "chan-1", "resourceId": answer["resourceId"]});
    assert_eq!(
        post_json(stop.as_str(), &stopped, Some(&token))
            .await
            .status,
        204
    );
    assert_eq!(fake.stopped_channels(), vec![stopped]);
}

#[tokio::test]
async fn switches_rate_limit_fail_and_calendar_access() {
    let fake = fake().await;
    let token = fake.issue_access_token();
    let url = events_url(&fake, &[("maxResults", "1")]);

    fake.rate_limit_next(2);
    for _ in 0..2 {
        let reply = get(&url, Some(&token)).await;
        assert_eq!(reply.status, 403);
        assert_eq!(
            reply.json()["error"]["errors"][0]["reason"],
            "rateLimitExceeded"
        );
    }
    assert_eq!(get(&url, Some(&token)).await.status, 200);

    fake.fail_next(1, 503);
    assert_eq!(get(&url, Some(&token)).await.status, 503);
    assert_eq!(get(&url, Some(&token)).await.status, 200);

    fake.revoke_calendar_access();
    let denied = get(&url, Some(&token)).await;
    assert_eq!(denied.status, 403);
    assert_eq!(
        denied.json()["error"]["errors"][0]["reason"],
        "insufficientPermissions"
    );
    assert_eq!(
        get(fake.userinfo_url().as_str(), Some(&token)).await.status,
        200,
        "the grant itself still works"
    );
    fake.restore_calendar_access();
    assert_eq!(get(&url, Some(&token)).await.status, 200);

    fake.expire_access_tokens();
    assert_eq!(get(&url, Some(&token)).await.status, 401);
}

#[tokio::test]
async fn the_request_log_records_calls_without_tokens() {
    let fake = fake().await;
    let token = fake.issue_access_token();
    let _ = get(&events_url(&fake, &[("maxResults", "1")]), Some(&token)).await;
    let _ = get(fake.userinfo_url().as_str(), None).await;
    let log = fake.requests();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].method, "GET");
    assert_eq!(log[0].path, "/calendar/v3/calendars/primary/events");
    assert!(log[0].query.contains("maxResults=1"));
    assert!(log[0].authorized);
    assert!(!log[1].authorized);
    assert!(!format!("{log:?}").contains(&token));
    assert_eq!(fake.requests_to("/v1/userinfo").len(), 1);
}

// ---------------------------------------------------------------- Gmail (ML1a task 4)

const GMAIL: &str = "https://www.googleapis.com/auth/gmail.send";
const RFC822: &str = "From: maya@wrapt.example\r\nTo: lee@client.example\r\n\
Subject: Hello\r\nMessage-ID: <k1@wrapt.example>\r\n\r\nHi Lee\r\n";

fn send_url(fake: &FakeGoogle) -> String {
    let mut url = fake.api_base_url();
    url.set_path("/gmail/v1/users/me/messages/send");
    url.to_string()
}

/// An access token whose grant includes (or lacks) `gmail.send`.
async fn gmail_token(fake: &FakeGoogle, with_gmail: bool) -> String {
    let verifier = "g".repeat(50);
    let mut url = Url::parse(&authorize_url(fake, "s", &s256(&verifier))).unwrap();
    if with_gmail {
        let scope = format!(
            "openid email https://www.googleapis.com/auth/calendar.events.readonly {GMAIL}"
        );
        let pairs: Vec<(String, String)> = url
            .query_pairs()
            .map(|(k, v)| {
                if k == "scope" {
                    (k.into_owned(), scope.clone())
                } else {
                    (k.into_owned(), v.into_owned())
                }
            })
            .collect();
        url.query_pairs_mut().clear().extend_pairs(pairs);
    }
    let reply = get(url.as_str(), None).await;
    let code = query_of(&reply.header("location").unwrap(), "code").unwrap();
    let answer = exchange(fake, &code, &verifier).await;
    assert_eq!(answer.status, 200);
    answer.json()["access_token"].as_str().unwrap().to_owned()
}

fn raw_body(message: &str) -> Value {
    json!({"raw": URL_SAFE_NO_PAD.encode(message)})
}

#[tokio::test]
async fn gmail_send_accepts_a_message_and_records_it() {
    let fake = fake().await;
    let token = gmail_token(&fake, true).await;
    let reply = post_json(&send_url(&fake), &raw_body(RFC822), Some(&token)).await;
    assert_eq!(
        reply.status,
        200,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    let body = reply.json();
    assert!(body["id"].as_str().unwrap().starts_with("fake-msg-"));
    assert!(
        body["threadId"]
            .as_str()
            .unwrap()
            .starts_with("fake-thread-")
    );
    assert_eq!(body["labelIds"], json!(["SENT"]));
    let sent = fake.sent_messages();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].id, body["id"].as_str().unwrap());
    assert_eq!(sent[0].thread_id, body["threadId"].as_str().unwrap());
    assert_eq!(sent[0].raw, RFC822);
}

#[tokio::test]
async fn gmail_send_checks_the_token_and_its_scope() {
    let fake = fake().await;
    // No token, a made-up token: 401.
    assert_eq!(
        post_json(&send_url(&fake), &raw_body(RFC822), None)
            .await
            .status,
        401
    );
    assert_eq!(
        post_json(&send_url(&fake), &raw_body(RFC822), Some("ya29.nope"))
            .await
            .status,
        401
    );
    // A grant without gmail.send: 403 insufficientPermissions, nothing stored.
    let calendar_only = gmail_token(&fake, false).await;
    let reply = post_json(&send_url(&fake), &raw_body(RFC822), Some(&calendar_only)).await;
    assert_eq!(reply.status, 403);
    assert_eq!(
        reply.json()["error"]["errors"][0]["reason"],
        "insufficientPermissions"
    );
    // An expired access token: 401.
    let token = gmail_token(&fake, true).await;
    fake.expire_access_tokens();
    assert_eq!(
        post_json(&send_url(&fake), &raw_body(RFC822), Some(&token))
            .await
            .status,
        401
    );
    assert!(fake.sent_messages().is_empty());
}

#[tokio::test]
async fn gmail_send_refuses_a_body_without_raw_or_with_bad_base64() {
    let fake = fake().await;
    let token = gmail_token(&fake, true).await;
    assert_eq!(
        post_json(&send_url(&fake), &json!({}), Some(&token))
            .await
            .status,
        400
    );
    assert_eq!(
        post_json(
            &send_url(&fake),
            &json!({"raw": "***not base64***"}),
            Some(&token)
        )
        .await
        .status,
        400
    );
    assert!(fake.sent_messages().is_empty());
}

#[tokio::test]
async fn revoke_gmail_scope_ends_sending_but_keeps_the_grant() {
    let fake = fake().await;
    let token = gmail_token(&fake, true).await;
    fake.revoke_gmail_scope();
    let reply = post_json(&send_url(&fake), &raw_body(RFC822), Some(&token)).await;
    assert_eq!(reply.status, 403);
    assert_eq!(
        reply.json()["error"]["errors"][0]["reason"],
        "insufficientPermissions"
    );
    // The calendar still works for the same token family.
    let calendar = get(&events_url(&fake, &[]), Some(&token)).await;
    assert_eq!(calendar.status, 200);
}

#[tokio::test]
async fn fail_next_send_answers_the_scripted_failure_once() {
    let fake = fake().await;
    let token = gmail_token(&fake, true).await;
    for (kind, status) in [
        (GmailFailure::RateLimited, 429),
        (GmailFailure::Server, 503),
        (GmailFailure::Unauthorized, 401),
        (GmailFailure::InsufficientPermissions, 403),
        (GmailFailure::Rejected, 400),
    ] {
        fake.fail_next_send(kind);
        let reply = post_json(&send_url(&fake), &raw_body(RFC822), Some(&token)).await;
        assert_eq!(reply.status, status, "{kind:?}");
        assert!(
            fake.sent_messages().is_empty(),
            "a failed send stores nothing"
        );
    }
    // Back to normal afterwards.
    let ok = post_json(&send_url(&fake), &raw_body(RFC822), Some(&token)).await;
    assert_eq!(ok.status, 200);
    assert_eq!(fake.sent_messages().len(), 1);
}

#[tokio::test]
async fn lose_response_next_send_accepts_the_message_but_the_caller_sees_a_failure() {
    let fake = fake().await;
    let token = gmail_token(&fake, true).await;
    fake.lose_response_next_send();
    let result = support::client()
        .post(send_url(&fake))
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&raw_body(RFC822)).unwrap())
        .send()
        .await;
    let outcome = match result {
        Err(_) => true,
        Ok(response) => response.bytes().await.is_err(),
    };
    assert!(outcome, "the caller never gets a clean answer");
    assert_eq!(fake.sent_messages().len(), 1, "but Gmail accepted it");
    // One-shot.
    let ok = post_json(&send_url(&fake), &raw_body(RFC822), Some(&token)).await;
    assert_eq!(ok.status, 200);
    assert_eq!(fake.sent_messages().len(), 2);
}
