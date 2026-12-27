//! Sync streams (D17) and the failure mapping (D10).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use serde_json::{Value, json};
use support::{Fixture, check_suite_json, check_suites_json, pr_json_at, repo, with_head_repo};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, ResponseTemplate};
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::events::{GithubHeadRepository, Origin};
use wrapt_integrations_api::sdk::{
    Budget, CallOutcome, Connector as _, ConnectorError, ItemPayload, NormalizedItem, SyncMode,
    SyncPage,
};

fn budget(f: &Fixture, max_pages: u32, since: Option<Timestamp>) -> Budget {
    Budget {
        deadline: Timestamp::from_jiff(
            f.clock_now().as_jiff() + jiff::SignedDuration::from_secs(30),
        ),
        max_pages,
        since,
    }
}

async fn run(
    f: &Fixture,
    stream: &str,
    mode: SyncMode,
    cursor: Option<Value>,
    b: Budget,
) -> Result<SyncPage, ConnectorError> {
    f.connector
        .sync()
        .unwrap()
        .sync(&f.conn_ctx(), stream, mode, cursor, b)
        .await
}

fn next_link(f: &Fixture, repo: &str, page: u32) -> String {
    format!(
        "<{}/repos/{repo}/pulls?page={page}>; rel=\"next\"",
        f.server.uri()
    )
}

fn numbers(items: &[NormalizedItem]) -> Vec<u64> {
    items
        .iter()
        .map(|i| match &i.payload {
            ItemPayload::GithubPullRequest(p) => p.number,
            ItemPayload::GithubBranch(_) => panic!("a pull request stream"),
            _ => panic!("unexpected payload"),
        })
        .collect()
}

#[tokio::test]
async fn backfill_lists_open_prs_with_continuation() {
    let f = Fixture::new().await;
    let mount = |repo: &'static str, page: &'static str, prs: Vec<Value>, link: Option<String>| {
        let server = &f.server;
        async move {
            let mut resp = ResponseTemplate::new(200).set_body_json(prs);
            if let Some(l) = link {
                resp = resp.insert_header("link", l.as_str());
            }
            Mock::given(method("GET"))
                .and(path(format!("/repos/acme-example/{repo}/pulls")))
                .and(query_param("state", "open"))
                .and(query_param("per_page", "100"))
                .and(query_param("page", page))
                .respond_with(resp)
                .expect(1)
                .mount(server)
                .await;
        }
    };
    mount(
        "api",
        "1",
        vec![
            pr_json_at(1, "open", "2026-10-26T08:00:00Z"),
            pr_json_at(2, "open", "2026-10-26T08:01:00Z"),
        ],
        Some(next_link(&f, "acme-example/api", 2)),
    )
    .await;
    mount(
        "api",
        "2",
        vec![pr_json_at(3, "open", "2026-10-26T08:02:00Z")],
        None,
    )
    .await;
    mount(
        "web",
        "1",
        vec![pr_json_at(4, "open", "2026-10-26T08:03:00Z")],
        None,
    )
    .await;

    // Two pages per call: the first call reads api p1 and p2, the second web p1.
    let first = run(
        &f,
        "github_pull_request",
        SyncMode::Backfill,
        None,
        budget(&f, 2, None),
    )
    .await
    .unwrap();
    assert_eq!(numbers(&first.items), [1, 2, 3]);
    assert!(!first.done);
    let cursor = first.cursor.clone().expect("a continuation cursor");
    assert_eq!(cursor["index"], json!(1));
    assert_eq!(cursor["page"], json!(1));
    assert_eq!(
        cursor["repos"],
        json!(["acme-example/api", "acme-example/web"])
    );

    let second = run(
        &f,
        "github_pull_request",
        SyncMode::Backfill,
        Some(cursor),
        budget(&f, 2, None),
    )
    .await
    .unwrap();
    assert_eq!(numbers(&second.items), [4]);
    assert!(second.done);
    assert_eq!(second.cursor, None);

    let ItemPayload::GithubPullRequest(p) = &first.items[0].payload else {
        panic!("pr");
    };
    assert_eq!(p.origin, Origin::Backfill);
    assert_eq!(p.action, None);
    assert_eq!(p.delivery_id, None);
    assert_eq!(p.sender_login, None);
    assert_eq!(p.repository.full_name, "acme-example/api");
    assert_eq!(p.connection_id, f.conn_id.as_uuid());
    assert_eq!(p.installation_id, 9001);
}

#[tokio::test]
async fn first_call_cursor_with_repos_is_the_backfill_scope() {
    let f = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/web/pulls"))
        .and(query_param("state", "open"))
        .respond_with(ResponseTemplate::new(200).set_body_json(vec![pr_json_at(
            5,
            "open",
            "2026-10-26T08:00:00Z",
        )]))
        .expect(1)
        .mount(&f.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls"))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<Value>::new()))
        .expect(0)
        .mount(&f.server)
        .await;
    // The core writes the scope as `{repos: [...]}`: no `index` or `page` yet.
    let page = run(
        &f,
        "github_pull_request",
        SyncMode::Backfill,
        Some(json!({"repos": ["acme-example/web"]})),
        budget(&f, 20, None),
    )
    .await
    .unwrap();
    assert_eq!(numbers(&page.items), [5]);
    assert!(page.done);

    // An empty scope means every repository of the connection.
    f.server.reset().await;
    for r in ["api", "web"] {
        Mock::given(method("GET"))
            .and(path(format!("/repos/acme-example/{r}/pulls")))
            .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<Value>::new()))
            .expect(1)
            .mount(&f.server)
            .await;
    }
    let page = run(
        &f,
        "github_pull_request",
        SyncMode::Backfill,
        Some(json!({"repos": []})),
        budget(&f, 20, None),
    )
    .await
    .unwrap();
    assert!(page.done);
    // Names the connection does not cover are skipped, not fetched.
    let page = run(
        &f,
        "github_pull_request",
        SyncMode::Backfill,
        Some(json!({"repos": ["other-example/nope"]})),
        budget(&f, 20, None),
    )
    .await
    .unwrap();
    assert!(page.done && page.items.is_empty());
}

#[tokio::test]
async fn reconcile_stops_at_previous_reconcile() {
    let f = Fixture::with_repos(&[repo(11, "acme-example/api")]).await;
    let since: Timestamp = "2026-10-25T00:00:00Z".parse().unwrap();
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls"))
        .and(query_param("state", "all"))
        .and(query_param("sort", "updated"))
        .and(query_param("direction", "desc"))
        .and(query_param("page", "1"))
        .and(header(
            "authorization",
            format!("Bearer {}", support::INSTALL_TOKEN),
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("link", next_link(&f, "acme-example/api", 2).as_str())
                .set_body_json(vec![
                    pr_json_at(30, "open", "2026-10-26T07:00:00Z"),
                    pr_json_at(29, "closed", "2026-10-25T12:00:00Z"),
                    pr_json_at(28, "closed", "2026-10-24T23:59:59Z"),
                    pr_json_at(27, "closed", "2026-10-20T00:00:00Z"),
                ]),
        )
        .expect(1)
        .mount(&f.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls"))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<Value>::new()))
        .expect(0)
        .mount(&f.server)
        .await;

    let page = run(
        &f,
        "github_pull_request",
        SyncMode::Reconcile,
        None,
        budget(&f, 20, Some(since)),
    )
    .await
    .unwrap();
    assert_eq!(numbers(&page.items), [30, 29]);
    assert!(
        page.done,
        "older pull requests end the run for the repository"
    );
    let ItemPayload::GithubPullRequest(p) = &page.items[1].payload else {
        panic!("pr");
    };
    assert_eq!(p.origin, Origin::Reconcile);
    assert_eq!(p.action, None);
}

#[tokio::test]
async fn branches_stream_lists_branches() {
    let f = Fixture::with_repos(&[repo(11, "acme-example/api")]).await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/branches"))
        .and(query_param("per_page", "100"))
        .and(query_param("page", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"name": "main", "commit": {"sha": "aaa111"}},
            {"name": "feature-x", "commit": {"sha": "bbb222"}},
        ])))
        .expect(1)
        .mount(&f.server)
        .await;
    for mode in [SyncMode::Backfill, SyncMode::Reconcile] {
        let page = run(&f, "github_branch", mode, None, budget(&f, 20, None))
            .await
            .unwrap();
        assert!(page.done);
        assert_eq!(page.items.len(), 2);
        let keys: Vec<_> = page.items.iter().map(|i| i.subject_key.as_str()).collect();
        assert_eq!(
            keys,
            ["github:11:branch:main", "github:11:branch:feature-x"]
        );
        let ItemPayload::GithubBranch(b) = &page.items[1].payload else {
            panic!("branch");
        };
        assert!(b.exists);
        assert_eq!(b.head_sha.as_deref(), Some("bbb222"));
        assert_eq!(b.action, None);
        assert_eq!(b.delivery_id, None);
        assert_eq!(
            b.origin,
            if mode == SyncMode::Backfill {
                Origin::Backfill
            } else {
                Origin::Reconcile
            }
        );
        assert_eq!(
            page.items[1].version,
            f.clock_now().as_jiff().as_millisecond()
        );
        f.server.reset().await;
        Mock::given(method("GET"))
            .and(path("/repos/acme-example/api/branches"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"name": "main", "commit": {"sha": "aaa111"}},
                {"name": "feature-x", "commit": {"sha": "bbb222"}},
            ])))
            .mount(&f.server)
            .await;
    }
}

#[tokio::test]
async fn unknown_stream_is_permanent() {
    let f = Fixture::new().await;
    let err = run(&f, "nope", SyncMode::Backfill, None, budget(&f, 1, None))
        .await
        .unwrap_err();
    assert!(matches!(err, ConnectorError::Permanent { .. }));
}

#[tokio::test]
async fn secondary_rate_limit_retry_after_is_rate_limited() {
    let f = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls"))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header("retry-after", "30")
                .set_body_json(json!({"message": "You have exceeded a secondary rate limit."})),
        )
        .mount(&f.server)
        .await;
    let err = run(
        &f,
        "github_pull_request",
        SyncMode::Backfill,
        None,
        budget(&f, 5, None),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err,
        ConnectorError::RateLimited {
            retry_after: Duration::from_secs(30)
        }
    );
    assert_eq!(
        f.gate.outcomes().last(),
        Some(&CallOutcome::RateLimited {
            retry_after: Duration::from_secs(30)
        })
    );

    // The primary limit: 403 with no calls remaining until the reset time.
    f.server.reset().await;
    let reset = f.clock_now().as_jiff().as_second() + 120;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls"))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header("x-ratelimit-remaining", "0")
                .insert_header("x-ratelimit-reset", reset.to_string().as_str())
                .set_body_json(json!({"message": "API rate limit exceeded"})),
        )
        .mount(&f.server)
        .await;
    let err = run(
        &f,
        "github_pull_request",
        SyncMode::Backfill,
        None,
        budget(&f, 5, None),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err,
        ConnectorError::RateLimited {
            retry_after: Duration::from_secs(120)
        }
    );

    // 429 with an HTTP-date Retry-After.
    f.server.reset().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "Mon, 26 Oct 2026 09:01:00 GMT"),
        )
        .mount(&f.server)
        .await;
    let err = run(
        &f,
        "github_pull_request",
        SyncMode::Backfill,
        None,
        budget(&f, 5, None),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err,
        ConnectorError::RateLimited {
            retry_after: Duration::from_secs(60)
        }
    );
}

#[tokio::test]
async fn server_errors_are_transient() {
    let f = Fixture::new().await;
    for status in [500, 502, 503] {
        f.server.reset().await;
        Mock::given(method("GET"))
            .and(path("/repos/acme-example/api/pulls"))
            .respond_with(ResponseTemplate::new(status))
            .mount(&f.server)
            .await;
        let err = run(
            &f,
            "github_pull_request",
            SyncMode::Backfill,
            None,
            budget(&f, 5, None),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, ConnectorError::Transient(_)),
            "{status}: {err:?}"
        );
        assert_eq!(f.gate.outcomes().last(), Some(&CallOutcome::Failure));
    }
}

#[tokio::test]
async fn unauthorized_installation_token_is_reported_to_the_core() {
    let f = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&f.server)
        .await;
    let err = run(
        &f,
        "github_pull_request",
        SyncMode::Backfill,
        None,
        budget(&f, 5, None),
    )
    .await
    .unwrap_err();
    assert_eq!(err, ConnectorError::Unauthorized);
    assert_eq!(
        f.tokens.rejected.lock().unwrap().as_slice(),
        [support::INSTALL_TOKEN]
    );
    // A 401 means the provider is up.
    assert_eq!(f.gate.outcomes().last(), Some(&CallOutcome::Ok));
}

#[tokio::test]
async fn sync_fills_head_repo_for_base_fork_and_deleted_fork() {
    let f = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls"))
        .respond_with(ResponseTemplate::new(200).set_body_json(vec![
            pr_json_at(1, "open", "2026-10-26T08:00:00Z"),
            with_head_repo(
                pr_json_at(2, "open", "2026-10-26T08:01:00Z"),
                Some((501, "fork-owner-example/api")),
            ),
            with_head_repo(pr_json_at(3, "open", "2026-10-26T08:02:00Z"), None),
        ]))
        .mount(&f.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/web/pulls"))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<Value>::new()))
        .mount(&f.server)
        .await;
    let page = run(
        &f,
        "github_pull_request",
        SyncMode::Backfill,
        None,
        budget(&f, 5, None),
    )
    .await
    .unwrap();
    let heads: Vec<_> = page
        .items
        .iter()
        .map(|i| match &i.payload {
            ItemPayload::GithubPullRequest(p) => p.head_repo.clone(),
            _ => panic!("a pull request"),
        })
        .collect();
    assert_eq!(
        heads,
        [
            Some(GithubHeadRepository {
                id: 11,
                full_name: "acme-example/api".into()
            }),
            Some(GithubHeadRepository {
                id: 501,
                full_name: "fork-owner-example/api".into()
            }),
            None,
        ]
    );
}

const SHA_A: &str = "1111111111111111111111111111111111111111";
const SHA_B: &str = "2222222222222222222222222222222222222222";

fn pr_on(number: u64, sha: &str) -> Value {
    let mut pr = pr_json_at(number, "open", "2026-10-26T08:00:00Z");
    pr["head"]["sha"] = json!(sha);
    pr
}

async fn mount_open_prs(f: &Fixture, prs: Vec<Value>, expect: u64) {
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls"))
        .and(query_param("state", "open"))
        .and(query_param("per_page", "100"))
        .and(query_param("page", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(prs))
        .expect(expect)
        .mount(&f.server)
        .await;
}

async fn mount_suites(f: &Fixture, sha: &str, response: ResponseTemplate, expect: u64) {
    Mock::given(method("GET"))
        .and(path(format!(
            "/repos/acme-example/api/commits/{sha}/check-suites"
        )))
        .and(query_param("per_page", "100"))
        .and(query_param("page", "1"))
        .respond_with(response)
        .expect(expect)
        .mount(&f.server)
        .await;
}

fn suites_of(items: &[NormalizedItem]) -> Vec<(u64, String, u64, Origin)> {
    items
        .iter()
        .map(|i| match &i.payload {
            ItemPayload::GithubCheckSuite(s) => (
                s.suite_id,
                s.head_sha.clone(),
                s.latest_check_runs_count,
                s.origin,
            ),
            _ => panic!("a check suite stream"),
        })
        .collect()
}

#[tokio::test]
async fn check_suite_reconcile_catches_a_suite_whose_webhook_was_missed() {
    let f = Fixture::with_repos(&[repo(11, "acme-example/api")]).await;
    mount_open_prs(
        &f,
        vec![pr_on(7, SHA_A), pr_on(8, SHA_B), pr_on(9, SHA_B)],
        1,
    )
    .await;
    mount_suites(
        &f,
        SHA_A,
        ResponseTemplate::new(200).set_body_json(check_suites_json(vec![check_suite_json(
            5001,
            SHA_A,
            "completed",
            Some("success"),
            4,
            "2026-10-25T10:00:00Z",
        )])),
        1,
    )
    .await;
    // Finished after the last reconcile, and no delivery arrived. Two pull requests share the
    // commit, which is read once.
    mount_suites(
        &f,
        SHA_B,
        ResponseTemplate::new(200).set_body_json(check_suites_json(vec![check_suite_json(
            5002,
            SHA_B,
            "completed",
            Some("failure"),
            6,
            "2026-10-26T08:55:00Z",
        )])),
        1,
    )
    .await;
    let since: Timestamp = "2026-10-26T00:00:00Z".parse().unwrap();
    let page = run(
        &f,
        "github_check_suite",
        SyncMode::Reconcile,
        None,
        budget(&f, 20, Some(since)),
    )
    .await
    .unwrap();
    assert!(page.done);
    assert_eq!(page.cursor, None);
    assert_eq!(
        suites_of(&page.items),
        [
            (5001, SHA_A.to_owned(), 4, Origin::Reconcile),
            (5002, SHA_B.to_owned(), 6, Origin::Reconcile)
        ]
    );
    assert_eq!(page.items[1].subject_key, "github:11:check_suite:5002");
    let ItemPayload::GithubCheckSuite(s) = &page.items[1].payload else {
        panic!("a check suite");
    };
    assert_eq!(s.conclusion.as_deref(), Some("failure"));
    assert_eq!(s.delivery_id, None);
}

#[tokio::test]
async fn check_suite_backfill_is_marked_backfill() {
    let f = Fixture::with_repos(&[repo(11, "acme-example/api")]).await;
    mount_open_prs(&f, vec![pr_on(7, SHA_A)], 1).await;
    mount_suites(
        &f,
        SHA_A,
        ResponseTemplate::new(200).set_body_json(check_suites_json(vec![check_suite_json(
            5001,
            SHA_A,
            "queued",
            None,
            0,
            "2026-10-26T08:00:00Z",
        )])),
        1,
    )
    .await;
    let page = run(
        &f,
        "github_check_suite",
        SyncMode::Backfill,
        Some(json!({"repos": ["acme-example/api"]})),
        budget(&f, 20, None),
    )
    .await
    .unwrap();
    assert!(page.done);
    assert_eq!(
        suites_of(&page.items),
        [(5001, SHA_A.to_owned(), 0, Origin::Backfill)]
    );
}

#[tokio::test]
async fn check_suite_sync_continues_across_calls_without_rereading_pull_requests() {
    let f = Fixture::with_repos(&[repo(11, "acme-example/api")]).await;
    mount_open_prs(&f, vec![pr_on(7, SHA_A), pr_on(8, SHA_B)], 1).await;
    for (sha, id) in [(SHA_A, 5001), (SHA_B, 5002)] {
        mount_suites(
            &f,
            sha,
            ResponseTemplate::new(200).set_body_json(check_suites_json(vec![check_suite_json(
                id,
                sha,
                "completed",
                Some("success"),
                2,
                "2026-10-26T08:00:00Z",
            )])),
            1,
        )
        .await;
    }
    // One request per call: the listing, then each commit.
    let first = run(
        &f,
        "github_check_suite",
        SyncMode::Reconcile,
        None,
        budget(&f, 1, None),
    )
    .await
    .unwrap();
    assert!(first.items.is_empty() && !first.done);
    let cursor = first.cursor.clone().unwrap();
    assert_eq!(cursor["listed"], json!(true));
    assert_eq!(cursor["shas"], json!([SHA_A, SHA_B]));
    assert_eq!(cursor["index"], json!(0));

    let second = run(
        &f,
        "github_check_suite",
        SyncMode::Reconcile,
        Some(cursor),
        budget(&f, 1, None),
    )
    .await
    .unwrap();
    assert_eq!(suites_of(&second.items).len(), 1);
    assert_eq!(suites_of(&second.items)[0].0, 5001);
    assert!(!second.done);
    let cursor = second.cursor.clone().unwrap();
    assert_eq!(cursor["shas"], json!([SHA_B]));
    assert_eq!(cursor["listed"], json!(true));

    let third = run(
        &f,
        "github_check_suite",
        SyncMode::Reconcile,
        Some(cursor),
        budget(&f, 1, None),
    )
    .await
    .unwrap();
    assert_eq!(suites_of(&third.items)[0].0, 5002);
    assert!(third.done);
    assert_eq!(third.cursor, None);
}

#[tokio::test]
async fn check_suite_sync_two_requests_per_call_and_moves_to_the_next_repository() {
    let f = Fixture::new().await;
    mount_open_prs(&f, vec![pr_on(7, SHA_A), pr_on(8, SHA_B)], 1).await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/web/pulls"))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<Value>::new()))
        .expect(1)
        .mount(&f.server)
        .await;
    for (sha, id) in [(SHA_A, 5001), (SHA_B, 5002)] {
        mount_suites(
            &f,
            sha,
            ResponseTemplate::new(200).set_body_json(check_suites_json(vec![check_suite_json(
                id,
                sha,
                "completed",
                Some("success"),
                2,
                "2026-10-26T08:00:00Z",
            )])),
            1,
        )
        .await;
    }
    let first = run(
        &f,
        "github_check_suite",
        SyncMode::Reconcile,
        None,
        budget(&f, 2, None),
    )
    .await
    .unwrap();
    assert_eq!(suites_of(&first.items).len(), 1);
    let cursor = first.cursor.clone().unwrap();
    assert_eq!(cursor["index"], json!(0));
    assert_eq!(cursor["shas"], json!([SHA_B]));
    let second = run(
        &f,
        "github_check_suite",
        SyncMode::Reconcile,
        Some(cursor),
        budget(&f, 2, None),
    )
    .await
    .unwrap();
    assert_eq!(suites_of(&second.items).len(), 1);
    assert!(second.done, "the web repository has no open pull request");
    assert_eq!(second.cursor, None);
}

#[tokio::test]
async fn check_suite_sync_skips_a_commit_that_is_gone() {
    let f = Fixture::with_repos(&[repo(11, "acme-example/api")]).await;
    mount_open_prs(
        &f,
        vec![
            pr_on(7, SHA_A),
            pr_on(8, SHA_B),
            pr_on(9, "3333333333333333333333333333333333333333"),
        ],
        1,
    )
    .await;
    mount_suites(&f, SHA_A, ResponseTemplate::new(404), 1).await;
    mount_suites(
        &f,
        SHA_B,
        ResponseTemplate::new(422).set_body_json(json!({"message": "No commit found for SHA"})),
        1,
    )
    .await;
    mount_suites(
        &f,
        "3333333333333333333333333333333333333333",
        ResponseTemplate::new(200).set_body_json(check_suites_json(vec![check_suite_json(
            5003,
            "3333333333333333333333333333333333333333",
            "completed",
            Some("success"),
            1,
            "2026-10-26T08:00:00Z",
        )])),
        1,
    )
    .await;
    let page = run(
        &f,
        "github_check_suite",
        SyncMode::Reconcile,
        None,
        budget(&f, 20, None),
    )
    .await
    .unwrap();
    assert!(page.done);
    assert_eq!(suites_of(&page.items).len(), 1);
    assert_eq!(suites_of(&page.items)[0].0, 5003);
}

#[tokio::test]
async fn pull_request_and_branch_cursors_carry_no_check_suite_fields() {
    let f = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls"))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<Value>::new()))
        .mount(&f.server)
        .await;
    let page = run(
        &f,
        "github_pull_request",
        SyncMode::Backfill,
        None,
        budget(&f, 1, None),
    )
    .await
    .unwrap();
    let cursor = page.cursor.unwrap();
    assert!(cursor.get("listed").is_none() && cursor.get("shas").is_none());
}
