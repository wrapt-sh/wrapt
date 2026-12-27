//! `IdentityActorGuard` (plan B2, D8): what a job's actor becomes before every attempt. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_core::future::BoxFuture;
use support::{MAYA, TOM, TestApp, WIDGETS, app_with, load_fixture_people, widgets};
use uuid::Uuid;
use wrapt_core::Actor;
use wrapt_core::actor::{AgentInfo, AgentKind};
use wrapt_core::id::{CorrelationId, GrantId, UserId};
use wrapt_core::principal::{PrincipalKind, Role, SYSTEM_USER_ID};
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::Tx;
use wrapt_identity::{Binding, NewAgentGrant};
use wrapt_jobs::{
    ActorGuard, ActorRejection, JobActor, JobCtx, JobDraft, JobError, JobFilter, JobHandler,
    JobSpec, JobState, WorkerConfig,
};

async fn context(t: &TestApp, actor: &Actor) -> Result<wrapt_core::Ctx, ActorRejection> {
    let clock: Arc<dyn Clock> = t.clock.clone();
    let correlation_id = CorrelationId::from_uuid(Uuid::from_u128(0xC0FFEE));
    let deadline = Timestamp::from_jiff(
        clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(60))
            .unwrap(),
    );
    t.app
        .actor_guard()
        .context(JobActor {
            actor,
            correlation_id,
            clock: &clock,
            deadline,
        })
        .await
}

fn user(id: UserId) -> Actor {
    Actor::User { user_id: id }
}

fn agent(id: UserId) -> Actor {
    Actor::Agent {
        user_id: id,
        agent: AgentInfo {
            kind: AgentKind::LoopRun,
            reference: "L-3/run-42".parse().unwrap(),
            grant_id: GrantId::from_uuid(Uuid::from_u128(0xB1)),
            provider: "codex".into(),
        },
    }
}

#[tokio::test]
async fn an_active_member_gets_a_context_with_their_principal_and_the_jobs_correlation_id() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    let cx = context(&t, &user(TOM)).await.unwrap();
    assert_eq!(cx.principal().user_id, TOM);
    assert_eq!(cx.principal().role, Role::Member);
    assert_eq!(cx.principal().kind, PrincipalKind::Session);
    assert_eq!(cx.actor(), &user(TOM));
    assert_eq!(cx.correlation_id().as_uuid(), Uuid::from_u128(0xC0FFEE));
    assert!(cx.deadline().is_some());
    let admin = context(&t, &user(MAYA)).await.unwrap();
    assert_eq!(admin.principal().role, Role::Admin);
}

#[tokio::test]
async fn a_suspended_or_deactivated_user_is_inactive() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    for status in ["suspended", "deactivated"] {
        sqlx::query("UPDATE identity.\"user\" SET status = $2 WHERE id = $1")
            .bind(TOM.as_uuid())
            .bind(status)
            .execute(t.test.admin())
            .await
            .unwrap();
        assert_eq!(
            context(&t, &user(TOM)).await.unwrap_err(),
            ActorRejection::Inactive,
            "{status}"
        );
    }
}

#[tokio::test]
async fn an_unknown_user_is_inactive() {
    let t = app_with(vec![]).await;
    let stranger = UserId::from_uuid(Uuid::from_u128(0xDEAD));
    assert_eq!(
        context(&t, &user(stranger)).await.unwrap_err(),
        ActorRejection::Inactive
    );
}

#[tokio::test]
async fn system_and_integration_actors_get_the_system_principal() {
    let t = app_with(vec![]).await;
    let system = Actor::System {
        user_id: SYSTEM_USER_ID,
        component: "scheduler".into(),
    };
    let cx = context(&t, &system).await.unwrap();
    assert_eq!(cx.principal().user_id, SYSTEM_USER_ID);
    assert_eq!(cx.principal().kind, PrincipalKind::System);
    let integration = Actor::Integration {
        user_id: SYSTEM_USER_ID,
        integration: "github".into(),
    };
    let cx = context(&t, &integration).await.unwrap();
    assert_eq!(cx.principal().kind, PrincipalKind::System);
}

#[tokio::test]
async fn an_agent_actor_without_a_live_grant_is_refused_even_when_its_user_is_active() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    assert_eq!(
        context(&t, &agent(TOM)).await.unwrap_err(),
        ActorRejection::GrantRevoked
    );
}

/// Issues a live sandbox grant for `user` (KR9) in identity's own transaction, as that user.
async fn issue_grant(t: &TestApp, user: UserId) -> GrantId {
    let identity = &t.app.platform.identity;
    let clock: Arc<dyn Clock> = t.clock.clone();
    let principal = identity
        .principal_for(user, PrincipalKind::Session)
        .await
        .unwrap()
        .unwrap();
    let cx = wrapt_core::Ctx::builder(
        Actor::User { user_id: user },
        Arc::new(principal),
        clock.clone(),
    )
    .build()
    .unwrap();
    let mut tx = Tx::begin(&t.app.platform.db, wrapt_identity::SCHEMA, &cx)
        .await
        .unwrap();
    let grant = identity
        .agent_grants()
        .issue(
            &mut tx,
            &cx,
            NewAgentGrant {
                tools: None,
                on_behalf_of: user,
                subject: "L-3/run-42".parse().unwrap(),
                scopes: vec!["tasks:read".parse().unwrap()],
                data_classes: vec![],
                resource_limit: None,
                toolsets: vec!["core".to_owned()],
                policies: serde_json::json!({}),
                binding: Binding::Sandbox,
                sandbox_id: Some("sb-fictional-app-1".to_owned()),
                expires_at: Timestamp::from_jiff(
                    clock
                        .now()
                        .as_jiff()
                        .checked_add(jiff::SignedDuration::from_secs(3600))
                        .unwrap(),
                ),
                project_id: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    grant.id
}

fn agent_with(user: UserId, grant_id: GrantId) -> Actor {
    Actor::Agent {
        user_id: user,
        agent: AgentInfo {
            kind: AgentKind::LoopRun,
            reference: "L-3/run-42".parse().unwrap(),
            grant_id,
            provider: "codex".into(),
        },
    }
}

#[tokio::test]
async fn an_agent_actor_with_a_live_grant_runs_with_the_agent_principal_until_it_is_revoked() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    let grant = issue_grant(&t, TOM).await;
    let actor = agent_with(TOM, grant);
    let cx = context(&t, &actor).await.unwrap();
    assert_eq!(cx.principal().kind, PrincipalKind::Agent);
    assert_eq!(cx.principal().user_id, TOM);
    assert_eq!(
        cx.principal().agent.as_ref().map(|a| a.grant_id),
        Some(grant)
    );
    assert_eq!(cx.correlation_id().as_uuid(), Uuid::from_u128(0xC0FFEE));

    let system = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .platform
        .identity
        .agent_grants()
        .revoke(&system, grant, "run_finished")
        .await
        .unwrap();
    assert_eq!(
        context(&t, &actor).await.unwrap_err(),
        ActorRejection::GrantRevoked
    );
}

#[tokio::test]
async fn a_closed_pool_is_unavailable_so_the_attempt_is_retried() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    t.app.platform.db.pool().close().await;
    t.app.platform.identity.lookup_db().pool().close().await;
    let rejection = context(&t, &user(TOM)).await.unwrap_err();
    assert!(
        matches!(rejection, ActorRejection::Unavailable(_)),
        "{rejection:?}"
    );
}

struct Recording(Arc<AtomicUsize>);

impl JobHandler for Recording {
    fn run<'a>(&'a self, _cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn a_job_for_an_agent_is_discarded_and_its_handler_never_runs() {
    let calls = Arc::new(AtomicUsize::new(0));
    let handler_calls = calls.clone();
    let t = app_with(vec![
        widgets(),
        Box::new(move |app| {
            app.job_kind(
                JobSpec {
                    kind: "widgets.record",
                    queue: "default",
                    max_attempts: 3,
                    timeout: std::time::Duration::from_secs(30),
                    critical: false,
                },
                Arc::new(Recording(handler_calls)),
            );
        }),
    ])
    .await;
    load_fixture_people(&t).await;
    let system = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .jobs
        .sync(t.test.db(), &system, wrapt_jobs::Generation(1))
        .await
        .unwrap();

    // One job for a user, one for an agent of the same user.
    for actor in [user(TOM), agent(TOM)] {
        let principal =
            wrapt_core::principal::Principal::new(TOM, Role::Member, PrincipalKind::Session);
        let clock: Arc<dyn Clock> = t.clock.clone();
        let cx = wrapt_core::Ctx::builder(actor, principal, clock)
            .build()
            .unwrap();
        let mut tx = Tx::begin(t.test.db(), WIDGETS, &cx).await.unwrap();
        t.app
            .jobs
            .enqueue(
                &mut tx,
                JobDraft::new("widgets.record", &serde_json::json!({})),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    let worker = t.app.jobs.worker(
        t.test.db().clone(),
        system.clone(),
        Arc::new(t.app.actor_guard()),
        WorkerConfig::default(),
    );
    let mut completed = 0;
    let mut discarded = 0;
    for _ in 0..5 {
        let report = worker.run_once().await.unwrap();
        completed += report.completed;
        discarded += report.discarded;
    }
    assert_eq!((completed, discarded), (1, 1));
    assert_eq!(calls.load(Ordering::SeqCst), 1, "only the user's job ran");

    let discarded_jobs = t
        .app
        .jobs
        .list(
            t.test.db(),
            &system,
            JobFilter {
                state: Some(JobState::Discarded),
                ..JobFilter::default()
            },
            None,
            50,
        )
        .await
        .unwrap();
    assert_eq!(discarded_jobs.len(), 1);
}
