//! The `google_ad_report_day` stream against a wiremock Google Ads API and token endpoint with
//! recorded, fictional fixtures.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use serde_json::{Value, json};
use support::{
    ACCESS_TOKEN, ACCOUNT, REFRESH_TOKEN, Rig, campaign_body, date, days, fixture, later, now,
    request, resting, runs, with_reach,
};
use wrapt_integrations_api::ads::{AdObjectKind, AdRunKind, AdRunOutcome, FailureKind};
use wrapt_integrations_api::dto::{ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    Budget, ConnCtx, ConnectionInfo, Connector, ConnectorError, SyncMode,
};

const FROM_CAMPAIGN: &str = "FROM campaign";

async fn sync_at(
    rig: &Rig,
    at: wrapt_core::time::Timestamp,
    cursor: Option<Value>,
) -> Result<wrapt_integrations_api::sdk::SyncPage, ConnectorError> {
    let ctx = rig.ctx_at(json!({}), at);
    rig.connector
        .sync()
        .expect("a sync source")
        .sync(
            &ctx,
            "google_ad_report_day",
            SyncMode::Incremental,
            cursor,
            Rig::budget(),
        )
        .await
}

async fn mount_day_report(rig: &Rig) {
    rig.mount_basics().await;
    rig.mount_search_has(ACCOUNT, FROM_CAMPAIGN, 200, fixture("report_campaign"))
        .await;
}

fn report_count(page: &wrapt_integrations_api::sdk::SyncPage) -> usize {
    runs(page)
        .iter()
        .filter(|r| r.kind == AdRunKind::Report)
        .count()
}

fn one(max_pages: u32) -> Budget {
    Budget {
        max_pages,
        ..Rig::budget()
    }
}

#[tokio::test]
async fn a_day_read_turns_campaign_rows_into_items_with_exact_money_and_the_run_id() {
    let rig = Rig::new().await;
    mount_day_report(&rig).await;
    let req = request(ACCOUNT, "2026-11-27", "2026-11-28");
    rig.dir.set(vec![req.clone()]);

    let page = rig.sync_with(json!({}), resting()).await.unwrap();
    let rows = days(&page);
    assert_eq!(
        rows.len(),
        3,
        "two batches: two days of one campaign, one of another"
    );
    let find = |obj: &str, d: &str| {
        rows.iter()
            .find(|r| r.object_id == obj && r.date == date(d))
            .unwrap_or_else(|| panic!("row {obj} {d}"))
            .clone()
    };
    let a = find("3300000001", "2026-11-27");
    assert_eq!(a.amount_minor, 1234, "12.34 EUR is 1234 cents");
    assert_eq!(a.currency, "EUR");
    assert_eq!((a.impressions, a.clicks), (1000, 20));
    assert_eq!(a.object_name, "MC-12 Spring Launch");
    assert_eq!(a.object_kind, AdObjectKind::Campaign);
    assert_eq!(a.platform, "google");
    assert_eq!(a.ad_account_id, ACCOUNT);
    assert_eq!(a.parent_object_id, None);
    assert_eq!(
        find("3300000001", "2026-11-28").amount_minor,
        7,
        "0.07 is 7 cents"
    );
    assert_eq!(find("3300000002", "2026-11-27").amount_minor, 123_450);
    assert!(rows.iter().all(|r| r.run_id == req.run_id));
    let item = page
        .items
        .iter()
        .find(|i| i.subject_key == format!("google:{ACCOUNT}:3300000001:2026-11-27"))
        .expect("the subject key");
    assert_eq!(
        item.binding,
        Some(("google_ad_account".to_owned(), ACCOUNT.to_owned()))
    );
}

#[tokio::test]
async fn utm_campaign_values_come_from_the_template_and_the_suffix_deduplicated() {
    let rig = Rig::new().await;
    mount_day_report(&rig).await;
    rig.dir
        .set(vec![request(ACCOUNT, "2026-11-27", "2026-11-28")]);

    let page = rig.sync_with(json!({}), resting()).await.unwrap();
    let rows = days(&page);
    let utm = |obj: &str| {
        rows.iter()
            .find(|r| r.object_id == obj)
            .unwrap()
            .utm_values
            .clone()
    };
    assert_eq!(
        utm("3300000001"),
        vec!["spring-launch"],
        "the template and the suffix agree: one value"
    );
    assert_eq!(
        utm("3300000002"),
        vec!["brand-a", "brand-b"],
        "different values are both passed"
    );
}

#[tokio::test]
async fn the_completion_is_authoritative_with_explicit_levels_and_account_facts() {
    let rig = Rig::new().await;
    mount_day_report(&rig).await;
    let req = request(ACCOUNT, "2026-11-27", "2026-11-28");
    rig.dir.set(vec![req.clone()]);

    let page = rig.sync_with(json!({}), resting()).await.unwrap();
    assert!(page.done);
    let report: Vec<_> = runs(&page)
        .into_iter()
        .filter(|r| r.kind == AdRunKind::Report)
        .collect();
    assert_eq!(report.len(), 1);
    let done = &report[0];
    assert_eq!(done.run_id, req.run_id);
    assert_eq!(done.outcome, AdRunOutcome::Ok);
    assert!(done.complete && done.access_confirmed);
    assert_eq!(done.levels, vec![AdObjectKind::Campaign]);
    assert_eq!(done.ad_account_id.as_deref(), Some(ACCOUNT));
    assert_eq!(
        (done.window_from, done.window_to),
        (Some(date("2026-11-27")), Some(date("2026-11-28")))
    );
    assert_eq!(done.currency.as_deref(), Some("EUR"));
    assert_eq!(done.timezone.as_deref(), Some("Europe/Berlin"));
    assert!(done.reach.is_empty());
    let mut ids = done.object_ids.clone();
    ids.sort();
    assert_eq!(ids, ["3300000001", "3300000002"]);
    let last = page.items.last().unwrap();
    assert_eq!(
        last.subject_key,
        format!("google:{ACCOUNT}:run:{}", req.run_id),
        "the completion is the last item"
    );
}

#[tokio::test]
async fn an_empty_report_with_confirmed_access_is_an_authoritative_zero() {
    let rig = Rig::new().await;
    rig.mount_basics().await;
    rig.mount_search_has(ACCOUNT, FROM_CAMPAIGN, 200, fixture("report_empty"))
        .await;
    rig.dir
        .set(vec![request(ACCOUNT, "2026-11-27", "2026-11-28")]);

    let page = rig.sync_with(json!({}), resting()).await.unwrap();
    assert!(days(&page).is_empty());
    let done = runs(&page).pop().unwrap();
    assert!(done.complete && done.access_confirmed);
    assert!(done.object_ids.is_empty());
}

#[tokio::test]
async fn an_empty_plan_makes_no_call_and_discovery_runs_once_a_day() {
    let rig = Rig::new().await;
    rig.mount_token(200, "token").await;
    rig.mount_accessible(200, "accessible_manager_only").await;
    rig.mount_search("9990000001", None, "FROM customer", 200, "customer_manager")
        .await;
    rig.mount_search(
        "9990000001",
        Some("9990000001"),
        "FROM customer_client",
        200,
        "customer_clients",
    )
    .await;

    let first = rig.sync_with(json!({}), None).await.unwrap();
    let found: Vec<_> = runs(&first)
        .into_iter()
        .filter(|r| r.kind == AdRunKind::Discovery)
        .collect();
    let ids: Vec<_> = found
        .iter()
        .map(|r| r.accounts[0].platform_account_id.as_str())
        .collect();
    assert_eq!(
        ids,
        ["1110000001", "2220000001", "2220000004"],
        "one item per advertiser"
    );
    assert_eq!(found[1].accounts[0].currency, "JPY");
    assert_eq!(found[1].accounts[0].timezone, "Asia/Tokyo");
    for item in &first.items {
        assert_eq!(
            item.binding.as_ref().map(|b| b.0.as_str()),
            Some("google_ad_account")
        );
    }
    let calls_after_first = rig.calls().await.len();

    let second = rig
        .sync_with(json!({}), first.cursor.clone())
        .await
        .unwrap();
    assert!(second.items.is_empty(), "the same day: no discovery again");
    assert!(second.done);
    assert_eq!(
        rig.calls().await.len(),
        calls_after_first,
        "an empty plan costs no call"
    );
    let cursor = first.cursor.unwrap();
    assert_eq!(cursor["routes"]["2220000001"], "9990000001");
}

#[tokio::test]
async fn a_window_is_read_in_chunks_of_ten_days_and_completes_after_the_last() {
    let rig = Rig::new().await;
    rig.mount_basics().await;
    for (from, to, day) in [
        ("2026-11-01", "2026-11-10", "2026-11-03"),
        ("2026-11-11", "2026-11-20", "2026-11-12"),
        ("2026-11-21", "2026-11-25", "2026-11-25"),
    ] {
        rig.mount_search_has(
            ACCOUNT,
            &format!("BETWEEN '{from}' AND '{to}'"),
            200,
            campaign_body(&[("3300000001", day, "1000000")]),
        )
        .await;
    }
    rig.dir
        .set(vec![request(ACCOUNT, "2026-11-01", "2026-11-25")]);

    let page = rig.sync_with(json!({}), resting()).await.unwrap();
    assert!(page.done);
    let got: Vec<_> = days(&page).iter().map(|d| d.date.to_string()).collect();
    assert_eq!(got, ["2026-11-03", "2026-11-12", "2026-11-25"]);
    assert_eq!(report_count(&page), 1);
    let campaign_queries: Vec<_> = rig
        .queries()
        .await
        .into_iter()
        .filter(|q| q.contains(FROM_CAMPAIGN))
        .collect();
    assert_eq!(campaign_queries.len(), 3, "one searchStream per chunk");
    assert!(campaign_queries.iter().all(|q| q.starts_with("SELECT")));
}

#[tokio::test]
async fn a_small_budget_resumes_by_chunk_with_a_cursor_that_holds_no_token() {
    let rig = Rig::new().await;
    rig.mount_basics().await;
    for (from, to, day) in [
        ("2026-11-01", "2026-11-10", "2026-11-03"),
        ("2026-11-11", "2026-11-20", "2026-11-12"),
        ("2026-11-21", "2026-11-25", "2026-11-25"),
    ] {
        rig.mount_search_has(
            ACCOUNT,
            &format!("BETWEEN '{from}' AND '{to}'"),
            200,
            campaign_body(&[("3300000001", day, "1000000")]),
        )
        .await;
    }
    rig.dir
        .set(vec![request(ACCOUNT, "2026-11-01", "2026-11-25")]);

    let (mut cursor, mut all, mut completions, mut polls) = (resting(), Vec::new(), 0, 0);
    loop {
        polls += 1;
        assert!(polls <= 10, "no progress");
        let page = rig.sync_budget(json!({}), cursor, one(1)).await.unwrap();
        all.extend(days(&page).into_iter().map(|d| d.date.to_string()));
        completions += report_count(&page);
        let saved = page.cursor.clone().unwrap().to_string();
        assert!(
            !saved.contains(REFRESH_TOKEN) && !saved.contains(ACCESS_TOKEN),
            "no token in {saved}"
        );
        if page.done {
            break;
        }
        assert_eq!(completions, 0, "no completion before the last chunk");
        cursor = page.cursor;
    }
    assert_eq!(completions, 1);
    assert_eq!(all, ["2026-11-03", "2026-11-12", "2026-11-25"]);
    let chunk_reads = rig
        .queries()
        .await
        .iter()
        .filter(|q| q.contains(FROM_CAMPAIGN))
        .count();
    assert_eq!(chunk_reads, 3, "each chunk read exactly once");
}

#[tokio::test]
async fn reordered_rows_and_changed_membership_between_polls_never_lose_a_day_or_complete_early() {
    let rig = Rig::new().await;
    rig.mount_basics().await;
    rig.mount_search_has(
        ACCOUNT,
        "BETWEEN '2026-11-01' AND '2026-11-10'",
        200,
        campaign_body(&[
            ("3300000001", "2026-11-01", "1000000"),
            ("3300000002", "2026-11-01", "2000000"),
            ("3300000001", "2026-11-05", "3000000"),
        ]),
    )
    .await;
    rig.dir
        .set(vec![request(ACCOUNT, "2026-11-01", "2026-11-20")]);

    // Account read and the first chunk.
    let first = rig.sync_budget(json!({}), resting(), one(2)).await.unwrap();
    assert!(!first.done);
    assert_eq!(days(&first).len(), 3);
    assert_eq!(report_count(&first), 0);

    // Between the polls the second chunk's rows come in another order and with another set
    // of campaigns than anything the first poll saw.
    rig.mount_search_has(
        ACCOUNT,
        "BETWEEN '2026-11-11' AND '2026-11-20'",
        200,
        campaign_body(&[
            ("3300000003", "2026-11-20", "4000000"),
            ("3300000001", "2026-11-11", "5000000"),
            ("3300000002", "2026-11-15", "6000000"),
        ]),
    )
    .await;
    let second = rig
        .sync_with(json!({}), first.cursor.clone())
        .await
        .unwrap();
    assert!(second.done);
    assert_eq!(report_count(&second), 1);

    let mut keys: Vec<String> = first
        .items
        .iter()
        .chain(second.items.iter())
        .filter(|i| !i.subject_key.contains(":run:"))
        .map(|i| i.subject_key.clone())
        .collect();
    keys.sort();
    let unique = keys.len();
    keys.dedup();
    assert_eq!(keys.len(), unique, "no day twice");
    assert_eq!(unique, 6, "every day of both chunks, none lost");
    let done = runs(&second).pop().unwrap();
    assert_eq!(done.object_ids, ["3300000001", "3300000002", "3300000003"]);
    let first_chunk_reads = rig
        .queries()
        .await
        .iter()
        .filter(|q| q.contains("BETWEEN '2026-11-01' AND '2026-11-10'"))
        .count();
    assert_eq!(first_chunk_reads, 1, "the first chunk is never re-read");
}

#[tokio::test]
async fn a_throttle_keeps_the_chunks_already_emitted_and_reports_throttled() {
    let rig = Rig::new().await;
    rig.mount_basics().await;
    rig.mount_search_has(
        ACCOUNT,
        "BETWEEN '2026-11-01' AND '2026-11-10'",
        200,
        campaign_body(&[("3300000001", "2026-11-02", "1000000")]),
    )
    .await;
    rig.mount_search_has(
        ACCOUNT,
        "BETWEEN '2026-11-11' AND '2026-11-20'",
        429,
        fixture("error_quota_short"),
    )
    .await;
    let req = request(ACCOUNT, "2026-11-01", "2026-11-20");
    rig.dir.set(vec![req.clone()]);

    let page = rig.sync_with(json!({}), resting()).await.unwrap();
    assert!(!page.done);
    assert_eq!(days(&page).len(), 1, "the first chunk is kept");
    assert_eq!(report_count(&page), 0);
    assert_eq!(
        rig.dir.failures.lock().unwrap()[0].1,
        FailureKind::Throttled
    );
    let cursor = page.cursor.unwrap();
    assert_eq!(
        cursor["run"]["next"], "2026-11-11",
        "it resumes at the chunk that failed"
    );

    // With nothing emitted the throttle is the error, with Google's delay (after the deadline).
    let again = sync_at(&rig, later(31), Some(cursor)).await.unwrap_err();
    assert!(
        matches!(again, ConnectorError::RateLimited { retry_after } if retry_after == Duration::from_secs(30)),
        "{again:?}"
    );
}

#[tokio::test]
async fn a_daily_quota_and_a_long_delay_need_setup_while_a_short_one_does_not() {
    for (fixture_name, outcome) in [
        ("error_quota_daily", AdRunOutcome::NeedsSetup),
        ("error_quota_long_delay", AdRunOutcome::NeedsSetup),
        ("error_cloud_project", AdRunOutcome::NeedsSetup),
        ("error_action_not_permitted", AdRunOutcome::NeedsSetup),
    ] {
        let rig = Rig::new().await;
        rig.mount_basics().await;
        rig.mount_search_has(ACCOUNT, FROM_CAMPAIGN, 429, fixture(fixture_name))
            .await;
        rig.dir
            .set(vec![request(ACCOUNT, "2026-11-27", "2026-11-28")]);

        let page = rig.sync_with(json!({}), resting()).await.unwrap();
        let done = runs(&page).pop().unwrap();
        assert_eq!(done.outcome, outcome, "{fixture_name}");
        assert!(!done.complete, "{fixture_name}: never authoritative");
        assert!(days(&page).is_empty());
        assert!(
            rig.dir.failures.lock().unwrap().is_empty(),
            "a completion, not a failure"
        );
    }
}

#[tokio::test]
async fn a_dead_refresh_token_fails_every_requested_run_and_is_an_invalid_grant() {
    let rig = Rig::new().await;
    rig.mount_token(400, "token_invalid_grant").await;
    let (a, b) = (
        request(ACCOUNT, "2026-11-27", "2026-11-28"),
        request("2220000001", "2026-11-27", "2026-11-28"),
    );
    rig.dir.set(vec![a.clone(), b.clone()]);

    let error = rig.sync_with(json!({}), resting()).await.unwrap_err();
    assert!(
        matches!(error, ConnectorError::InvalidGrant(_)),
        "{error:?}"
    );
    let failures = rig.dir.failures.lock().unwrap().clone();
    assert_eq!(failures.len(), 2);
    for run in [a.run_id, b.run_id] {
        assert!(
            failures
                .iter()
                .any(|f| f.0 == run && f.1 == FailureKind::TokenInvalid),
            "{run}"
        );
    }
    for (.., detail) in &failures {
        assert!(!detail.contains(REFRESH_TOKEN));
    }
}

#[tokio::test]
async fn an_authentication_error_from_the_api_is_the_same() {
    let rig = Rig::new().await;
    rig.mount_basics().await;
    rig.mount_search_has(ACCOUNT, FROM_CAMPAIGN, 401, fixture("error_auth_expired"))
        .await;
    let req = request(ACCOUNT, "2026-11-27", "2026-11-28");
    rig.dir.set(vec![req.clone()]);

    let error = rig.sync_with(json!({}), resting()).await.unwrap_err();
    assert!(
        matches!(error, ConnectorError::InvalidGrant(_)),
        "{error:?}"
    );
    let failures = rig.dir.failures.lock().unwrap().clone();
    assert_eq!(
        (failures[0].0, failures[0].1),
        (req.run_id, FailureKind::TokenInvalid)
    );
}

#[tokio::test]
async fn a_dead_token_in_discovery_also_fails_the_requested_runs() {
    let rig = Rig::new().await;
    rig.mount_token(400, "token_invalid_grant").await;
    let req = request(ACCOUNT, "2026-11-27", "2026-11-28");
    rig.dir.set(vec![req.clone()]);

    let error = rig.sync_with(json!({}), None).await.unwrap_err();
    assert!(matches!(error, ConnectorError::InvalidGrant(_)));
    assert_eq!(rig.dir.failures.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn permission_denied_ends_that_account_as_unavailable_and_the_next_account_continues() {
    let rig = Rig::new().await;
    rig.mount_token(200, "token").await;
    rig.mount_search(
        ACCOUNT,
        None,
        "FROM customer",
        403,
        "error_permission_denied",
    )
    .await;
    rig.mount_search("2220000001", None, "FROM customer", 200, "customer_jpy")
        .await;
    rig.mount_search_has("2220000001", FROM_CAMPAIGN, 200, fixture("report_jpy"))
        .await;
    let (a, b) = (
        request(ACCOUNT, "2026-11-27", "2026-11-28"),
        request("2220000001", "2026-11-27", "2026-11-28"),
    );
    rig.dir.set(vec![a.clone(), b.clone()]);
    let cursor = Some(json!({"v": 1, "discovery_day": "2026-11-29",
        "routes": {ACCOUNT: null, "2220000001": null}}));

    let page = rig.sync_with(json!({}), cursor).await.unwrap();
    let all = runs(&page);
    let gone = all.iter().find(|r| r.run_id == a.run_id).unwrap();
    assert_eq!(gone.outcome, AdRunOutcome::AccountUnavailable);
    assert!(!gone.complete && !gone.access_confirmed);
    let ok = all.iter().find(|r| r.run_id == b.run_id).unwrap();
    assert_eq!(ok.outcome, AdRunOutcome::Ok);
    assert_eq!(ok.currency.as_deref(), Some("JPY"));
    assert_eq!(ok.timezone.as_deref(), Some("Asia/Tokyo"));
    let row = &days(&page)[0];
    assert_eq!(row.amount_minor, 1235, "1234.56789 JPY rounds to 1235 yen");
    assert_eq!(row.currency, "JPY");
}

#[tokio::test]
async fn a_schema_error_is_reported_for_that_run_and_nothing_of_the_chunk_is_emitted() {
    let rig = Rig::new().await;
    rig.mount_basics().await;
    rig.mount_search_has(ACCOUNT, FROM_CAMPAIGN, 200, fixture("report_bad_cost"))
        .await;
    let req = request(ACCOUNT, "2026-11-27", "2026-11-28");
    rig.dir.set(vec![req.clone()]);

    let page = rig.sync_with(json!({}), resting()).await.unwrap();
    assert!(page.items.is_empty(), "no completion and no day");
    assert_eq!(
        rig.dir.failures.lock().unwrap()[0].1,
        FailureKind::SchemaError
    );
    assert_eq!(rig.dir.failures.lock().unwrap()[0].0, req.run_id);
}

#[tokio::test]
async fn reach_is_never_read_even_when_wanted() {
    let rig = Rig::new().await;
    mount_day_report(&rig).await;
    rig.dir.set(vec![with_reach(
        request(ACCOUNT, "2026-11-27", "2026-11-28"),
        "3300000001",
    )]);

    let page = rig.sync_with(json!({}), resting()).await.unwrap();
    let done = runs(&page).pop().unwrap();
    assert!(done.reach.is_empty());
    assert!(done.complete);
    for q in rig.queries().await {
        assert!(!q.to_lowercase().contains("reach"), "{q}");
    }
}

#[tokio::test]
async fn ad_group_rows_are_read_only_when_the_connection_asks_for_them() {
    let rig = Rig::new().await;
    mount_day_report(&rig).await;
    rig.mount_search_has(ACCOUNT, "FROM ad_group", 200, fixture("report_ad_groups"))
        .await;
    rig.dir
        .set(vec![request(ACCOUNT, "2026-11-27", "2026-11-28")]);

    let plain = rig.sync_with(json!({}), resting()).await.unwrap();
    assert!(
        !rig.queries()
            .await
            .iter()
            .any(|q| q.contains("FROM ad_group")),
        "campaign level only by default"
    );
    assert_eq!(
        runs(&plain).pop().unwrap().levels,
        vec![AdObjectKind::Campaign]
    );

    rig.dir
        .set(vec![request(ACCOUNT, "2026-11-27", "2026-11-28")]);
    let page = rig
        .sync_with(json!({"adset_level": true}), resting())
        .await
        .unwrap();
    let rows = days(&page);
    let group = rows
        .iter()
        .find(|r| r.object_kind == AdObjectKind::Adset)
        .expect("an ad group row");
    assert_eq!(group.object_id, "4400000001");
    assert_eq!(group.parent_object_id.as_deref(), Some("3300000001"));
    assert_eq!(group.amount_minor, 500);
    assert_eq!(group.utm_values, vec!["spring-brand"]);
    assert_eq!(
        rows.iter()
            .filter(|r| r.object_kind == AdObjectKind::Campaign)
            .count(),
        3,
        "campaign totals are kept beside the ad groups"
    );
    let done = runs(&page).pop().unwrap();
    assert_eq!(
        done.levels,
        vec![AdObjectKind::Campaign, AdObjectKind::Adset]
    );
    assert!(done.complete);
}

#[tokio::test]
async fn a_manager_route_is_sent_as_login_customer_id_on_every_read() {
    let rig = Rig::new().await;
    rig.mount_token(200, "token").await;
    rig.mount_search(
        "2220000001",
        Some("9990000001"),
        "FROM customer",
        200,
        "customer_jpy",
    )
    .await;
    rig.mount_search_has("2220000001", FROM_CAMPAIGN, 200, fixture("report_jpy"))
        .await;
    rig.dir
        .set(vec![request("2220000001", "2026-11-27", "2026-11-28")]);
    let cursor = Some(json!({"v": 1, "discovery_day": "2026-11-29",
        "routes": {"2220000001": "9990000001"}}));

    let page = rig.sync_with(json!({}), cursor).await.unwrap();
    assert!(runs(&page).pop().unwrap().complete);
    let reads: Vec<_> = rig
        .calls()
        .await
        .into_iter()
        .filter(|r| r.url.path().ends_with("searchStream"))
        .collect();
    assert_eq!(reads.len(), 2);
    for call in reads {
        assert_eq!(
            call.headers
                .get("login-customer-id")
                .unwrap()
                .to_str()
                .unwrap(),
            "9990000001"
        );
    }
}

#[tokio::test]
async fn an_unknown_route_tries_direct_then_the_known_managers() {
    let rig = Rig::new().await;
    rig.mount_token(200, "token").await;
    rig.mount_search(
        "2220000001",
        None,
        "FROM customer",
        403,
        "error_permission_denied",
    )
    .await;
    rig.mount_search(
        "2220000001",
        Some("9990000001"),
        "FROM customer",
        200,
        "customer_jpy",
    )
    .await;
    rig.mount_search_has("2220000001", FROM_CAMPAIGN, 200, fixture("report_jpy"))
        .await;
    rig.dir
        .set(vec![request("2220000001", "2026-11-27", "2026-11-28")]);
    let mut ctx: ConnCtx = rig.ctx(json!({}));
    ctx.connection = ConnectionInfo {
        metadata: json!({"accounts": [
            {"id": "1110000001", "via_manager": "9990000001"}
        ]}),
        scope_kind: ScopeKind::Org,
        status: Status::Active,
        ..ctx.connection
    };

    let page = rig
        .connector
        .sync()
        .unwrap()
        .sync(
            &ctx,
            "google_ad_report_day",
            SyncMode::Incremental,
            Some(json!({"v": 1, "discovery_day": "2026-11-29"})),
            Rig::budget(),
        )
        .await
        .unwrap();
    let done = runs(&page).pop().unwrap();
    assert!(done.complete && done.access_confirmed);
    let last = rig.calls().await.pop().unwrap();
    assert_eq!(
        last.headers
            .get("login-customer-id")
            .unwrap()
            .to_str()
            .unwrap(),
        "9990000001",
        "the chunk read goes through the manager that worked"
    );
}

#[tokio::test]
async fn the_configured_manager_wins_over_everything() {
    let rig = Rig::new().await;
    rig.mount_token(200, "token").await;
    rig.mount_search(
        ACCOUNT,
        Some("9990000001"),
        "FROM customer",
        200,
        "customer_1110000001",
    )
    .await;
    rig.mount_search_has(ACCOUNT, FROM_CAMPAIGN, 200, fixture("report_campaign"))
        .await;
    rig.dir
        .set(vec![request(ACCOUNT, "2026-11-27", "2026-11-28")]);

    let page = rig
        .sync_with(json!({"login_customer_id": "999-000-0001"}), resting())
        .await
        .unwrap();
    assert!(runs(&page).pop().unwrap().complete);
    for call in rig
        .calls()
        .await
        .iter()
        .filter(|r| r.url.path().ends_with("searchStream"))
    {
        assert_eq!(
            call.headers
                .get("login-customer-id")
                .unwrap()
                .to_str()
                .unwrap(),
            "9990000001"
        );
    }
}

#[tokio::test]
async fn only_reads_are_sent_and_no_secret_is_printed() {
    let rig = Rig::new().await;
    mount_day_report(&rig).await;
    rig.dir
        .set(vec![request(ACCOUNT, "2026-11-27", "2026-11-28")]);
    let page = rig.sync_with(json!({}), resting()).await.unwrap();

    for call in rig.calls().await {
        let path = call.url.path().to_owned();
        let method = call.method.as_str().to_owned();
        let allowed = (method == "POST" && path == "/token")
            || (method == "POST" && path.ends_with("googleAds:searchStream"))
            || (method == "GET" && path.ends_with("customers:listAccessibleCustomers"));
        assert!(allowed, "{method} {path}");
        if path.ends_with("searchStream") {
            let body: Value = serde_json::from_slice(&call.body).unwrap();
            assert!(body["query"].as_str().unwrap().starts_with("SELECT"));
            assert!(call.headers.get("developer-token").is_none());
        }
    }
    assert!(
        !rig.gate.admitted.lock().unwrap().is_empty(),
        "every call goes through the gate"
    );
    let shown = format!("{:?} {:?}", rig.connector, page.cursor);
    assert!(!shown.contains(REFRESH_TOKEN) && !shown.contains(ACCESS_TOKEN));
}

#[tokio::test]
async fn backfill_and_reconcile_do_nothing_and_cost_no_call() {
    let rig = Rig::new().await;
    rig.dir
        .set(vec![request(ACCOUNT, "2026-11-27", "2026-11-28")]);
    let ctx = rig.ctx(json!({}));
    for mode in [SyncMode::Backfill, SyncMode::Reconcile] {
        let page = rig
            .connector
            .sync()
            .unwrap()
            .sync(&ctx, "google_ad_report_day", mode, resting(), Rig::budget())
            .await
            .unwrap();
        assert!(page.items.is_empty() && page.done);
    }
    assert!(rig.calls().await.is_empty());
}

#[tokio::test]
async fn the_stream_is_polled_every_five_minutes_and_nothing_else_is() {
    let rig = Rig::new().await;
    let source = rig.connector.sync().unwrap();
    assert_eq!(
        source.poll_every("google_ad_report_day"),
        Some(Duration::from_secs(300))
    );
    assert_eq!(source.poll_every("other"), None);
    let error = source
        .sync(
            &rig.ctx(json!({})),
            "other",
            SyncMode::Incremental,
            None,
            Rig::budget(),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, ConnectorError::Permanent { .. }));
}

#[tokio::test]
async fn the_report_levels_are_fixed_when_a_run_starts_even_if_the_config_changes_between_chunks() {
    let rig = Rig::new().await;
    rig.mount_basics().await;
    rig.mount_search_has(
        ACCOUNT,
        "BETWEEN '2026-11-01' AND '2026-11-10'",
        200,
        campaign_body(&[("3300000001", "2026-11-02", "1000000")]),
    )
    .await;
    rig.mount_search_has(
        ACCOUNT,
        "BETWEEN '2026-11-11' AND '2026-11-20'",
        200,
        campaign_body(&[("3300000001", "2026-11-12", "1000000")]),
    )
    .await;
    rig.dir
        .set(vec![request(ACCOUNT, "2026-11-01", "2026-11-20")]);

    // Campaign level only: account read and the first chunk.
    let first = rig.sync_budget(json!({}), resting(), one(2)).await.unwrap();
    assert!(!first.done);
    // The connection now asks for ad groups; the run in flight keeps the levels it started with.
    let second = rig
        .sync_with(json!({"adset_level": true}), first.cursor.clone())
        .await
        .unwrap();
    assert!(second.done);
    assert_eq!(
        runs(&second).pop().unwrap().levels,
        vec![AdObjectKind::Campaign],
        "the first chunk has no ad-group rows, so ad groups are not authoritative"
    );
    assert!(
        !rig.queries()
            .await
            .iter()
            .any(|q| q.contains("FROM ad_group")),
        "no ad-group query after the flip"
    );
}

#[tokio::test]
async fn after_a_throttle_the_next_polls_wait_for_googles_delay_and_then_resume() {
    let rig = Rig::new().await;
    rig.mount_basics().await;
    rig.mount_search_has(
        ACCOUNT,
        "BETWEEN '2026-11-01' AND '2026-11-10'",
        200,
        campaign_body(&[("3300000001", "2026-11-02", "1000000")]),
    )
    .await;
    rig.mount_search_has(
        ACCOUNT,
        "BETWEEN '2026-11-11' AND '2026-11-20'",
        429,
        fixture("error_quota_short"),
    )
    .await;
    rig.dir
        .set(vec![request(ACCOUNT, "2026-11-01", "2026-11-20")]);

    let first = sync_at(&rig, now(), resting()).await.unwrap();
    assert!(!first.done);
    assert_eq!(days(&first).len(), 1);
    let calls = rig.calls().await.len();

    // The retryDelay is 30 s: a poll a second later makes no request and keeps the cursor.
    let soon = sync_at(&rig, later(1), first.cursor.clone()).await.unwrap();
    assert!(!soon.done);
    assert!(soon.items.is_empty());
    assert_eq!(soon.cursor, first.cursor, "the cursor is unchanged");
    assert_eq!(rig.calls().await.len(), calls, "no Google request");

    // After the deadline the run resumes at the chunk that was throttled.
    rig.server.reset().await;
    rig.mount_basics().await;
    rig.mount_search_has(
        ACCOUNT,
        "BETWEEN '2026-11-11' AND '2026-11-20'",
        200,
        campaign_body(&[("3300000001", "2026-11-12", "1000000")]),
    )
    .await;
    let after = sync_at(&rig, later(31), soon.cursor.clone()).await.unwrap();
    assert!(after.done);
    assert_eq!(days(&after).len(), 1);
    assert_eq!(report_count(&after), 1);
}

async fn mount_manager_discovery(rig: &Rig) {
    rig.mount_token(200, "token").await;
    rig.mount_accessible(200, "accessible_manager_only").await;
    rig.mount_search("9990000001", None, "FROM customer", 200, "customer_manager")
        .await;
    rig.mount_search(
        "9990000001",
        Some("9990000001"),
        "FROM customer_client",
        200,
        "customer_clients",
    )
    .await;
}

async fn count_calls(rig: &Rig) -> (usize, usize, usize) {
    let calls = rig.calls().await;
    let list = calls
        .iter()
        .filter(|r| r.url.path().ends_with("listAccessibleCustomers"))
        .count();
    let queries = rig.queries().await;
    let facts = queries
        .iter()
        .filter(|q| q.ends_with("FROM customer"))
        .count();
    let clients = queries
        .iter()
        .filter(|q| q.contains("FROM customer_client"))
        .count();
    (list, facts, clients)
}

#[tokio::test]
async fn discovery_stops_when_the_budget_is_used_and_continues_without_repeating_calls() {
    let rig = Rig::new().await;
    mount_manager_discovery(&rig).await;

    // One call a poll: the list, then the facts, then the manager's clients.
    let mut cursor = None;
    let mut found = Vec::new();
    for poll in 1..=3 {
        let page = rig.sync_budget(json!({}), cursor, one(1)).await.unwrap();
        found.extend(runs(&page));
        assert_eq!(page.done, poll == 3, "poll {poll}");
        assert_eq!(found.is_empty(), poll < 3, "items only when discovery ends");
        cursor = page.cursor;
    }
    assert_eq!(found.len(), 3);
    assert_eq!(count_calls(&rig).await, (1, 1, 1), "no call twice");
    let saved = cursor.unwrap().to_string();
    assert!(!saved.contains(REFRESH_TOKEN) && !saved.contains(ACCESS_TOKEN));
}

#[tokio::test]
async fn a_throttle_in_discovery_keeps_the_completed_calls_and_waits_for_the_delay() {
    let rig = Rig::new().await;
    // The manager's customer_client read is throttled once (first mounted, first matched).
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path(
            "/v26/customers/9990000001/googleAds:searchStream",
        ))
        .and(wiremock::matchers::body_string_contains(
            "FROM customer_client",
        ))
        .respond_with(
            wiremock::ResponseTemplate::new(429)
                .set_body_raw(fixture("error_quota_short"), "application/json"),
        )
        .up_to_n_times(1)
        .mount(&rig.server)
        .await;
    mount_manager_discovery(&rig).await;

    let first = rig
        .sync_with(json!({}), None)
        .await
        .expect("a throttle keeps the checkpoint, it is not an error");
    assert!(!first.done);
    assert!(first.items.is_empty());
    assert_eq!(count_calls(&rig).await, (1, 1, 1));

    // Inside the delay: nothing is called.
    let soon = sync_at(&rig, later(1), first.cursor.clone()).await.unwrap();
    assert!(!soon.done);
    assert_eq!(count_calls(&rig).await, (1, 1, 1));

    let after = sync_at(&rig, later(31), soon.cursor.clone()).await.unwrap();
    assert!(after.done);
    assert_eq!(runs(&after).len(), 3);
    assert_eq!(
        count_calls(&rig).await,
        (1, 1, 2),
        "only the throttled call is repeated"
    );
}
