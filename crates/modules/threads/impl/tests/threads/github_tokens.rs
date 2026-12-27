//! The Threads job `threads.github_tokens` (threads-token-revocation, ADR-0057 control 6): it
//! revokes the GitHub tokens of threads that gained a class or ended, and pushes
//! `refresh_credentials` to a guest that can take it.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::json;
use wrapt_core::{Ctx, Timestamp};
use wrapt_integrations_api::{
    GithubRepoAccess, IntegrationsError, RepoTokenOutcome, RepoTokenRequest, RevokeReason,
    RevokeThreadTokens, ThreadTokens, sdk::RevocationSummary,
};
use wrapt_jobs::{Generation, JobDraft, Jobs, QueueSpec};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};
use wrapt_threads::github_tokens;
use wrapt_threads_api::internal::{
    CAPABILITY_REFRESH_CREDENTIALS_V1, CAPABILITY_RELAY_REFRESH_CREDENTIALS_V1,
};

use super::stream::live;
use super::support::*;

/// Scripted summaries in, recorded revocation calls out.
struct FakeGithub {
    summaries: Mutex<Vec<ThreadTokens>>,
    calls: Mutex<Vec<RevokeThreadTokens>>,
    answer: Mutex<RevocationSummary>,
}

impl FakeGithub {
    fn new(summaries: Vec<ThreadTokens>) -> Arc<Self> {
        Arc::new(Self {
            summaries: Mutex::new(summaries),
            calls: Mutex::default(),
            answer: Mutex::new(RevocationSummary {
                requested: 1,
                revoked: 0,
                pending: 1,
            }),
        })
    }
    fn set(&self, summaries: Vec<ThreadTokens>) {
        *self.summaries.lock().unwrap() = summaries;
    }
    fn calls(&self) -> Vec<RevokeThreadTokens> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl GithubRepoAccess for FakeGithub {
    async fn thread_token(
        &self,
        _cx: &Ctx,
        _req: &RepoTokenRequest,
    ) -> Result<RepoTokenOutcome, IntegrationsError> {
        Ok(RepoTokenOutcome::NotConfigured)
    }
    async fn thread_tokens(&self, cx: &Ctx) -> Result<Vec<ThreadTokens>, IntegrationsError> {
        assert!(cx.principal().is_system());
        Ok(self.summaries.lock().unwrap().clone())
    }
    async fn revoke_thread_tokens(
        &self,
        cx: &Ctx,
        req: &RevokeThreadTokens,
    ) -> Result<RevocationSummary, IntegrationsError> {
        assert!(cx.principal().is_system());
        self.calls.lock().unwrap().push(req.clone());
        Ok(*self.answer.lock().unwrap())
    }
}

fn tokens(purpose: &str, live: usize, live_unrestricted: usize) -> ThreadTokens {
    ThreadTokens {
        purpose: purpose.to_owned(),
        live,
        live_unrestricted,
        revoking: 0,
        last_change_at: None,
    }
}

fn revoke(purpose: &str, only_unrestricted: bool, reason: RevokeReason) -> RevokeThreadTokens {
    RevokeThreadTokens {
        purpose: purpose.to_owned(),
        only_unrestricted,
        reason,
    }
}

fn with(fx: &Fx, github: &Arc<FakeGithub>) -> wrapt_threads::ThreadsDeps {
    let mut deps = fx.deps.clone();
    deps.github = github.clone();
    deps
}

async fn set_status(fx: &Fx, key: &str, status: &str) {
    let class = if status == "failed" {
        ", failure_class = 'boot'"
    } else {
        ""
    };
    fx.exec(
        &format!("UPDATE threads.thread SET status = '{status}'{class} WHERE id = $1"),
        key,
    )
    .await;
}

async fn raise(fx: &Fx, key: &str) {
    fx.exec(
        "UPDATE threads.thread SET classes = ARRAY['revenue'] WHERE id = $1",
        key,
    )
    .await;
}

async fn announce(fx: &Fx, key: &str, capabilities: &[&str]) {
    fx.exec(
        &format!(
            "UPDATE threads.sandbox SET machine = '{}'::jsonb WHERE thread_id = $1",
            json!({"capabilities": capabilities})
        ),
        key,
    )
    .await;
}

async fn refreshes(fx: &Fx) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM threads.driver_command WHERE kind = 'refresh_credentials'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

const BOTH: [&str; 2] = [
    CAPABILITY_REFRESH_CREDENTIALS_V1,
    CAPABILITY_RELAY_REFRESH_CREDENTIALS_V1,
];

#[tokio::test]
async fn a_thread_that_gained_a_class_loses_its_unrestricted_tokens_only() {
    let fx = Fx::new().await;
    let key = live(&fx).await;
    let github = FakeGithub::new(vec![tokens(&key, 2, 2)]);
    // No class yet: nothing to revoke.
    github_tokens::reconcile(&with(&fx, &github)).await.unwrap();
    assert!(github.calls().is_empty());

    raise(&fx, &key).await;
    github_tokens::reconcile(&with(&fx, &github)).await.unwrap();
    assert_eq!(
        github.calls(),
        [revoke(&key, true, RevokeReason::ClassGained)]
    );

    // A restricted thread holding only restricted tokens gets no call.
    github.calls.lock().unwrap().clear();
    github.set(vec![tokens(&key, 2, 0)]);
    github_tokens::reconcile(&with(&fx, &github)).await.unwrap();
    assert!(github.calls().is_empty());
}

#[tokio::test]
async fn an_ended_thread_and_an_unknown_key_lose_every_live_token() {
    let fx = Fx::new().await;
    let a = live(&fx).await;
    fx.start("second").await;
    fx.start("third").await;
    fx.start("fourth").await;
    set_status(&fx, &a, "done").await;
    set_status(&fx, "TH-2", "failed").await;
    let github = FakeGithub::new(vec![
        tokens(&a, 1, 1),
        tokens("TH-2", 3, 0),
        tokens("TH-3", 1, 1),
        tokens("TH-99999", 1, 0),
        tokens("TH-4", 0, 0),
    ]);
    github_tokens::reconcile(&with(&fx, &github)).await.unwrap();
    let calls = github.calls();
    let ended = |k: &str| revoke(k, false, RevokeReason::ThreadEnded);
    assert!(calls.contains(&ended(&a)), "{calls:?}");
    assert!(calls.contains(&ended("TH-2")), "{calls:?}");
    assert!(calls.contains(&ended("TH-99999")), "{calls:?}");
    // A live, unrestricted thread is left alone, and no token left means no call.
    assert_eq!(calls.len(), 3, "{calls:?}");
}

fn jobs_for(deps: wrapt_threads::ThreadsDeps, fx: &Fx) -> Jobs {
    let (spec, handler) = wrapt_threads::github_tokens_job(deps);
    Jobs::builder(fx.clock.clone())
        .queue(QueueSpec::new("maintenance", 2))
        .job_kind(spec, handler)
        .schedule(wrapt_threads::github_tokens_schedule())
        .build()
        .unwrap()
}

#[test]
fn the_job_is_threads_github_tokens_every_minute() {
    let schedule = wrapt_threads::github_tokens_schedule();
    assert_eq!(schedule.kind, "threads.github_tokens");
    assert_eq!(schedule.cron, "* * * * *");
}

#[tokio::test]
async fn the_job_runs_with_the_kill_switch_off() {
    let fx = Fx::new().await;
    let key = live(&fx).await;
    set_status(&fx, &key, "done").await;
    fx.gate(false).await;
    let github = FakeGithub::new(vec![tokens(&key, 1, 1)]);
    let jobs = jobs_for(with(&fx, &github), &fx);
    jobs.sync(fx.test.db(), &fx.system_cx(), Generation(1))
        .await
        .unwrap();
    let mut tx = fx.tx().await;
    jobs.enqueue(&mut tx, JobDraft::new("threads.github_tokens", &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    drain_until_idle(
        &jobs,
        fx.test.db(),
        DrainOptions::new().with_clock(fx.clock.clone()),
    )
    .await
    .unwrap();
    assert_eq!(
        github.calls(),
        [revoke(&key, false, RevokeReason::ThreadEnded)]
    );
}

fn at(ts: Timestamp, secs: i64) -> Option<Timestamp> {
    Some(plus(ts, secs))
}

#[tokio::test]
async fn a_revocation_pushes_one_refresh_and_a_later_change_pushes_another() {
    let fx = Fx::new().await;
    let key = live(&fx).await;
    announce(&fx, &key, &BOTH).await;
    raise(&fx, &key).await;
    let github = FakeGithub::new(vec![tokens(&key, 1, 1)]);
    let t0 = fx.now();
    github_tokens::reconcile(&with(&fx, &github)).await.unwrap();
    assert_eq!(refreshes(&fx).await, 1);

    // The same change again: nothing new.
    let mut summary = tokens(&key, 0, 0);
    summary.revoking = 1;
    summary.last_change_at = Some(t0);
    github.set(vec![summary.clone()]);
    github_tokens::reconcile(&with(&fx, &github)).await.unwrap();
    assert_eq!(refreshes(&fx).await, 1);

    // The revocation completed later: one more.
    fx.advance(120);
    summary.revoking = 0;
    summary.last_change_at = at(t0, 90);
    github.set(vec![summary]);
    github_tokens::reconcile(&with(&fx, &github)).await.unwrap();
    assert_eq!(refreshes(&fx).await, 2);
    github_tokens::reconcile(&with(&fx, &github)).await.unwrap();
    assert_eq!(refreshes(&fx).await, 2);
}

#[tokio::test]
async fn no_refresh_without_both_capabilities_or_without_a_driver() {
    let fx = Fx::new().await;
    let key = live(&fx).await;
    raise(&fx, &key).await;
    let github = FakeGithub::new(vec![tokens(&key, 1, 1)]);
    for caps in [
        vec![],
        vec![CAPABILITY_REFRESH_CREDENTIALS_V1],
        vec![CAPABILITY_RELAY_REFRESH_CREDENTIALS_V1],
    ] {
        announce(&fx, &key, &caps).await;
        fx.advance(60);
        github_tokens::reconcile(&with(&fx, &github)).await.unwrap();
    }
    assert_eq!(refreshes(&fx).await, 0);
    // Both capabilities, but the thread is suspended (no driver).
    announce(&fx, &key, &BOTH).await;
    set_status(&fx, &key, "suspended").await;
    fx.advance(60);
    github_tokens::reconcile(&with(&fx, &github)).await.unwrap();
    assert_eq!(refreshes(&fx).await, 0);
    // Back with a driver: it is sent.
    set_status(&fx, &key, "idle").await;
    fx.advance(60);
    github_tokens::reconcile(&with(&fx, &github)).await.unwrap();
    assert_eq!(refreshes(&fx).await, 1);
}

#[tokio::test]
async fn a_refresh_credentials_command_is_stored_and_read_back() {
    let fx = Fx::new().await;
    let key = live(&fx).await;
    announce(&fx, &key, &BOTH).await;
    raise(&fx, &key).await;
    let github = FakeGithub::new(vec![tokens(&key, 1, 1)]);
    github_tokens::reconcile(&with(&fx, &github)).await.unwrap();
    let (kind, payload): (String, serde_json::Value) = sqlx::query_as(
        "SELECT kind, payload FROM threads.driver_command WHERE kind = 'refresh_credentials'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(kind, "refresh_credentials");
    assert_eq!(payload, json!({}));
}
