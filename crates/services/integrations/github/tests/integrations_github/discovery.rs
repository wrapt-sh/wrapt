//! Repository discovery from the installations (OV4h): `installation_repositories` and `covers`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::{Fixture, INSTALLATION, conn_info};
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};
use wrapt_integrations_api::domain::{
    RepoListOutcome, RepoListQuery, RepoSummary, RepoTokenOutcome, RepoTokenRequest,
};
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_integrations_api::sdk::{Connector as _, Handled, LifecycleChange, StoredDelivery};

/// 120 repositories `acme-example/repo-000..119`, listed in a scrambled order; every third is
/// public, the default branch alternates.
fn many() -> Vec<Value> {
    let mut all: Vec<Value> = (0..120u64)
        .map(|i| {
            json!({
                "id": 1000 + i,
                "full_name": format!("acme-example/repo-{i:03}"),
                "private": i % 3 != 0,
                "default_branch": if i % 2 == 0 { "main" } else { "trunk" },
            })
        })
        .collect();
    all.reverse();
    all.rotate_left(17);
    all
}

fn names(items: &[RepoSummary]) -> Vec<String> {
    items.iter().map(|r| r.full_name.clone()).collect()
}

fn query(q: Option<&str>, after: Option<&str>, limit: u16, refresh: bool) -> RepoListQuery {
    RepoListQuery {
        q: q.map(str::to_owned),
        after: after.map(str::to_owned),
        limit,
        refresh,
    }
}

async fn list(f: &Fixture, q: &RepoListQuery) -> RepoListOutcome {
    f.connector
        .repo_access()
        .installation_repositories(&f.system_cx(), q)
        .await
        .unwrap()
}

fn listed(out: RepoListOutcome) -> (Vec<RepoSummary>, Option<String>, bool) {
    match out {
        RepoListOutcome::Listed {
            items,
            next,
            refreshed,
        } => (items, next, refreshed),
        RepoListOutcome::NotConfigured => panic!("expected a list"),
    }
}

async fn mount_listing(f: &Fixture, repos: &[Value]) {
    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "total_count": repos.len(),
            "repositories": repos,
        })))
        .mount(&f.server)
        .await;
}

async fn requests(f: &Fixture) -> Vec<(String, String)> {
    f.server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| (r.method.to_string(), r.url.path().to_owned()))
        .collect()
}

#[tokio::test]
async fn pages_are_sorted_stable_and_end_after_the_last() {
    let f = Fixture::with_repos(&many()).await;
    let (first, next, refreshed) = listed(list(&f, &query(None, None, 50, false)).await);
    assert!(!refreshed);
    assert_eq!(first.len(), 50);
    assert_eq!(first[0].full_name, "acme-example/repo-000");
    assert_eq!(first[49].full_name, "acme-example/repo-049");
    assert_eq!(next.as_deref(), Some("acme-example/repo-049"));
    // Visibility, default branch and the connection come with each row.
    assert!(!first[0].private, "repo-000 is public");
    assert_eq!(first[0].default_branch, "main");
    assert!(first[1].private);
    assert_eq!(first[1].default_branch, "trunk");
    assert_eq!(first[1].connection_id, f.conn_id);

    let (second, next, _) = listed(list(&f, &query(None, next.as_deref(), 50, false)).await);
    assert_eq!(second.len(), 50);
    assert_eq!(second[0].full_name, "acme-example/repo-050");
    let (third, next, _) = listed(list(&f, &query(None, next.as_deref(), 50, false)).await);
    assert_eq!(third.len(), 20);
    assert_eq!(third[19].full_name, "acme-example/repo-119");
    assert_eq!(next, None, "no page after the last");

    // Stable: the same page again is identical.
    let (again, _, _) = listed(list(&f, &query(None, None, 50, false)).await);
    assert_eq!(again, first);
    // The pages together are every repository once, in order.
    let mut all = names(&first);
    all.extend(names(&second));
    all.extend(names(&third));
    let mut sorted = all.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(all, sorted);
    assert_eq!(all.len(), 120);
}

#[tokio::test]
async fn limit_is_clamped_to_one_through_two_hundred() {
    let f = Fixture::with_repos(&many()).await;
    let (zero, _, _) = listed(list(&f, &query(None, None, 0, false)).await);
    assert_eq!(zero.len(), 1);
    let (big, next, _) = listed(list(&f, &query(None, None, 500, false)).await);
    assert_eq!(big.len(), 120);
    assert_eq!(next, None);
}

#[tokio::test]
async fn search_is_a_case_insensitive_substring_of_the_full_name() {
    let f = Fixture::with_repos(&many()).await;
    let (hits, next, _) = listed(list(&f, &query(Some("REPO-01"), None, 50, false)).await);
    assert_eq!(hits.len(), 10);
    assert_eq!(hits[0].full_name, "acme-example/repo-010");
    assert_eq!(next, None);
    let (owner, _, _) = listed(list(&f, &query(Some("ACME-EX"), None, 200, false)).await);
    assert_eq!(owner.len(), 120, "the owner part matches too");
    let (none, next, _) =
        listed(list(&f, &query(Some("nothing-like-this"), None, 50, false)).await);
    assert!(none.is_empty());
    assert_eq!(next, None);
}

fn removal_delivery(f: &Fixture) -> StoredDelivery {
    StoredDelivery {
        id: uuid::Uuid::now_v7(),
        provider: "github".to_owned(),
        connection_id: f.conn_id,
        event_type: "installation_repositories.removed".to_owned(),
        dedupe_key: "dlv-removed".to_owned(),
        resource_id: "x".to_owned(),
        headers: json!({}),
        payload: json!({
            "action": "removed",
            "installation": {"id": 9001},
            "repositories_added": [],
            "repositories_removed": [{"id": 12, "full_name": "acme-example/web"}],
        }),
    }
}

#[tokio::test]
async fn a_repository_the_installation_drops_leaves_the_list_after_the_webhook() {
    let f = Fixture::new().await;
    let (before, _, _) = listed(list(&f, &query(None, None, 50, false)).await);
    assert_eq!(
        names(&before),
        ["acme-example/api", "acme-example/web"],
        "the fixture covers two"
    );
    // GitHub now lists only `api`; the webhook re-reads it and the core stores the metadata.
    mount_listing(&f, &[support::repo(11, "acme-example/api")]).await;
    let Handled::Lifecycle(changes) = f
        .connector
        .webhooks()
        .unwrap()
        .handle(&f.conn_ctx(), &removal_delivery(&f))
        .await
        .unwrap()
    else {
        panic!("lifecycle");
    };
    let Some(LifecycleChange::Metadata(metadata)) = changes.first() else {
        panic!("metadata first: {changes:?}");
    };
    f.host.connections.lock().unwrap()[0].metadata = metadata.clone();

    let (after, _, _) = listed(list(&f, &query(None, None, 50, false)).await);
    assert_eq!(names(&after), ["acme-example/api"]);
    let covered = f
        .connector
        .repo_access()
        .covers(&f.system_cx(), &["acme-example/web".to_owned()])
        .await
        .unwrap();
    assert!(covered.is_empty(), "no longer covered: {covered:?}");
}

#[tokio::test]
async fn a_repository_the_installation_drops_leaves_the_list_on_refresh() {
    let f = Fixture::new().await;
    mount_listing(&f, &[support::repo(11, "acme-example/api")]).await;
    let (items, _, refreshed) = listed(list(&f, &query(None, None, 50, true)).await);
    assert!(refreshed);
    assert_eq!(names(&items), ["acme-example/api"]);
    // The refresh stored what it read, so a later list without a refresh agrees.
    let (cached, _, refreshed) = listed(list(&f, &query(None, None, 50, false)).await);
    assert!(!refreshed);
    assert_eq!(names(&cached), ["acme-example/api"]);
}

#[tokio::test]
async fn a_failing_github_returns_the_cache_unrefreshed() {
    let f = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&f.server)
        .await;
    let (items, _, refreshed) = listed(list(&f, &query(None, None, 50, true)).await);
    assert!(!refreshed);
    assert_eq!(names(&items), ["acme-example/api", "acme-example/web"]);
}

#[tokio::test]
async fn a_stalled_github_returns_the_cache_within_the_deadline() {
    let f = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"total_count": 0, "repositories": []}))
                .set_delay(Duration::from_secs(8)),
        )
        .mount(&f.server)
        .await;
    let started = Instant::now();
    let (items, _, refreshed) = listed(list(&f, &query(None, None, 50, true)).await);
    let took = started.elapsed();
    assert!(!refreshed);
    assert_eq!(names(&items), ["acme-example/api", "acme-example/web"]);
    assert!(took < Duration::from_secs(6), "returned after {took:?}");
}

#[tokio::test]
async fn two_installations_merge_without_duplicates_and_the_oldest_wins() {
    let f = Fixture::new().await;
    let second = ConnectionId::new();
    f.host.connections.lock().unwrap().push(conn_info(
        second,
        "9002",
        &[
            // Also covered by the first installation, spelled differently.
            support::repo(11, "Acme-Example/API"),
            support::repo(21, "other-example/tool"),
        ],
    ));
    let (items, next, _) = listed(list(&f, &query(None, None, 50, false)).await);
    assert_eq!(
        names(&items),
        ["acme-example/api", "acme-example/web", "other-example/tool"]
    );
    assert_eq!(next, None);
    assert_eq!(items[0].connection_id, f.conn_id, "the oldest connection");
    assert_eq!(items[2].connection_id, second);
}

#[tokio::test]
async fn covers_is_case_insensitive_and_answers_the_requested_spelling() {
    let f = Fixture::new().await;
    let asked = [
        "ACME-EXAMPLE/Api".to_owned(),
        "acme-example/web".to_owned(),
        "acme-example/missing".to_owned(),
    ];
    let covered = f
        .connector
        .repo_access()
        .covers(&f.system_cx(), &asked)
        .await
        .unwrap();
    assert_eq!(
        covered.into_iter().collect::<Vec<_>>(),
        ["ACME-EXAMPLE/Api", "acme-example/web"]
    );
}

#[tokio::test]
async fn with_no_connection_nothing_is_listed_and_nothing_is_covered() {
    let f = Fixture::new().await;
    f.host.connections.lock().unwrap().clear();
    assert_eq!(
        list(&f, &query(None, None, 50, true)).await,
        RepoListOutcome::NotConfigured
    );
    let covered = f
        .connector
        .repo_access()
        .covers(&f.system_cx(), &["acme-example/api".to_owned()])
        .await
        .unwrap();
    assert!(covered.is_empty());
    assert!(
        requests(&f).await.is_empty(),
        "no GitHub call without a connection"
    );
}

fn minted() -> ResponseTemplate {
    ResponseTemplate::new(201).set_body_json(json!({
        "token": "ghs_thread_token_example",
        "expires_at": "2026-10-26T10:00:00Z",
        "permissions": {
            "contents": "write", "pull_requests": "write", "metadata": "read",
            "checks": "read", "actions": "read",
        },
        "repositories": [{"full_name": "acme-example/api"}],
    }))
}

fn thread_request() -> RepoTokenRequest {
    RepoTokenRequest {
        repositories: vec!["acme-example/api".to_owned()],
        purpose: "TH-12".to_owned(),
        block_public_writes: false,
    }
}

#[tokio::test]
async fn discovery_mints_nothing_and_leaves_the_thread_token_unchanged() {
    let f = Fixture::new().await;
    let mint = format!("/app/installations/{INSTALLATION}/access_tokens");
    Mock::given(method("POST"))
        .and(path(mint.clone()))
        .respond_with(minted())
        .mount(&f.server)
        .await;
    mount_listing(
        &f,
        &[
            support::repo(11, "acme-example/api"),
            support::repo(12, "acme-example/web"),
        ],
    )
    .await;
    let access = f.connector.repo_access();
    let cx = f.system_cx();

    let before = access.thread_token(&cx, &thread_request()).await.unwrap();
    let mints_before = requests(&f)
        .await
        .iter()
        .filter(|(_, p)| *p == mint)
        .count();
    assert_eq!(mints_before, 1);

    // Without a refresh: no request at all. With a refresh: only the read-only listing.
    let seen = requests(&f).await.len();
    let (items, _, _) = listed(
        access
            .installation_repositories(&cx, &query(None, None, 50, false))
            .await
            .unwrap(),
    );
    assert_eq!(
        requests(&f).await.len(),
        seen,
        "a cached list calls nothing"
    );
    let (refreshed_items, _, refreshed) = listed(
        access
            .installation_repositories(&cx, &query(None, None, 50, true))
            .await
            .unwrap(),
    );
    assert!(refreshed);
    let after_calls = requests(&f).await;
    assert!(
        after_calls[seen..]
            .iter()
            .all(|(m, p)| m == "GET" && p == "/installation/repositories"),
        "only the listing was read: {after_calls:?}"
    );
    // No credential in what discovery returns.
    for out in [format!("{items:?}"), format!("{refreshed_items:?}")] {
        assert!(!out.contains("ghs_"), "{out}");
    }
    // The thread token for the same repositories is the same afterwards.
    let after = access.thread_token(&cx, &thread_request()).await.unwrap();
    assert_eq!(before, after);
    assert!(matches!(after, RepoTokenOutcome::Issued { .. }));
    let mints: Vec<_> = f
        .server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.method.as_str() == "POST" && r.url.path() == mint)
        .collect();
    assert_eq!(mints.len(), 2);
    assert_eq!(
        mints[0].body, mints[1].body,
        "the mint request is unchanged"
    );
}
