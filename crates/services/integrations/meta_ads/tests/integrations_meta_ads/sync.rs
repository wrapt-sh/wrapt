//! The `meta_ad_report_day` stream against a wiremock Graph API with recorded fictional fixtures.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use serde_json::json;
use support::{
    ACCOUNT_A, ACCOUNT_B, ADSET_FIELDS, CAMPAIGN_1, CAMPAIGN_2, Rig, date, days, request, runs,
    with_reach,
};
use wrapt_integrations_api::ads::{AdObjectKind, AdRunKind, AdRunOutcome, FailureKind};
use wrapt_integrations_api::sdk::{Connector, ConnectorError, SyncMode};

const ACT_A: &str = "/v26.0/act_1110000000001";

/// A poll of the same day, after discovery ran.
async fn run_poll(rig: &Rig) -> Result<wrapt_integrations_api::sdk::SyncPage, ConnectorError> {
    let cursor = rig.discovered_cursor().await;
    rig.sync_with(json!({}), SyncMode::Incremental, cursor)
        .await
}

#[tokio::test]
async fn insights_paging_turns_days_into_rows_with_exact_money_and_the_run_id() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A, "2026-11-27", "2026-11-28")
        .await;
    let req = request(ACCOUNT_A, "2026-11-27", "2026-11-28");
    rig.dir.set(vec![req.clone()]);

    let page = run_poll(&rig).await.unwrap();
    let rows = days(&page);

    assert_eq!(
        rows.len(),
        3,
        "two pages: two days of campaign 1, one of campaign 2"
    );
    let find = |obj: &str, d: &str| {
        rows.iter()
            .find(|r| r.object_id == obj && r.date == date(d))
            .unwrap_or_else(|| panic!("row {obj} {d}"))
            .clone()
    };
    let a = find(CAMPAIGN_1, "2026-11-27");
    assert_eq!(a.amount_minor, 1234, "12.34 EUR is 1234 cents, exactly");
    assert_eq!(a.currency, "EUR");
    assert_eq!((a.impressions, a.clicks), (1000, 20));
    assert_eq!(a.object_name, "MC-12 Spring Launch");
    assert_eq!(a.object_kind, AdObjectKind::Campaign);
    assert_eq!(a.platform, "meta");
    assert_eq!(a.ad_account_id, ACCOUNT_A);
    assert_eq!(
        find(CAMPAIGN_1, "2026-11-28").amount_minor,
        7,
        "0.07 is 7 cents, no float error"
    );
    assert_eq!(
        find(CAMPAIGN_2, "2026-11-27").amount_minor,
        123_450,
        "1234.5 is 123450"
    );
    assert!(
        rows.iter().all(|r| r.run_id == req.run_id),
        "every row carries the run id"
    );
    // Subject keys and versions come from the SDK constructors.
    assert!(
        page.items
            .iter()
            .any(|i| i.subject_key == format!("meta:{ACCOUNT_A}:{CAMPAIGN_1}:2026-11-27"))
    );
}

#[tokio::test]
async fn the_completion_item_is_authoritative_only_after_every_page_and_an_account_read() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A, "2026-11-27", "2026-11-28")
        .await;
    let req = request(ACCOUNT_A, "2026-11-27", "2026-11-28");
    rig.dir.set(vec![req.clone()]);

    let page = run_poll(&rig).await.unwrap();
    let report: Vec<_> = runs(&page)
        .into_iter()
        .filter(|r| r.kind == AdRunKind::Report)
        .collect();
    assert_eq!(report.len(), 1);
    let done = &report[0];
    assert_eq!(done.run_id, req.run_id);
    assert_eq!(done.outcome, AdRunOutcome::Ok);
    assert!(done.complete && done.access_confirmed);
    assert_eq!(done.ad_account_id.as_deref(), Some(ACCOUNT_A));
    assert_eq!(
        (done.window_from, done.window_to),
        (Some(date("2026-11-27")), Some(date("2026-11-28")))
    );
    assert_eq!(done.currency.as_deref(), Some("EUR"));
    assert_eq!(done.timezone.as_deref(), Some("Europe/Berlin"));
    let mut ids = done.object_ids.clone();
    ids.sort();
    assert_eq!(ids, vec![CAMPAIGN_1.to_owned(), CAMPAIGN_2.to_owned()]);
    // The completion item is the last item of the run, after its day items.
    let last = page.items.last().unwrap();
    assert!(last.subject_key.contains(&format!(":run:{}", req.run_id)));
}

#[tokio::test]
async fn an_empty_result_with_confirmed_access_is_authoritative() {
    let rig = Rig::new().await;
    rig.mount(ACT_A, &[], 200, "account").await;
    rig.mount(
        &format!("{ACT_A}/insights"),
        &[("level", "campaign")],
        200,
        "insights_empty",
    )
    .await;
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-27", "2026-11-28")]);

    let page = run_poll(&rig).await.unwrap();
    assert!(days(&page).is_empty());
    let done = runs(&page)
        .into_iter()
        .find(|r| r.kind == AdRunKind::Report)
        .unwrap();
    assert!(
        done.complete && done.access_confirmed,
        "an authoritative zero"
    );
}

#[tokio::test]
async fn an_empty_result_without_confirmed_access_is_not_authoritative() {
    let rig = Rig::new().await;
    rig.mount(ACT_A, &[], 403, "error_200").await;
    rig.mount(&format!("{ACT_A}/insights"), &[], 200, "insights_empty")
        .await;
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-27", "2026-11-28")]);

    let page = run_poll(&rig).await.unwrap();
    assert!(days(&page).is_empty());
    let done = runs(&page)
        .into_iter()
        .find(|r| r.kind == AdRunKind::Report)
        .unwrap();
    assert!(!done.access_confirmed, "the account read failed");
    assert!(!done.complete, "so nothing may be treated as zero");
}

#[tokio::test]
async fn discovery_emits_account_facts_and_the_token_expiry_once_a_day() {
    let rig = Rig::new().await;
    rig.mount_discovery().await;

    let first = rig.poll().await.unwrap();
    let found: Vec<_> = runs(&first)
        .into_iter()
        .filter(|r| r.kind == AdRunKind::Discovery)
        .collect();
    assert_eq!(found.len(), 2, "one discovery item per account");
    assert!(found.iter().all(|d| d.connection_id == rig.conn.as_uuid()
        && d.accounts.len() == 1
        && d.ad_account_id.is_none()
        && d.outcome == AdRunOutcome::Ok));
    let accounts: Vec<_> = found.iter().flat_map(|d| d.accounts.clone()).collect();
    let a = accounts
        .iter()
        .find(|a| a.platform_account_id == ACCOUNT_A)
        .unwrap();
    assert_eq!(
        (
            a.name.as_str(),
            a.currency.as_str(),
            a.timezone.as_str(),
            a.status.as_str()
        ),
        ("Northwind Example EU", "EUR", "Europe/Berlin", "active")
    );
    let b = accounts
        .iter()
        .find(|a| a.platform_account_id == ACCOUNT_B)
        .unwrap();
    assert_eq!(
        (b.currency.as_str(), b.status.as_str()),
        ("USD", "disabled")
    );
    for d in &found {
        assert_eq!(
            d.token_expires_at.unwrap().as_jiff().as_second(),
            1_796_083_200,
            "from debug_token"
        );
    }

    // The same day again: no discovery, no call.
    let before = rig.calls().await.len();
    let again = rig
        .sync_with(json!({}), SyncMode::Incremental, first.cursor.clone())
        .await
        .unwrap();
    assert!(runs(&again).is_empty());
    assert_eq!(
        rig.calls().await.len(),
        before,
        "nothing to do means no HTTP call"
    );

    // The next day discovers again.
    rig.clock.advance(jiff::SignedDuration::from_hours(24));
    let mut ctx = rig.ctx(json!({}));
    ctx.now = "2026-11-30T10:00:00Z".parse().unwrap();
    let next = rig
        .connector
        .sync()
        .unwrap()
        .sync(
            &ctx,
            "meta_ad_report_day",
            SyncMode::Incremental,
            first.cursor,
            Rig::budget(),
        )
        .await
        .unwrap();
    assert_eq!(runs(&next).len(), 2);
}

#[tokio::test]
async fn a_token_that_never_expires_has_no_expiry() {
    let rig = Rig::new().await;
    rig.mount("/v26.0/me/adaccounts", &[], 200, "adaccounts")
        .await;
    rig.mount("/v26.0/debug_token", &[], 200, "debug_token_never")
        .await;
    let page = rig.poll().await.unwrap();
    assert!(runs(&page)[0].token_expires_at.is_none());
}

#[tokio::test]
async fn no_plan_means_no_account_call_and_an_empty_plan_after_discovery_means_zero_calls() {
    let rig = Rig::new().await;
    rig.mount_discovery().await;
    let first = rig.poll().await.unwrap();
    assert!(days(&first).is_empty());
    assert!(
        rig.calls()
            .await
            .iter()
            .all(|r| !r.url.path().contains("/act_")),
        "discovery reads no account's data"
    );
    let before = rig.calls().await.len();
    let _ = rig
        .sync_with(json!({}), SyncMode::Incremental, first.cursor)
        .await
        .unwrap();
    assert_eq!(rig.calls().await.len(), before);
    assert!(
        rig.dir.plan_calls.load(std::sync::atomic::Ordering::SeqCst) >= 2,
        "it still asks"
    );
}

#[tokio::test]
async fn accounts_the_plan_omits_are_never_read() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A, "2026-11-27", "2026-11-28")
        .await;
    rig.mount_account(ACCOUNT_B, "2026-11-27", "2026-11-28")
        .await;
    // Account B is listed by discovery but `off` in Campaigns: the plan has account A only.
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-27", "2026-11-28")]);
    let _ = run_poll(&rig).await.unwrap();
    let calls = rig.calls().await;
    assert!(
        calls
            .iter()
            .any(|r| r.url.path().contains("act_1110000000001"))
    );
    assert!(
        calls
            .iter()
            .all(|r| !r.url.path().contains("act_1110000000002")),
        "an off account gets no insights call and no read of any kind"
    );
}

#[tokio::test]
async fn reach_is_read_in_a_separate_call_without_a_breakdown_and_never_summed() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A, "2026-11-27", "2026-11-28")
        .await;
    rig.mount(
        &format!("/v26.0/{CAMPAIGN_1}/insights"),
        &[
            ("fields", "reach"),
            (
                "time_range",
                r#"{"since":"2026-11-27","until":"2026-11-28"}"#,
            ),
        ],
        200,
        "reach_2200000000001",
    )
    .await;
    rig.dir.set(vec![with_reach(
        request(ACCOUNT_A, "2026-11-27", "2026-11-28"),
        CAMPAIGN_1,
    )]);

    let page = run_poll(&rig).await.unwrap();
    let done = runs(&page)
        .into_iter()
        .find(|r| r.kind == AdRunKind::Report)
        .unwrap();
    assert_eq!(done.reach.len(), 1, "one window, not one per day");
    let w = &done.reach[0];
    assert_eq!((w.object_id.as_str(), w.reach), (CAMPAIGN_1, 7500));
    assert_eq!((w.from, w.to), (date("2026-11-27"), date("2026-11-28")));
    let calls = rig.calls().await;
    let reach_call = calls
        .iter()
        .find(|r| r.url.path() == format!("/v26.0/{CAMPAIGN_1}/insights"))
        .expect("a reach call");
    assert!(
        !reach_call
            .url
            .query()
            .unwrap_or_default()
            .contains("time_increment"),
        "reach is never read per day"
    );
    // The daily rows carry no reach field at all.
    let value = serde_json::to_value(&days(&page)[0]).unwrap();
    assert!(value.get("reach").is_none());
}

#[tokio::test]
async fn utm_campaign_values_come_from_ad_url_tags_per_campaign() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A, "2026-11-27", "2026-11-28")
        .await;
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-27", "2026-11-28")]);
    let page = run_poll(&rig).await.unwrap();
    let rows = days(&page);
    let one = rows.iter().find(|r| r.object_id == CAMPAIGN_1).unwrap();
    assert_eq!(
        one.utm_values,
        vec!["spring-launch".to_owned()],
        "deduplicated, read-only"
    );
    let two = rows.iter().find(|r| r.object_id == CAMPAIGN_2).unwrap();
    assert!(two.utm_values.is_empty(), "an ad without url_tags has none");
}

#[tokio::test]
async fn ad_set_rows_are_read_only_when_the_connection_asks_for_them() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A, "2026-11-27", "2026-11-28")
        .await;
    rig.mount(
        &format!("{ACT_A}/insights"),
        &[
            ("level", "adset"),
            ("time_increment", "1"),
            ("fields", ADSET_FIELDS),
        ],
        200,
        "insights_adset",
    )
    .await;
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-27", "2026-11-28")]);
    let cursor = rig.discovered_cursor().await;

    let plain = rig
        .sync_with(json!({}), SyncMode::Incremental, cursor.clone())
        .await
        .unwrap();
    assert!(
        days(&plain)
            .iter()
            .all(|r| r.object_kind == AdObjectKind::Campaign)
    );
    assert!(
        rig.calls().await.iter().all(|r| !r
            .url
            .query()
            .unwrap_or_default()
            .contains("level=adset"))
    );

    let with = rig
        .sync_with(json!({"adset_level": true}), SyncMode::Incremental, cursor)
        .await
        .unwrap();
    let sets: Vec<_> = days(&with)
        .into_iter()
        .filter(|r| r.object_kind == AdObjectKind::Adset)
        .collect();
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0].object_id, "3300000000001");
    assert_eq!(sets[0].parent_object_id.as_deref(), Some(CAMPAIGN_1));
    assert_eq!(sets[0].amount_minor, 500);
    assert_eq!(sets[0].utm_values, vec!["spring-launch".to_owned()]);
}

#[tokio::test]
async fn error_190_reports_token_invalid_for_every_requested_run_and_is_an_invalid_grant() {
    let rig = Rig::new().await;
    rig.mount(ACT_A, &[], 400, "error_190").await;
    let r1 = request(ACCOUNT_A, "2026-11-27", "2026-11-28");
    let r2 = request(ACCOUNT_B, "2026-11-27", "2026-11-28");
    rig.dir.set(vec![r1.clone(), r2.clone()]);

    let err = run_poll(&rig).await.unwrap_err();
    assert!(matches!(err, ConnectorError::InvalidGrant(_)), "{err:?}");
    let failed = rig.dir.failures();
    assert_eq!(
        failed.len(),
        2,
        "the second account's run too, it would fail the same way"
    );
    assert!(
        failed
            .iter()
            .all(|(_, k, _)| *k == FailureKind::TokenInvalid)
    );
    let ids: Vec<_> = failed.iter().map(|f| f.0).collect();
    assert!(ids.contains(&r1.run_id) && ids.contains(&r2.run_id));
    // No token, no response body in anything handed over.
    for (_, _, detail) in &failed {
        assert!(!detail.contains(support::TOKEN) && !detail.contains("Session has expired"));
    }
    assert!(!format!("{err:?} {err}").contains(support::TOKEN));
}

#[tokio::test]
async fn error_190_in_discovery_also_fails_the_requested_runs() {
    let rig = Rig::new().await;
    rig.mount("/v26.0/me/adaccounts", &[], 400, "error_190")
        .await;
    let r1 = request(ACCOUNT_A, "2026-11-27", "2026-11-28");
    rig.dir.set(vec![r1.clone()]);
    let err = rig.poll().await.unwrap_err();
    assert!(matches!(err, ConnectorError::InvalidGrant(_)));
    assert_eq!(rig.dir.failures().len(), 1);
    assert_eq!(rig.dir.failures()[0].0, r1.run_id);
}

#[tokio::test]
async fn throttle_codes_and_http_429_are_rate_limited_and_the_run_stays_requested() {
    for (status, body, header) in [
        (400, "error_17", None),
        (400, "error_80000", None),
        (429, "error_17", Some("45")),
    ] {
        let rig = Rig::new().await;
        let headers: Vec<(&str, &str)> = header.map(|h| ("Retry-After", h)).into_iter().collect();
        rig.mount_with(ACT_A, &[], &[], status, body, &headers)
            .await;
        rig.dir
            .set(vec![request(ACCOUNT_A, "2026-11-27", "2026-11-28")]);
        let err = run_poll(&rig).await.unwrap_err();
        match err {
            ConnectorError::RateLimited { retry_after } => {
                assert!(
                    retry_after >= Duration::from_secs(1),
                    "a delay is given: {retry_after:?}"
                );
                if let Some(h) = header {
                    assert_eq!(retry_after, Duration::from_secs(h.parse().unwrap()));
                }
            }
            other => panic!("expected RateLimited, got {other:?}"),
        }
        assert!(
            rig.dir.failures().is_empty(),
            "the run stays requested, nothing is failed"
        );
    }
}

#[tokio::test]
async fn error_codes_80003_and_80004_are_rate_limited() {
    for code in [80003, 80004] {
        let rig = Rig::new().await;
        let body =
            json!({"error": {"message": "too many calls", "type": "OAuthException", "code": code}});
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .respond_with(wiremock::ResponseTemplate::new(400).set_body_json(body))
            .mount(&rig.server)
            .await;
        rig.dir
            .set(vec![request(ACCOUNT_A, "2026-11-27", "2026-11-28")]);
        let err = rig.poll().await.unwrap_err();
        assert!(
            matches!(err, ConnectorError::RateLimited { .. }),
            "{code}: {err:?}"
        );
    }
}

#[tokio::test]
async fn a_usage_header_near_one_hundred_percent_stops_before_the_next_call() {
    let rig = Rig::new().await;
    let usage = rig.body("usage_high").replace(['\n', ' '], "");
    rig.mount_with(
        ACT_A,
        &[],
        &[],
        200,
        "account",
        &[("X-Business-Use-Case-Usage", &usage)],
    )
    .await;
    rig.mount(&format!("{ACT_A}/insights"), &[], 200, "insights_empty")
        .await;
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-27", "2026-11-28")]);

    let err = run_poll(&rig).await.unwrap_err();
    match err {
        ConnectorError::RateLimited { retry_after } => {
            assert!(
                retry_after >= Duration::from_secs(180),
                "the reported regain time: {retry_after:?}"
            );
        }
        other => panic!("expected RateLimited, got {other:?}"),
    }
    assert!(
        rig.calls()
            .await
            .iter()
            .all(|r| !r.url.path().ends_with("/insights")),
        "no further call after the header said the budget is nearly spent"
    );
}

#[tokio::test]
async fn an_inaccessible_account_is_unavailable_and_the_next_account_continues() {
    for (status, body) in [(400, "error_200"), (400, "error_10"), (403, "error_200")] {
        let rig = Rig::new().await;
        rig.mount(ACT_A, &[], status, body).await;
        rig.mount_account(ACCOUNT_B, "2026-11-27", "2026-11-28")
            .await;
        let ra = request(ACCOUNT_A, "2026-11-27", "2026-11-28");
        let rb = request(ACCOUNT_B, "2026-11-27", "2026-11-28");
        rig.dir.set(vec![ra.clone(), rb.clone()]);

        let page = run_poll(&rig).await.unwrap();
        let done = runs(&page);
        let a = done
            .iter()
            .find(|r| r.run_id == ra.run_id)
            .expect("a completion for A");
        assert_eq!(a.outcome, AdRunOutcome::AccountUnavailable);
        assert!(!a.complete && !a.access_confirmed);
        let b = done
            .iter()
            .find(|r| r.run_id == rb.run_id)
            .expect("a completion for B");
        assert_eq!(b.outcome, AdRunOutcome::Ok);
        assert!(b.complete && b.access_confirmed);
        assert!(
            days(&page).iter().all(|r| r.run_id == rb.run_id),
            "A produced no day"
        );
        assert!(rig.dir.failures().is_empty());
    }
}

#[tokio::test]
async fn development_mode_is_needs_setup() {
    let rig = Rig::new().await;
    rig.mount(ACT_A, &[], 400, "error_dev_mode").await;
    let r = request(ACCOUNT_A, "2026-11-27", "2026-11-28");
    rig.dir.set(vec![r.clone()]);
    let page = run_poll(&rig).await.unwrap();
    let done = runs(&page)
        .into_iter()
        .find(|x| x.run_id == r.run_id)
        .unwrap();
    assert_eq!(done.outcome, AdRunOutcome::NeedsSetup);
    assert!(!done.complete && !done.access_confirmed);
}

#[tokio::test]
async fn a_schema_or_version_error_reports_schema_error_for_that_run() {
    // A deprecated-version error code, and a 200 body of an unexpected shape.
    for (status, body) in [(400, "error_version"), (200, "me")] {
        let rig = Rig::new().await;
        rig.mount(ACT_A, &[], 200, "account").await;
        rig.mount(&format!("{ACT_A}/insights"), &[], status, body)
            .await;
        let r = request(ACCOUNT_A, "2026-11-27", "2026-11-28");
        rig.dir.set(vec![r.clone()]);
        let page = run_poll(&rig).await.unwrap();
        let failed = rig.dir.failures();
        assert_eq!(failed.len(), 1, "{body}");
        assert_eq!(
            (failed[0].0, failed[0].1),
            (r.run_id, FailureKind::SchemaError)
        );
        assert!(
            runs(&page).iter().all(|x| x.run_id != r.run_id),
            "no completion item"
        );
        assert!(days(&page).is_empty());
    }
}

#[tokio::test]
async fn a_paging_link_to_another_host_is_refused_and_the_token_never_goes_there() {
    let rig = Rig::new().await;
    rig.mount(ACT_A, &[], 200, "account").await;
    let body = json!({"data": [], "paging": {"next": "https://evil.example/v26.0/steal"}});
    wiremock::Mock::given(wiremock::matchers::path(format!("{ACT_A}/insights")))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(body))
        .mount(&rig.server)
        .await;
    let r = request(ACCOUNT_A, "2026-11-27", "2026-11-28");
    rig.dir.set(vec![r.clone()]);
    let page = run_poll(&rig).await.unwrap();
    assert_eq!(rig.dir.failures().len(), 1);
    assert_eq!(rig.dir.failures()[0].1, FailureKind::SchemaError);
    assert!(runs(&page).iter().all(|x| x.run_id != r.run_id));
}

#[tokio::test]
async fn only_get_requests_are_sent_and_every_call_goes_through_the_gate() {
    let rig = Rig::new().await;
    rig.mount_discovery().await;
    rig.mount_account(ACCOUNT_A, "2026-11-27", "2026-11-28")
        .await;
    rig.mount(
        &format!("/v26.0/{CAMPAIGN_1}/insights"),
        &[("fields", "reach")],
        200,
        "reach_2200000000001",
    )
    .await;
    rig.dir.set(vec![with_reach(
        request(ACCOUNT_A, "2026-11-27", "2026-11-28"),
        CAMPAIGN_1,
    )]);
    let _ = rig.poll().await.unwrap();
    let calls = rig.calls().await;
    assert!(calls.len() >= 6);
    assert!(
        calls
            .iter()
            .all(|r| r.method == wiremock::http::Method::GET),
        "read-only: GET only"
    );
    assert_eq!(
        rig.gate.admitted.lock().unwrap().len(),
        calls.len(),
        "every call is admitted by the gate"
    );
    // One pinned version in every path.
    assert!(calls.iter().all(|r| r.url.path().starts_with("/v26.0/")));
    // The token travels in the Authorization header, never in a URL (except debug_token's input).
    for r in &calls {
        let url = r.url.as_str();
        if r.url.path() != "/v26.0/debug_token" {
            assert!(
                !url.contains(support::TOKEN),
                "token in a URL: {}",
                r.url.path()
            );
        }
        assert_eq!(
            r.headers
                .get("authorization")
                .map(|v| v.to_str().unwrap().to_owned()),
            Some(format!("Bearer {}", support::TOKEN))
        );
    }
}

#[tokio::test]
async fn backfill_and_reconcile_do_nothing_and_cost_no_call() {
    let rig = Rig::new().await;
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-27", "2026-11-28")]);
    for mode in [SyncMode::Backfill, SyncMode::Reconcile] {
        let page = rig.sync_with(json!({}), mode, None).await.unwrap();
        assert!(page.done && page.items.is_empty());
    }
    assert!(rig.calls().await.is_empty());
    assert_eq!(
        rig.dir.plan_calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
async fn the_stream_is_polled_every_five_minutes_and_nothing_else_is() {
    let rig = Rig::new().await;
    let src = rig.connector.sync().unwrap();
    assert_eq!(
        src.poll_every("meta_ad_report_day"),
        Some(Duration::from_secs(300))
    );
    assert_eq!(src.poll_every("other"), None);
    assert!(
        rig.connector.actions().is_none(),
        "no ActionSink: nothing is ever written"
    );
    assert!(rig.connector.webhooks().is_none() && rig.connector.oauth().is_none());
}

// CM6a fix M1: discovery and the account read ask for `currency`; only Insights asks for
// `account_currency`.
#[tokio::test]
async fn account_requests_use_currency_and_only_insights_use_account_currency() {
    let rig = Rig::new().await;
    rig.mount_discovery().await;
    let first = rig.poll().await.unwrap();
    let found: Vec<_> = runs(&first)
        .into_iter()
        .flat_map(|r| r.accounts)
        .map(|a| (a.platform_account_id, a.currency))
        .collect();
    assert_eq!(
        found,
        vec![
            (ACCOUNT_A.to_owned(), "EUR".to_owned()),
            (ACCOUNT_B.to_owned(), "USD".to_owned())
        ]
    );
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-01", "2026-11-02")]);
    rig.mount_account(ACCOUNT_A, "2026-11-01", "2026-11-02")
        .await;
    let page = rig
        .sync_with(json!({}), SyncMode::Incremental, first.cursor)
        .await
        .unwrap();
    let done = runs(&page).pop().unwrap();
    assert_eq!(
        done.currency.as_deref(),
        Some("EUR"),
        "read from `currency`"
    );
    for call in rig.calls().await {
        let fields: Vec<String> = call
            .url
            .query_pairs()
            .find(|(k, _)| k == "fields")
            .map(|(_, v)| v.split(',').map(str::to_owned).collect())
            .unwrap_or_default();
        let path = call.url.path().to_owned();
        let spend_insights = path.ends_with("/insights") && fields.iter().any(|f| f == "spend");
        if spend_insights {
            assert!(fields.contains(&"account_currency".to_owned()), "{path}");
        } else {
            assert!(
                !fields.contains(&"account_currency".to_owned()),
                "{path}: {fields:?}"
            );
        }
    }
    assert!(rig.calls().await.iter().any(|c| {
        c.url.path().ends_with(&format!("act_{ACCOUNT_A}"))
            && c.url.query().unwrap_or_default().contains("currency")
    }));
}
