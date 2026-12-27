//! The `linkedin_ad_report_day` stream against recorded-response fakes: day rows with exact
//! money, names, chunking, reach, the 15,000 cap, authoritative or not, errors, discovery, and
//! that no token ever reaches an item, a cursor or a failure detail.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use serde_json::{Value, json};
use support::{
    ACCOUNT_A, ACCOUNT_B, CAMPAIGN_1, CAMPAIGN_2, Key, Refreshing, Rig, TOKEN, date, days, element,
    elements_body, no_secret, reach_body, request, runs, ts, with_reach,
};
use wrapt_integrations_api::ads::{AdObjectKind, AdRunKind, AdRunOutcome, FailureKind};
use wrapt_integrations_api::sdk::{Connector, ConnectorError, ItemPayload, SyncMode, SyncPage};

const ACCOUNT_PATH_A: &str = "/rest/adAccounts/5100000001";

/// A poll of the same day, after discovery ran.
async fn run_poll(rig: &Rig) -> Result<SyncPage, ConnectorError> {
    let cursor = rig.discovered_cursor().await;
    rig.sync_with(json!({}), SyncMode::Incremental, cursor)
        .await
}

fn completion(page: &SyncPage) -> wrapt_integrations_api::ads::AdReportRunV1 {
    runs(page)
        .into_iter()
        .find(|r| r.kind == AdRunKind::Report)
        .expect("a completion item")
}

#[tokio::test]
async fn analytics_rows_become_days_with_exact_money_names_and_the_run_id() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A).await;
    rig.mount_body(
        "/rest/adAnalytics",
        &[("timeGranularity", "DAILY")],
        &[],
        200,
        rig.body("adanalytics_day"),
        &[],
    )
    .await;
    let req = request(ACCOUNT_A, "2026-11-01", "2026-11-05");
    rig.dir.set(vec![req.clone()]);
    let page = run_poll(&rig).await.unwrap();
    assert!(page.done);
    let mut rows = days(&page);
    rows.sort_by(|a, b| (&a.object_id, a.date).cmp(&(&b.object_id, b.date)));
    assert_eq!(rows.len(), 3);
    let first = &rows[0];
    assert_eq!(first.platform, "linkedin");
    assert_eq!(first.ad_account_id, ACCOUNT_A);
    assert_eq!(first.object_kind, AdObjectKind::Campaign);
    assert_eq!(first.object_id, CAMPAIGN_1);
    assert_eq!(first.object_name, "MC-12 Spring Launch");
    assert_eq!(first.parent_object_id, None);
    assert_eq!(first.date, date("2026-11-02"));
    assert_eq!(first.amount_minor, 1992, "19.91833 USD, half up");
    assert_eq!((first.impressions, first.clicks), (1200, 15));
    assert_eq!(first.currency, "USD");
    assert!(first.utm_values.is_empty());
    assert_eq!(first.run_id, req.run_id);
    // An absent integer is zero; a zero cost is a zero.
    assert_eq!(rows[1].amount_minor, 0);
    assert_eq!((rows[1].impressions, rows[1].clicks), (0, 0));
    // The name comes from the second page of campaigns.
    assert_eq!(rows[2].object_id, CAMPAIGN_2);
    assert_eq!(rows[2].object_name, "Autumn Webinar");
    assert_eq!(rows[2].amount_minor, 550);

    let done = completion(&page);
    assert_eq!(done.run_id, req.run_id);
    assert_eq!(done.outcome, AdRunOutcome::Ok);
    assert!(done.complete && done.access_confirmed);
    assert_eq!(done.ad_account_id.as_deref(), Some(ACCOUNT_A));
    assert_eq!(done.currency.as_deref(), Some("USD"));
    assert_eq!(done.timezone.as_deref(), Some("UTC"));
    assert_eq!(done.levels, vec![AdObjectKind::Campaign]);
    assert_eq!(
        done.object_ids,
        vec![CAMPAIGN_1.to_owned(), CAMPAIGN_2.to_owned()]
    );
    assert_eq!(
        (done.window_from, done.window_to),
        (Some(date("2026-11-01")), Some(date("2026-11-05")))
    );
    assert!(rig.dir.failures().is_empty());
}

#[tokio::test]
async fn the_campaign_search_names_its_criteria_on_every_page_and_pages_by_token() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A).await;
    rig.mount_chunk(
        ACCOUNT_A,
        "2026-11-01",
        "2026-11-05",
        200,
        elements_body(&[]),
    )
    .await;
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-01", "2026-11-05")]);
    let page = run_poll(&rig).await.unwrap();
    assert!(page.done);
    let calls = rig
        .calls_to("/rest/adAccounts/5100000001/adCampaigns")
        .await;
    assert_eq!(calls.len(), 2, "two pages");
    for call in &calls {
        let q = call.url.query().unwrap();
        assert!(q.contains("q=search"), "{q}");
        assert!(
            q.contains("search=(status:(values:List(ACTIVE,PAUSED,ARCHIVED,COMPLETED,CANCELED,DRAFT,PENDING_DELETION,REMOVED)))"),
            "{q}"
        );
        assert!(q.contains("pageSize=1000"), "{q}");
    }
    let q2 = calls[1].url.query().unwrap();
    assert!(
        q2.contains("pageToken=camp%3Dtwo%2Ftoken%2B2"),
        "encoded, not a link: {q2}"
    );
}

#[tokio::test]
async fn the_analytics_request_uses_the_account_facet_and_restli_arguments() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A).await;
    rig.mount_chunk(
        ACCOUNT_A,
        "2026-11-01",
        "2026-11-05",
        200,
        elements_body(&[]),
    )
    .await;
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-01", "2026-11-05")]);
    run_poll(&rig).await.unwrap();
    let calls = rig.calls_to("/rest/adAnalytics").await;
    assert_eq!(calls.len(), 1);
    let q = calls[0].url.query().unwrap();
    assert!(q.contains("q=analytics"), "{q}");
    assert!(q.contains("pivot=CAMPAIGN"), "{q}");
    assert!(q.contains("timeGranularity=DAILY"), "{q}");
    assert!(
        q.contains("dateRange=(start:(year:2026,month:11,day:1),end:(year:2026,month:11,day:5))"),
        "{q}"
    );
    assert!(
        q.contains("accounts=List(urn%3Ali%3AsponsoredAccount%3A5100000001)"),
        "{q}"
    );
    assert!(
        q.contains("fields=dateRange,pivotValues,costInLocalCurrency,impressions,clicks"),
        "{q}"
    );
}

#[tokio::test]
async fn a_ninety_day_window_is_read_in_three_chunks_of_at_most_31_days() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A).await;
    for (from, to, day) in [
        ("2026-09-01", "2026-10-01", "2026-09-15"),
        ("2026-10-02", "2026-11-01", "2026-10-20"),
        ("2026-11-02", "2026-11-29", "2026-11-20"),
    ] {
        rig.mount_chunk(
            ACCOUNT_A,
            from,
            to,
            200,
            elements_body(&[element(CAMPAIGN_1, day, "1.00")]),
        )
        .await;
    }
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-09-01", "2026-11-29")]);
    let page = run_poll(&rig).await.unwrap();
    assert!(page.done);
    let mut seen: Vec<_> = days(&page).iter().map(|d| d.date.to_string()).collect();
    seen.sort();
    assert_eq!(seen, vec!["2026-09-15", "2026-10-20", "2026-11-20"]);
    assert_eq!(rig.calls_to("/rest/adAnalytics").await.len(), 3);
    assert!(completion(&page).complete);
}

#[tokio::test]
async fn an_empty_plan_makes_no_request_after_discovery() {
    let rig = Rig::new().await;
    let cursor = rig.discovered_cursor().await;
    let before = rig.calls().await.len();
    let page = rig
        .sync_with(json!({}), SyncMode::Incremental, cursor)
        .await
        .unwrap();
    assert!(page.done && page.items.is_empty());
    assert_eq!(
        rig.calls().await.len(),
        before,
        "nothing to do: no HTTP call"
    );
}

#[tokio::test]
async fn accounts_the_plan_omits_are_never_read() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A).await;
    rig.mount_chunk(
        ACCOUNT_A,
        "2026-11-01",
        "2026-11-05",
        200,
        elements_body(&[]),
    )
    .await;
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-01", "2026-11-05")]);
    run_poll(&rig).await.unwrap();
    assert!(
        rig.calls()
            .await
            .iter()
            .all(|r| !r.url.path().contains(ACCOUNT_B)
                && !r.url.query().unwrap_or("").contains(ACCOUNT_B)),
        "account B is only listed by discovery"
    );
    // A run for an account the connection's config does not allow is skipped too.
    rig.dir
        .set(vec![request(ACCOUNT_B, "2026-11-01", "2026-11-05")]);
    let cursor = rig.discovered_cursor().await;
    let before = rig.calls().await.len();
    let page = rig
        .sync_with(
            json!({"enabled_accounts": [ACCOUNT_A]}),
            SyncMode::Incremental,
            cursor,
        )
        .await
        .unwrap();
    assert!(page.items.is_empty());
    assert_eq!(rig.calls().await.len(), before);
}

// ---------------------------------------------------------------------------------------------
// Reach

#[tokio::test]
async fn reach_over_a_120_day_request_is_clamped_to_92_days_and_labelled_with_that_window() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A).await;
    rig.mount_chunk(
        ACCOUNT_A,
        "2026-11-01",
        "2026-11-05",
        200,
        elements_body(&[]),
    )
    .await;
    rig.mount_reach(
        CAMPAIGN_1,
        "2026-08-29",
        "2026-11-28",
        reach_body(CAMPAIGN_1, "2026-08-29", "2026-11-28", 4200),
    )
    .await;
    rig.dir.set(vec![with_reach(
        request(ACCOUNT_A, "2026-11-01", "2026-11-05"),
        CAMPAIGN_1,
        "2026-07-31",
        "2026-11-28",
    )]);
    let page = run_poll(&rig).await.unwrap();
    let done = completion(&page);
    assert_eq!(done.reach.len(), 1);
    let w = &done.reach[0];
    assert_eq!(w.object_id, CAMPAIGN_1);
    assert_eq!((w.from, w.to), (date("2026-08-29"), date("2026-11-28")));
    assert_eq!(w.reach, 4200);
    assert!(w.approximate, "LinkedIn's member reach is approximate");
    let call = &rig.calls_to("/rest/adAnalytics").await[1];
    let q = call.url.query().unwrap();
    assert!(q.contains("timeGranularity=ALL"), "{q}");
    assert!(
        q.contains("campaigns=List(urn%3Ali%3AsponsoredCampaign%3A7100000001)"),
        "{q}"
    );
    assert!(
        q.contains("fields=dateRange,pivotValues,approximateMemberReach"),
        "{q}"
    );
    assert!(!q.contains("accounts="), "{q}");
}

#[tokio::test]
async fn reach_for_a_short_range_uses_the_exact_range() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A).await;
    rig.mount_chunk(
        ACCOUNT_A,
        "2026-11-01",
        "2026-11-05",
        200,
        elements_body(&[]),
    )
    .await;
    rig.mount_reach(
        CAMPAIGN_1,
        "2026-11-01",
        "2026-11-20",
        reach_body(CAMPAIGN_1, "2026-11-01", "2026-11-20", 900),
    )
    .await;
    rig.dir.set(vec![with_reach(
        request(ACCOUNT_A, "2026-11-01", "2026-11-05"),
        CAMPAIGN_1,
        "2026-11-01",
        "2026-11-20",
    )]);
    let done = completion(&run_poll(&rig).await.unwrap());
    assert_eq!(
        (done.reach[0].from, done.reach[0].to, done.reach[0].reach),
        (date("2026-11-01"), date("2026-11-20"), 900)
    );
}

#[tokio::test]
async fn reach_older_than_the_daily_retention_is_not_asked_and_spend_is_unaffected() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A).await;
    rig.mount_chunk(
        ACCOUNT_A,
        "2026-11-01",
        "2026-11-05",
        200,
        elements_body(&[element(CAMPAIGN_1, "2026-11-02", "1.00")]),
    )
    .await;
    // The campaign ended on 2026-05-20: its window starts 212 days ago, beyond 180.
    rig.dir.set(vec![with_reach(
        request(ACCOUNT_A, "2026-11-01", "2026-11-05"),
        CAMPAIGN_1,
        "2026-05-01",
        "2026-05-20",
    )]);
    let page = run_poll(&rig).await.unwrap();
    assert_eq!(
        rig.calls_to("/rest/adAnalytics").await.len(),
        1,
        "no reach call"
    );
    let done = completion(&page);
    assert!(done.reach.is_empty());
    assert!(
        done.complete && done.access_confirmed,
        "spend is unaffected"
    );
    assert_eq!(days(&page).len(), 1);
}

#[tokio::test]
async fn a_reach_answer_for_another_range_is_discarded() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A).await;
    rig.mount_chunk(
        ACCOUNT_A,
        "2026-11-01",
        "2026-11-05",
        200,
        elements_body(&[]),
    )
    .await;
    // LinkedIn answers with a rounded range.
    rig.mount_reach(
        CAMPAIGN_1,
        "2026-11-01",
        "2026-11-20",
        reach_body(CAMPAIGN_1, "2026-11-01", "2026-11-30", 900),
    )
    .await;
    rig.dir.set(vec![with_reach(
        request(ACCOUNT_A, "2026-11-01", "2026-11-05"),
        CAMPAIGN_1,
        "2026-11-01",
        "2026-11-20",
    )]);
    let done = completion(&run_poll(&rig).await.unwrap());
    assert!(done.reach.is_empty());
    assert!(done.complete);
}

#[tokio::test]
async fn no_reach_data_gives_no_window() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A).await;
    rig.mount_chunk(
        ACCOUNT_A,
        "2026-11-01",
        "2026-11-05",
        200,
        elements_body(&[]),
    )
    .await;
    rig.mount_reach(CAMPAIGN_1, "2026-11-01", "2026-11-20", elements_body(&[]))
        .await;
    rig.dir.set(vec![with_reach(
        request(ACCOUNT_A, "2026-11-01", "2026-11-05"),
        CAMPAIGN_1,
        "2026-11-01",
        "2026-11-20",
    )]);
    let done = completion(&run_poll(&rig).await.unwrap());
    assert!(done.reach.is_empty());
}

// ---------------------------------------------------------------------------------------------
// Authority

#[tokio::test]
async fn a_chunk_at_the_15000_element_cap_makes_the_run_partial_not_complete() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A).await;
    let rows: Vec<Value> = (0..15_000)
        .map(|i| element(&format!("{}", 7_200_000_000_u64 + i), "2026-11-02", "0.01"))
        .collect();
    rig.mount_chunk(
        ACCOUNT_A,
        "2026-11-01",
        "2026-11-05",
        200,
        elements_body(&rows),
    )
    .await;
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-01", "2026-11-05")]);
    let page = run_poll(&rig).await.unwrap();
    assert_eq!(days(&page).len(), 15_000, "what was read is kept");
    let done = completion(&page);
    assert_eq!(done.outcome, AdRunOutcome::Partial);
    assert!(!done.complete, "never authoritative");
    assert!(done.access_confirmed);
}

#[tokio::test]
async fn an_empty_result_with_a_successful_account_read_is_authoritative_with_zero_rows() {
    for body in [elements_body(&[]), String::new()] {
        let rig = Rig::new().await;
        rig.mount_account(ACCOUNT_A).await;
        rig.mount_chunk(ACCOUNT_A, "2026-11-01", "2026-11-05", 200, body)
            .await;
        rig.dir
            .set(vec![request(ACCOUNT_A, "2026-11-01", "2026-11-05")]);
        let page = run_poll(&rig).await.unwrap();
        assert!(days(&page).is_empty());
        let done = completion(&page);
        assert_eq!(done.outcome, AdRunOutcome::Ok);
        assert!(done.complete && done.access_confirmed);
        assert!(done.object_ids.is_empty());
    }
}

// Only an empty body or `elements: []` is an empty result; any other answer without an
// `elements` list is a schema error for the run and zeroes nothing.
#[tokio::test]
async fn an_answer_without_an_elements_list_is_a_schema_error_not_an_empty_result() {
    for body in [
        "{}",
        r#"{"message":"unexpected"}"#,
        r#"{"elements":null}"#,
        r#"{"elements":{}}"#,
        "[]",
        "null",
    ] {
        let rig = Rig::new().await;
        rig.mount_account(ACCOUNT_A).await;
        rig.mount_chunk(ACCOUNT_A, "2026-11-01", "2026-11-05", 200, body.to_owned())
            .await;
        let req = request(ACCOUNT_A, "2026-11-01", "2026-11-05");
        rig.dir.set(vec![req.clone()]);
        let page = run_poll(&rig).await.unwrap();
        assert!(days(&page).is_empty(), "{body}");
        assert!(
            runs(&page)
                .iter()
                .all(|r| r.kind != wrapt_integrations_api::ads::AdRunKind::Report),
            "no completion (no zeroing) for {body}"
        );
        assert_eq!(
            rig.dir
                .failures()
                .iter()
                .map(|f| (f.0, f.1))
                .collect::<Vec<_>>(),
            vec![(req.run_id, FailureKind::SchemaError)],
            "{body}"
        );
    }
}

#[tokio::test]
async fn an_empty_result_with_a_refused_account_read_is_unavailable_and_not_authoritative() {
    let rig = Rig::new().await;
    rig.mount(ACCOUNT_PATH_A, &[], 403, "error_forbidden").await;
    rig.dir.set(vec![
        request(ACCOUNT_A, "2026-11-01", "2026-11-05"),
        request(ACCOUNT_B, "2026-11-01", "2026-11-05"),
    ]);
    rig.mount_account(ACCOUNT_B).await;
    rig.mount_chunk(
        ACCOUNT_B,
        "2026-11-01",
        "2026-11-05",
        200,
        elements_body(&[]),
    )
    .await;
    let page = run_poll(&rig).await.unwrap();
    let all = runs(&page);
    let reports: Vec<_> = all.iter().filter(|r| r.kind == AdRunKind::Report).collect();
    assert_eq!(reports.len(), 2, "the other account continues");
    let a = reports
        .iter()
        .find(|r| r.ad_account_id.as_deref() == Some(ACCOUNT_A))
        .unwrap();
    assert_eq!(a.outcome, AdRunOutcome::AccountUnavailable);
    assert!(!a.complete && !a.access_confirmed);
    assert!(a.object_ids.is_empty() && a.reach.is_empty());
    let b = reports
        .iter()
        .find(|r| r.ad_account_id.as_deref() == Some(ACCOUNT_B))
        .unwrap();
    assert!(b.complete && b.access_confirmed);
    assert!(days(&page).is_empty());
}

#[tokio::test]
async fn a_missing_account_is_unavailable_too() {
    let rig = Rig::new().await;
    rig.mount(ACCOUNT_PATH_A, &[], 404, "error_forbidden").await;
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-01", "2026-11-05")]);
    let done = completion(&run_poll(&rig).await.unwrap());
    assert_eq!(done.outcome, AdRunOutcome::AccountUnavailable);
}

#[tokio::test]
async fn a_refused_reporting_read_after_a_working_account_read_needs_setup() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A).await;
    rig.mount_chunk(
        ACCOUNT_A,
        "2026-11-01",
        "2026-11-05",
        403,
        rig.body("error_forbidden"),
    )
    .await;
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-01", "2026-11-05")]);
    let page = run_poll(&rig).await.unwrap();
    let done = completion(&page);
    assert_eq!(done.outcome, AdRunOutcome::NeedsSetup);
    assert!(!done.complete);
    assert!(done.access_confirmed, "the account read worked in this run");
    assert!(days(&page).is_empty());
}

// ---------------------------------------------------------------------------------------------
// Errors

#[tokio::test]
async fn throttling_keeps_the_run_requested_and_reports_nothing() {
    for status in [429_u16, 503] {
        let rig = Rig::new().await;
        rig.mount_body(
            ACCOUNT_PATH_A,
            &[],
            &[],
            status,
            rig.body("error_throttled"),
            &[("Retry-After", "90")],
        )
        .await;
        rig.dir
            .set(vec![request(ACCOUNT_A, "2026-11-01", "2026-11-05")]);
        let err = run_poll(&rig).await.unwrap_err();
        assert_eq!(
            err,
            ConnectorError::RateLimited {
                retry_after: std::time::Duration::from_secs(90)
            },
            "{status}"
        );
        assert!(rig.dir.failures().is_empty(), "the run stays requested");
    }
}

#[tokio::test]
async fn a_dead_token_fails_every_requested_run_and_is_an_invalid_grant() {
    let rig = Rig::new().await;
    rig.mount(ACCOUNT_PATH_A, &[], 401, "error_unauthorized")
        .await;
    let r1 = request(ACCOUNT_A, "2026-11-01", "2026-11-05");
    let r2 = request(ACCOUNT_B, "2026-11-01", "2026-11-05");
    rig.dir.set(vec![r1.clone(), r2.clone()]);
    let err = run_poll(&rig).await.unwrap_err();
    assert!(matches!(err, ConnectorError::InvalidGrant(_)), "{err:?}");
    let failed = rig.dir.failures();
    assert_eq!(failed.len(), 2);
    assert!(
        failed
            .iter()
            .all(|(_, k, _)| *k == FailureKind::TokenInvalid)
    );
    let ids: Vec<_> = failed.iter().map(|f| f.0).collect();
    assert!(ids.contains(&r1.run_id) && ids.contains(&r2.run_id));
    for (_, _, detail) in &failed {
        assert!(no_secret(detail) && !detail.contains("revoked by the user"));
    }
    assert!(no_secret(&format!("{err:?} {err}")));
}

#[tokio::test]
async fn a_401_that_a_refresh_fixes_keeps_the_run_and_its_rows() {
    let rig = Rig::new().await;
    let new = "AQX-fictional-second-token";
    rig.mount_discovery().await;
    // The first token is refused everywhere; the refreshed one works.
    for (p, name) in [
        (ACCOUNT_PATH_A.to_owned(), "adaccount"),
        (format!("{ACCOUNT_PATH_A}/adCampaigns"), "adcampaigns_page2"),
    ] {
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(p))
            .and(wiremock::matchers::header(
                "authorization",
                format!("Bearer {new}"),
            ))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_raw(rig.body(name), "application/json"),
            )
            .mount(&rig.server)
            .await;
    }
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/rest/adAnalytics"))
        .and(wiremock::matchers::header(
            "authorization",
            format!("Bearer {new}"),
        ))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_raw(
            elements_body(&[element(CAMPAIGN_2, "2026-11-02", "2.00")]),
            "application/json",
        ))
        .mount(&rig.server)
        .await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/rest/adAccounts/5100000001"))
        .respond_with(
            wiremock::ResponseTemplate::new(401)
                .set_body_raw(rig.body("error_unauthorized"), "application/json"),
        )
        .mount(&rig.server)
        .await;
    let tokens = Refreshing::new(&[TOKEN, new]);
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-01", "2026-11-05")]);
    let ctx = rig.ctx_with(json!({}), json!({}), tokens.clone());
    // Discovery runs with the first token (its mock does not check the header) and the account
    // read is then refused once.
    let page = rig.sync_ctx(&ctx, None, Rig::budget()).await.unwrap();
    assert_eq!(days(&page).len(), 1, "the run kept going after the refresh");
    assert!(completion(&page).complete);
    assert!(rig.dir.failures().is_empty());
    assert_eq!(
        tokens
            .rejected_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[tokio::test]
async fn a_schema_break_is_reported_for_that_run_only() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A).await;
    rig.mount_account(ACCOUNT_B).await;
    rig.mount_chunk(
        ACCOUNT_A,
        "2026-11-01",
        "2026-11-05",
        200,
        json!({"elements": [{"pivotValues": ["urn:li:sponsoredCampaign:7100000001"]}]}).to_string(),
    )
    .await;
    rig.mount_chunk(
        ACCOUNT_B,
        "2026-11-01",
        "2026-11-05",
        200,
        elements_body(&[element(CAMPAIGN_2, "2026-11-02", "3.00")]),
    )
    .await;
    let r1 = request(ACCOUNT_A, "2026-11-01", "2026-11-05");
    let r2 = request(ACCOUNT_B, "2026-11-01", "2026-11-05");
    rig.dir.set(vec![r1.clone(), r2.clone()]);
    let page = run_poll(&rig).await.unwrap();
    let failed = rig.dir.failures();
    assert_eq!(failed.len(), 1);
    assert_eq!(
        (failed[0].0, failed[0].1),
        (r1.run_id, FailureKind::SchemaError)
    );
    assert_eq!(days(&page).len(), 1);
    assert_eq!(days(&page)[0].run_id, r2.run_id);
    let reports: Vec<_> = runs(&page)
        .into_iter()
        .filter(|r| r.kind == AdRunKind::Report)
        .collect();
    assert_eq!(reports.len(), 1, "no completion for the broken run");
    assert_eq!(reports[0].run_id, r2.run_id);
}

#[tokio::test]
async fn a_version_error_is_a_schema_failure_with_no_body_in_the_detail() {
    let rig = Rig::new().await;
    rig.mount(ACCOUNT_PATH_A, &[], 400, "error_version").await;
    let r1 = request(ACCOUNT_A, "2026-11-01", "2026-11-05");
    rig.dir.set(vec![r1.clone()]);
    run_poll(&rig).await.unwrap();
    let failed = rig.dir.failures();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].1, FailureKind::SchemaError);
    assert!(!failed[0].2.contains("202401"), "{}", failed[0].2);
}

#[tokio::test]
async fn a_malformed_cost_is_a_schema_error_not_a_zero() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A).await;
    for bad in ["1e3", "", "x"] {
        rig.server.reset().await;
        rig.mount_account(ACCOUNT_A).await;
        rig.mount_chunk(
            ACCOUNT_A,
            "2026-11-01",
            "2026-11-05",
            200,
            elements_body(&[element(CAMPAIGN_1, "2026-11-02", bad)]),
        )
        .await;
        rig.dir
            .set(vec![request(ACCOUNT_A, "2026-11-01", "2026-11-05")]);
        let page = run_poll(&rig).await.unwrap();
        assert!(days(&page).is_empty(), "{bad}");
        assert!(
            rig.dir
                .failures()
                .iter()
                .any(|f| f.1 == FailureKind::SchemaError),
            "{bad}"
        );
        rig.dir.failures.lock().unwrap().clear();
    }
}

// ---------------------------------------------------------------------------------------------
// Discovery, bindings, hygiene

#[tokio::test]
async fn discovery_emits_account_facts_and_the_stored_token_expiry_once_a_day() {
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
        && d.platform == "linkedin"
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
        ("Acme Ads", "USD", "UTC", "active")
    );
    let b = accounts
        .iter()
        .find(|a| a.platform_account_id == ACCOUNT_B)
        .unwrap();
    assert_eq!(
        (b.currency.as_str(), b.status.as_str()),
        ("EUR", "disabled")
    );
    for d in &found {
        assert_eq!(
            d.token_expires_at,
            Some(ts("2027-01-15T08:00:00Z")),
            "from the stored expiry"
        );
    }
    // Page two was asked for by its token.
    let calls = rig.calls_to("/rest/adAccounts").await;
    assert_eq!(calls.len(), 2);
    assert!(
        calls[1]
            .url
            .query()
            .unwrap()
            .contains("pageToken=page%3Dtwo%2Ftoken%2B1")
    );

    // The same day again: no discovery, no call.
    let before = rig.calls().await.len();
    let again = rig
        .sync_with(json!({}), SyncMode::Incremental, first.cursor.clone())
        .await
        .unwrap();
    assert!(runs(&again).is_empty());
    assert_eq!(rig.calls().await.len(), before);

    // The next day discovers again.
    let mut ctx = rig.ctx(json!({}));
    ctx.now = ts("2026-11-30T10:00:00Z");
    let next = rig
        .sync_ctx(&ctx, first.cursor, Rig::budget())
        .await
        .unwrap();
    assert_eq!(runs(&next).len(), 2);
}

#[tokio::test]
async fn an_older_token_raises_the_existing_expiry_warning_window() {
    let rig = Rig::new().await;
    rig.mount_discovery().await;
    // Three days left: Campaigns' 3-day Inbox item fires from this value.
    let ctx = rig.ctx_with(
        json!({}),
        json!({"refresh_token": false, "access_expires_at": "2026-12-02T10:00:00Z"}),
        Arc::new(Key(TOKEN.to_owned())),
    );
    let page = rig.sync_ctx(&ctx, None, Rig::budget()).await.unwrap();
    for d in runs(&page) {
        assert_eq!(d.token_expires_at, Some(ts("2026-12-02T10:00:00Z")));
    }
}

#[tokio::test]
async fn with_app_credentials_discovery_reports_linkedins_own_expiry() {
    let rig = Rig::with_client().await;
    rig.mount_discovery().await;
    rig.mount_post("/oauth/v2/introspectToken", 200, "introspect_active")
        .await;
    let page = rig.poll().await.unwrap();
    for d in runs(&page) {
        assert_eq!(d.token_expires_at, Some(ts("2027-01-15T08:00:00Z")));
    }
    // A failed introspection is not fatal: the stored expiry is used.
    let rig = Rig::with_client().await;
    rig.mount_discovery().await;
    rig.mount_post("/oauth/v2/introspectToken", 500, "introspect_inactive")
        .await;
    let page = rig.poll().await.unwrap();
    assert_eq!(runs(&page).len(), 2);
}

#[tokio::test]
async fn discovery_honours_enabled_accounts() {
    let rig = Rig::new().await;
    rig.mount_discovery().await;
    let page = rig
        .sync_with(
            json!({"enabled_accounts": [ACCOUNT_B]}),
            SyncMode::Incremental,
            None,
        )
        .await
        .unwrap();
    let accounts: Vec<_> = runs(&page)
        .iter()
        .flat_map(|r| r.accounts.clone())
        .collect();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].platform_account_id, ACCOUNT_B);
}

#[tokio::test]
async fn a_dead_token_in_discovery_also_fails_the_requested_runs() {
    let rig = Rig::new().await;
    rig.mount("/rest/adAccounts", &[], 401, "error_unauthorized")
        .await;
    let r1 = request(ACCOUNT_A, "2026-11-01", "2026-11-05");
    rig.dir.set(vec![r1.clone()]);
    let err = rig.poll().await.unwrap_err();
    assert!(matches!(err, ConnectorError::InvalidGrant(_)));
    assert_eq!(rig.dir.failures().len(), 1);
    assert_eq!(rig.dir.failures()[0].1, FailureKind::TokenInvalid);
}

#[tokio::test]
async fn every_ad_item_carries_the_binding_of_its_account() {
    let rig = Rig::new().await;
    rig.mount_discovery().await;
    rig.mount_account(ACCOUNT_A).await;
    rig.mount_chunk(
        ACCOUNT_A,
        "2026-11-01",
        "2026-11-05",
        200,
        elements_body(&[element(CAMPAIGN_1, "2026-11-02", "1.00")]),
    )
    .await;
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-01", "2026-11-05")]);
    let page = rig.poll().await.unwrap();
    let (discoveries, others): (Vec<_>, Vec<_>) = page.items.iter().partition(
        |i| matches!(&i.payload, ItemPayload::AdReportRun(r) if r.kind == AdRunKind::Discovery),
    );
    let mut bound: Vec<_> = discoveries
        .iter()
        .map(|i| i.binding.clone().unwrap())
        .collect();
    bound.sort();
    assert_eq!(
        bound,
        vec![
            ("linkedin_ad_account".to_owned(), ACCOUNT_A.to_owned()),
            ("linkedin_ad_account".to_owned(), ACCOUNT_B.to_owned()),
        ]
    );
    assert_eq!(others.len(), 2, "a day and a completion");
    for item in others {
        assert_eq!(
            item.binding,
            Some(("linkedin_ad_account".to_owned(), ACCOUNT_A.to_owned())),
            "{}",
            item.subject_key
        );
    }
}

#[tokio::test]
async fn only_get_requests_are_sent_every_call_is_gated_and_no_secret_is_anywhere() {
    let rig = Rig::new().await;
    rig.mount_discovery().await;
    rig.mount_account(ACCOUNT_A).await;
    rig.mount_chunk(
        ACCOUNT_A,
        "2026-11-01",
        "2026-11-05",
        200,
        elements_body(&[element(CAMPAIGN_1, "2026-11-02", "1.00")]),
    )
    .await;
    rig.mount_reach(
        CAMPAIGN_1,
        "2026-11-01",
        "2026-11-20",
        reach_body(CAMPAIGN_1, "2026-11-01", "2026-11-20", 900),
    )
    .await;
    rig.dir.set(vec![with_reach(
        request(ACCOUNT_A, "2026-11-01", "2026-11-05"),
        CAMPAIGN_1,
        "2026-11-01",
        "2026-11-20",
    )]);
    let page = rig.poll().await.unwrap();
    let calls = rig.calls().await;
    assert!(calls.len() >= 6);
    assert!(
        calls
            .iter()
            .all(|r| r.method == wiremock::http::Method::GET),
        "read-only"
    );
    assert_eq!(rig.gate.admitted.lock().unwrap().len(), calls.len());
    for r in &calls {
        assert!(r.url.path().starts_with("/rest/"));
        assert!(!r.url.as_str().contains(TOKEN));
        assert_eq!(r.headers.get("linkedin-version").unwrap(), "202611");
        assert_eq!(r.headers.get("x-restli-protocol-version").unwrap(), "2.0.0");
        assert_eq!(
            r.headers.get("authorization").unwrap().to_str().unwrap(),
            format!("Bearer {TOKEN}")
        );
    }
    // Serialised values: items, cursor, failures.
    let items = serde_json::to_string(
        &page
            .items
            .iter()
            .map(|i| match &i.payload {
                ItemPayload::AdReportDay(d) => serde_json::to_value(&**d).unwrap(),
                ItemPayload::AdReportRun(r) => serde_json::to_value(&**r).unwrap(),
                _ => Value::Null,
            })
            .collect::<Vec<_>>(),
    )
    .unwrap();
    assert!(no_secret(&items) && !items.contains("access_token"));
    assert!(no_secret(&page.cursor.unwrap().to_string()));
}

#[tokio::test]
async fn backfill_and_reconcile_do_nothing_and_cost_no_call() {
    let rig = Rig::new().await;
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-01", "2026-11-05")]);
    for mode in [SyncMode::Backfill, SyncMode::Reconcile] {
        let page = rig.sync_with(json!({}), mode, None).await.unwrap();
        assert!(page.items.is_empty() && page.done);
    }
    assert!(rig.calls().await.is_empty());
}

#[tokio::test]
async fn the_stream_is_polled_every_five_minutes_and_nothing_else_is() {
    let rig = Rig::new().await;
    let source = rig.connector.sync().unwrap();
    assert_eq!(
        source.poll_every("linkedin_ad_report_day"),
        Some(std::time::Duration::from_secs(300))
    );
    assert_eq!(source.poll_every("other"), None);
    let err = rig
        .connector
        .sync()
        .unwrap()
        .sync(
            &rig.ctx(json!({})),
            "other",
            SyncMode::Incremental,
            None,
            Rig::budget(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ConnectorError::Permanent { code, .. } if code == "unknown_stream"));
}
