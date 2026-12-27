//! Worker-held agent grants (AG7 D3, ADR-0009): `Binding::Worker` grants back a Loops run's agent
//! `Ctx` inside the worker. They are never bearer tokens, and `worker_context` re-reads the grant
//! and the owner's principal on every call. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use serde_json::json;
use support::{Fixture, MAYA, TOM, admin_cx, advance, fixture, member_cx, seeds};
use uuid::Uuid;
use wrapt_core::actor::{Actor, AgentKind};
use wrapt_core::id::{CorrelationId, GrantId};
use wrapt_core::principal::{DataClass, PolicyMode, PrincipalKind, Role};
use wrapt_core::time::Timestamp;
use wrapt_core::{Clock, Ctx};
use wrapt_db::Tx;
use wrapt_identity::{
    AgentGrant, Binding, GrantTarget, IdentityError, NewAgentGrant, SCHEMA, UserStatus,
};
use wrapt_jobs::{ActorRejection, JobActor};
use wrapt_testkit::system_ctx;

const HOUR: i64 = 3_600;

async fn seeded() -> Fixture {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    for class in [DataClass::Revenue, DataClass::CrmPii] {
        f.identity
            .grant_data_class(
                &admin_cx(&f, MAYA, 0),
                GrantTarget::User(TOM),
                class,
                "r",
                None,
            )
            .await
            .unwrap();
    }
    f.sink.take();
    f
}

fn at(f: &Fixture, secs: i64) -> Timestamp {
    Timestamp::from_jiff(
        f.clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(secs))
            .unwrap(),
    )
}

fn worker_grant(f: &Fixture) -> NewAgentGrant {
    NewAgentGrant {
        tools: None,
        on_behalf_of: TOM,
        subject: "L-1".parse().unwrap(),
        scopes: vec![
            "tasks:read".parse().unwrap(),
            "notes:write".parse().unwrap(),
        ],
        data_classes: vec![DataClass::Revenue, DataClass::CrmPii],
        resource_limit: None,
        toolsets: vec!["core".to_owned(), "tasks".to_owned()],
        policies: json!({"notes:write": {"mode": "review"}, "*": {"mode": "deny"}}),
        binding: Binding::Worker,
        sandbox_id: None,
        expires_at: at(f, HOUR),
        project_id: None,
    }
}

fn sys(f: &Fixture) -> Ctx {
    system_ctx(f.clock.clone())
}

async fn issue(f: &Fixture, new: NewAgentGrant) -> Result<AgentGrant, IdentityError> {
    let cx = sys(f);
    let mut tx = Tx::begin(f.test.db(), SCHEMA, &cx).await.unwrap();
    match f.identity.agent_grants().issue(&mut tx, &cx, new).await {
        Ok(g) => {
            tx.commit().await.unwrap();
            Ok(g)
        }
        Err(e) => {
            tx.rollback().await.unwrap();
            Err(e)
        }
    }
}

async fn worker_context(f: &Fixture, id: GrantId) -> Result<Ctx, ActorRejection> {
    f.identity.worker_context(&sys(f), id).await
}

fn classes(cx: &Ctx) -> Vec<DataClass> {
    cx.principal().data_classes.iter().collect()
}

#[tokio::test]
async fn a_worker_grant_is_issued_without_a_sandbox_and_stored_as_worker() {
    let f = seeded().await;
    let g = issue(&f, worker_grant(&f)).await.unwrap();
    assert_eq!((g.binding, g.sandbox_id.clone()), (Binding::Worker, None));
    let stored = f.identity.agent_grants().get(&sys(&f), g.id).await.unwrap();
    assert_eq!(stored, g);
    let binding: String =
        sqlx::query_scalar("SELECT binding FROM identity.agent_grant WHERE id = $1")
            .bind(g.id.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(binding, "worker");
    // Several live worker grants coexist: the one-live-grant rule is per sandbox.
    let mut other = worker_grant(&f);
    other.subject = "L-2".parse().unwrap();
    issue(&f, other).await.unwrap();
}

#[tokio::test]
async fn a_sandbox_id_on_a_worker_grant_is_refused() {
    let f = seeded().await;
    let mut new = worker_grant(&f);
    new.sandbox_id = Some("sb-fictional-1".to_owned());
    assert!(matches!(
        issue(&f, new).await,
        Err(IdentityError::Invalid(_))
    ));
}

#[tokio::test]
async fn the_database_accepts_the_worker_binding_and_still_checks_the_sandbox_pairing() {
    let f = seeded().await;
    let insert = |binding: &'static str, sandbox: Option<&'static str>| {
        let admin = f.test.admin().clone();
        async move {
            sqlx::query(
                "INSERT INTO identity.agent_grant (id, on_behalf_of, subject_ref, scopes, binding, \
                   sandbox_id, epoch, created_at, expires_at, created_by) \
                 VALUES ($1, $2, 'L-9', '{}', $3, $4, 1, now(), now() + interval '1 hour', '{}')",
            )
            .bind(Uuid::now_v7())
            .bind(TOM.as_uuid())
            .bind(binding)
            .bind(sandbox)
            .execute(&admin)
            .await
        }
    };
    insert("worker", None).await.unwrap();
    assert!(insert("worker", Some("sb-x")).await.is_err());
    assert!(insert("bogus", None).await.is_err());
    assert!(insert("sandbox", None).await.is_err());
    insert("sandbox", Some("sb-y")).await.unwrap();
}

#[tokio::test]
async fn a_worker_grant_never_becomes_a_token_or_a_sandbox_session() {
    let f = seeded().await;
    let g = issue(&f, worker_grant(&f)).await.unwrap();
    let grants = f.identity.agent_grants();
    assert!(matches!(
        grants.mint_token(&sys(&f), g.id).await,
        Err(IdentityError::Forbidden(_))
    ));
    let tokens: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.agent_token")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(tokens, 0);
    // A sandbox session is found by sandbox id, which a worker grant does not have.
    assert!(matches!(
        grants.sandbox_session(&sys(&f), "sb-fictional-1").await,
        Err(IdentityError::NotFound)
    ));
    assert!(matches!(
        grants.latest_for_sandbox(&sys(&f), "sb-fictional-1").await,
        Err(IdentityError::NotFound)
    ));
}

#[tokio::test]
async fn worker_context_builds_the_agent_principal_of_the_owner_and_the_grant() {
    let f = seeded().await;
    let g = issue(&f, worker_grant(&f)).await.unwrap();
    let cx = worker_context(&f, g.id).await.unwrap();
    let p = cx.principal();
    assert_eq!(
        (p.kind, p.user_id, p.role),
        (PrincipalKind::Agent, TOM, Role::Member)
    );
    let agent = p.agent.as_ref().unwrap();
    assert_eq!(agent.grant_id, g.id);
    assert_eq!(agent.subject.to_string(), "L-1");
    assert_eq!(agent.sandbox, None);
    assert_eq!(
        agent
            .toolsets
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["core", "tasks"]
    );
    assert_eq!(
        agent.policies.get(&"notes:write".parse().unwrap()),
        PolicyMode::Review
    );
    assert_eq!(classes(&cx), [DataClass::Revenue, DataClass::CrmPii]);
    let scopes: Vec<String> = p
        .scopes
        .as_ref()
        .unwrap()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(scopes.contains(&"tasks:read".to_owned()) && scopes.contains(&"dc:revenue".to_owned()));
    match cx.actor() {
        Actor::Agent { user_id, agent } => {
            assert_eq!(*user_id, TOM);
            assert_eq!(agent.kind, AgentKind::LoopRun);
            assert_eq!(agent.grant_id, g.id);
            assert_eq!(agent.reference.to_string(), "L-1");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn only_the_platform_asks_and_only_for_worker_grants() {
    let f = seeded().await;
    let g = issue(&f, worker_grant(&f)).await.unwrap();
    for cx in [member_cx(&f, TOM), admin_cx(&f, MAYA, 0)] {
        assert!(matches!(
            f.identity.worker_context(&cx, g.id).await,
            Err(ActorRejection::Unavailable(_))
        ));
    }
    // A sandbox grant is for the broker, not for a worker.
    let cx = member_cx(&f, TOM);
    let mut tx = Tx::begin(f.test.db(), SCHEMA, &cx).await.unwrap();
    let mut sb = worker_grant(&f);
    sb.binding = Binding::Sandbox;
    sb.sandbox_id = Some("sb-fictional-1".to_owned());
    sb.subject = "TH-1".parse().unwrap();
    let sandbox = f
        .identity
        .agent_grants()
        .issue(&mut tx, &cx, sb)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(matches!(
        worker_context(&f, sandbox.id).await,
        Err(ActorRejection::Unavailable(_))
    ));
    assert_eq!(
        worker_context(&f, GrantId::new()).await.unwrap_err(),
        ActorRejection::GrantRevoked
    );
}

#[tokio::test]
async fn a_revoked_grant_is_refused_on_the_next_call_without_any_cache() {
    let f = seeded().await;
    let g = issue(&f, worker_grant(&f)).await.unwrap();
    worker_context(&f, g.id).await.unwrap();
    // Revoked behind the service's back: no eviction, no event.
    sqlx::query(
        "UPDATE identity.agent_grant SET revoked_at = now(), revoked_reason = 'x' WHERE id = $1",
    )
    .bind(g.id.as_uuid())
    .execute(f.test.admin())
    .await
    .unwrap();
    assert_eq!(
        worker_context(&f, g.id).await.unwrap_err(),
        ActorRejection::GrantRevoked
    );
}

#[tokio::test]
async fn revoke_through_the_service_expiry_and_freeze_end_the_grant() {
    let f = seeded().await;
    let g = issue(&f, worker_grant(&f)).await.unwrap();
    f.identity
        .agent_grants()
        .revoke(&sys(&f), g.id, "run_finished")
        .await
        .unwrap();
    assert_eq!(
        worker_context(&f, g.id).await.unwrap_err(),
        ActorRejection::GrantRevoked
    );

    let g = issue(&f, worker_grant(&f)).await.unwrap();
    worker_context(&f, g.id).await.unwrap();
    advance(&f, HOUR);
    assert_eq!(
        worker_context(&f, g.id).await.unwrap_err(),
        ActorRejection::GrantRevoked
    );

    advance(&f, -HOUR);
    let g = issue(&f, worker_grant(&f)).await.unwrap();
    worker_context(&f, g.id).await.unwrap();
    f.identity
        .agent_grants()
        .freeze(&admin_cx(&f, MAYA, 60), "incident")
        .await
        .unwrap();
    assert_eq!(
        worker_context(&f, g.id).await.unwrap_err(),
        ActorRejection::GrantRevoked
    );
    // Lifting the freeze does not revive a grant of the old epoch.
    f.identity
        .agent_grants()
        .unfreeze(&admin_cx(&f, MAYA, 60), "ok")
        .await
        .unwrap();
    assert_eq!(
        worker_context(&f, g.id).await.unwrap_err(),
        ActorRejection::GrantRevoked
    );
}

#[tokio::test]
async fn an_owner_who_loses_a_class_between_two_calls_narrows_the_second_principal() {
    let f = seeded().await;
    let g = issue(&f, worker_grant(&f)).await.unwrap();
    let first = worker_context(&f, g.id).await.unwrap();
    assert_eq!(classes(&first), [DataClass::Revenue, DataClass::CrmPii]);
    let revenue: Uuid = sqlx::query_scalar(
        "SELECT id FROM identity.\"grant\" WHERE data_class = 'revenue' AND revoked_at IS NULL",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    f.identity
        .revoke_grant(&admin_cx(&f, MAYA, 0), revenue)
        .await
        .unwrap();
    // The grant itself is still live: the owner's loss is what narrows the principal.
    let second = worker_context(&f, g.id).await.unwrap();
    assert_eq!(classes(&second), [DataClass::CrmPii]);
    // (`scopes` keeps the grant's `dc:` entries, as for tokens; `data_classes` is the effective set.)
    // The first context a caller still holds is unchanged: callers must ask again every time.
    assert_eq!(classes(&first), [DataClass::Revenue, DataClass::CrmPii]);
}

#[tokio::test]
async fn a_suspended_or_downgraded_owner_stops_the_next_call() {
    let f = seeded().await;
    let g = issue(&f, worker_grant(&f)).await.unwrap();
    worker_context(&f, g.id).await.unwrap();
    // Edited directly, so the grant itself is still unrevoked.
    sqlx::query("UPDATE identity.\"user\" SET role = 'guest' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    assert_eq!(
        worker_context(&f, g.id).await.unwrap_err(),
        ActorRejection::Inactive
    );
    sqlx::query("UPDATE identity.\"user\" SET role = 'member', status = 'suspended' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    assert_eq!(
        worker_context(&f, g.id).await.unwrap_err(),
        ActorRejection::Inactive
    );
}

#[tokio::test]
async fn suspending_the_owner_through_the_admin_api_revokes_the_worker_grant() {
    let f = seeded().await;
    let g = issue(&f, worker_grant(&f)).await.unwrap();
    f.identity
        .set_status(&admin_cx(&f, MAYA, 0), TOM, UserStatus::Suspended)
        .await
        .unwrap();
    assert_eq!(
        worker_context(&f, g.id).await.unwrap_err(),
        ActorRejection::GrantRevoked
    );
}

#[tokio::test]
async fn a_job_whose_actor_names_a_worker_grant_runs_with_that_principal() {
    let f = seeded().await;
    let g = issue(&f, worker_grant(&f)).await.unwrap();
    let clock: Arc<dyn Clock> = f.clock.clone();
    let deadline = at(&f, 30);
    let actor = g.actor();
    let ask = || async {
        f.identity
            .agent_job_context(JobActor {
                actor: &actor,
                correlation_id: CorrelationId::new(),
                clock: &clock,
                deadline,
            })
            .await
    };
    let cx = ask().await.unwrap();
    assert_eq!(cx.actor(), &actor);
    let p = cx.principal();
    assert_eq!((p.kind, p.user_id), (PrincipalKind::Agent, TOM));
    assert_eq!(p.agent.as_ref().unwrap().grant_id, g.id);
    assert_eq!(classes(&cx), [DataClass::Revenue, DataClass::CrmPii]);
    // The same principal as `worker_context` builds.
    assert_eq!(p, worker_context(&f, g.id).await.unwrap().principal());
    // Freeze revokes it for jobs too.
    f.identity
        .agent_grants()
        .freeze(&admin_cx(&f, MAYA, 60), "incident")
        .await
        .unwrap();
    assert_eq!(ask().await.unwrap_err(), ActorRejection::GrantRevoked);
}

/// ADR-0129: an Ask turn's grant is a worker grant for the subject `ask:<uuid>`, issued by the
/// person's own session; its actor (and the context `worker_context` builds) is an Ask agent, and
/// it is never minted as a token.
#[tokio::test]
async fn an_ask_turn_grant_is_issued_by_the_session_and_acts_as_ask() {
    let f = seeded().await;
    let session = member_cx(&f, TOM);
    let new = NewAgentGrant {
        subject: "ask:0192f000-0000-7000-8000-00000000a5c1".parse().unwrap(),
        tools: Some(vec!["toolset:core".to_owned(), "toolset:tasks".to_owned()]),
        policies: json!({"*": {"mode": "deny"}}),
        scopes: vec!["tasks:read".parse().unwrap()],
        expires_at: at(&f, 180),
        ..worker_grant(&f)
    };
    let mut tx = Tx::begin(f.test.db(), SCHEMA, &session).await.unwrap();
    let g = f
        .identity
        .agent_grants()
        .issue(&mut tx, &session, new)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    match g.actor() {
        Actor::Agent { user_id, agent } => {
            assert_eq!((user_id, agent.kind), (TOM, AgentKind::Ask));
            assert_eq!(
                agent.reference.to_string(),
                "ask:0192f000-0000-7000-8000-00000000a5c1"
            );
        }
        other => panic!("{other:?}"),
    }
    let cx = worker_context(&f, g.id).await.unwrap();
    match cx.actor() {
        Actor::Agent { agent, .. } => assert_eq!(agent.kind, AgentKind::Ask),
        other => panic!("{other:?}"),
    }
    // The exact tool list and the deny policy travel with the principal.
    let agent = cx.principal().agent.clone().unwrap();
    assert_eq!(
        agent.tools.as_deref(),
        Some(&["toolset:core".to_owned(), "toolset:tasks".to_owned()][..])
    );
    assert_eq!(
        agent.policies.get(&"tasks:write".parse().unwrap()),
        PolicyMode::Deny
    );
    // No bearer secret exists for it.
    assert!(matches!(
        f.identity.agent_grants().mint_token(&sys(&f), g.id).await,
        Err(IdentityError::Forbidden(_))
    ));
}
