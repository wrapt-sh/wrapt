//! The jobs actor hook for agents (ADR-0012 plan D8), with a real `wrapt-jobs` worker.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use support::{Fixture, MAYA, TOM, admin_cx, advance, fixture, member_cx, seeds};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::id::{CorrelationId, GrantId, UserId};
use wrapt_core::principal::{AgentScope, Principal, PrincipalKind, Role};
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::Tx;
use wrapt_fixture_widgets::SCHEMA as WIDGETS;
use wrapt_identity::{Binding, Identity, NewAgentGrant, SCHEMA, UserStatus};
use wrapt_jobs::{
    ActorGuard, ActorRejection, Generation, JobActor, JobCtx, JobDraft, JobError, JobHandler,
    JobSpec, Jobs, WorkerConfig,
};
use wrapt_testkit::system_ctx;

const HOUR: i64 = 3_600;

/// What the handler saw.
#[derive(Default)]
struct Seen(Mutex<Vec<SeenRun>>);

type SeenRun = (Principal, Actor, CorrelationId, Option<Timestamp>);

struct Record(Arc<Seen>);

impl JobHandler for Record {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        let c = cx.cx();
        self.0.0.lock().unwrap().push((
            c.principal().clone(),
            c.actor().clone(),
            c.correlation_id(),
            c.deadline(),
        ));
        Box::pin(std::future::ready(Ok(())))
    }
}

/// Delegates agents to `agent_job_context`, as the composition root does.
struct Guard(Identity);

impl ActorGuard for Guard {
    fn context<'a>(&'a self, job: JobActor<'a>) -> BoxFuture<'a, Result<Ctx, ActorRejection>> {
        Box::pin(async move {
            match job.actor {
                Actor::Agent { .. } => self.0.agent_job_context(job).await,
                other => {
                    Ok(
                        Ctx::builder(other.clone(), Principal::system(), Arc::clone(job.clock))
                            .build()
                            .unwrap(),
                    )
                }
            }
        })
    }
}

struct Env {
    f: Fixture,
    jobs: Jobs,
    seen: Arc<Seen>,
    grant: GrantId,
}

async fn env() -> Env {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let seen = Arc::new(Seen::default());
    let clock: Arc<dyn Clock> = f.clock.clone();
    let jobs = Jobs::builder(clock)
        .job_kind(
            JobSpec {
                kind: "fx.ok",
                queue: "default",
                max_attempts: 3,
                timeout: Duration::from_secs(30),
                critical: false,
            },
            Arc::new(Record(seen.clone())),
        )
        .build()
        .unwrap();
    jobs.sync(f.test.db(), &system_ctx(f.clock.clone()), Generation(1))
        .await
        .unwrap();
    let cx = member_cx(&f, TOM);
    let mut tx = Tx::begin(f.test.db(), SCHEMA, &cx).await.unwrap();
    let grant = f
        .identity
        .agent_grants()
        .issue(
            &mut tx,
            &cx,
            NewAgentGrant {
                tools: None,
                on_behalf_of: TOM,
                subject: "TH-1".parse().unwrap(),
                scopes: vec!["tasks:read".parse().unwrap()],
                data_classes: vec![],
                resource_limit: None,
                toolsets: vec!["core".to_owned()],
                policies: json!({}),
                binding: Binding::Sandbox,
                sandbox_id: Some("sb-fictional-1".to_owned()),
                expires_at: Timestamp::from_jiff(
                    f.clock
                        .now()
                        .as_jiff()
                        .checked_add(jiff::SignedDuration::from_secs(2 * HOUR))
                        .unwrap(),
                ),
                project_id: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    Env {
        f,
        jobs,
        seen,
        grant: grant.id,
    }
}

fn agent_actor(user: UserId, grant: GrantId) -> Actor {
    Actor::Agent {
        user_id: user,
        agent: AgentInfo {
            kind: AgentKind::Thread,
            reference: "TH-1".parse().unwrap(),
            grant_id: grant,
            provider: "claude_code".to_owned(),
        },
    }
}

impl Env {
    /// Enqueues `fx.ok` as the agent of `grant`.
    async fn enqueue(&self, correlation: CorrelationId) -> Uuid {
        let principal = Principal::new(TOM, Role::Member, PrincipalKind::Agent).with_agent(
            AgentScope::new(self.grant, "TH-1".parse().unwrap(), self.f.clock.now()),
        );
        let clock: Arc<dyn Clock> = self.f.clock.clone();
        let cx = Ctx::builder(agent_actor(TOM, self.grant), principal, clock)
            .correlation_id(correlation)
            .build()
            .unwrap();
        let mut tx = Tx::begin(self.f.test.db(), WIDGETS, &cx).await.unwrap();
        let id = match self
            .jobs
            .enqueue(&mut tx, JobDraft::new("fx.ok", &json!({})))
            .await
            .unwrap()
        {
            wrapt_jobs::Enqueued::New(id) | wrapt_jobs::Enqueued::Existing(id) => id,
        };
        tx.commit().await.unwrap();
        id.as_uuid()
    }

    async fn run(&self) -> wrapt_jobs::RunReport {
        self.jobs
            .worker(
                self.f.test.db().clone(),
                system_ctx(self.f.clock.clone()),
                Arc::new(Guard(self.f.identity.clone())),
                WorkerConfig {
                    poll_interval: Duration::from_millis(5),
                    ..WorkerConfig::default()
                },
            )
            .run_once()
            .await
            .unwrap()
    }

    async fn row(&self, id: Uuid) -> (String, Option<String>) {
        let (state, errors): (String, serde_json::Value) =
            sqlx::query_as("SELECT state, errors FROM jobs.job WHERE id = $1")
                .bind(id)
                .fetch_one(self.f.test.admin())
                .await
                .unwrap();
        let code = errors
            .as_array()
            .and_then(|a| a.last())
            .and_then(|e| e["code"].as_str())
            .map(str::to_owned);
        (state, code)
    }

    async fn discarded_with(&self, code: &str) {
        let id = self.enqueue(CorrelationId::new()).await;
        let r = self.run().await;
        assert_eq!((r.claimed, r.discarded), (1, 1));
        assert_eq!(
            self.row(id).await,
            ("discarded".to_owned(), Some(code.to_owned()))
        );
        assert!(
            self.seen.0.lock().unwrap().is_empty(),
            "the handler never ran"
        );
    }
}

#[tokio::test]
async fn a_live_grants_job_runs_with_the_agent_principal() {
    let e = env().await;
    let correlation = CorrelationId::new();
    let id = e.enqueue(correlation).await;
    let r = e.run().await;
    assert_eq!((r.claimed, r.completed), (1, 1));
    assert_eq!(e.row(id).await.0, "completed");
    let seen = e.seen.0.lock().unwrap();
    let (principal, actor, corr, deadline) = &seen[0];
    assert_eq!(
        (principal.kind, principal.user_id, principal.role),
        (PrincipalKind::Agent, TOM, Role::Member)
    );
    let scope = principal.agent.as_ref().unwrap();
    assert_eq!(scope.grant_id, e.grant);
    assert_eq!(scope.sandbox.as_deref(), Some("sb-fictional-1"));
    assert!(principal.scopes.is_some());
    assert_eq!(actor, &agent_actor(TOM, e.grant));
    assert_eq!(*corr, correlation);
    assert!(deadline.is_some());
}

#[tokio::test]
async fn a_revoked_grant_discards_the_job_without_running_the_handler() {
    let e = env().await;
    e.f.identity
        .agent_grants()
        .revoke(&member_cx(&e.f, TOM), e.grant, "thread_ended")
        .await
        .unwrap();
    e.discarded_with("grant_revoked").await;
}

#[tokio::test]
async fn a_freeze_discards_the_job_and_so_does_an_unfreeze_afterwards() {
    let e = env().await;
    e.f.identity
        .agent_grants()
        .freeze(&admin_cx(&e.f, MAYA, 60), "incident")
        .await
        .unwrap();
    e.discarded_with("grant_revoked").await;
    e.f.identity
        .agent_grants()
        .unfreeze(&admin_cx(&e.f, MAYA, 60), "ok")
        .await
        .unwrap();
    e.discarded_with("grant_revoked").await;
}

#[tokio::test]
async fn an_expired_grant_discards_the_job() {
    let e = env().await;
    advance(&e.f, 2 * HOUR);
    e.discarded_with("grant_revoked").await;
}

#[tokio::test]
async fn an_inactive_user_discards_the_job_with_actor_inactive() {
    let e = env().await;
    // Edited directly, so the grant itself is still unrevoked.
    sqlx::query("UPDATE identity.\"user\" SET status = 'suspended' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(e.f.test.admin())
        .await
        .unwrap();
    e.discarded_with("actor_inactive").await;
}

#[tokio::test]
async fn a_guest_discards_the_job_with_actor_inactive() {
    let e = env().await;
    sqlx::query("UPDATE identity.\"user\" SET role = 'guest' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(e.f.test.admin())
        .await
        .unwrap();
    e.discarded_with("actor_inactive").await;
}

#[tokio::test]
async fn suspending_the_user_through_the_admin_api_revokes_the_grant_and_discards_the_job() {
    let e = env().await;
    e.f.identity
        .set_status(&admin_cx(&e.f, MAYA, 0), TOM, UserStatus::Suspended)
        .await
        .unwrap();
    e.discarded_with("grant_revoked").await;
}

#[tokio::test]
async fn direct_calls_cover_the_odd_cases() {
    let e = env().await;
    let clock: Arc<dyn Clock> = e.f.clock.clone();
    let deadline = Timestamp::from_jiff(
        e.f.clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(30))
            .unwrap(),
    );
    let ask = |actor: Actor| {
        let clock = clock.clone();
        let identity = e.f.identity.clone();
        async move {
            identity
                .agent_job_context(JobActor {
                    actor: &actor,
                    correlation_id: CorrelationId::new(),
                    clock: &clock,
                    deadline,
                })
                .await
        }
    };
    // An unknown grant.
    assert_eq!(
        ask(agent_actor(TOM, GrantId::new())).await.unwrap_err(),
        ActorRejection::GrantRevoked
    );
    // A grant of another user than the actor's.
    assert_eq!(
        ask(agent_actor(MAYA, e.grant)).await.unwrap_err(),
        ActorRejection::GrantRevoked
    );
    // A non-agent actor is a programming error with a message.
    match ask(Actor::User { user_id: TOM }).await.unwrap_err() {
        ActorRejection::Unavailable(m) => assert!(m.contains("not an agent"), "{m}"),
        other => panic!("{other:?}"),
    }
    // The good case carries the job's deadline and the agent actor.
    let cx = ask(agent_actor(TOM, e.grant)).await.unwrap();
    assert_eq!(cx.deadline(), Some(deadline));
    assert_eq!(cx.actor(), &agent_actor(TOM, e.grant));
}
