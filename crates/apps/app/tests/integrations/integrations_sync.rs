//! Sync runs through the composed app and a mock GitHub: pages read before a
//! rate limit are committed, and a repository added during a running sync is still synced.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::integrations::{Api, Github, INSTALLATION, borrowed, master_key, pull_request};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, Request, Respond, ResponseTemplate};
use wrapt_core::Ctx;
use wrapt_integrations_github::client::gate_key;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const PAGES: u64 = 25;

const OUTBOX_PR: &str = "integrations.github_pull_request.synced";

/// Two pages of open pull requests for `acme-example/api`, mounted ahead of the empty default.
async fn two_pages(github: &Github) {
    let next = format!(
        "<{}/repos/acme-example/api/pulls?page=2>; rel=\"next\"",
        github.server.uri()
    );
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls"))
        .and(query_param("page", "1"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("link", next.as_str())
                .set_body_json(json!([pull_request(1, "2026-10-20T13:00:00Z")])),
        )
        .with_priority(1)
        .mount(&github.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls"))
        .and(query_param("page", "2"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([pull_request(2, "2026-10-20T13:01:00Z")])),
        )
        .with_priority(1)
        .mount(&github.server)
        .await;
}

async fn requests_for_page(github: &Github, page: &str) -> usize {
    github
        .server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| {
            r.url.path() == "/repos/acme-example/api/pulls"
                && r.url.query_pairs().any(|(k, v)| k == "page" && v == page)
        })
        .count()
}

#[tokio::test]
async fn pages_read_before_a_rate_limit_are_committed_and_the_run_continues_after_them() {
    let github = Github::start().await;
    two_pages(&github).await;
    let settings = github.settings(&master_key());
    let api = Api::new(&borrowed(&settings)).await;
    let t = &api.t;
    let cx = Ctx::system("test", t.clock.clone());
    // Connecting enqueues the backfill; it has not run yet.
    t.app
        .platform
        .integrations
        .ensure_configured(&cx)
        .await
        .unwrap();
    // The installation's bucket holds a single token: the second page is rate limited.
    t.app
        .jobs
        .rate_limit(
            t.test.db(),
            &cx,
            &gate_key(INSTALLATION.parse().unwrap()),
            2,
        )
        .await
        .unwrap();
    drain_until_idle(
        &t.app.jobs,
        t.test.db(),
        DrainOptions::new().with_clock(t.clock.clone()),
    )
    .await
    .unwrap();
    let synced: i64 = sqlx::query_scalar("SELECT count(*) FROM events.outbox WHERE type = $1")
        .bind(OUTBOX_PR)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(synced, 2, "both pull requests were synced");
    // Two streams list the open pull requests with the same request: `github_pull_request` and
    // `github_check_suite` (for the head commits). Each reads each page once.
    assert_eq!(
        requests_for_page(&github, "1").await,
        2,
        "the first page was read once per stream, not again after the limit"
    );
    assert_eq!(requests_for_page(&github, "2").await, 2);
}

/// 25 pages of one pull request each for `acme-example/api`: more than one invocation reads.
struct ManyPages {
    base: String,
}

impl Respond for ManyPages {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let page: u64 = request
            .url
            .query_pairs()
            .find(|(k, _)| k == "page")
            .and_then(|(_, v)| v.parse().ok())
            .unwrap_or(1);
        let mut response = ResponseTemplate::new(200)
            .set_body_json(json!([pull_request(page, "2026-10-20T13:00:00Z")]));
        if page < PAGES {
            response = response.insert_header(
                "link",
                format!(
                    "<{}/repos/acme-example/api/pulls?page={}>; rel=\"next\"",
                    self.base,
                    page + 1
                )
                .as_str(),
            );
        }
        response
    }
}

/// Pull request 900 of `acme-example/web`, which only the later repository listing knows.
async fn second_repository(github: &Github) {
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/web/pulls"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([pull_request(900, "2026-10-20T13:02:00Z")])),
        )
        .with_priority(1)
        .mount(&github.server)
        .await;
}

#[tokio::test]
async fn a_repository_added_during_a_running_sync_is_synced_when_the_run_ends() {
    let github = Github::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls"))
        .respond_with(ManyPages {
            base: github.server.uri(),
        })
        .with_priority(1)
        .mount(&github.server)
        .await;
    second_repository(&github).await;
    let settings = github.settings(&master_key());
    let api = Api::new(&borrowed(&settings)).await;
    let t = &api.t;
    let svc = &t.app.platform.integrations;
    let cx = Ctx::system("test", t.clock.clone());
    svc.ensure_configured(&cx).await.unwrap();
    let id: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM integrations.connection WHERE provider = 'github'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();

    // The first invocation reads 20 pages and yields: the run is under way.
    let mut one_round = DrainOptions::new().with_clock(t.clock.clone());
    one_round.max_rounds = 1;
    let _ = drain_until_idle(&t.app.jobs, t.test.db(), one_round).await;
    let running: String = sqlx::query_scalar(
        "SELECT status FROM integrations.sync_cursor \
         WHERE connection_id = $1 AND stream = 'github_pull_request'",
    )
    .bind(id)
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(running, "running", "the run is under way");

    // GitHub now lists a second repository, and says it was added to the installation.
    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "total_count": 2,
            "repositories": [
                {"id": 11, "full_name": "acme-example/api", "private": true, "default_branch": "main"},
                {"id": 12, "full_name": "acme-example/web", "private": true, "default_branch": "main"},
            ],
        })))
        .with_priority(1)
        .mount(&github.server)
        .await;
    let delivery = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO integrations.webhook_delivery \
         (id, provider, connection_id, dedupe_key, event_type, resource_id, status, headers, \
          payload, received_at) \
         VALUES ($1, 'github', $2, 'dlv-added', 'installation_repositories.added', \
                 'installation:9001', 'received', '{}', $3, now())",
    )
    .bind(delivery)
    .bind(id)
    .bind(json!({
        "action": "added",
        "installation": {"id": 9001},
        "repositories_added": [{"id": 12, "full_name": "acme-example/web"}],
        "repositories_removed": [],
    }))
    .execute(t.test.admin())
    .await
    .unwrap();
    svc.process_delivery(delivery, 1, 10).await.unwrap();

    drain_until_idle(
        &t.app.jobs,
        t.test.db(),
        DrainOptions::new().with_clock(t.clock.clone()),
    )
    .await
    .unwrap();
    let mut numbers: Vec<i64> = sqlx::query_scalar(
        "SELECT (payload->>'number')::bigint FROM events.outbox WHERE type = $1 ORDER BY 1",
    )
    .bind(OUTBOX_PR)
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    numbers.dedup();
    let mut expected: Vec<i64> = (1..=25).collect();
    expected.push(900);
    assert_eq!(numbers, expected, "the added repository was synced too");
}
