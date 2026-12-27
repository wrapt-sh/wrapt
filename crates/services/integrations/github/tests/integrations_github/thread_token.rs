//! Per-thread repository tokens (D16, ADR-0055 G2) and the `GithubApi` read for WK3.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use std::sync::Arc;
use support::{Fixture, INSTALLATION, RecordingAudit, repo};
use wiremock::matchers::{body_json, header, header_regex, method, path};
use wiremock::{Mock, ResponseTemplate};
use wrapt_core::principal::PrincipalKind;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::domain::{
    RepoTokenOutcome, RepoTokenRequest, RevokeReason, RevokeThreadTokens,
};
use wrapt_integrations_api::sdk::{
    Connector as _, ConnectorError, Host as _, NewTrackedToken, TrackedTokenQuery,
    TrackedTokenState,
};
use wrapt_integrations_github::{GithubConfig, GithubConnector, MintOutcome, no_github};

fn permissions() -> Value {
    json!({
        "contents": "write",
        "pull_requests": "write",
        "metadata": "read",
        "checks": "read",
        "actions": "read",
    })
}

fn request(repos: &[&str]) -> RepoTokenRequest {
    RepoTokenRequest {
        repositories: repos.iter().map(|r| (*r).to_owned()).collect(),
        purpose: "TH-12".to_owned(),
        block_public_writes: false,
    }
}

fn restricted(repos: &[&str]) -> RepoTokenRequest {
    RepoTokenRequest {
        block_public_writes: true,
        ..request(repos)
    }
}

/// A repository as the installation listing reports it.
fn listed(id: u64, name: &str, private: bool, fork: bool) -> Value {
    json!({"id": id, "full_name": name, "private": private, "fork": fork, "default_branch": "main"})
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

/// How many requests of `verb` to `target` the mock GitHub has seen.
async fn count(f: &Fixture, verb: &str, target: &str) -> usize {
    f.server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == verb && r.url.path() == target)
        .count()
}

fn mint_path() -> String {
    format!("/app/installations/{INSTALLATION}/access_tokens")
}

fn minted(names: &[&str]) -> ResponseTemplate {
    ResponseTemplate::new(201).set_body_json(json!({
        "token": "ghs_thread_token_example",
        "expires_at": "2026-10-26T10:00:00Z",
        "permissions": permissions(),
        "repositories": names.iter().map(|n| json!({"full_name": n})).collect::<Vec<_>>(),
    }))
}

#[tokio::test]
async fn thread_token_requests_exact_permissions_and_repos() {
    let f = Fixture::new().await;
    Mock::given(method("POST"))
        .and(path(mint_path()))
        .and(header_regex(
            "authorization",
            r"^Bearer [\w-]+\.[\w-]+\.[\w-]+$",
        ))
        .and(body_json(json!({
            "repositories": ["api", "web"],
            "permissions": permissions(),
        })))
        .respond_with(minted(&["acme-example/api", "acme-example/web"]))
        .expect(1)
        .mount(&f.server)
        .await;

    // Case-insensitive match; the answer names the repositories as GitHub spells them.
    let out = f
        .connector
        .repo_access()
        .thread_token(
            &f.system_cx(),
            &request(&["Acme-Example/API", "acme-example/web"]),
        )
        .await
        .unwrap();
    let RepoTokenOutcome::Issued {
        token,
        expires_at,
        repositories,
        denied,
        public_read_only,
    } = out
    else {
        panic!("expected a token");
    };
    assert_eq!(token.expose_secret(), "ghs_thread_token_example");
    assert_eq!(
        expires_at,
        "2026-10-26T10:00:00Z".parse::<Timestamp>().unwrap()
    );
    assert_eq!(repositories, ["acme-example/api", "acme-example/web"]);
    assert!(denied.is_empty());
    assert!(public_read_only.is_empty());

    for r in f.server.received_requests().await.unwrap() {
        assert!(!String::from_utf8_lossy(&r.body).contains("workflows"));
    }
    // One audit record per mint; never the token.
    let records = f.audit.records.lock().unwrap().clone();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].purpose, "TH-12");
    assert_eq!(records[0].installation_id, INSTALLATION);
    assert_eq!(
        records[0].repositories,
        ["acme-example/api", "acme-example/web"]
    );
    assert_eq!(records[0].outcome, MintOutcome::Issued);
    assert!(!records[0].block_public_writes);
    assert!(records[0].public_read_only.is_empty());
    assert!(!format!("{records:?}").contains("ghs_thread_token_example"));
}

#[tokio::test]
async fn thread_token_denies_uncovered_repos() {
    let f = Fixture::new().await;
    Mock::given(method("POST"))
        .and(path(mint_path()))
        .and(body_json(
            json!({"repositories": ["api"], "permissions": permissions()}),
        ))
        .respond_with(minted(&["acme-example/api"]))
        .expect(1)
        .mount(&f.server)
        .await;
    let access = f.connector.repo_access();
    let out = access
        .thread_token(
            &f.system_cx(),
            &request(&["acme-example/api", "other-example/secret"]),
        )
        .await
        .unwrap();
    match out {
        RepoTokenOutcome::Issued {
            repositories,
            denied,
            ..
        } => {
            assert_eq!(repositories, ["acme-example/api"]);
            assert_eq!(denied, ["other-example/secret"]);
        }
        other => panic!("{other:?}"),
    }

    // Nothing covered: no call to GitHub at all.
    let before = f.server.received_requests().await.unwrap().len();
    let out = access
        .thread_token(&f.system_cx(), &request(&["other-example/secret"]))
        .await
        .unwrap();
    assert_eq!(
        out,
        RepoTokenOutcome::Denied {
            denied: vec!["other-example/secret".to_owned()]
        }
    );
    assert_eq!(f.server.received_requests().await.unwrap().len(), before);
    let records = f.audit.records.lock().unwrap().clone();
    assert_eq!(records.len(), 2);
    assert_eq!(records[1].outcome, MintOutcome::Denied);
}

#[tokio::test]
async fn thread_token_prefers_the_installation_covering_most_repos() {
    let f = Fixture::with_repos(&[repo(11, "acme-example/api")]).await;
    // A second, newer installation covers both requested repositories.
    {
        let mut all = f.host.connections.lock().unwrap();
        let mut second = support::conn_info(
            wrapt_integrations_api::dto::ConnectionId::new(),
            "9002",
            &[repo(11, "acme-example/api"), repo(12, "acme-example/web")],
        );
        second.metadata["installation_id"] = json!("9002");
        all.push(second);
    }
    Mock::given(method("POST"))
        .and(path("/app/installations/9002/access_tokens"))
        .and(body_json(
            json!({"repositories": ["api", "web"], "permissions": permissions()}),
        ))
        .respond_with(minted(&["acme-example/api", "acme-example/web"]))
        .expect(1)
        .mount(&f.server)
        .await;
    let out = f
        .connector
        .repo_access()
        .thread_token(
            &f.system_cx(),
            &request(&["acme-example/api", "acme-example/web"]),
        )
        .await
        .unwrap();
    assert!(matches!(out, RepoTokenOutcome::Issued { .. }), "{out:?}");
}

/// OV4h M1: private repositories from two installations that share none are not served by one
/// token; the one the chosen installation lacks is denied and no token is requested for it.
#[tokio::test]
async fn thread_token_with_disjoint_installations_denies_the_uncovered_repository() {
    let f = Fixture::with_repos(&[repo(11, "acme-example/api")]).await;
    {
        let mut all = f.host.connections.lock().unwrap();
        let mut second = support::conn_info(
            wrapt_integrations_api::dto::ConnectionId::new(),
            "9002",
            &[repo(12, "other-example/web")],
        );
        second.metadata["installation_id"] = json!("9002");
        all.push(second);
    }
    Mock::given(method("POST"))
        .and(path(mint_path()))
        .respond_with(minted(&["acme-example/api"]))
        .mount(&f.server)
        .await;
    Mock::given(method("POST"))
        .and(path("/app/installations/9002/access_tokens"))
        .respond_with(minted(&["other-example/web"]))
        .mount(&f.server)
        .await;
    let out = f
        .connector
        .repo_access()
        .thread_token(
            &f.system_cx(),
            &request(&["acme-example/api", "other-example/web"]),
        )
        .await
        .unwrap();
    let RepoTokenOutcome::Issued {
        repositories,
        denied,
        ..
    } = out
    else {
        panic!("{out:?}");
    };
    assert_eq!(repositories.len(), 1, "{repositories:?}");
    assert_eq!(denied.len(), 1, "{denied:?}");
    assert_ne!(repositories[0], denied[0]);
    let mints: Vec<Value> = f
        .server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.method.as_str() == "POST" && r.url.path().ends_with("/access_tokens"))
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    assert_eq!(mints.len(), 1, "one token, for one installation: {mints:?}");
    let asked = mints[0]["repositories"].as_array().unwrap();
    assert_eq!(asked.len(), 1);
    let denied_name = denied[0].rsplit('/').next().unwrap();
    assert_ne!(
        asked[0], denied_name,
        "no token for the uncovered repository"
    );
}

#[tokio::test]
async fn thread_token_retries_once_on_422_after_refresh() {
    let f = Fixture::new().await;
    Mock::given(method("POST"))
        .and(path(mint_path()))
        .and(body_json(
            json!({"repositories": ["api", "web"], "permissions": permissions()}),
        ))
        .respond_with(
            ResponseTemplate::new(422).set_body_json(json!({"message": "Validation Failed"})),
        )
        .up_to_n_times(1)
        .mount(&f.server)
        .await;
    // After the refresh the installation no longer covers `web`.
    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "total_count": 1,
            "repositories": [{"id": 11, "full_name": "acme-example/api", "private": true, "default_branch": "main"}],
        })))
        .mount(&f.server)
        .await;
    Mock::given(method("POST"))
        .and(path(mint_path()))
        .and(body_json(
            json!({"repositories": ["api"], "permissions": permissions()}),
        ))
        .respond_with(minted(&["acme-example/api"]))
        .expect(1)
        .mount(&f.server)
        .await;

    let out = f
        .connector
        .repo_access()
        .thread_token(
            &f.system_cx(),
            &request(&["acme-example/api", "acme-example/web"]),
        )
        .await
        .unwrap();
    match out {
        RepoTokenOutcome::Issued {
            repositories,
            denied,
            ..
        } => {
            assert_eq!(repositories, ["acme-example/api"]);
            assert_eq!(denied, ["acme-example/web"]);
        }
        other => panic!("{other:?}"),
    }
    let posts = f
        .server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.method.as_str() == "POST")
        .count();
    assert_eq!(posts, 2, "one retry, no more");
    let updates = f.host.updates.lock().unwrap().clone();
    assert_eq!(
        updates.len(),
        1,
        "the installation's repositories were refreshed once"
    );
    assert_eq!(updates[0].1["repositories"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn thread_token_is_denied_when_422_persists() {
    let f = Fixture::new().await;
    Mock::given(method("POST"))
        .and(path(mint_path()))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({"message": "nope"})))
        .mount(&f.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "total_count": 2,
            "repositories": [
                {"id": 11, "full_name": "acme-example/api", "private": true, "default_branch": "main"},
                {"id": 12, "full_name": "acme-example/web", "private": true, "default_branch": "main"},
            ],
        })))
        .mount(&f.server)
        .await;
    let out = f
        .connector
        .repo_access()
        .thread_token(&f.system_cx(), &request(&["acme-example/api"]))
        .await
        .unwrap();
    assert_eq!(
        out,
        RepoTokenOutcome::Denied {
            denied: vec!["acme-example/api".to_owned()]
        }
    );
    let posts = f
        .server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.method.as_str() == "POST")
        .count();
    assert_eq!(posts, 2);
}

#[tokio::test]
async fn not_configured_without_app() {
    // A missing key file: GitHub is not configured (and the server keeps starting).
    let audit = Arc::new(RecordingAudit::default());
    let none = GithubConnector::from_config(
        &GithubConfig {
            app_id: "1".to_owned(),
            private_key_path: "/nonexistent/wrapt-test/app.pem".to_owned(),
            installation_id: None,
            webhook_secret: None,
            api_base_url: "http://127.0.0.1:1".to_owned(),
        },
        audit.clone(),
    );
    assert!(none.is_none());

    // An unreadable PEM is the same.
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.pem");
    std::fs::write(&bad, "not a key").unwrap();
    assert!(
        GithubConnector::from_config(
            &GithubConfig {
                app_id: "1".to_owned(),
                private_key_path: bad.display().to_string(),
                installation_id: None,
                webhook_secret: Some(SecretString::from("x".to_owned())),
                api_base_url: "http://127.0.0.1:1".to_owned(),
            },
            audit,
        )
        .is_none()
    );

    let cx = support::Fixture::new().await.system_cx();
    let out = no_github()
        .thread_token(&cx, &request(&["acme-example/api"]))
        .await
        .unwrap();
    assert_eq!(out, RepoTokenOutcome::NotConfigured);
}

#[tokio::test]
async fn no_active_connection_is_not_configured() {
    let f = Fixture::new().await;
    f.host.connections.lock().unwrap().clear();
    let out = f
        .connector
        .repo_access()
        .thread_token(&f.system_cx(), &request(&["acme-example/api"]))
        .await
        .unwrap();
    assert_eq!(out, RepoTokenOutcome::NotConfigured);
}

#[tokio::test]
async fn thread_token_refuses_human_and_agent_ctx() {
    let f = Fixture::new().await;
    let access = f.connector.repo_access();
    for kind in [
        PrincipalKind::Session,
        PrincipalKind::Pat,
        PrincipalKind::Agent,
        PrincipalKind::Ticket,
    ] {
        let err = access
            .thread_token(&f.cx_of(kind), &request(&["acme-example/api"]))
            .await
            .unwrap_err();
        assert_eq!(err, IntegrationsError::Forbidden, "{kind:?}");
    }
    assert!(f.server.received_requests().await.unwrap().is_empty());
    assert!(
        f.audit.records.lock().unwrap().is_empty()
            || f.audit
                .records
                .lock()
                .unwrap()
                .iter()
                .all(|r| r.outcome != MintOutcome::Issued)
    );

    // The service account (threads' control plane) may.
    Mock::given(method("POST"))
        .and(path(mint_path()))
        .respond_with(minted(&["acme-example/api"]))
        .mount(&f.server)
        .await;
    let out = access
        .thread_token(
            &f.cx_of(PrincipalKind::ServiceAccount),
            &request(&["acme-example/api"]),
        )
        .await
        .unwrap();
    assert!(matches!(out, RepoTokenOutcome::Issued { .. }));
}

#[tokio::test]
async fn pull_request_read_for_manual_links() {
    let f = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(support::pr_json(7, "open")))
        .mount(&f.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls/8"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&f.server)
        .await;
    let api = f.connector.api();
    let pr = api
        .pull_request(&f.system_cx(), "acme-example/api", 7)
        .await
        .unwrap()
        .expect("found");
    assert_eq!(pr.number, 7);
    assert_eq!(pr.origin, wrapt_integrations_api::events::Origin::Fetch);
    assert_eq!(pr.action, None);
    assert_eq!(pr.connection_id, f.conn_id.as_uuid());
    assert!(
        api.pull_request(&f.system_cx(), "acme-example/api", 8)
            .await
            .unwrap()
            .is_none()
    );
    // No connection covers the repository.
    assert!(
        api.pull_request(&f.system_cx(), "other-example/x", 1)
            .await
            .unwrap()
            .is_none()
    );
}

/// `GithubApi::check_suites` (threads-composer TC9b, Revision 4): Threads reads every suite of a
/// newly linked head, so suites that ran before the link count.
#[tokio::test]
async fn check_suites_read_for_a_linked_head() {
    let f = Fixture::new().await;
    let sha = "9fceb02d0ae598e95dc970b74767f19372d61af8";
    let gone = "1111111111111111111111111111111111111111";
    Mock::given(method("GET"))
        .and(path(format!(
            "/repos/acme-example/api/commits/{sha}/check-suites"
        )))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(support::check_suites_json(vec![
                support::check_suite_json(
                    7001,
                    sha,
                    "completed",
                    Some("failure"),
                    9,
                    "2026-10-26T07:00:00Z",
                ),
                support::check_suite_json(
                    7002,
                    sha,
                    "in_progress",
                    None,
                    3,
                    "2026-10-26T07:05:00Z",
                ),
            ])),
        )
        .expect(1)
        .mount(&f.server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/repos/acme-example/api/commits/{gone}/check-suites"
        )))
        .respond_with(
            ResponseTemplate::new(422)
                .set_body_json(json!({"message": format!("No commit found for SHA: {gone}")})),
        )
        .expect(1)
        .mount(&f.server)
        .await;
    let api = f.connector.api();
    let suites = api
        .check_suites(&f.system_cx(), "acme-example/api", sha)
        .await
        .unwrap()
        .expect("found");
    assert_eq!(suites.len(), 2);
    let first = &suites[0];
    assert_eq!(first.connection_id, f.conn_id.as_uuid());
    assert_eq!(first.installation_id, Some(9001));
    assert_eq!(first.repository.full_name, "acme-example/api");
    assert_eq!(first.head_sha, sha);
    assert_eq!(first.suite_id, 7001);
    assert_eq!(first.app.as_deref(), Some("github-actions"));
    assert_eq!(first.status, "completed");
    assert_eq!(first.conclusion.as_deref(), Some("failure"));
    assert_eq!(first.latest_check_runs_count, 9);
    assert_eq!(
        first.updated_at,
        "2026-10-26T07:00:00Z".parse::<Timestamp>().unwrap()
    );
    assert_eq!(first.origin, wrapt_integrations_api::events::Origin::Fetch);
    assert_eq!(first.delivery_id, None);
    assert_eq!(
        (
            suites[1].suite_id,
            suites[1].status.as_str(),
            suites[1].latest_check_runs_count
        ),
        (7002, "in_progress", 3)
    );
    // A commit GitHub does not know.
    assert!(
        api.check_suites(&f.system_cx(), "acme-example/api", gone)
            .await
            .unwrap()
            .is_none()
    );
    // Not a commit SHA: no request at all.
    for bad in ["../../installation", "main", ""] {
        assert!(
            api.check_suites(&f.system_cx(), "acme-example/api", bad)
                .await
                .unwrap()
                .is_none(),
            "{bad}"
        );
    }
    // No connection covers the repository.
    assert!(
        api.check_suites(&f.system_cx(), "other-example/x", sha)
            .await
            .unwrap()
            .is_none()
    );
}

// ---- D3: a restricted thread never holds a token that covers a public repository ----

fn api_web_site_mint(names: &[&str]) -> wiremock::MockBuilder {
    Mock::given(method("POST"))
        .and(path(mint_path()))
        .and(body_json(json!({
            "repositories": names,
            "permissions": permissions(),
        })))
}

#[tokio::test]
async fn restricted_token_lists_only_private_repositories() {
    let f =
        Fixture::with_repos(&[repo(11, "acme-example/app"), repo(12, "acme-example/site")]).await;
    mount_listing(
        &f,
        &[
            listed(11, "acme-example/app", true, false),
            listed(12, "acme-example/site", false, false),
        ],
    )
    .await;
    api_web_site_mint(&["app"])
        .respond_with(minted(&["acme-example/app"]))
        .expect(1)
        .mount(&f.server)
        .await;
    let out = f
        .connector
        .repo_access()
        .thread_token(
            &f.system_cx(),
            &restricted(&["acme-example/app", "acme-example/site"]),
        )
        .await
        .unwrap();
    let RepoTokenOutcome::Issued {
        repositories,
        denied,
        public_read_only,
        ..
    } = out
    else {
        panic!("{out:?}");
    };
    assert_eq!(repositories, ["acme-example/app"]);
    assert_eq!(public_read_only, ["acme-example/site"]);
    assert!(denied.is_empty());
}

#[tokio::test]
async fn restricted_mint_reads_visibility_fresh_not_from_the_cache() {
    // Cached as private; GitHub now says public.
    let f =
        Fixture::with_repos(&[repo(11, "acme-example/app"), repo(12, "acme-example/site")]).await;
    mount_listing(
        &f,
        &[
            listed(11, "acme-example/app", true, false),
            listed(12, "acme-example/site", false, false),
        ],
    )
    .await;
    api_web_site_mint(&["app"])
        .respond_with(minted(&["acme-example/app"]))
        .expect(1)
        .mount(&f.server)
        .await;
    let out = f
        .connector
        .repo_access()
        .thread_token(
            &f.system_cx(),
            &restricted(&["acme-example/app", "acme-example/site"]),
        )
        .await
        .unwrap();
    assert!(matches!(out, RepoTokenOutcome::Issued { .. }), "{out:?}");
    assert_eq!(count(&f, "GET", "/installation/repositories").await, 1);
    // The refresh repaired the cached metadata too.
    assert_eq!(f.host.updates.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn restricted_all_public_makes_no_token_request() {
    let f = Fixture::new().await;
    mount_listing(
        &f,
        &[
            listed(11, "acme-example/api", false, false),
            listed(12, "acme-example/web", false, false),
        ],
    )
    .await;
    let out = f
        .connector
        .repo_access()
        .thread_token(
            &f.system_cx(),
            &restricted(&["acme-example/api", "acme-example/web"]),
        )
        .await
        .unwrap();
    assert_eq!(
        out,
        RepoTokenOutcome::NoWriteToken {
            public_read_only: vec!["acme-example/api".to_owned(), "acme-example/web".to_owned()],
            denied: vec![],
        }
    );
    assert_eq!(count(&f, "POST", &mint_path()).await, 0);
    let records = f.audit.records.lock().unwrap().clone();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, MintOutcome::Denied);
    assert!(records[0].block_public_writes);
}

#[tokio::test]
async fn restricted_fails_closed_when_the_fresh_read_fails() {
    let f = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&f.server)
        .await;
    let err = f
        .connector
        .repo_access()
        .thread_token(&f.system_cx(), &restricted(&["acme-example/api"]))
        .await
        .unwrap_err();
    assert_eq!(err, IntegrationsError::ProviderUnavailable);
    assert_eq!(count(&f, "POST", &mint_path()).await, 0);
    let records = f.audit.records.lock().unwrap().clone();
    assert_eq!(records.len(), 1);
    assert!(matches!(records[0].outcome, MintOutcome::Failed(_)));
    assert!(records[0].block_public_writes);
}

#[tokio::test]
async fn restricted_leaves_out_public_forks_and_keeps_private_forks() {
    let f = Fixture::with_repos(&[
        repo(11, "acme-example/app"),
        repo(12, "acme-example/pub-fork"),
    ])
    .await;
    mount_listing(
        &f,
        &[
            listed(11, "acme-example/app", true, true),
            listed(12, "acme-example/pub-fork", false, true),
        ],
    )
    .await;
    api_web_site_mint(&["app"])
        .respond_with(minted(&["acme-example/app"]))
        .expect(1)
        .mount(&f.server)
        .await;
    let out = f
        .connector
        .repo_access()
        .thread_token(
            &f.system_cx(),
            &restricted(&["acme-example/app", "acme-example/pub-fork"]),
        )
        .await
        .unwrap();
    let RepoTokenOutcome::Issued {
        repositories,
        public_read_only,
        ..
    } = out
    else {
        panic!("{out:?}");
    };
    assert_eq!(repositories, ["acme-example/app"]);
    assert_eq!(public_read_only, ["acme-example/pub-fork"]);
}

#[tokio::test]
async fn unrestricted_mint_is_unchanged_and_lists_nothing() {
    // Even a public repository keeps write access when the thread has no restricted class.
    let f = Fixture::with_repos(&[
        repo(11, "acme-example/app"),
        listed(12, "acme-example/site", false, false),
    ])
    .await;
    api_web_site_mint(&["app", "site"])
        .respond_with(minted(&["acme-example/app", "acme-example/site"]))
        .expect(1)
        .mount(&f.server)
        .await;
    let out = f
        .connector
        .repo_access()
        .thread_token(
            &f.system_cx(),
            &request(&["acme-example/app", "acme-example/site"]),
        )
        .await
        .unwrap();
    let RepoTokenOutcome::Issued {
        repositories,
        public_read_only,
        ..
    } = out
    else {
        panic!("{out:?}");
    };
    assert_eq!(repositories, ["acme-example/app", "acme-example/site"]);
    assert!(public_read_only.is_empty());
    assert_eq!(count(&f, "GET", "/installation/repositories").await, 0);
    assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn mint_audit_carries_public_read_only_and_the_flag() {
    let f =
        Fixture::with_repos(&[repo(11, "acme-example/app"), repo(12, "acme-example/site")]).await;
    mount_listing(
        &f,
        &[
            listed(11, "acme-example/app", true, false),
            listed(12, "acme-example/site", false, false),
        ],
    )
    .await;
    api_web_site_mint(&["app"])
        .respond_with(minted(&["acme-example/app"]))
        .mount(&f.server)
        .await;
    f.connector
        .repo_access()
        .thread_token(
            &f.system_cx(),
            &restricted(&["acme-example/app", "acme-example/site"]),
        )
        .await
        .unwrap();
    let records = f.audit.records.lock().unwrap().clone();
    assert_eq!(records.len(), 1);
    assert!(records[0].block_public_writes);
    assert_eq!(records[0].public_read_only, ["acme-example/site"]);
    assert_eq!(records[0].repositories, ["acme-example/app"]);
    assert!(!format!("{records:?}").contains("ghs_thread_token_example"));
}

#[tokio::test]
async fn restricted_retry_after_422_keeps_the_filter() {
    let f =
        Fixture::with_repos(&[repo(11, "acme-example/app"), repo(12, "acme-example/site")]).await;
    // The first listing (the fresh read) is all private; the mint then answers 422, and the
    // listing taken for the retry shows `site` public.
    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "total_count": 2,
            "repositories": [
                listed(11, "acme-example/app", true, false),
                listed(12, "acme-example/site", true, false),
            ],
        })))
        .up_to_n_times(1)
        .mount(&f.server)
        .await;
    mount_listing(
        &f,
        &[
            listed(11, "acme-example/app", true, false),
            listed(12, "acme-example/site", false, false),
        ],
    )
    .await;
    api_web_site_mint(&["app", "site"])
        .respond_with(
            ResponseTemplate::new(422).set_body_json(json!({"message": "Validation Failed"})),
        )
        .up_to_n_times(1)
        .mount(&f.server)
        .await;
    api_web_site_mint(&["app"])
        .respond_with(minted(&["acme-example/app"]))
        .expect(1)
        .mount(&f.server)
        .await;
    let out = f
        .connector
        .repo_access()
        .thread_token(
            &f.system_cx(),
            &restricted(&["acme-example/app", "acme-example/site"]),
        )
        .await
        .unwrap();
    let RepoTokenOutcome::Issued {
        repositories,
        public_read_only,
        ..
    } = out
    else {
        panic!("{out:?}");
    };
    assert_eq!(repositories, ["acme-example/app"]);
    assert_eq!(public_read_only, ["acme-example/site"]);
    // Every mint body that went out was checked by its mock; none listed `site` after the refresh.
    assert_eq!(count(&f, "POST", &mint_path()).await, 2);
}

#[tokio::test]
async fn restricted_retry_with_only_public_left_mints_nothing_more() {
    let f = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "total_count": 2,
            "repositories": [
                listed(11, "acme-example/api", true, false),
                listed(12, "acme-example/web", true, false),
            ],
        })))
        .up_to_n_times(1)
        .mount(&f.server)
        .await;
    mount_listing(
        &f,
        &[
            listed(11, "acme-example/api", false, false),
            listed(12, "acme-example/web", false, false),
        ],
    )
    .await;
    Mock::given(method("POST"))
        .and(path(mint_path()))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({"message": "nope"})))
        .mount(&f.server)
        .await;
    let out = f
        .connector
        .repo_access()
        .thread_token(&f.system_cx(), &restricted(&["acme-example/api"]))
        .await
        .unwrap();
    assert!(
        matches!(out, RepoTokenOutcome::NoWriteToken { .. }),
        "{out:?}"
    );
    assert_eq!(
        count(&f, "POST", &mint_path()).await,
        1,
        "no mint after the empty refresh"
    );
}

// ---------------------------------------------------------------------------------------------
// Issued-token tracking and revocation (ADR-0057 control 6)

const THREAD_TOKEN: &str = "ghs_thread_token_example";

fn expiry() -> Timestamp {
    "2026-10-26T10:00:00Z".parse().unwrap()
}

/// Records a token as the mint would, and returns its id.
async fn seed(
    f: &Fixture,
    holder: &str,
    resources: &[&str],
    restricted: bool,
    token: &str,
) -> uuid::Uuid {
    f.host
        .record_tracked_token(
            &f.system_cx(),
            "github",
            NewTrackedToken {
                connection: f.conn_id,
                holder: holder.to_owned(),
                account: INSTALLATION.to_owned(),
                resources: resources.iter().map(|r| (*r).to_owned()).collect(),
                permissions: std::collections::BTreeMap::new(),
                restricted,
                expires_at: expiry(),
                token: SecretString::from(token.to_owned()),
            },
        )
        .await
        .unwrap()
}

/// `DELETE /installation/token` answering `status`, only for requests bearing `token`.
async fn mount_delete(f: &Fixture, token: &str, status: u16) {
    Mock::given(method("DELETE"))
        .and(path("/installation/token"))
        .and(header("authorization", format!("Bearer {token}")))
        .respond_with(ResponseTemplate::new(status))
        .mount(&f.server)
        .await;
}

fn state_of(f: &Fixture, id: uuid::Uuid) -> TrackedTokenState {
    f.host
        .store
        .lock()
        .unwrap()
        .rows
        .iter()
        .find(|r| r.row.id == id)
        .unwrap()
        .row
        .state
}

#[tokio::test]
async fn a_mint_records_one_tracked_token_without_exposing_it() {
    let f = Fixture::new().await;
    Mock::given(method("POST"))
        .and(path(mint_path()))
        .respond_with(minted(&["acme-example/api", "acme-example/web"]))
        .mount(&f.server)
        .await;
    let out = f
        .connector
        .repo_access()
        .thread_token(
            &f.system_cx(),
            &request(&["acme-example/api", "acme-example/web"]),
        )
        .await
        .unwrap();
    assert!(matches!(out, RepoTokenOutcome::Issued { .. }), "{out:?}");

    let rows = f
        .host
        .tracked_tokens(&f.system_cx(), &TrackedTokenQuery::provider("github"))
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.holder, "TH-12");
    assert_eq!(row.connection, f.conn_id);
    assert_eq!(row.account, INSTALLATION);
    assert_eq!(row.resources, ["acme-example/api", "acme-example/web"]);
    assert_eq!(row.expires_at, expiry());
    assert!(!row.restricted);
    assert_eq!(row.state, TrackedTokenState::Live);
    let expected: std::collections::BTreeMap<String, String> = support::thread_permissions();
    assert_eq!(row.permissions, expected);
    assert!(!format!("{rows:?}").contains(THREAD_TOKEN));
}

#[tokio::test]
async fn a_restricted_mint_records_the_restriction() {
    let f = Fixture::new().await;
    mount_listing(
        &f,
        &[
            listed(11, "acme-example/api", true, false),
            listed(12, "acme-example/web", true, false),
        ],
    )
    .await;
    Mock::given(method("POST"))
        .and(path(mint_path()))
        .respond_with(minted(&["acme-example/api"]))
        .mount(&f.server)
        .await;
    f.connector
        .repo_access()
        .thread_token(&f.system_cx(), &restricted(&["acme-example/api"]))
        .await
        .unwrap();
    let store = f.host.store.lock().unwrap();
    assert_eq!(store.rows.len(), 1);
    assert!(store.rows[0].row.restricted);
}

#[tokio::test]
async fn a_failed_record_revokes_the_new_token_and_answers_unavailable() {
    let f = Fixture::new().await;
    f.host.store.lock().unwrap().fail_record = true;
    Mock::given(method("POST"))
        .and(path(mint_path()))
        .respond_with(minted(&["acme-example/api"]))
        .mount(&f.server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/installation/token"))
        .and(header("authorization", format!("Bearer {THREAD_TOKEN}")))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&f.server)
        .await;
    let out = f
        .connector
        .repo_access()
        .thread_token(&f.system_cx(), &request(&["acme-example/api"]))
        .await;
    assert_eq!(out.unwrap_err(), IntegrationsError::ProviderUnavailable);
    let records = f.audit.records.lock().unwrap().clone();
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].outcome,
        MintOutcome::Failed("untracked".to_owned())
    );
}

#[tokio::test]
async fn revoke_tracked_sends_delete_with_the_issued_token() {
    let f = Fixture::new().await;
    let revoker = f.connector.token_revoker().expect("a revoker");
    let token = SecretString::from("ghs_fictional_revoke_me".to_owned());

    for answer in [204_u16, 401] {
        f.server.reset().await;
        mount_delete(&f, "ghs_fictional_revoke_me", answer).await;
        revoker.revoke_tracked(&f.conn_ctx(), &token).await.unwrap();
        assert_eq!(count(&f, "DELETE", "/installation/token").await, 1);
    }

    f.server.reset().await;
    mount_delete(&f, "ghs_fictional_revoke_me", 500).await;
    let err = revoker
        .revoke_tracked(&f.conn_ctx(), &token)
        .await
        .unwrap_err();
    assert!(matches!(err, ConnectorError::Transient(_)), "{err:?}");

    f.server.reset().await;
    Mock::given(method("DELETE"))
        .and(path("/installation/token"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "30"))
        .mount(&f.server)
        .await;
    let err = revoker
        .revoke_tracked(&f.conn_ctx(), &token)
        .await
        .unwrap_err();
    assert_eq!(
        err,
        ConnectorError::RateLimited {
            retry_after: std::time::Duration::from_secs(30)
        }
    );
}

#[tokio::test]
async fn the_gate_withholds_a_token_while_a_revocation_is_pending() {
    let f = Fixture::new().await;
    let old = seed(
        &f,
        "TH-12",
        &["acme-example/api"],
        false,
        "ghs_fictional_old",
    )
    .await;
    f.host
        .store
        .lock()
        .unwrap()
        .request_revocation("TH-12", f.clock_now());
    mount_delete(&f, "ghs_fictional_old", 500).await;
    Mock::given(method("POST"))
        .and(path(mint_path()))
        .respond_with(minted(&["acme-example/api"]))
        .mount(&f.server)
        .await;

    let out = f
        .connector
        .repo_access()
        .thread_token(&f.system_cx(), &request(&["acme-example/api"]))
        .await
        .unwrap();
    assert_eq!(out, RepoTokenOutcome::RevocationPending);
    assert_eq!(count(&f, "POST", &mint_path()).await, 0, "no mint call");
    assert_eq!(state_of(&f, old), TrackedTokenState::Revoking);

    // GitHub now accepts the revocation: the next delivery mints again.
    f.server.reset().await;
    mount_delete(&f, "ghs_fictional_old", 204).await;
    Mock::given(method("POST"))
        .and(path(mint_path()))
        .respond_with(minted(&["acme-example/api"]))
        .mount(&f.server)
        .await;
    let out = f
        .connector
        .repo_access()
        .thread_token(&f.system_cx(), &request(&["acme-example/api"]))
        .await
        .unwrap();
    assert!(matches!(out, RepoTokenOutcome::Issued { .. }), "{out:?}");
    assert_eq!(state_of(&f, old), TrackedTokenState::Revoked);
}

#[tokio::test]
async fn a_restricted_mint_answers_pending_when_its_own_token_covers_a_now_public_repository() {
    let f = Fixture::new().await;
    let own = seed(
        &f,
        "TH-12",
        &["acme-example/api"],
        true,
        "ghs_fictional_own",
    )
    .await;
    mount_listing(
        &f,
        &[
            listed(11, "acme-example/api", false, false),
            listed(12, "acme-example/web", true, false),
        ],
    )
    .await;
    mount_delete(&f, "ghs_fictional_own", 500).await;
    Mock::given(method("POST"))
        .and(path(mint_path()))
        .respond_with(minted(&["acme-example/web"]))
        .mount(&f.server)
        .await;

    let out = f
        .connector
        .repo_access()
        .thread_token(
            &f.system_cx(),
            &restricted(&["acme-example/api", "acme-example/web"]),
        )
        .await
        .unwrap();
    assert_eq!(out, RepoTokenOutcome::RevocationPending);
    assert_eq!(count(&f, "POST", &mint_path()).await, 0, "no token minted");
    assert_eq!(state_of(&f, own), TrackedTokenState::Revoking);
    assert_eq!(
        f.host.store.lock().unwrap().rows[0].row.revoke_reason,
        Some(RevokeReason::RepositoryPublic)
    );
}

#[tokio::test]
async fn a_revocation_requested_during_the_mint_withholds_the_new_token() {
    let f = Fixture::new().await;
    let old = seed(
        &f,
        "TH-12",
        &["acme-example/api"],
        false,
        "ghs_fictional_old",
    )
    .await;
    mount_delete(&f, "ghs_fictional_old", 500).await;
    let store = f.host.store.clone();
    let now = f.clock_now();
    Mock::given(method("POST"))
        .and(path(mint_path()))
        .respond_with(move |_: &wiremock::Request| {
            // The Threads job (or a sweep) asks for the thread's tokens to be revoked while the
            // mint is in flight.
            store.lock().unwrap().request_revocation("TH-12", now);
            minted(&["acme-example/api"])
        })
        .mount(&f.server)
        .await;

    let out = f
        .connector
        .repo_access()
        .thread_token(&f.system_cx(), &request(&["acme-example/api"]))
        .await
        .unwrap();
    assert_eq!(out, RepoTokenOutcome::RevocationPending);
    let store = f.host.store.lock().unwrap();
    assert_eq!(store.rows.len(), 2, "the new token is recorded");
    assert_eq!(store.rows[0].row.id, old);
    assert_eq!(store.rows[1].token, THREAD_TOKEN);
    // The mint itself is still audited as issued.
    let records = f.audit.records.lock().unwrap().clone();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, MintOutcome::Issued);
}

#[tokio::test]
async fn a_revocation_covering_the_new_token_withholds_it_even_when_it_was_revoked() {
    let f = Fixture::new().await;
    f.host.store.lock().unwrap().revoke_on_record = true;
    mount_delete(&f, THREAD_TOKEN, 204).await;
    Mock::given(method("POST"))
        .and(path(mint_path()))
        .respond_with(minted(&["acme-example/api"]))
        .mount(&f.server)
        .await;
    let out = f
        .connector
        .repo_access()
        .thread_token(&f.system_cx(), &request(&["acme-example/api"]))
        .await
        .unwrap();
    assert_eq!(out, RepoTokenOutcome::RevocationPending);
    let store = f.host.store.lock().unwrap();
    assert_eq!(store.rows.len(), 1);
    assert_eq!(store.rows[0].row.state, TrackedTokenState::Revoked);
}

#[tokio::test]
async fn a_restricted_mint_revokes_other_threads_restricted_tokens_over_a_public_repository() {
    let f = Fixture::new().await;
    let other = seed(&f, "TH-7", &["acme-example/api"], true, "ghs_fictional_th7").await;
    let free = seed(
        &f,
        "TH-8",
        &["acme-example/api"],
        false,
        "ghs_fictional_th8",
    )
    .await;
    mount_listing(
        &f,
        &[
            listed(11, "acme-example/api", false, false),
            listed(12, "acme-example/web", true, false),
        ],
    )
    .await;
    Mock::given(method("DELETE"))
        .and(path("/installation/token"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&f.server)
        .await;
    Mock::given(method("POST"))
        .and(path(mint_path()))
        .and(body_json(json!({
            "repositories": ["web"],
            "permissions": permissions(),
        })))
        .respond_with(minted(&["acme-example/web"]))
        .mount(&f.server)
        .await;

    let out = f
        .connector
        .repo_access()
        .thread_token(
            &f.system_cx(),
            &restricted(&["acme-example/api", "acme-example/web"]),
        )
        .await
        .unwrap();
    assert!(matches!(out, RepoTokenOutcome::Issued { .. }), "{out:?}");
    assert_eq!(state_of(&f, other), TrackedTokenState::Revoked);
    assert_eq!(state_of(&f, free), TrackedTokenState::Live);
    assert_eq!(count(&f, "DELETE", "/installation/token").await, 1);
    let deleted = f.server.received_requests().await.unwrap();
    let delete = deleted
        .iter()
        .find(|r| r.method.as_str() == "DELETE")
        .unwrap();
    assert_eq!(
        delete
            .headers
            .get("authorization")
            .unwrap()
            .to_str()
            .unwrap(),
        "Bearer ghs_fictional_th7"
    );
    assert_eq!(
        f.host.store.lock().unwrap().rows[0].row.revoke_reason,
        Some(RevokeReason::RepositoryPublic)
    );
}

#[tokio::test]
async fn stale_tracked_returns_the_restricted_tokens_over_a_public_repository() {
    let f = Fixture::new().await;
    let stale = seed(&f, "TH-1", &["Acme-Example/API"], true, "ghs_fictional_a").await;
    let _safe = seed(&f, "TH-2", &["acme-example/web"], true, "ghs_fictional_b").await;
    let _free = seed(&f, "TH-3", &["acme-example/api"], false, "ghs_fictional_c").await;
    let _gone = seed(&f, "TH-4", &["acme-example/gone"], true, "ghs_fictional_d").await;
    mount_listing(
        &f,
        &[
            listed(11, "acme-example/api", false, false),
            listed(12, "acme-example/web", true, false),
        ],
    )
    .await;
    let live = f
        .host
        .tracked_tokens(
            &f.system_cx(),
            &TrackedTokenQuery {
                states: vec![TrackedTokenState::Live],
                ..TrackedTokenQuery::provider("github")
            },
        )
        .await
        .unwrap();
    let ids = f
        .connector
        .token_revoker()
        .unwrap()
        .stale_tracked(&f.conn_ctx(), &live)
        .await
        .unwrap();
    // A restricted token over a repository missing from the listing is unsafe too (M2).
    assert_eq!(ids, [stale, _gone]);
    // The fresh listing was stored for the connection.
    assert_eq!(f.host.updates.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn revoke_thread_tokens_can_leave_restricted_tokens_live() {
    let f = Fixture::new().await;
    let kept = seed(&f, "TH-1", &["acme-example/api"], true, "ghs_fictional_r").await;
    let gone = seed(&f, "TH-1", &["acme-example/web"], false, "ghs_fictional_u").await;
    mount_delete(&f, "ghs_fictional_u", 204).await;
    let access = f.connector.repo_access();
    let summary = access
        .revoke_thread_tokens(
            &f.system_cx(),
            &RevokeThreadTokens {
                purpose: "TH-1".to_owned(),
                only_unrestricted: true,
                reason: RevokeReason::ClassGained,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        (summary.requested, summary.revoked, summary.pending),
        (1, 1, 0)
    );
    assert_eq!(state_of(&f, kept), TrackedTokenState::Live);
    assert_eq!(state_of(&f, gone), TrackedTokenState::Revoked);

    let none = access
        .revoke_thread_tokens(
            &f.system_cx(),
            &RevokeThreadTokens {
                purpose: "TH-99".to_owned(),
                only_unrestricted: false,
                reason: RevokeReason::ThreadEnded,
            },
        )
        .await
        .unwrap();
    assert_eq!((none.requested, none.revoked, none.pending), (0, 0, 0));
}

#[tokio::test]
async fn thread_tokens_summarises_each_holder() {
    let f = Fixture::new().await;
    let t0 = f.clock_now();
    seed(&f, "TH-1", &["acme-example/api"], true, "ghs_fictional_1a").await;
    seed(&f, "TH-1", &["acme-example/web"], false, "ghs_fictional_1b").await;
    seed(&f, "TH-2", &["acme-example/api"], false, "ghs_fictional_2a").await;
    f.host.store.lock().unwrap().request_revocation("TH-2", t0);
    seed(&f, "TH-2", &["acme-example/web"], false, "ghs_fictional_2b").await;
    f.clock.advance(jiff::SignedDuration::from_mins(5));
    mount_delete(&f, "ghs_fictional_1b", 204).await;
    f.connector
        .repo_access()
        .revoke_thread_tokens(
            &f.system_cx(),
            &RevokeThreadTokens {
                purpose: "TH-1".to_owned(),
                only_unrestricted: true,
                reason: RevokeReason::ClassGained,
            },
        )
        .await
        .unwrap();

    let got = f
        .connector
        .repo_access()
        .thread_tokens(&f.system_cx())
        .await
        .unwrap();
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].purpose, "TH-1");
    assert_eq!(
        (got[0].live, got[0].live_unrestricted, got[0].revoking),
        (1, 0, 0)
    );
    assert_eq!(got[0].last_change_at, Some(f.clock_now()));
    assert_eq!(got[1].purpose, "TH-2");
    assert_eq!(
        (got[1].live, got[1].live_unrestricted, got[1].revoking),
        (1, 1, 1)
    );
    assert_eq!(got[1].last_change_at, Some(t0));
}

#[tokio::test]
async fn token_tracking_methods_refuse_non_system_callers() {
    let f = Fixture::new().await;
    let access = f.connector.repo_access();
    for kind in [PrincipalKind::Session, PrincipalKind::Agent] {
        let cx = f.cx_of(kind);
        assert_eq!(
            access.thread_tokens(&cx).await.unwrap_err(),
            IntegrationsError::Forbidden
        );
        let denied = access
            .revoke_thread_tokens(
                &cx,
                &RevokeThreadTokens {
                    purpose: "TH-1".to_owned(),
                    only_unrestricted: false,
                    reason: RevokeReason::ThreadEnded,
                },
            )
            .await;
        assert_eq!(denied.unwrap_err(), IntegrationsError::Forbidden);
    }
}

#[tokio::test]
async fn stale_tracked_returns_a_restricted_token_whose_repository_was_renamed() {
    let f = Fixture::new().await;
    let renamed = seed(
        &f,
        "TH-1",
        &["acme-example/old-name"],
        true,
        "ghs_fictional_a",
    )
    .await;
    let _free = seed(
        &f,
        "TH-2",
        &["acme-example/old-name"],
        false,
        "ghs_fictional_b",
    )
    .await;
    mount_listing(&f, &[listed(11, "acme-example/new-name", false, false)]).await;
    let live = f
        .host
        .tracked_tokens(
            &f.system_cx(),
            &TrackedTokenQuery {
                states: vec![TrackedTokenState::Live],
                ..TrackedTokenQuery::provider("github")
            },
        )
        .await
        .unwrap();
    let ids = f
        .connector
        .token_revoker()
        .unwrap()
        .stale_tracked(&f.conn_ctx(), &live)
        .await
        .unwrap();
    // Unrestricted tokens are never revoked for visibility.
    assert_eq!(ids, [renamed]);
}

#[tokio::test]
async fn a_restricted_mint_revokes_another_threads_token_whose_repository_left_the_listing() {
    let f = Fixture::new().await;
    let other = seed(
        &f,
        "TH-7",
        &["acme-example/old-name"],
        true,
        "ghs_fictional_th7",
    )
    .await;
    let free = seed(
        &f,
        "TH-8",
        &["acme-example/old-name"],
        false,
        "ghs_fictional_th8",
    )
    .await;
    mount_listing(
        &f,
        &[
            listed(11, "acme-example/new-name", true, false),
            listed(12, "acme-example/web", true, false),
        ],
    )
    .await;
    Mock::given(method("DELETE"))
        .and(path("/installation/token"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&f.server)
        .await;
    Mock::given(method("POST"))
        .and(path(mint_path()))
        .respond_with(minted(&["acme-example/web"]))
        .mount(&f.server)
        .await;
    let out = f
        .connector
        .repo_access()
        .thread_token(&f.system_cx(), &restricted(&["acme-example/web"]))
        .await
        .unwrap();
    assert!(matches!(out, RepoTokenOutcome::Issued { .. }), "{out:?}");
    assert_eq!(state_of(&f, other), TrackedTokenState::Revoked);
    assert_eq!(state_of(&f, free), TrackedTokenState::Live);
}
