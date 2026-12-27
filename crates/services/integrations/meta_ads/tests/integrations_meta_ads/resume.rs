//! The budgeted, resumable read (CM6a fix M2) and the resource binding of every ad item (fix B1).
//! A run is read page by page across polls: the cursor holds where it stopped (never a token),
//! day items are emitted as pages are read, and the completion item comes only after the last
//! page.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::{ACCOUNT_A, ACCOUNT_B, CAMPAIGN_1, Rig, TOKEN, days, request, runs};
use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, ResponseTemplate};
use wrapt_integrations_api::ads::AdRunKind;
use wrapt_integrations_api::sdk::{Budget, SyncMode, SyncPage};

const ACT_A: &str = "/v26.0/act_1110000000001";

fn insights_row(day: &str, spend: &str) -> Value {
    json!({"campaign_id": CAMPAIGN_1, "campaign_name": "MC-12 Spring Launch", "spend": spend,
        "impressions": "10", "clicks": "1", "account_currency": "EUR",
        "date_start": day, "date_stop": day})
}

/// A page whose next link (as Meta sends it, with the access token in it) leads to `after`.
fn page(rows: &[Value], rig: &Rig, after: Option<&str>) -> String {
    let mut body = json!({"data": rows});
    if let Some(a) = after {
        body["paging"] = json!({"cursors": {"after": a},
            "next": format!("{}{ACT_A}/insights?after={a}&level=campaign&access_token={TOKEN}",
                rig.server.uri())});
    }
    body.to_string()
}

async fn mount_pages(rig: &Rig, throttle_third_once: bool) {
    rig.mount(ACT_A, &[], 200, "account").await;
    rig.mount(&format!("{ACT_A}/ads"), &[], 200, "ads_url_tags")
        .await;
    let insights = format!("{ACT_A}/insights");
    let ok = |body: String| ResponseTemplate::new(200).set_body_raw(body, "application/json");
    Mock::given(method("GET"))
        .and(path(insights.clone()))
        .and(query_param_is_missing("after"))
        .respond_with(ok(page(
            &[insights_row("2026-11-26", "1.00")],
            rig,
            Some("b"),
        )))
        .mount(&rig.server)
        .await;
    Mock::given(method("GET"))
        .and(path(insights.clone()))
        .and(query_param("after", "b"))
        .respond_with(ok(page(
            &[insights_row("2026-11-27", "2.00")],
            rig,
            Some("c"),
        )))
        .mount(&rig.server)
        .await;
    if throttle_third_once {
        Mock::given(method("GET"))
            .and(path(insights.clone()))
            .and(query_param("after", "c"))
            .respond_with(
                ResponseTemplate::new(400).set_body_raw(rig.body("error_17"), "application/json"),
            )
            .up_to_n_times(1)
            .mount(&rig.server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(insights))
        .and(query_param("after", "c"))
        .respond_with(ok(page(&[insights_row("2026-11-28", "3.00")], rig, None)))
        .mount(&rig.server)
        .await;
}

async fn insight_pages_seen(rig: &Rig, after: Option<&str>) -> usize {
    rig.calls()
        .await
        .iter()
        .filter(|r| r.url.path() == format!("{ACT_A}/insights"))
        .filter(|r| {
            r.url
                .query_pairs()
                .find(|(k, _)| k == "after")
                .map(|(_, v)| v.into_owned())
                .as_deref()
                == after
        })
        .count()
}

fn reports(page: &SyncPage) -> usize {
    runs(page)
        .iter()
        .filter(|r| r.kind == AdRunKind::Report)
        .count()
}

// CM6a fix M2: a throttle after page two keeps pages one and two: the next poll resumes at page
// three, nothing is fetched or emitted twice, and the completion waits for the last page.
#[tokio::test]
async fn a_run_throttled_after_page_two_resumes_at_page_three() {
    let rig = Rig::new().await;
    mount_pages(&rig, true).await;
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-26", "2026-11-28")]);
    let cursor = rig.discovered_cursor().await;

    let first = rig
        .sync_with(json!({}), SyncMode::Incremental, cursor)
        .await
        .unwrap();
    assert!(!first.done, "the run is not finished");
    assert_eq!(days(&first).len(), 2, "pages one and two are emitted");
    assert_eq!(reports(&first), 0, "no completion before the last page");
    let saved = first.cursor.clone().unwrap();
    assert!(
        !saved.to_string().contains(TOKEN) && !saved.to_string().contains("access_token"),
        "the cursor keeps where it stopped, never a link with a token: {saved}"
    );

    let second = rig
        .sync_with(json!({}), SyncMode::Incremental, first.cursor)
        .await
        .unwrap();
    assert!(second.done);
    assert_eq!(days(&second).len(), 1, "only page three is new");
    assert_eq!(
        reports(&second),
        1,
        "the completion comes with the last page"
    );
    let done = runs(&second).pop().unwrap();
    assert!(done.complete && done.access_confirmed);
    assert_eq!(done.object_ids, vec![CAMPAIGN_1.to_owned()]);
    assert_eq!(insight_pages_seen(&rig, None).await, 1, "page one once");
    assert_eq!(
        insight_pages_seen(&rig, Some("b")).await,
        1,
        "page two once"
    );
    assert_eq!(
        insight_pages_seen(&rig, Some("c")).await,
        2,
        "page three: throttled, then read"
    );
    // The resting cursor of the finished run holds no run state.
    let resting = second.cursor.unwrap();
    assert!(resting.get("run").is_none_or(Value::is_null), "{resting}");
}

// CM6a fix M2: a budget of one page makes progress over several polls and still ends with exactly
// one completion and each day once.
#[tokio::test]
async fn a_budget_of_one_page_finishes_the_run_across_several_polls() {
    let rig = Rig::new().await;
    mount_pages(&rig, false).await;
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-26", "2026-11-28")]);
    let mut cursor = rig.discovered_cursor().await;
    let one = || Budget {
        max_pages: 1,
        ..Rig::budget()
    };
    let (mut all_days, mut completions, mut polls) = (Vec::new(), 0, 0);
    loop {
        polls += 1;
        assert!(polls <= 20, "no progress");
        let page = rig.sync_budget(json!({}), cursor, one()).await.unwrap();
        all_days.extend(days(&page).into_iter().map(|d| d.date.to_string()));
        completions += reports(&page);
        if page.done {
            break;
        }
        assert_eq!(completions, 0, "the completion is only the last item");
        cursor = page.cursor;
    }
    assert_eq!(completions, 1);
    all_days.sort();
    assert_eq!(all_days, vec!["2026-11-26", "2026-11-27", "2026-11-28"]);
    assert!(polls > 3, "one page per poll takes several polls: {polls}");
}

// CM6a fix M2: the deadline is honoured too: a poll that starts after it reads nothing of the run.
#[tokio::test]
async fn a_poll_past_its_deadline_reads_no_page_and_keeps_the_run() {
    let rig = Rig::new().await;
    mount_pages(&rig, false).await;
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-26", "2026-11-28")]);
    let cursor = rig.discovered_cursor().await;
    let before = rig.calls().await.len();
    let late = Budget {
        deadline: "2026-11-29T09:00:00Z".parse().unwrap(),
        ..Rig::budget()
    };
    let page = rig.sync_budget(json!({}), cursor, late).await.unwrap();
    assert!(!page.done && page.items.is_empty());
    assert_eq!(rig.calls().await.len(), before, "no call past the deadline");
}

// CM6a fix B1: every ad item names the platform account it is about, so the core stamps it with
// the projects that bind that account; discovery is one item per account.
#[tokio::test]
async fn every_ad_item_carries_the_binding_of_its_account() {
    let rig = Rig::new().await;
    rig.mount_discovery().await;
    mount_pages(&rig, false).await;
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-11-26", "2026-11-28")]);
    let page = rig.poll().await.unwrap();
    let discoveries: Vec<_> = page
        .items
        .iter()
        .filter(|i| {
            matches!(&i.payload,
                wrapt_integrations_api::sdk::ItemPayload::AdReportRun(r) if r.kind == AdRunKind::Discovery)
        })
        .collect();
    assert_eq!(discoveries.len(), 2, "one discovery item per account");
    let mut bound: Vec<_> = discoveries
        .iter()
        .map(|i| i.binding.clone().expect("a binding"))
        .collect();
    bound.sort();
    assert_eq!(
        bound,
        vec![
            ("meta_ad_account".to_owned(), ACCOUNT_A.to_owned()),
            ("meta_ad_account".to_owned(), ACCOUNT_B.to_owned()),
        ]
    );
    for item in &discoveries {
        let wrapt_integrations_api::sdk::ItemPayload::AdReportRun(r) = &item.payload else {
            unreachable!()
        };
        assert_eq!(r.accounts.len(), 1);
        assert_eq!(
            item.binding.as_ref().unwrap().1,
            r.accounts[0].platform_account_id
        );
    }
    let others = page.items.iter().filter(|i| !discoveries.contains(i));
    let mut n = 0;
    for item in others {
        n += 1;
        assert_eq!(
            item.binding,
            Some(("meta_ad_account".to_owned(), ACCOUNT_A.to_owned())),
            "{}",
            item.subject_key
        );
    }
    assert!(n >= 4, "three days and a completion: {n}");
}
