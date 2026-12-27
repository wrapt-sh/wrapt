//! The budgeted, resumable read: a run is read call by call across polls, the cursor holds where
//! it stopped (never a token), day items are emitted as chunks complete, a finished chunk is
//! never fetched twice, and the completion item comes only after the last step.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::{
    ACCOUNT_A, CAMPAIGN_1, Rig, days, element, elements_body, no_secret, request, restli_range,
    runs,
};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, ResponseTemplate};
use wrapt_integrations_api::ads::AdRunKind;
use wrapt_integrations_api::sdk::{Budget, SyncPage};

const CHUNKS: [(&str, &str, &str); 3] = [
    ("2026-09-01", "2026-10-01", "2026-09-15"),
    ("2026-10-02", "2026-11-01", "2026-10-20"),
    ("2026-11-02", "2026-11-29", "2026-11-20"),
];

async fn mount_chunks(rig: &Rig) {
    rig.mount_account(ACCOUNT_A).await;
    for (from, to, day) in CHUNKS {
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
}

async fn chunk_calls(rig: &Rig, from: &str, to: &str) -> usize {
    let wanted = restli_range(from, to);
    rig.calls_to("/rest/adAnalytics")
        .await
        .iter()
        .filter(|r| {
            r.url
                .query_pairs()
                .any(|(k, v)| k == "dateRange" && v == wanted)
        })
        .count()
}

fn reports(page: &SyncPage) -> usize {
    runs(page)
        .iter()
        .filter(|r| r.kind == AdRunKind::Report)
        .count()
}

fn pages(n: u32) -> Budget {
    Budget {
        max_pages: n,
        ..Rig::budget()
    }
}

// A budget of one call makes progress over several polls and still ends with exactly one
// completion, each day once and no chunk read twice.
#[tokio::test]
async fn a_budget_of_one_call_finishes_the_run_across_several_polls() {
    let rig = Rig::new().await;
    mount_chunks(&rig).await;
    let mut cursor = rig.discovered_cursor().await;
    let (mut all_days, mut completions, mut polls) = (Vec::new(), 0, 0);
    loop {
        polls += 1;
        assert!(polls <= 20, "no progress");
        let page = rig.sync_budget(json!({}), cursor, pages(1)).await.unwrap();
        all_days.extend(days(&page).into_iter().map(|d| d.date.to_string()));
        completions += reports(&page);
        if let Some(saved) = &page.cursor {
            assert!(no_secret(&saved.to_string()), "{saved}");
        }
        if page.done {
            break;
        }
        assert_eq!(completions, 0, "the completion is only the last item");
        cursor = page.cursor;
    }
    assert_eq!(completions, 1);
    all_days.sort();
    assert_eq!(all_days, vec!["2026-09-15", "2026-10-20", "2026-11-20"]);
    // account read + two name pages + three chunks.
    assert_eq!(polls, 6);
    for (from, to, _) in CHUNKS {
        assert_eq!(chunk_calls(&rig, from, to).await, 1, "{from}..{to} once");
    }
    assert_eq!(rig.calls_to("/rest/adAccounts/5100000001").await.len(), 1);
    assert_eq!(
        rig.calls_to("/rest/adAccounts/5100000001/adCampaigns")
            .await
            .len(),
        2
    );
}

// A throttle on the third chunk keeps chunks one and two: the next poll resumes at chunk three,
// nothing is fetched or emitted twice and the completion waits for the last chunk.
#[tokio::test]
async fn a_run_throttled_at_the_third_chunk_resumes_there() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A).await;
    for (from, to, day) in &CHUNKS[..2] {
        rig.mount_chunk(
            ACCOUNT_A,
            from,
            to,
            200,
            elements_body(&[element(CAMPAIGN_1, day, "1.00")]),
        )
        .await;
    }
    let (from, to, day) = CHUNKS[2];
    Mock::given(method("GET"))
        .and(path("/rest/adAnalytics"))
        .and(query_param("dateRange", restli_range(from, to)))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("Retry-After", "30")
                .set_body_raw(rig.body("error_throttled"), "application/json"),
        )
        .up_to_n_times(1)
        .mount(&rig.server)
        .await;
    rig.mount_chunk(
        ACCOUNT_A,
        from,
        to,
        200,
        elements_body(&[element(CAMPAIGN_1, day, "1.00")]),
    )
    .await;
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-09-01", "2026-11-29")]);
    let cursor = rig.discovered_cursor().await;

    let first = rig
        .sync_with(
            json!({}),
            wrapt_integrations_api::sdk::SyncMode::Incremental,
            cursor,
        )
        .await
        .unwrap();
    assert!(!first.done, "the run is not finished");
    assert_eq!(days(&first).len(), 2, "chunks one and two are emitted");
    assert_eq!(reports(&first), 0, "no completion before the last chunk");

    // The 30 s Retry-After has passed.
    rig.clock.advance(jiff::SignedDuration::from_secs(31));
    let second = rig
        .sync_with(
            json!({}),
            wrapt_integrations_api::sdk::SyncMode::Incremental,
            first.cursor,
        )
        .await
        .unwrap();
    assert!(second.done);
    assert_eq!(days(&second).len(), 1, "only chunk three is new");
    assert_eq!(reports(&second), 1);
    let done = runs(&second).pop().unwrap();
    assert!(done.complete && done.access_confirmed);
    assert_eq!(done.object_ids, vec![CAMPAIGN_1.to_owned()]);
    assert_eq!(chunk_calls(&rig, CHUNKS[0].0, CHUNKS[0].1).await, 1);
    assert_eq!(chunk_calls(&rig, CHUNKS[1].0, CHUNKS[1].1).await, 1);
    assert_eq!(chunk_calls(&rig, from, to).await, 2, "throttled, then read");
    // The resting cursor of the finished run holds no run state.
    let resting = second.cursor.unwrap();
    assert!(resting.get("run").is_none_or(Value::is_null), "{resting}");
}

// A throttle after chunks were emitted keeps its Retry-After: the next polls before the
// deadline make no request at all and stay unfinished; the first poll after it resumes.
#[tokio::test]
async fn a_throttle_after_emitted_chunks_is_honoured_by_the_next_polls() {
    let rig = Rig::new().await;
    rig.mount_account(ACCOUNT_A).await;
    let (from, to, day) = CHUNKS[0];
    rig.mount_chunk(
        ACCOUNT_A,
        from,
        to,
        200,
        elements_body(&[element(CAMPAIGN_1, day, "1.00")]),
    )
    .await;
    let (from, to, day) = CHUNKS[1];
    Mock::given(method("GET"))
        .and(path("/rest/adAnalytics"))
        .and(query_param("dateRange", restli_range(from, to)))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "30"))
        .up_to_n_times(1)
        .mount(&rig.server)
        .await;
    rig.mount_chunk(
        ACCOUNT_A,
        from,
        to,
        200,
        elements_body(&[element(CAMPAIGN_1, day, "1.00")]),
    )
    .await;
    let (from, to, day) = CHUNKS[2];
    rig.mount_chunk(
        ACCOUNT_A,
        from,
        to,
        200,
        elements_body(&[element(CAMPAIGN_1, day, "1.00")]),
    )
    .await;
    rig.dir
        .set(vec![request(ACCOUNT_A, "2026-09-01", "2026-11-29")]);
    let cursor = rig.discovered_cursor().await;

    let first = rig
        .sync_budget(json!({}), cursor, Rig::budget())
        .await
        .unwrap();
    assert!(!first.done);
    assert_eq!(days(&first).len(), 1, "chunk one is emitted");
    assert!(no_secret(&first.cursor.clone().unwrap().to_string()));
    let sent = rig.calls().await.len();

    // 10 s later: still inside the 30 s Retry-After.
    rig.clock.advance(jiff::SignedDuration::from_secs(10));
    let early = rig
        .sync_budget(json!({}), first.cursor, Rig::budget())
        .await
        .unwrap();
    assert!(!early.done && early.items.is_empty());
    assert_eq!(
        rig.calls().await.len(),
        sent,
        "no request before the deadline"
    );
    let early_again = rig
        .sync_budget(json!({}), early.cursor, Rig::budget())
        .await
        .unwrap();
    assert!(!early_again.done && early_again.items.is_empty());
    assert_eq!(rig.calls().await.len(), sent);

    // Past it, the run resumes at chunk two and finishes.
    rig.clock.advance(jiff::SignedDuration::from_secs(21));
    let later = rig
        .sync_budget(json!({}), early_again.cursor, Rig::budget())
        .await
        .unwrap();
    assert!(later.done);
    assert_eq!(days(&later).len(), 2);
    assert_eq!(reports(&later), 1);
    assert!(rig.calls().await.len() > sent);
}

#[tokio::test]
async fn the_cursor_of_a_half_read_run_names_where_it_stopped_and_holds_no_token() {
    let rig = Rig::new().await;
    mount_chunks(&rig).await;
    let cursor = rig.discovered_cursor().await;
    // Account read, both name pages and the first chunk: four calls.
    let page = rig.sync_budget(json!({}), cursor, pages(4)).await.unwrap();
    assert!(!page.done);
    assert_eq!(days(&page).len(), 1);
    let saved = page.cursor.unwrap();
    let run = &saved["run"];
    assert_eq!(run["chunk"], json!(1));
    assert_eq!(run["names_done"], json!(true));
    assert_eq!(run["account_read"], json!(true));
    assert_eq!(run["rows_emitted"], json!(1));
    assert!(no_secret(&saved.to_string()));
    assert!(!saved.to_string().contains("Bearer"));
}

#[tokio::test]
async fn a_poll_past_its_deadline_reads_no_call_and_keeps_the_run() {
    let rig = Rig::new().await;
    mount_chunks(&rig).await;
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

#[tokio::test]
async fn a_run_campaigns_no_longer_wants_is_dropped_from_the_cursor() {
    let rig = Rig::new().await;
    mount_chunks(&rig).await;
    let cursor = rig.discovered_cursor().await;
    let page = rig.sync_budget(json!({}), cursor, pages(2)).await.unwrap();
    assert!(!page.done);
    // Campaigns now wants a different run: the half-read one is forgotten, the new one starts.
    let other = request(ACCOUNT_A, "2026-11-02", "2026-11-29");
    rig.dir.set(vec![other.clone()]);
    let next = rig
        .sync_budget(json!({}), page.cursor, Rig::budget())
        .await
        .unwrap();
    assert!(next.done);
    assert!(days(&next).iter().all(|d| d.run_id == other.run_id));
    assert_eq!(reports(&next), 1);
}

// Discovery spends the framework budget like any other read. A budget of one page over
// a two-page account list reads one page a poll, emits that page's accounts, keeps the page
// token in the cursor and resumes; an expired budget makes no request.
#[tokio::test]
async fn discovery_reads_one_account_page_per_poll_under_a_one_page_budget() {
    let rig = Rig::new().await;
    rig.mount_discovery().await;
    let discoveries = |page: &SyncPage| {
        runs(page)
            .into_iter()
            .filter(|r| r.kind == AdRunKind::Discovery)
            .flat_map(|r| r.accounts)
            .map(|a| a.platform_account_id)
            .collect::<Vec<_>>()
    };

    let first = rig.sync_budget(json!({}), None, pages(1)).await.unwrap();
    assert!(!first.done, "discovery is not finished");
    assert_eq!(discoveries(&first), vec!["5100000001".to_owned()]);
    assert_eq!(rig.calls_to("/rest/adAccounts").await.len(), 1);
    let saved = first.cursor.clone().unwrap();
    assert!(saved.to_string().contains("page=two/token+1"), "{saved}");
    assert!(no_secret(&saved.to_string()));

    let second = rig
        .sync_budget(json!({}), first.cursor, pages(1))
        .await
        .unwrap();
    assert!(second.done, "the last page ends discovery");
    assert_eq!(discoveries(&second), vec!["5100000002".to_owned()]);
    assert_eq!(rig.calls_to("/rest/adAccounts").await.len(), 2);
    let resting = second.cursor.clone().unwrap();
    assert!(!resting.to_string().contains("page=two"), "{resting}");

    // Discovered for the day: the next poll reads nothing.
    let third = rig
        .sync_budget(json!({}), second.cursor, pages(1))
        .await
        .unwrap();
    assert!(third.done && third.items.is_empty());
    assert_eq!(rig.calls_to("/rest/adAccounts").await.len(), 2);
}

#[tokio::test]
async fn an_expired_budget_makes_no_discovery_request() {
    let rig = Rig::new().await;
    rig.mount_discovery().await;
    let late = Budget {
        deadline: "2026-11-29T09:00:00Z".parse().unwrap(),
        ..Rig::budget()
    };
    let page = rig.sync_budget(json!({}), None, late).await.unwrap();
    assert!(!page.done && page.items.is_empty());
    assert!(rig.calls().await.is_empty(), "no request past the deadline");
}
