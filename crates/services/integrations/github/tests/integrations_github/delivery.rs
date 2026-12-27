//! Handling stored deliveries (D17): re-fetch, branches, lifecycle.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::{
    Fixture, INSTALL_TOKEN, check_suite_json, check_suites_json, pr_json, with_head_repo,
};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, ResponseTemplate};
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::dto::Status;
use wrapt_integrations_api::events::{
    BranchAction, GithubHeadRepository, Origin, PullRequestState,
};
use wrapt_integrations_api::sdk::{
    Connector as _, Handled, ItemPayload, LifecycleChange, StoredDelivery,
};

fn stored(f: &Fixture, event: &str, key: &str, payload: Value) -> StoredDelivery {
    StoredDelivery {
        id: uuid::Uuid::now_v7(),
        provider: "github".to_owned(),
        connection_id: f.conn_id,
        event_type: event.to_owned(),
        dedupe_key: key.to_owned(),
        resource_id: "x".to_owned(),
        headers: json!({}),
        payload,
    }
}

fn pr_event(action: &str, number: u64) -> Value {
    json!({
        "action": action,
        "number": number,
        "pull_request": {"number": number, "title": "STALE TITLE FROM THE PAYLOAD"},
        "repository": {"id": 11, "full_name": "acme-example/api"},
        "installation": {"id": 9001},
        "sender": {"login": "tom-example"},
    })
}

async fn handle(
    f: &Fixture,
    d: &StoredDelivery,
) -> Result<Handled, wrapt_integrations_api::sdk::ConnectorError> {
    f.connector
        .webhooks()
        .unwrap()
        .handle(&f.conn_ctx(), d)
        .await
}

#[tokio::test]
async fn pull_request_delivery_refetches_and_carries_adr_0035_fields() {
    let f = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls/7"))
        .and(header("authorization", format!("Bearer {INSTALL_TOKEN}")))
        .and(header("user-agent", "wrapt-integrations"))
        .and(header("accept", "application/vnd.github+json"))
        .and(header("x-github-api-version", "2022-11-28"))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr_json(7, "open")))
        .expect(1)
        .mount(&f.server)
        .await;
    let d = stored(&f, "pull_request.opened", "dlv-1", pr_event("opened", 7));
    let Handled::Items(items) = handle(&f, &d).await.unwrap() else {
        panic!("expected items");
    };
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].subject_key, "github:11:pr:7");
    let expected_version = "2026-10-26T08:30:00Z"
        .parse::<Timestamp>()
        .unwrap()
        .as_jiff()
        .as_millisecond();
    assert_eq!(items[0].version, expected_version);
    let ItemPayload::GithubPullRequest(pr) = &items[0].payload else {
        panic!("a pull request");
    };
    assert_eq!(pr.connection_id, f.conn_id.as_uuid());
    assert_eq!(pr.installation_id, 9001);
    assert_eq!(pr.repository.id, 11);
    assert_eq!(pr.repository.full_name, "acme-example/api");
    assert_eq!(pr.repository.default_branch, "main");
    assert!(pr.repository.private);
    assert_eq!(pr.number, 7);
    assert_eq!(pr.url, "https://github.example/acme-example/api/pull/7");
    assert_eq!(
        pr.title, "Add widget 7",
        "the provider is the truth, not the payload"
    );
    assert_eq!(pr.body, "Closes T-1");
    assert!(!pr.body_truncated);
    assert_eq!(pr.state, PullRequestState::Open);
    assert!(!pr.draft && !pr.merged);
    assert_eq!(pr.merged_at, None);
    assert_eq!(pr.closed_at, None);
    assert_eq!(
        (
            pr.head_ref.as_str(),
            pr.head_sha.as_str(),
            pr.base_ref.as_str()
        ),
        ("feature-x", "abc123", "main")
    );
    assert_eq!(pr.author_login, "maya-example");
    assert_eq!(pr.action.as_deref(), Some("opened"));
    assert_eq!(pr.origin, Origin::Webhook);
    assert_eq!(pr.delivery_id.as_deref(), Some("dlv-1"));
    assert_eq!(pr.sender_login.as_deref(), Some("tom-example"));
    // Through the gate on the installation's key.
    assert!(
        f.gate
            .admitted
            .lock()
            .unwrap()
            .iter()
            .all(|(k, n)| k == "github:9001" && *n == 80)
    );
}

/// The head repository the webhook path reports for a pull request fetched with `pr`.
async fn webhook_head_repo(pr: Value) -> Option<GithubHeadRepository> {
    let f = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr))
        .mount(&f.server)
        .await;
    let d = stored(&f, "pull_request.opened", "dlv-hr", pr_event("opened", 7));
    let Handled::Items(items) = handle(&f, &d).await.unwrap() else {
        panic!("expected items");
    };
    let ItemPayload::GithubPullRequest(pr) = &items[0].payload else {
        panic!("a pull request");
    };
    pr.head_repo.clone()
}

#[tokio::test]
async fn head_repo_is_the_base_repository_a_fork_or_none() {
    let same = webhook_head_repo(pr_json(7, "open")).await;
    assert_eq!(
        same,
        Some(GithubHeadRepository {
            id: 11,
            full_name: "acme-example/api".into()
        })
    );
    let fork = webhook_head_repo(with_head_repo(
        pr_json(7, "open"),
        Some((501, "fork-owner-example/api")),
    ))
    .await;
    assert_eq!(
        fork,
        Some(GithubHeadRepository {
            id: 501,
            full_name: "fork-owner-example/api".into()
        })
    );
    let deleted = webhook_head_repo(with_head_repo(pr_json(7, "open"), None)).await;
    assert_eq!(deleted, None);
}

#[tokio::test]
async fn merged_pull_request_is_read_from_merged_at() {
    let f = Fixture::new().await;
    let mut pr = pr_json(9, "closed");
    pr["merged"] = json!(true);
    pr["merged_at"] = json!("2026-10-26T08:00:00Z");
    pr["closed_at"] = json!("2026-10-26T08:00:00Z");
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls/9"))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr))
        .mount(&f.server)
        .await;
    let d = stored(&f, "pull_request.closed", "dlv-9", pr_event("closed", 9));
    let Handled::Items(items) = handle(&f, &d).await.unwrap() else {
        panic!("items");
    };
    let ItemPayload::GithubPullRequest(pr) = &items[0].payload else {
        panic!("pr");
    };
    assert_eq!(pr.state, PullRequestState::Closed);
    assert!(pr.merged);
    assert_eq!(pr.merged_at, Some("2026-10-26T08:00:00Z".parse().unwrap()));
    assert_eq!(pr.closed_at, Some("2026-10-26T08:00:00Z".parse().unwrap()));
}

#[tokio::test]
async fn pull_request_gone_is_ignored_as_not_found() {
    let f = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls/7"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&f.server)
        .await;
    let d = stored(&f, "pull_request.opened", "dlv-1", pr_event("opened", 7));
    assert_eq!(handle(&f, &d).await.unwrap(), Handled::Ignored("not_found"));
}

#[tokio::test]
async fn body_truncated_at_32_kib() {
    let f = Fixture::new().await;
    // Multi-byte characters: the cut must not split one.
    let long = "é".repeat(20_000); // 40,000 bytes
    let mut pr = pr_json(7, "open");
    pr["body"] = json!(long);
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr))
        .mount(&f.server)
        .await;
    let d = stored(&f, "pull_request.edited", "dlv-1", pr_event("edited", 7));
    let Handled::Items(items) = handle(&f, &d).await.unwrap() else {
        panic!("items");
    };
    let ItemPayload::GithubPullRequest(pr) = &items[0].payload else {
        panic!("pr");
    };
    assert!(pr.body_truncated);
    assert!(pr.body.len() <= 32 * 1024);
    assert!(pr.body.len() > 32 * 1024 - 4);
    assert!(pr.body.chars().all(|c| c == 'é'));

    // Exactly 32 KiB is kept whole.
    let mut exact = pr_json(8, "open");
    exact["body"] = json!("a".repeat(32 * 1024));
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls/8"))
        .respond_with(ResponseTemplate::new(200).set_body_json(exact))
        .mount(&f.server)
        .await;
    let d = stored(&f, "pull_request.edited", "dlv-2", pr_event("edited", 8));
    let Handled::Items(items) = handle(&f, &d).await.unwrap() else {
        panic!("items");
    };
    let ItemPayload::GithubPullRequest(pr) = &items[0].payload else {
        panic!("pr");
    };
    assert!(!pr.body_truncated);
    assert_eq!(pr.body.len(), 32 * 1024);
}

fn branch_event(kind: &str, name: &str) -> Value {
    json!({
        "ref": name,
        "ref_type": kind,
        "repository": {"id": 11, "full_name": "acme-example/api"},
        "installation": {"id": 9001},
        "sender": {"login": "tom-example"},
    })
}

#[tokio::test]
async fn branch_create_delete_checks_existence() {
    let f = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/branches/feature-x"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"name": "feature-x", "commit": {"sha": "deadbeef"}})),
        )
        .mount(&f.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/branches/old-branch"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&f.server)
        .await;

    let created = stored(&f, "create", "dlv-c", branch_event("branch", "feature-x"));
    let Handled::Items(items) = handle(&f, &created).await.unwrap() else {
        panic!("items");
    };
    assert_eq!(items[0].subject_key, "github:11:branch:feature-x");
    let ItemPayload::GithubBranch(b) = &items[0].payload else {
        panic!("branch");
    };
    assert!(b.exists);
    assert_eq!(b.head_sha.as_deref(), Some("deadbeef"));
    assert_eq!(b.action, Some(BranchAction::Created));
    assert_eq!(b.origin, Origin::Webhook);
    assert_eq!(b.delivery_id.as_deref(), Some("dlv-c"));
    assert_eq!(b.sender_login.as_deref(), Some("tom-example"));
    assert_eq!(b.installation_id, 9001);
    assert_eq!(b.repository.full_name, "acme-example/api");
    assert_eq!(items[0].version, f.clock_now().as_jiff().as_millisecond());

    let deleted = stored(&f, "delete", "dlv-d", branch_event("branch", "old-branch"));
    let Handled::Items(items) = handle(&f, &deleted).await.unwrap() else {
        panic!("items");
    };
    let ItemPayload::GithubBranch(b) = &items[0].payload else {
        panic!("branch");
    };
    assert!(!b.exists);
    assert_eq!(b.head_sha, None);
    assert_eq!(b.action, Some(BranchAction::Deleted));

    // A delivery for a branch that exists although it says "delete" (recreated since): the
    // check wins.
    let stale = stored(&f, "delete", "dlv-s", branch_event("branch", "feature-x"));
    let Handled::Items(items) = handle(&f, &stale).await.unwrap() else {
        panic!("items");
    };
    let ItemPayload::GithubBranch(b) = &items[0].payload else {
        panic!("branch");
    };
    assert!(b.exists);
    assert_eq!(b.action, Some(BranchAction::Deleted));
}

#[tokio::test]
async fn tag_events_ignored() {
    let f = Fixture::new().await;
    for event in ["create", "delete"] {
        let d = stored(&f, event, "dlv-t", branch_event("tag", "v1.0.0"));
        assert_eq!(handle(&f, &d).await.unwrap(), Handled::Ignored("tag"));
    }
    assert!(f.server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn unknown_repository_ignored() {
    let f = Fixture::new().await;
    let mut event = pr_event("opened", 7);
    event["repository"] = json!({"id": 99, "full_name": "other-example/elsewhere"});
    let d = stored(&f, "pull_request.opened", "dlv-u", event);
    assert_eq!(
        handle(&f, &d).await.unwrap(),
        Handled::Ignored("unknown_repository")
    );
    let mut event = branch_event("branch", "x");
    event["repository"] = json!({"id": 99, "full_name": "other-example/elsewhere"});
    let d = stored(&f, "create", "dlv-u2", event);
    assert_eq!(
        handle(&f, &d).await.unwrap(),
        Handled::Ignored("unknown_repository")
    );
    assert!(f.server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn unsupported_events_are_ignored() {
    let f = Fixture::new().await;
    let d = stored(&f, "push", "dlv-p", json!({"ref": "refs/heads/main"}));
    assert_eq!(
        handle(&f, &d).await.unwrap(),
        Handled::Ignored("unsupported_event")
    );
}

#[tokio::test]
async fn installation_deleted_revokes() {
    let f = Fixture::new().await;
    let d = stored(
        &f,
        "installation.deleted",
        "dlv-i",
        json!({"action": "deleted", "installation": {"id": 9001}}),
    );
    assert_eq!(
        handle(&f, &d).await.unwrap(),
        Handled::Lifecycle(vec![LifecycleChange::Status(
            Status::Revoked,
            Some("installation_deleted".to_owned())
        )])
    );
}

#[tokio::test]
async fn installation_suspend_pauses() {
    let f = Fixture::new().await;
    let d = stored(
        &f,
        "installation.suspend",
        "dlv-s",
        json!({"action": "suspend", "installation": {"id": 9001}}),
    );
    assert_eq!(
        handle(&f, &d).await.unwrap(),
        Handled::Lifecycle(vec![LifecycleChange::Status(
            Status::Paused,
            Some("suspended".to_owned())
        )])
    );
    for action in ["unsuspend", "new_permissions_accepted"] {
        let d = stored(
            &f,
            &format!("installation.{action}"),
            "dlv-u",
            json!({"action": action, "installation": {"id": 9001}}),
        );
        assert_eq!(
            handle(&f, &d).await.unwrap(),
            Handled::Lifecycle(vec![LifecycleChange::Status(Status::Active, None)])
        );
    }
}

#[tokio::test]
async fn repositories_added_backfills() {
    let f = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .and(header("authorization", format!("Bearer {INSTALL_TOKEN}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "total_count": 3,
            "repositories": [
                {"id": 11, "full_name": "acme-example/api", "private": true, "default_branch": "main"},
                {"id": 12, "full_name": "acme-example/web", "private": true, "default_branch": "main"},
                {"id": 13, "full_name": "acme-example/docs", "private": false, "default_branch": "main"},
            ],
        })))
        .mount(&f.server)
        .await;
    let d = stored(
        &f,
        "installation_repositories.added",
        "dlv-r",
        json!({
            "action": "added",
            "installation": {"id": 9001},
            "repositories_added": [{"id": 13, "full_name": "acme-example/docs"}],
            "repositories_removed": [],
        }),
    );
    let Handled::Lifecycle(changes) = handle(&f, &d).await.unwrap() else {
        panic!("lifecycle");
    };
    assert_eq!(changes.len(), 4);
    let LifecycleChange::Metadata(meta) = &changes[0] else {
        panic!("metadata first: {changes:?}");
    };
    assert_eq!(meta["repositories"].as_array().unwrap().len(), 3);
    assert_eq!(
        meta["account"]["login"],
        json!("acme-example"),
        "the rest of the metadata is kept"
    );
    assert_eq!(
        changes[1..],
        [
            LifecycleChange::Backfill {
                stream: "github_pull_request".to_owned(),
                scope: json!({"repos": ["acme-example/docs"]}),
            },
            LifecycleChange::Backfill {
                stream: "github_branch".to_owned(),
                scope: json!({"repos": ["acme-example/docs"]}),
            },
            LifecycleChange::Backfill {
                stream: "github_check_suite".to_owned(),
                scope: json!({"repos": ["acme-example/docs"]}),
            },
        ]
    );

    // Removal only refreshes the metadata.
    let d = stored(
        &f,
        "installation_repositories.removed",
        "dlv-r2",
        json!({
            "action": "removed",
            "installation": {"id": 9001},
            "repositories_added": [],
            "repositories_removed": [{"id": 12, "full_name": "acme-example/web"}],
        }),
    );
    let Handled::Lifecycle(changes) = handle(&f, &d).await.unwrap() else {
        panic!("lifecycle");
    };
    assert_eq!(changes.len(), 1);
    assert!(matches!(changes[0], LifecycleChange::Metadata(_)));
}

#[tokio::test]
async fn installation_events_of_another_installation_are_ignored() {
    let f = Fixture::new().await;
    for (event, action) in [
        ("installation", "deleted"),
        ("installation", "suspend"),
        ("installation_repositories", "added"),
    ] {
        let d = stored(
            &f,
            &format!("{event}.{action}"),
            "dlv-other",
            json!({
                "action": action,
                "installation": {"id": 4242},
                "repositories_added": [{"id": 13, "full_name": "acme-example/docs"}],
            }),
        );
        assert_eq!(
            handle(&f, &d).await.unwrap(),
            Handled::Ignored("other_installation"),
            "{event}.{action}"
        );
    }
}

const SHA: &str = "9fceb02d0ae598e95dc970b74767f19372d61af8";

fn check_suite_event() -> Value {
    json!({
        "action": "completed",
        "check_suite": {
            "id": 4401, "head_sha": SHA, "status": "completed", "conclusion": "success",
            "latest_check_runs_count": 1, "updated_at": "2026-10-26T08:00:00Z",
            "app": {"slug": "github-actions"},
        },
        "repository": {"id": 11, "full_name": "acme-example/api"},
        "installation": {"id": 9001},
        "sender": {"login": "tom-example"},
    })
}

fn ms(text: &str) -> i64 {
    text.parse::<Timestamp>()
        .unwrap()
        .as_jiff()
        .as_millisecond()
}

#[tokio::test]
async fn check_suite_delivery_emits_every_suite_of_the_commit() {
    let f = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/repos/acme-example/api/commits/{SHA}/check-suites"
        )))
        .and(query_param("per_page", "100"))
        .and(query_param("page", "1"))
        .and(header("authorization", format!("Bearer {INSTALL_TOKEN}")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(check_suites_json(vec![
                // The delivered one: the payload said success with 1 run, the provider says failure.
                check_suite_json(
                    4401,
                    SHA,
                    "completed",
                    Some("failure"),
                    9,
                    "2026-10-26T08:45:00Z",
                ),
                check_suite_json(4402, SHA, "in_progress", None, 3, "2026-10-26T08:46:00Z"),
                check_suite_json(4403, SHA, "queued", None, 0, "2026-10-26T08:47:00Z"),
            ])),
        )
        .expect(1)
        .mount(&f.server)
        .await;
    let d = stored(&f, "check_suite.completed", "dlv-cs", check_suite_event());
    let Handled::Items(items) = handle(&f, &d).await.unwrap() else {
        panic!("expected items");
    };
    assert_eq!(items.len(), 3);
    let keys: Vec<_> = items.iter().map(|i| i.subject_key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "github:11:check_suite:4401",
            "github:11:check_suite:4402",
            "github:11:check_suite:4403"
        ]
    );
    assert_eq!(
        items.iter().map(|i| i.version).collect::<Vec<_>>(),
        [
            ms("2026-10-26T08:45:00Z"),
            ms("2026-10-26T08:46:00Z"),
            ms("2026-10-26T08:47:00Z")
        ]
    );
    let expected = [
        ("completed", Some("failure"), 9_u64, "2026-10-26T08:45:00Z"),
        ("in_progress", None, 3, "2026-10-26T08:46:00Z"),
        ("queued", None, 0, "2026-10-26T08:47:00Z"),
    ];
    for (item, (status, conclusion, runs, updated)) in items.iter().zip(expected) {
        assert_eq!(
            item.binding.as_ref().map(|b| (b.0.as_str(), b.1.as_str())),
            Some(("github_repo", "acme-example/api"))
        );
        let ItemPayload::GithubCheckSuite(s) = &item.payload else {
            panic!("a check suite");
        };
        assert_eq!(s.connection_id, f.conn_id.as_uuid());
        assert_eq!(s.installation_id, Some(9001));
        assert_eq!(s.repository.id, 11);
        assert_eq!(s.repository.full_name, "acme-example/api");
        assert_eq!(s.head_sha, SHA);
        assert_eq!(s.app.as_deref(), Some("github-actions"));
        assert_eq!(s.status, status);
        assert_eq!(s.conclusion.as_deref(), conclusion);
        assert_eq!(s.latest_check_runs_count, runs);
        assert_eq!(s.updated_at, updated.parse::<Timestamp>().unwrap());
        assert_eq!(s.origin, Origin::Webhook);
        assert_eq!(s.delivery_id.as_deref(), Some("dlv-cs"));
    }
}

#[tokio::test]
async fn check_suite_delivery_follows_pages_and_fills_gaps() {
    let f = Fixture::new().await;
    let listing = format!("/repos/acme-example/api/commits/{SHA}/check-suites");
    let mut suite = check_suite_json(4501, SHA, "completed", None, 2, "2026-10-26T08:45:00Z");
    suite["status"] = Value::Null;
    suite["updated_at"] = Value::Null;
    suite["app"] = json!({"id": 1, "name": "Example CI"});
    Mock::given(method("GET"))
        .and(path(listing.clone()))
        .and(query_param("page", "1"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header(
                    "link",
                    format!("<{}{listing}?page=2>; rel=\"next\"", f.server.uri()).as_str(),
                )
                .set_body_json(check_suites_json(vec![suite])),
        )
        .expect(1)
        .mount(&f.server)
        .await;
    Mock::given(method("GET"))
        .and(path(listing))
        .and(query_param("page", "2"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(check_suites_json(vec![check_suite_json(
                4502,
                SHA,
                "completed",
                Some("success"),
                1,
                "2026-10-26T08:50:00Z",
            )])),
        )
        .expect(1)
        .mount(&f.server)
        .await;
    let d = stored(&f, "check_suite.completed", "dlv-cs2", check_suite_event());
    let Handled::Items(items) = handle(&f, &d).await.unwrap() else {
        panic!("expected items");
    };
    assert_eq!(items.len(), 2);
    let ItemPayload::GithubCheckSuite(s) = &items[0].payload else {
        panic!("a check suite");
    };
    assert_eq!(s.status, "queued", "no status reads as queued");
    assert_eq!(
        s.app.as_deref(),
        Some("Example CI"),
        "the name when there is no slug"
    );
    // No updated_at: the suite's created_at.
    assert_eq!(
        s.updated_at,
        "2026-10-26T08:00:00Z".parse::<Timestamp>().unwrap()
    );
}

#[tokio::test]
async fn check_suite_delivery_ignores_unknown_repository_and_missing_commit() {
    let f = Fixture::new().await;
    let mut event = check_suite_event();
    event["repository"] = json!({"id": 99, "full_name": "other-example/elsewhere"});
    let d = stored(&f, "check_suite.completed", "dlv-u", event);
    assert_eq!(
        handle(&f, &d).await.unwrap(),
        Handled::Ignored("unknown_repository")
    );
    assert!(f.server.received_requests().await.unwrap().is_empty());

    let mut event = check_suite_event();
    event["check_suite"] = json!({"id": 4401});
    let d = stored(&f, "check_suite.completed", "dlv-m", event);
    assert_eq!(handle(&f, &d).await.unwrap(), Handled::Ignored("malformed"));

    for status in [404, 422] {
        f.server.reset().await;
        Mock::given(method("GET"))
            .and(path(format!(
                "/repos/acme-example/api/commits/{SHA}/check-suites"
            )))
            .respond_with(
                ResponseTemplate::new(status)
                    .set_body_json(json!({"message": format!("No commit found for SHA: {SHA}")})),
            )
            .mount(&f.server)
            .await;
        let d = stored(&f, "check_suite.completed", "dlv-n", check_suite_event());
        assert_eq!(
            handle(&f, &d).await.unwrap(),
            Handled::Ignored("not_found"),
            "{status}"
        );
    }
}
