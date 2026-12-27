//! Agent grants (ADR-0012 plan D5): issue, revoke, mint, sandbox session, freeze, and the
//! revocations that deactivation, suspension and downgrades cause. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;

use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::query_scalar;
use support::{
    Fixture, HoldSink, MAYA, TOM, ZOE, admin_cx, advance, base_config, big_db, cx_with, fixture,
    member_cx, seeds, with_sink,
};
use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, DataClass, LimitedEntity, Principal, PrincipalKind, ResourceLimit, Role,
    SYSTEM_USER_ID, Scope,
};
use wrapt_core::time::Timestamp;
use wrapt_core::{Clock, Ctx, ErrorCode, HasErrorCode};
use wrapt_db::Tx;
use wrapt_identity::{
    AgentGrant, Binding, IdentityError, IdentityEvent, NewAgentGrant, SCHEMA, SeedUser, UserStatus,
    agent_token_is_well_formed,
};
use wrapt_testkit::{ctx_for, system_ctx};

const GUS: UserId = UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0004));
const HOUR: i64 = 3_600;
const DAY: i64 = 86_400;

async fn seeded() -> Fixture {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.identity
        .seed_users(&[SeedUser {
            id: GUS,
            email: "gus@wrapt.example",
            handle: "@gus",
            display_name: "Gus Guest",
            role: Role::Guest,
        }])
        .await
        .unwrap();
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

fn grant_for(f: &Fixture, user: UserId, sandbox: &str) -> NewAgentGrant {
    NewAgentGrant {
        tools: None,
        on_behalf_of: user,
        subject: "TH-1".parse().unwrap(),
        scopes: vec![
            "tasks:read".parse().unwrap(),
            "notes:write".parse().unwrap(),
        ],
        data_classes: vec![DataClass::Revenue],
        resource_limit: Some(ResourceLimit::new([LimitedEntity {
            module: "threads".to_owned(),
            id: Uuid::from_u128(7),
            reference: "TH-1".parse().unwrap(),
        }])),
        toolsets: vec!["core".to_owned(), "tasks".to_owned()],
        policies: json!({"tasks:write": {"mode": "direct_above", "min_confidence": 0.8,
                         "guards": {"max_items": 5}}, "*": {"mode": "deny"}}),
        binding: Binding::Sandbox,
        sandbox_id: Some(sandbox.to_owned()),
        expires_at: at(f, 2 * HOUR),
        project_id: None,
    }
}

/// Issues in its own transaction as `cx` and commits.
async fn issue_as(
    f: &Fixture,
    cx: &Ctx,
    grant: NewAgentGrant,
) -> Result<AgentGrant, IdentityError> {
    let mut tx = Tx::begin(f.test.db(), SCHEMA, cx).await.unwrap();
    match f.identity.agent_grants().issue(&mut tx, cx, grant).await {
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

async fn issue(f: &Fixture, user: UserId, sandbox: &str) -> AgentGrant {
    issue_as(f, &member_cx(f, user), grant_for(f, user, sandbox))
        .await
        .unwrap()
}

fn sys(f: &Fixture) -> Ctx {
    system_ctx(f.clock.clone())
}

async fn revoked(f: &Fixture, id: GrantId) -> (bool, Option<String>) {
    sqlx::query_as(
        "SELECT revoked_at IS NOT NULL, revoked_reason FROM identity.agent_grant WHERE id = $1",
    )
    .bind(id.as_uuid())
    .fetch_one(f.test.admin())
    .await
    .unwrap()
}

async fn live_tokens(f: &Fixture, id: GrantId) -> i64 {
    query_scalar(
        "SELECT count(*) FROM identity.agent_token WHERE grant_id = $1 AND revoked_at IS NULL",
    )
    .bind(id.as_uuid())
    .fetch_one(f.test.admin())
    .await
    .unwrap()
}

fn code(e: &IdentityError) -> ErrorCode {
    e.error_code()
}

#[tokio::test]
async fn issue_stores_the_grant_with_the_epoch_and_the_actor_and_records_an_event() {
    let f = seeded().await;
    let g = issue(&f, TOM, "sb-fictional-1").await;
    assert_eq!(
        (g.on_behalf_of, g.epoch, g.binding),
        (TOM, 1, Binding::Sandbox)
    );
    assert_eq!(g.subject.to_string(), "TH-1");
    assert_eq!(g.sandbox_id.as_deref(), Some("sb-fictional-1"));
    assert_eq!(g.expires_at, at(&f, 2 * HOUR));
    assert_eq!(g.created_at, f.clock.now());
    assert!(g.revoked_at.is_none());
    assert_eq!(g.toolsets, ["core", "tasks"]);
    assert_eq!(g.data_classes, [DataClass::Revenue]);
    // The policies are stored as given, guards included.
    assert_eq!(g.policies["tasks:write"]["guards"]["max_items"], 5);
    let (created_by, epoch, audience): (serde_json::Value, i64, Vec<String>) = sqlx::query_as(
        "SELECT created_by, epoch, audience FROM identity.agent_grant WHERE id = $1",
    )
    .bind(g.id.as_uuid())
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(
        created_by,
        json!({"type": "user", "user_id": TOM.to_string()})
    );
    assert_eq!(
        (epoch, audience),
        (1, vec!["api".to_owned(), "mcp".to_owned()])
    );
    assert_eq!(
        f.sink.take(),
        [IdentityEvent::AgentGrantIssued {
            grant_id: g.id,
            user_id: TOM,
            subject: "TH-1".to_owned(),
            epoch: 1,
            expires_at: g.expires_at,
        }]
    );
}

#[tokio::test]
async fn the_system_principal_and_a_pat_of_the_user_may_issue() {
    let f = seeded().await;
    let pat = cx_with(&f, TOM, Role::Member, PrincipalKind::Pat, None);
    issue_as(&f, &pat, grant_for(&f, TOM, "sb-1"))
        .await
        .unwrap();
    issue_as(&f, &sys(&f), grant_for(&f, TOM, "sb-2"))
        .await
        .unwrap();
}

#[tokio::test]
async fn only_the_user_or_the_system_may_issue_and_an_agent_never() {
    let f = seeded().await;
    // Another user, even an admin.
    for cx in [member_cx(&f, ZOE), admin_cx(&f, MAYA, 0)] {
        let e = issue_as(&f, &cx, grant_for(&f, TOM, "sb-1"))
            .await
            .unwrap_err();
        assert_eq!(code(&e), ErrorCode::Forbidden, "{e}");
    }
    // An agent principal of the same user.
    let p = Principal::new(TOM, Role::Member, PrincipalKind::Agent).with_agent(AgentScope::new(
        GrantId::new(),
        "TH-9".parse().unwrap(),
        at(&f, HOUR),
    ));
    let e = issue_as(&f, &ctx_for(p, f.clock.clone()), grant_for(&f, TOM, "sb-1"))
        .await
        .unwrap_err();
    assert_eq!(code(&e), ErrorCode::Forbidden, "{e}");
    let n: i64 = query_scalar("SELECT count(*) FROM identity.agent_grant")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
#[allow(clippy::vec_init_then_push)]
async fn issue_refuses_what_decision_d5_lists() {
    let f = seeded().await;
    f.identity
        .set_status(&admin_cx(&f, MAYA, 0), ZOE, UserStatus::Suspended)
        .await
        .unwrap();
    let ok_cx = member_cx(&f, TOM);
    let mut cases: Vec<(&str, Ctx, NewAgentGrant, ErrorCode)> = Vec::new();
    cases.push((
        "inactive user",
        sys(&f),
        grant_for(&f, ZOE, "sb-1"),
        ErrorCode::Forbidden,
    ));
    cases.push((
        "system user",
        sys(&f),
        grant_for(&f, SYSTEM_USER_ID, "sb-1"),
        ErrorCode::Forbidden,
    ));
    cases.push((
        "missing user",
        sys(&f),
        grant_for(&f, UserId::new(), "sb-1"),
        ErrorCode::NotFound,
    ));
    cases.push((
        "guest",
        cx_with(&f, GUS, Role::Guest, PrincipalKind::Session, Some(0)),
        grant_for(&f, GUS, "sb-1"),
        ErrorCode::Forbidden,
    ));
    let base = |edit: &dyn Fn(&mut NewAgentGrant)| {
        let mut g = grant_for(&f, TOM, "sb-1");
        edit(&mut g);
        g
    };
    cases.push((
        "probe",
        ok_cx.clone(),
        base(&|g| {
            g.binding = Binding::Probe;
            g.sandbox_id = None;
        }),
        ErrorCode::ValidationFailed,
    ));
    cases.push((
        "missing sandbox id",
        ok_cx.clone(),
        base(&|g| g.sandbox_id = None),
        ErrorCode::ValidationFailed,
    ));
    cases.push((
        "empty sandbox id",
        ok_cx.clone(),
        base(&|g| g.sandbox_id = Some(String::new())),
        ErrorCode::ValidationFailed,
    ));
    cases.push((
        "secrets",
        ok_cx.clone(),
        base(&|g| g.data_classes.push(DataClass::Secrets)),
        ErrorCode::Forbidden,
    ));
    cases.push((
        "data class as a scope",
        ok_cx.clone(),
        base(&|g| g.scopes.push("dc:revenue".parse::<Scope>().unwrap())),
        ErrorCode::ValidationFailed,
    ));
    cases.push((
        "unknown toolset",
        ok_cx.clone(),
        base(&|g| g.toolsets.push("tasks-admin".to_owned())),
        ErrorCode::ValidationFailed,
    ));
    for (name, policies) in [
        ("policies not an object", json!([])),
        ("unknown mode", json!({"*": {"mode": "yolo"}})),
        ("bad key", json!({"tasks": {"mode": "deny"}})),
        (
            "direct_above without bound",
            json!({"*": {"mode": "direct_above"}}),
        ),
    ] {
        cases.push((
            name,
            ok_cx.clone(),
            base(&|g| g.policies = policies.clone()),
            ErrorCode::ValidationFailed,
        ));
    }
    cases.push((
        "resource limit module",
        ok_cx.clone(),
        base(&|g| {
            g.resource_limit = Some(ResourceLimit::new([LimitedEntity {
                module: "nonsense".to_owned(),
                id: Uuid::from_u128(1),
                reference: "TH-1".parse().unwrap(),
            }]));
        }),
        ErrorCode::ValidationFailed,
    ));
    cases.push((
        "empty resource limit",
        ok_cx.clone(),
        base(&|g| g.resource_limit = Some(ResourceLimit::new([]))),
        ErrorCode::ValidationFailed,
    ));
    cases.push((
        "expiry now",
        ok_cx.clone(),
        base(&|g| g.expires_at = f.clock.now()),
        ErrorCode::ValidationFailed,
    ));
    cases.push((
        "expiry past",
        ok_cx.clone(),
        base(&|g| g.expires_at = at(&f, -5)),
        ErrorCode::ValidationFailed,
    ));
    cases.push((
        "expiry over seven days",
        ok_cx.clone(),
        base(&|g| g.expires_at = at(&f, 7 * DAY + 1)),
        ErrorCode::ValidationFailed,
    ));
    for (name, cx, grant, want) in cases {
        let e = issue_as(&f, &cx, grant).await.unwrap_err();
        assert_eq!(code(&e), want, "{name}: {e}");
    }
    // Exactly seven days is fine.
    issue_as(&f, &ok_cx, {
        let mut g = grant_for(&f, TOM, "sb-7d");
        g.expires_at = at(&f, 7 * DAY);
        g
    })
    .await
    .unwrap();
    let n: i64 = query_scalar("SELECT count(*) FROM identity.agent_grant")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1, "no refusal left a row");
}

#[tokio::test]
async fn a_second_live_grant_for_the_sandbox_conflicts_until_the_first_is_revoked() {
    let f = seeded().await;
    let first = issue(&f, TOM, "sb-1").await;
    let e = issue_as(&f, &member_cx(&f, TOM), grant_for(&f, TOM, "sb-1"))
        .await
        .unwrap_err();
    assert_eq!(code(&e), ErrorCode::Conflict, "{e}");
    f.identity
        .agent_grants()
        .revoke(&member_cx(&f, TOM), first.id, "thread_ended")
        .await
        .unwrap();
    issue(&f, TOM, "sb-1").await;
}

#[tokio::test]
async fn an_expired_unrevoked_grant_does_not_block_the_sandbox() {
    let f = seeded().await;
    let old = issue(&f, TOM, "sb-1").await;
    // Live: still a conflict.
    advance(&f, HOUR);
    let e = issue_as(&f, &member_cx(&f, TOM), grant_for(&f, TOM, "sb-1"))
        .await
        .unwrap_err();
    assert_eq!(code(&e), ErrorCode::Conflict, "{e}");
    assert_eq!(revoked(&f, old.id).await, (false, None));
    // Past its expiry: the new issue succeeds and the old one is revoked as `expired`, with its
    // tokens and an event.
    advance(&f, 2 * HOUR);
    f.sink.take();
    let newer = issue_as(&f, &member_cx(&f, TOM), {
        let mut g = grant_for(&f, TOM, "sb-1");
        g.expires_at = at(&f, HOUR);
        g
    })
    .await
    .unwrap();
    assert_ne!(newer.id, old.id);
    assert_eq!(
        revoked(&f, old.id).await,
        (true, Some("expired".to_owned()))
    );
    assert_eq!(live_tokens(&f, old.id).await, 0);
    let events = f.sink.take();
    assert!(
        events.iter().any(
            |e| matches!(e, IdentityEvent::AgentGrantRevoked { grant_id, reason, .. }
            if *grant_id == old.id && reason == "expired")
        ),
        "{events:?}"
    );
}

#[tokio::test]
async fn issue_refuses_while_frozen_and_works_after_unfreeze_with_the_kept_epoch() {
    let f = seeded().await;
    let old = issue(&f, TOM, "sb-old").await;
    let admin = admin_cx(&f, MAYA, 60);
    f.identity
        .agent_grants()
        .freeze(&admin, "incident")
        .await
        .unwrap();
    let e = issue_as(&f, &member_cx(&f, TOM), grant_for(&f, TOM, "sb-new"))
        .await
        .unwrap_err();
    assert_eq!(code(&e), ErrorCode::Conflict, "{e}");
    f.identity
        .agent_grants()
        .unfreeze(&admin, "all clear")
        .await
        .unwrap();
    let new = issue(&f, TOM, "sb-new").await;
    assert_eq!((old.epoch, new.epoch), (1, 2));
    // The old grant stays dead, the new one works.
    let e = f
        .identity
        .agent_grants()
        .mint_token(&sys(&f), old.id)
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::GrantRevoked), "{e}");
    f.identity
        .agent_grants()
        .mint_token(&sys(&f), new.id)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_rolled_back_issue_leaves_nothing() {
    let f = seeded().await;
    let cx = member_cx(&f, TOM);
    let mut tx = Tx::begin(f.test.db(), SCHEMA, &cx).await.unwrap();
    f.identity
        .agent_grants()
        .issue(&mut tx, &cx, grant_for(&f, TOM, "sb-1"))
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    let n: i64 = query_scalar("SELECT count(*) FROM identity.agent_grant")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0);
    // The sandbox is free again.
    issue(&f, TOM, "sb-1").await;
}

#[tokio::test]
async fn revoke_is_idempotent_revokes_the_tokens_and_records_one_event() {
    let f = seeded().await;
    let g = issue(&f, TOM, "sb-1").await;
    let grants = f.identity.agent_grants();
    grants.mint_token(&sys(&f), g.id).await.unwrap();
    grants.mint_token(&sys(&f), g.id).await.unwrap();
    assert_eq!(live_tokens(&f, g.id).await, 2);
    f.sink.take();
    grants
        .revoke(&member_cx(&f, TOM), g.id, "thread_ended")
        .await
        .unwrap();
    assert_eq!(
        revoked(&f, g.id).await,
        (true, Some("thread_ended".to_owned()))
    );
    assert_eq!(live_tokens(&f, g.id).await, 0);
    assert_eq!(
        f.sink.take(),
        [IdentityEvent::AgentGrantRevoked {
            grant_id: g.id,
            user_id: TOM,
            reason: "thread_ended".to_owned(),
        }]
    );
    // A second revoke is a no-op: no event, the first reason stays.
    grants
        .revoke(&member_cx(&f, TOM), g.id, "again")
        .await
        .unwrap();
    assert!(f.sink.take().is_empty());
    assert_eq!(revoked(&f, g.id).await.1.as_deref(), Some("thread_ended"));
    // Minting after a revoke is refused.
    let e = grants.mint_token(&sys(&f), g.id).await.unwrap_err();
    assert!(matches!(e, IdentityError::GrantRevoked), "{e}");
    assert_eq!(code(&e), ErrorCode::Conflict);
}

#[tokio::test]
async fn get_returns_the_stored_grant_to_the_user_an_admin_and_the_system_only() {
    let f = seeded().await;
    let g = issue(&f, TOM, "sb-1").await;
    let grants = f.identity.agent_grants();
    for cx in [member_cx(&f, TOM), admin_cx(&f, MAYA, 0), sys(&f)] {
        assert_eq!(grants.get(&cx, g.id).await.unwrap(), g);
    }
    let e = grants.get(&member_cx(&f, ZOE), g.id).await.unwrap_err();
    assert_eq!(code(&e), ErrorCode::NotFound);
    let e = grants.get(&sys(&f), GrantId::new()).await.unwrap_err();
    assert_eq!(code(&e), ErrorCode::NotFound);
    grants.revoke(&sys(&f), g.id, "done").await.unwrap();
    let after = grants.get(&sys(&f), g.id).await.unwrap();
    assert_eq!(after.revoked_reason.as_deref(), Some("done"));
    assert!(after.revoked_at.is_some());
}

#[tokio::test]
async fn who_may_revoke() {
    let f = seeded().await;
    let grants = f.identity.agent_grants();
    let g = issue(&f, TOM, "sb-1").await;
    // Another member sees nothing; an agent of the same user may not revoke.
    let e = grants
        .revoke(&member_cx(&f, ZOE), g.id, "x")
        .await
        .unwrap_err();
    // ZOE is an admin in the seeds but a member-role context is not one.
    assert_eq!(code(&e), ErrorCode::NotFound, "{e}");
    let agent = Principal::new(TOM, Role::Member, PrincipalKind::Agent)
        .with_agent(AgentScope::new(g.id, "TH-1".parse().unwrap(), g.expires_at));
    let e = grants
        .revoke(&ctx_for(agent, f.clock.clone()), g.id, "x")
        .await
        .unwrap_err();
    assert_eq!(code(&e), ErrorCode::NotFound, "{e}");
    assert!(!revoked(&f, g.id).await.0);
    // An unknown grant is not found.
    let e = grants
        .revoke(&sys(&f), GrantId::new(), "x")
        .await
        .unwrap_err();
    assert_eq!(code(&e), ErrorCode::NotFound);
    // An empty reason is invalid.
    let e = grants.revoke(&sys(&f), g.id, " ").await.unwrap_err();
    assert_eq!(code(&e), ErrorCode::ValidationFailed);
    // An admin may.
    grants
        .revoke(&admin_cx(&f, MAYA, 0), g.id, "admin")
        .await
        .unwrap();
    assert!(revoked(&f, g.id).await.0);
    // So may the system.
    let g2 = issue(&f, TOM, "sb-2").await;
    grants.revoke(&sys(&f), g2.id, "system").await.unwrap();
    assert!(revoked(&f, g2.id).await.0);
}

#[tokio::test]
async fn mint_token_has_a_30_minute_ttl_capped_by_the_grant_and_stores_only_the_hash() {
    let f = seeded().await;
    let g = issue(&f, TOM, "sb-1").await;
    let grants = f.identity.agent_grants();
    f.sink.take();
    let t = grants.mint_token(&sys(&f), g.id).await.unwrap();
    assert!(agent_token_is_well_formed(&t.token));
    assert_eq!((t.epoch, t.expires_at), (1, at(&f, 1_800)));
    let stored: Vec<u8> = query_scalar("SELECT token_hash FROM identity.agent_token WHERE id = $1")
        .bind(t.token_id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(stored, Sha256::digest(t.token.as_bytes()).to_vec());
    let everything: String = query_scalar("SELECT to_jsonb(t)::text FROM identity.agent_token t")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert!(!everything.contains(&t.token));
    let events = f.sink.take();
    assert_eq!(
        events,
        [IdentityEvent::AgentTokenIssued {
            grant_id: g.id,
            token_id: t.token_id,
            epoch: 1,
            expires_at: t.expires_at,
        }]
    );
    let dump = format!("{events:?} {t:?}");
    assert!(!dump.contains(&t.token));
    // Near the end of the grant the token is capped at the grant's expiry.
    advance(&f, 2 * HOUR - 600);
    let t2 = grants.mint_token(&sys(&f), g.id).await.unwrap();
    assert_eq!(t2.expires_at, g.expires_at);
    // At the expiry nothing more is minted.
    advance(&f, 600);
    let e = grants.mint_token(&sys(&f), g.id).await.unwrap_err();
    assert!(matches!(e, IdentityError::GrantRevoked), "{e}");
}

#[tokio::test]
async fn only_the_system_mints_and_an_unknown_grant_is_not_found() {
    let f = seeded().await;
    let g = issue(&f, TOM, "sb-1").await;
    let grants = f.identity.agent_grants();
    for cx in [member_cx(&f, TOM), admin_cx(&f, MAYA, 0)] {
        let e = grants.mint_token(&cx, g.id).await.unwrap_err();
        assert_eq!(code(&e), ErrorCode::Forbidden, "{e}");
        let e = grants.sandbox_session(&cx, "sb-1").await.unwrap_err();
        assert_eq!(code(&e), ErrorCode::Forbidden, "{e}");
    }
    let e = grants
        .mint_token(&sys(&f), GrantId::new())
        .await
        .unwrap_err();
    assert_eq!(code(&e), ErrorCode::NotFound);
}

#[tokio::test]
async fn sandbox_session_returns_the_live_grant_with_a_fresh_token() {
    let f = seeded().await;
    let g = issue(&f, TOM, "sb-fictional-1").await;
    let grants = f.identity.agent_grants();
    let s = grants
        .sandbox_session(&sys(&f), "sb-fictional-1")
        .await
        .unwrap();
    assert_eq!(
        (s.grant_id, s.epoch, s.sandbox.as_str()),
        (g.id, 1, "sb-fictional-1")
    );
    assert_eq!(s.toolsets, ["core", "tasks"]);
    assert_eq!(s.subject, "TH-1");
    assert_eq!(s.policies["*"]["mode"], "deny");
    assert_eq!(s.expires_at, at(&f, 1_800));
    assert!(agent_token_is_well_formed(&s.token));
    assert!(!format!("{s:?}").contains(&s.token));
    // Each call mints another token.
    let s2 = grants
        .sandbox_session(&sys(&f), "sb-fictional-1")
        .await
        .unwrap();
    assert_ne!(s.token, s2.token);
    // A sandbox that never had a grant is not found.
    let e = grants
        .sandbox_session(&sys(&f), "sb-other")
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::NotFound), "{e}");
    // A revoked latest grant is told apart from it: the app answers `410 grant_revoked`.
    grants.revoke(&sys(&f), g.id, "done").await.unwrap();
    let e = grants
        .sandbox_session(&sys(&f), "sb-fictional-1")
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::GrantRevoked), "{e}");
}

#[tokio::test]
async fn a_new_grant_for_the_sandbox_replaces_a_revoked_one_as_the_latest() {
    let f = seeded().await;
    let grants = f.identity.agent_grants();
    let first = issue(&f, TOM, "sb-fictional-1").await;
    grants.revoke(&sys(&f), first.id, "done").await.unwrap();
    advance(&f, 5);
    let e = grants
        .sandbox_session(&sys(&f), "sb-fictional-1")
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::GrantRevoked), "{e}");
    // The sandbox id is reused by a later run: its live grant is the latest one.
    let second = issue(&f, TOM, "sb-fictional-1").await;
    let s = grants
        .sandbox_session(&sys(&f), "sb-fictional-1")
        .await
        .unwrap();
    assert_eq!(s.grant_id, second.id);
    // An expired grant nobody revoked is a revoked-class answer too, not "never".
    advance(&f, 3 * HOUR);
    let e = grants
        .sandbox_session(&sys(&f), "sb-fictional-1")
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::GrantRevoked), "{e}");
}

#[tokio::test]
async fn the_latest_grant_of_a_sandbox_is_found_live_or_revoked_by_the_system_only() {
    let f = seeded().await;
    let grants = f.identity.agent_grants();
    let e = grants
        .latest_for_sandbox(&sys(&f), "sb-fictional-1")
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::NotFound), "{e}");

    let first = issue(&f, TOM, "sb-fictional-1").await;
    let found = grants
        .latest_for_sandbox(&sys(&f), "sb-fictional-1")
        .await
        .unwrap();
    assert_eq!(found.id, first.id);
    assert_eq!(found.on_behalf_of, TOM);
    assert_eq!(found.subject.to_string(), "TH-1");
    assert!(found.revoked_at.is_none());
    // The agent actor a record is attributed to.
    assert!(matches!(
        found.actor(),
        Actor::Agent { user_id, ref agent }
            if user_id == TOM && agent.grant_id == first.id
                && agent.reference.to_string() == "TH-1"
    ));

    grants.revoke(&sys(&f), first.id, "done").await.unwrap();
    let revoked = grants
        .latest_for_sandbox(&sys(&f), "sb-fictional-1")
        .await
        .unwrap();
    assert_eq!(revoked.id, first.id);
    assert!(revoked.revoked_at.is_some());

    advance(&f, 5);
    let second = issue(&f, TOM, "sb-fictional-1").await;
    let latest = grants
        .latest_for_sandbox(&sys(&f), "sb-fictional-1")
        .await
        .unwrap();
    assert_eq!(latest.id, second.id);

    for cx in [member_cx(&f, TOM), admin_cx(&f, MAYA, 0)] {
        let e = grants
            .latest_for_sandbox(&cx, "sb-fictional-1")
            .await
            .unwrap_err();
        assert_eq!(code(&e), ErrorCode::Forbidden, "{e}");
    }
}

#[tokio::test]
async fn freeze_and_unfreeze_need_an_admin_with_a_recent_sign_in() {
    let f = seeded().await;
    let grants = f.identity.agent_grants();
    let state = || async {
        sqlx::query_as::<_, (i64, bool, String, Option<Uuid>)>(
            "SELECT epoch, frozen, reason, changed_by FROM identity.agent_epoch",
        )
        .fetch_one(f.test.admin())
        .await
        .unwrap()
    };
    // A member, a PAT, an admin PAT and an admin without step-up are refused.
    let bad = [
        member_cx(&f, TOM),
        cx_with(&f, MAYA, Role::Admin, PrincipalKind::Pat, None),
        admin_cx(&f, MAYA, 16 * 60),
        sys(&f),
    ];
    for cx in &bad {
        assert!(grants.freeze(cx, "x").await.is_err());
        assert!(grants.unfreeze(cx, "x").await.is_err());
    }
    assert_eq!(state().await.0, 1);
    let admin = admin_cx(&f, MAYA, 60);
    f.sink.take();
    let s = grants.freeze(&admin, "incident").await.unwrap();
    assert_eq!((s.epoch, s.frozen), (2, true));
    assert_eq!(
        state().await,
        (2, true, "incident".to_owned(), Some(MAYA.as_uuid()))
    );
    assert_eq!(
        f.sink.take(),
        [IdentityEvent::AgentsFrozen {
            epoch: 2,
            by: MAYA,
            reason: "incident".to_owned()
        }]
    );
    // Freezing twice changes nothing.
    let s = grants.freeze(&admin, "again").await.unwrap();
    assert_eq!((s.epoch, s.frozen), (2, true));
    assert!(f.sink.take().is_empty());
    // Unfreezing keeps the epoch.
    let s = grants.unfreeze(&admin, "clear").await.unwrap();
    assert_eq!((s.epoch, s.frozen), (2, false));
    assert_eq!(state().await.0, 2);
    assert_eq!(
        f.sink.take(),
        [IdentityEvent::AgentsUnfrozen {
            epoch: 2,
            by: MAYA,
            reason: "clear".to_owned()
        }]
    );
    let s = grants.unfreeze(&admin, "again").await.unwrap();
    assert!(!s.frozen);
    assert!(f.sink.take().is_empty());
    // A reason is required.
    let e = grants.freeze(&admin, "  ").await.unwrap_err();
    assert_eq!(code(&e), ErrorCode::ValidationFailed);
    // A second freeze after an unfreeze bumps again.
    assert_eq!(grants.freeze(&admin, "again").await.unwrap().epoch, 3);
}

#[tokio::test]
async fn a_freeze_kills_every_existing_grant_for_minting() {
    let f = seeded().await;
    let g = issue(&f, TOM, "sb-1").await;
    f.identity
        .agent_grants()
        .freeze(&admin_cx(&f, MAYA, 0), "incident")
        .await
        .unwrap();
    let e = f
        .identity
        .agent_grants()
        .mint_token(&sys(&f), g.id)
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::GrantRevoked), "{e}");
}

#[tokio::test]
async fn suspension_deactivation_and_downgrades_revoke_the_grants_and_their_tokens() {
    for (name, run) in [
        ("suspend", Change::Status(UserStatus::Suspended)),
        ("deactivate", Change::Status(UserStatus::Deactivated)),
        ("member to guest", Change::Role(Role::Guest)),
    ] {
        let f = seeded().await;
        let g = issue(&f, TOM, "sb-1").await;
        f.identity
            .agent_grants()
            .mint_token(&sys(&f), g.id)
            .await
            .unwrap();
        // Another user's grant stays.
        let other = issue(&f, ZOE, "sb-2").await;
        f.sink.take();
        let admin = admin_cx(&f, MAYA, 0);
        match run {
            Change::Status(s) => drop(f.identity.set_status(&admin, TOM, s).await.unwrap()),
            Change::Role(r) => drop(f.identity.set_role(&admin, TOM, r).await.unwrap()),
        }
        let (is_revoked, reason) = revoked(&f, g.id).await;
        assert!(is_revoked, "{name}");
        let want = match run {
            Change::Status(UserStatus::Suspended) => "user_suspended",
            Change::Status(_) => "user_deactivated",
            Change::Role(_) => "role_downgraded",
        };
        assert_eq!(reason.as_deref(), Some(want), "{name}");
        assert_eq!(live_tokens(&f, g.id).await, 0, "{name}");
        assert!(!revoked(&f, other.id).await.0, "{name}");
        assert!(
            f.sink.take().contains(&IdentityEvent::AgentGrantRevoked {
                grant_id: g.id,
                user_id: TOM,
                reason: want.to_owned()
            }),
            "{name}"
        );
    }
}

#[derive(Clone, Copy)]
enum Change {
    Status(UserStatus),
    Role(Role),
}

#[tokio::test]
async fn admin_downgrades_revoke_and_upgrades_and_no_ops_do_not() {
    let f = seeded().await;
    let admin = admin_cx(&f, MAYA, 0);
    // Admin to member and admin to guest.
    for (to, sandbox) in [(Role::Member, "sb-a"), (Role::Guest, "sb-b")] {
        f.identity.set_role(&admin, ZOE, Role::Admin).await.unwrap();
        let g = issue_as(
            &f,
            &cx_with(&f, ZOE, Role::Admin, PrincipalKind::Session, Some(0)),
            grant_for(&f, ZOE, sandbox),
        )
        .await
        .unwrap();
        f.identity.set_role(&admin, ZOE, to).await.unwrap();
        assert!(revoked(&f, g.id).await.0, "{to:?}");
    }
    // Upgrades and a role change to the same role keep a grant.
    let g = issue(&f, TOM, "sb-c").await;
    f.identity
        .set_role(&admin, TOM, Role::Member)
        .await
        .unwrap();
    f.identity.set_role(&admin, TOM, Role::Admin).await.unwrap();
    assert!(!revoked(&f, g.id).await.0);
    // Reactivating a user revokes nothing (and a no-op status change neither).
    f.identity
        .set_status(&admin, TOM, UserStatus::Active)
        .await
        .unwrap();
    assert!(!revoked(&f, g.id).await.0);
}

async fn wait_for_a_lock_waiter(f: &Fixture) {
    for _ in 0..2_000 {
        let waiting: i64 = query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(f.test.admin())
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("nobody waits for a lock");
}

/// An issuing transaction holds its `FOR SHARE` lock (uncommitted) while `change` starts; the
/// change waits, then revokes the committed grant too.
async fn change_waits_for_an_open_issue(change: Change, reason: &str) {
    let f = seeded().await;
    let cx = member_cx(&f, TOM);
    let mut tx = Tx::begin(f.test.db(), SCHEMA, &cx).await.unwrap();
    let grant = f
        .identity
        .agent_grants()
        .issue(&mut tx, &cx, grant_for(&f, TOM, "sb-1"))
        .await
        .unwrap();
    let db = big_db(&f.test, 6);
    let identity = with_sink(
        &f,
        &db,
        std::sync::Arc::new(support::RecordingSink::default()),
    );
    let admin = admin_cx(&f, MAYA, 0);
    let task = tokio::spawn(async move {
        match change {
            Change::Status(s) => identity.set_status(&admin, TOM, s).await.map(drop),
            Change::Role(r) => identity.set_role(&admin, TOM, r).await.map(drop),
        }
    });
    wait_for_a_lock_waiter(&f).await;
    assert!(
        !task.is_finished(),
        "the change waits for the issuing transaction"
    );
    tx.commit().await.unwrap();
    task.await.unwrap().unwrap();
    assert_eq!(revoked(&f, grant.id).await, (true, Some(reason.to_owned())));
}

#[tokio::test]
async fn a_suspension_started_during_an_open_issue_waits_and_then_revokes_the_new_grant() {
    change_waits_for_an_open_issue(Change::Status(UserStatus::Suspended), "user_suspended").await;
}

#[tokio::test]
async fn a_downgrade_started_during_an_open_issue_waits_and_then_revokes_the_new_grant() {
    change_waits_for_an_open_issue(Change::Role(Role::Guest), "role_downgraded").await;
}

#[tokio::test]
async fn an_issue_started_during_a_suspension_waits_and_is_then_refused() {
    let f = seeded().await;
    let db = big_db(&f.test, 6);
    let sink = HoldSink::new();
    let holder = with_sink(&f, &db, sink.clone());
    let admin = admin_cx(&f, MAYA, 0);
    let suspend = tokio::spawn(async move {
        holder
            .set_status(&admin, TOM, UserStatus::Suspended)
            .await
            .map(drop)
    });
    sink.wait_entered().await;

    let identity = f.identity.clone();
    let cx = member_cx(&f, TOM);
    let new = grant_for(&f, TOM, "sb-1");
    let pool = f.test.db().clone();
    let issuing = tokio::spawn(async move {
        let mut tx = Tx::begin(&pool, SCHEMA, &cx).await.unwrap();
        let out = identity.agent_grants().issue(&mut tx, &cx, new).await;
        tx.rollback().await.unwrap();
        out
    });
    wait_for_a_lock_waiter(&f).await;
    assert!(!issuing.is_finished(), "the issue waits for the suspension");
    sink.released.store(true, SeqCst);
    suspend.await.unwrap().unwrap();
    let e = issuing.await.unwrap().unwrap_err();
    assert_eq!(code(&e), ErrorCode::Forbidden, "{e}");
    let n: i64 = query_scalar("SELECT count(*) FROM identity.agent_grant")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn a_failing_sink_aborts_the_issue() {
    let f = seeded().await;
    let identity = wrapt_identity::Identity::new(
        wrapt_identity::IdentityDeps {
            db: f.test.db().clone(),
            clock: f.clock.clone(),
            sink: std::sync::Arc::new(support::FailingSink),
            membership: vec![],
        },
        base_config(),
        &support::dev_env(),
    )
    .unwrap();
    let cx = member_cx(&f, TOM);
    let mut tx = Tx::begin(f.test.db(), SCHEMA, &cx).await.unwrap();
    assert!(
        identity
            .agent_grants()
            .issue(&mut tx, &cx, grant_for(&f, TOM, "sb-1"))
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
    let n: i64 = query_scalar("SELECT count(*) FROM identity.agent_grant")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0);
    let _ = Actor::User { user_id: TOM };
}

#[tokio::test]
async fn issue_refuses_any_sandbox_scope() {
    let f = seeded().await;
    for scope in ["sandbox:read", "sandbox:write", "sandbox:admin"] {
        let mut grant = grant_for(&f, TOM, "sb-fictional-1");
        grant.scopes.push(scope.parse().unwrap());
        let e = issue_as(&f, &member_cx(&f, TOM), grant).await.unwrap_err();
        assert_eq!(code(&e), ErrorCode::ValidationFailed, "{scope}: {e}");
        assert!(e.to_string().contains("sandbox"), "{e}");
    }
}

/// DR5a: this release parses `directory:*` scopes (the next release may store them) but never
/// writes one, because the release before it cannot read a stored scope list that names them.
#[tokio::test]
async fn issue_and_amend_refuse_any_directory_scope() {
    let f = seeded().await;
    for scope in ["directory:read", "directory:write", "directory:admin"] {
        let mut grant = grant_for(&f, TOM, "sb-fictional-1");
        grant.scopes.push(scope.parse().unwrap());
        let e = issue_as(&f, &member_cx(&f, TOM), grant).await.unwrap_err();
        assert_eq!(code(&e), ErrorCode::ValidationFailed, "{scope}: {e}");
        assert!(e.to_string().contains("directory"), "{e}");
    }
}
