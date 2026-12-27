//! GitHub in `GET /sandbox/{id}/credentials` (SV3 D20): the thread's repositories go to the
//! GitHub access seam with the thread key as purpose; the answer shapes `github` and
//! `github_denied`; a missing App or a failure never withholds the agent token.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use secrecy::SecretString;
use serde_json::json;
use tokio::sync::Notify;
use wrapt_core::Ctx;
use wrapt_integrations_api::{
    GithubRepoAccess, IntegrationsError, RepoTokenOutcome, RepoTokenRequest,
};
use wrapt_threads::sandbox;
use wrapt_threads_api::internal::{CredentialsQuery, InternalErrorCode};

use super::support::*;

const TOKEN: &str = "ghs_fictional-installation-token";

/// Records every request and answers with a canned outcome.
struct FakeGithub {
    answer: Result<RepoTokenOutcome, IntegrationsError>,
    seen: Mutex<Vec<(RepoTokenRequest, bool)>>,
    /// Pauses minting: `(reached, go)`. The call signals `reached`, then waits for `go`.
    gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
}

impl FakeGithub {
    fn new(answer: Result<RepoTokenOutcome, IntegrationsError>) -> Arc<Self> {
        Arc::new(Self {
            answer,
            seen: Mutex::default(),
            gate: Mutex::default(),
        })
    }
}

#[async_trait]
impl GithubRepoAccess for FakeGithub {
    async fn thread_token(
        &self,
        cx: &Ctx,
        req: &RepoTokenRequest,
    ) -> Result<RepoTokenOutcome, IntegrationsError> {
        self.seen
            .lock()
            .unwrap()
            .push((req.clone(), cx.principal().is_system()));
        let gate = self.gate.lock().unwrap().clone();
        if let Some((reached, go)) = gate {
            reached.notify_one();
            go.notified().await;
        }
        self.answer.clone()
    }
}

fn in_an_hour(fx: &Fx) -> wrapt_core::Timestamp {
    wrapt_core::Timestamp::from_microsecond(fx.now().as_microsecond() + 3_600_000_000).unwrap()
}

/// A thread started in a project with these repositories (threads-ux-v2: a thread's repositories
/// come from its project and are copied into `threads.thread_repo` at start).
async fn thread_with_repos(repos: &[&str]) -> Fx {
    let fx = Fx::new().await;
    let repos: Vec<_> = repos.iter().map(|r| (*r, "main")).collect();
    let project = fx.pproject("Fictional project", &repos).await;
    fx.service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "x", "project": project})),
        )
        .await
        .unwrap();
    fx
}

async fn deliver(
    fx: &Fx,
    github: Arc<FakeGithub>,
) -> wrapt_threads_api::internal::SandboxCredentials {
    let mut deps = fx.deps.clone();
    deps.github = github;
    sandbox::credentials(&deps, "th-1", &CredentialsQuery { generation: 1 })
        .await
        .unwrap()
}

#[tokio::test]
async fn credentials_include_github_token_for_thread_repos() {
    let fx = thread_with_repos(&["acme/app", "acme/docs"]).await;
    let expires_at = in_an_hour(&fx);
    let fake = FakeGithub::new(Ok(RepoTokenOutcome::Issued {
        token: SecretString::from(TOKEN),
        expires_at,
        repositories: vec!["acme/app".to_owned(), "acme/docs".to_owned()],
        denied: vec![],
        public_read_only: vec![],
    }));
    let got = deliver(&fx, fake.clone()).await;

    let seen = fake.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let (request, system) = &seen[0];
    assert_eq!(request.purpose, "TH-1");
    let mut repositories = request.repositories.clone();
    repositories.sort();
    assert_eq!(repositories, ["acme/app", "acme/docs"]);
    assert!(system, "the call is made with a system context");

    let github = got.github.expect("a GitHub credential");
    assert_eq!(github.token.expose(), TOKEN);
    assert_eq!(github.expires_at, expires_at);
    assert_eq!(github.repositories, ["acme/app", "acme/docs"]);
    let now = fx.now();
    let life = expires_at.as_microsecond() - now.as_microsecond();
    let until = github.refresh_after.as_microsecond() - now.as_microsecond();
    assert!(
        (until - life / 2).abs() < 2_000_000,
        "refresh_after is about half the lifetime"
    );
    assert!(got.github_denied.is_empty());
    assert!(!got.agent.token.expose().is_empty());
}

#[tokio::test]
async fn credentials_without_github_app_have_null_github() {
    let fx = thread_with_repos(&["acme/app"]).await;
    let got = deliver(&fx, FakeGithub::new(Ok(RepoTokenOutcome::NotConfigured))).await;
    assert!(got.github.is_none());
    assert!(got.github_denied.is_empty());
    assert!(!got.agent.token.expose().is_empty());
    assert_eq!(serde_json::to_value(&got).unwrap()["github"], json!(null));
}

#[tokio::test]
async fn credentials_denied_repos_are_listed() {
    let fx = thread_with_repos(&["acme/app", "acme/infra"]).await;
    let expires_at = in_an_hour(&fx);
    // Partly covered: a token for one, the other listed.
    let got = deliver(
        &fx,
        FakeGithub::new(Ok(RepoTokenOutcome::Issued {
            token: SecretString::from(TOKEN),
            expires_at,
            repositories: vec!["acme/app".to_owned()],
            denied: vec!["acme/infra".to_owned()],
            public_read_only: vec![],
        })),
    )
    .await;
    assert_eq!(got.github.unwrap().repositories, ["acme/app"]);
    assert_eq!(got.github_denied, ["acme/infra"]);
    // Nothing covered: no token, everything listed.
    let got = deliver(
        &fx,
        FakeGithub::new(Ok(RepoTokenOutcome::Denied {
            denied: vec!["acme/app".to_owned(), "acme/infra".to_owned()],
        })),
    )
    .await;
    assert!(got.github.is_none());
    assert_eq!(got.github_denied, ["acme/app", "acme/infra"]);
}

#[tokio::test]
async fn credentials_integrations_error_still_delivers_agent_token() {
    let fx = thread_with_repos(&["acme/app"]).await;
    for error in [
        IntegrationsError::ProviderUnavailable,
        IntegrationsError::Internal,
        IntegrationsError::Forbidden,
    ] {
        let got = deliver(&fx, FakeGithub::new(Err(error))).await;
        assert!(got.github.is_none());
        assert!(got.github_denied.is_empty());
        assert!(!got.agent.token.expose().is_empty());
    }
}

#[tokio::test]
async fn credentials_without_repositories_skip_the_github_call() {
    let fx = Fx::new().await;
    fx.service
        .create(&fx.cx(member(1)), input(json!({"goal": "x"})))
        .await
        .unwrap();
    let fake = FakeGithub::new(Ok(RepoTokenOutcome::NotConfigured));
    let got = deliver(&fx, fake.clone()).await;
    assert!(fake.seen.lock().unwrap().is_empty());
    assert!(got.github.is_none());
}

fn issued(fx: &Fx, public_read_only: Vec<String>) -> RepoTokenOutcome {
    RepoTokenOutcome::Issued {
        token: SecretString::from(TOKEN),
        expires_at: in_an_hour(fx),
        repositories: vec!["acme/app".to_owned()],
        denied: vec![],
        public_read_only,
    }
}

fn flags(fake: &FakeGithub) -> Vec<bool> {
    fake.seen
        .lock()
        .unwrap()
        .iter()
        .map(|(r, _)| r.block_public_writes)
        .collect()
}

#[tokio::test]
async fn credentials_unclassified_thread_sends_no_block_and_no_read_only_key() {
    let fx = thread_with_repos(&["acme/app"]).await;
    let fake = FakeGithub::new(Ok(issued(&fx, vec![])));
    let got = deliver(&fx, fake.clone()).await;
    assert_eq!(flags(&fake), [false]);
    assert!(got.github_public_read_only.is_empty());
    let json = serde_json::to_value(&got).unwrap();
    assert!(json.get("github_public_read_only").is_none());
}

#[tokio::test]
async fn credentials_restricted_thread_blocks_public_writes_and_lists_read_only() {
    let fx = thread_with_repos(&["acme/app", "acme/docs"]).await;
    fx.exec(
        "UPDATE threads.thread SET data_class = 'revenue', classes = '{revenue}' WHERE id = $1",
        "TH-1",
    )
    .await;
    // A mixed delivery: a token for the private one, the public one read-only.
    let fake = FakeGithub::new(Ok(issued(&fx, vec!["acme/docs".to_owned()])));
    let got = deliver(&fx, fake.clone()).await;
    assert_eq!(flags(&fake), [true]);
    assert_eq!(got.github_public_read_only, ["acme/docs"]);
    assert_eq!(got.github.unwrap().token.expose(), TOKEN);
    // Only public repositories: no token, the list delivered.
    let fake = FakeGithub::new(Ok(RepoTokenOutcome::NoWriteToken {
        denied: vec!["acme/gone".to_owned()],
        public_read_only: vec!["acme/docs".to_owned()],
    }));
    let got = deliver(&fx, fake.clone()).await;
    assert_eq!(flags(&fake), [true]);
    assert!(got.github.is_none());
    assert_eq!(got.github_public_read_only, ["acme/docs"]);
    assert_eq!(got.github_denied, ["acme/gone"]);
    assert!(!got.agent.token.expose().is_empty());
}

#[tokio::test]
async fn credentials_classes_raised_mid_thread_apply_to_the_next_delivery() {
    let fx = thread_with_repos(&["acme/app"]).await;
    let fake = FakeGithub::new(Ok(issued(&fx, vec![])));
    deliver(&fx, fake.clone()).await;
    fx.exec(
        "UPDATE threads.thread SET data_class = 'crm.pii', classes = '{crm.pii}' WHERE id = $1",
        "TH-1",
    )
    .await;
    deliver(&fx, fake.clone()).await;
    assert_eq!(flags(&fake), [false, true]);
}

#[tokio::test]
async fn credentials_a_class_the_owner_lost_still_counts() {
    let fx = thread_with_repos(&["acme/app"]).await;
    fx.exec(
        "UPDATE threads.thread SET data_class = 'revenue', classes = '{revenue}' WHERE id = $1",
        "TH-1",
    )
    .await;
    // The owner holds no class at all (the fixture member has none): the thread's own
    // classification, which never drops, decides.
    let fake = FakeGithub::new(Ok(issued(&fx, vec![])));
    deliver(&fx, fake.clone()).await;
    deliver(&fx, fake.clone()).await;
    assert_eq!(flags(&fake), [true, true]);
}

#[tokio::test]
async fn credentials_a_class_raised_during_minting_is_scrub_pending_not_a_write_token() {
    let fx = thread_with_repos(&["acme/app"]).await;
    let fake = FakeGithub::new(Ok(issued(&fx, vec![])));
    let (reached, go) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    *fake.gate.lock().unwrap() = Some((reached.clone(), go.clone()));
    let mut deps = fx.deps.clone();
    deps.github = fake.clone();
    let task = tokio::spawn(async move {
        sandbox::credentials(&deps, "th-1", &CredentialsQuery { generation: 1 }).await
    });
    reached.notified().await;
    fx.exec(
        "UPDATE threads.thread SET data_class = 'revenue', classes = '{revenue}' WHERE id = $1",
        "TH-1",
    )
    .await;
    go.notify_one();
    let err = task.await.unwrap().unwrap_err();
    assert_eq!(err.code, InternalErrorCode::ScrubPending);
    assert_eq!(flags(&fake), [false]);
    // The retry mints under the flag.
    *fake.gate.lock().unwrap() = None;
    deliver(&fx, fake.clone()).await;
    assert_eq!(flags(&fake), [false, true]);
}

#[tokio::test]
async fn credentials_revocation_pending_delivers_no_github_but_the_agent_token() {
    let fx = thread_with_repos(&["acme/app"]).await;
    let got = deliver(
        &fx,
        FakeGithub::new(Ok(RepoTokenOutcome::RevocationPending)),
    )
    .await;
    assert!(got.github.is_none());
    assert!(got.github_denied.is_empty());
    assert!(got.github_public_read_only.is_empty());
    assert!(!got.agent.token.expose().is_empty());
    assert_eq!(serde_json::to_value(&got).unwrap()["github"], json!(null));
}
