//! `AgentGrants::amend` (AG6a G2, ADR-0009 "As built (AG6a)"): a live grant keeps its id while its
//! scopes, toolsets, classes, policies and expiry change, and the next resolution sees them.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;

use serde_json::json;
use sqlx::query_scalar;
use support::{
    Fixture, HoldSink, MAYA, TOM, ZOE, admin_cx, advance, big_db, cx_with, fixture, member_cx,
    seeds, with_sink,
};
use uuid::Uuid;
use wrapt_core::auth::{Authorization, Credentials};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{DataClass, LimitedEntity, PrincipalKind, ResourceLimit, Role, Scope};
use wrapt_core::time::Timestamp;
use wrapt_core::{Clock, Ctx, ErrorCode, HasErrorCode};
use wrapt_db::Tx;
use wrapt_identity::{
    AgentAmendment, AgentGrant, AgentToken, Authentication, Binding, GrantTarget, IdentityError,
    IdentityEvent, Listener, NewAgentGrant, SCHEMA, SeedUser,
};
use wrapt_testkit::system_ctx;

const GUS: UserId = UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0004));
const HOUR: i64 = 3_600;
const DAY: i64 = 86_400;
const SANDBOX: &str = "th-1";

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
    f.identity
        .grant_data_class(
            &admin_cx(&f, MAYA, 0),
            GrantTarget::User(TOM),
            DataClass::Revenue,
            "r",
            None,
        )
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

fn new_grant(f: &Fixture, user: UserId, sandbox: &str) -> NewAgentGrant {
    NewAgentGrant {
        tools: None,
        on_behalf_of: user,
        subject: "TH-1".parse().unwrap(),
        scopes: vec!["tasks:read".parse().unwrap()],
        data_classes: vec![DataClass::Revenue],
        resource_limit: Some(ResourceLimit::new([LimitedEntity {
            module: "threads".to_owned(),
            id: Uuid::from_u128(7),
            reference: "TH-1".parse().unwrap(),
        }])),
        toolsets: vec!["core".to_owned(), "tasks".to_owned()],
        policies: json!({"*": {"mode": "deny"}}),
        binding: Binding::Sandbox,
        sandbox_id: Some(sandbox.to_owned()),
        expires_at: at(f, 2 * HOUR),
        project_id: None,
    }
}

fn amendment(f: &Fixture) -> AgentAmendment {
    AgentAmendment {
        scopes: vec![
            "tasks:read".parse().unwrap(),
            "notes:write".parse().unwrap(),
        ],
        data_classes: vec![],
        toolsets: vec![
            "core".to_owned(),
            "notes".to_owned(),
            "notes-write".to_owned(),
        ],
        policies: json!({"notes:write": {"mode": "direct"}, "*": {"mode": "review"}}),
        expires_at: at(f, 5 * HOUR),
    }
}

async fn issue(f: &Fixture, user: UserId, sandbox: &str) -> AgentGrant {
    let cx = member_cx(f, user);
    let mut tx = Tx::begin(f.test.db(), SCHEMA, &cx).await.unwrap();
    let g = f
        .identity
        .agent_grants()
        .issue(&mut tx, &cx, new_grant(f, user, sandbox))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    g
}

fn sys(f: &Fixture) -> Ctx {
    system_ctx(f.clock.clone())
}

fn code(e: &IdentityError) -> ErrorCode {
    e.error_code()
}

async fn token(f: &Fixture, id: GrantId) -> AgentToken {
    f.identity
        .agent_grants()
        .mint_token(&sys(f), id)
        .await
        .unwrap()
}

async fn resolve(f: &Fixture, token: &str) -> Result<Authentication, IdentityError> {
    f.identity
        .resolve(&Credentials {
            listener: Listener::Sandbox,
            session: None,
            authorization: Some(Authorization::Bearer(token.to_owned())),
            client_ip: None,
            sandbox: Some(SANDBOX.to_owned()),
        })
        .await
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

#[tokio::test]
async fn amend_changes_a_live_grant_keeps_its_id_and_the_next_resolution_sees_it() {
    let f = seeded().await;
    let g = issue(&f, TOM, SANDBOX).await;
    let t = token(&f, g.id).await;

    // Warm the credential cache with the old principal.
    let Authentication::Agent {
        principal: before, ..
    } = resolve(&f, &t.token).await.unwrap()
    else {
        panic!("expected an agent");
    };
    assert!(before.data_classes.iter().any(|c| c == DataClass::Revenue));
    assert!(before.agent.as_ref().unwrap().toolsets.contains("tasks"));

    let amended = f
        .identity
        .agent_grants()
        .amend(&member_cx(&f, TOM), g.id, amendment(&f))
        .await
        .unwrap();
    assert_eq!(amended.id, g.id);
    assert_eq!(amended.scopes, amendment(&f).scopes);
    assert_eq!(amended.toolsets, amendment(&f).toolsets);
    assert!(amended.data_classes.is_empty());
    assert_eq!(amended.expires_at, at(&f, 5 * HOUR));
    // What amend does not take stays.
    assert_eq!(amended.subject, g.subject);
    assert_eq!(amended.sandbox_id, g.sandbox_id);
    assert_eq!(amended.resource_limit, g.resource_limit);
    assert_eq!(amended.epoch, g.epoch);
    assert_eq!(amended.created_at, g.created_at);
    assert_eq!(
        f.identity
            .agent_grants()
            .get(&member_cx(&f, TOM), g.id)
            .await
            .unwrap(),
        amended
    );

    // The same token, the next call: the new principal (the cache was evicted).
    let Authentication::Agent {
        principal: after, ..
    } = resolve(&f, &t.token).await.unwrap()
    else {
        panic!("expected an agent");
    };
    let agent = after.agent.as_ref().unwrap();
    assert!(!after.data_classes.iter().any(|c| c == DataClass::Revenue));
    assert!(agent.toolsets.contains("notes-write"));
    assert!(!agent.toolsets.contains("tasks"));
    assert_eq!(agent.expires_at, at(&f, 5 * HOUR));
    let notes_write: Scope = "notes:write".parse().unwrap();
    assert!(
        after
            .scopes
            .as_ref()
            .unwrap()
            .iter()
            .any(|s| *s == notes_write)
    );

    // A token minted afterwards is capped by the new expiry, not the old one.
    advance(&f, 3 * HOUR);
    let again = token(&f, g.id).await;
    assert_eq!(
        again.expires_at,
        at(&f, 30 * 60),
        "30 minutes, well inside the new expiry"
    );
}

#[tokio::test]
async fn amend_emits_grant_changed_amended_with_the_owner() {
    let f = seeded().await;
    let g = issue(&f, TOM, SANDBOX).await;
    f.sink.take();
    f.identity
        .agent_grants()
        .amend(&sys(&f), g.id, amendment(&f))
        .await
        .unwrap();
    let events = f.sink.take();
    assert_eq!(
        events,
        vec![IdentityEvent::AgentGrantAmended {
            grant_id: g.id,
            user_id: TOM,
            expires_at: at(&f, 5 * HOUR),
        }]
    );
}

#[tokio::test]
async fn the_owner_and_the_system_may_amend_and_nobody_else() {
    let f = seeded().await;
    let g = issue(&f, TOM, SANDBOX).await;
    let grants = f.identity.agent_grants();
    // Another member, an admin who is not the owner, and the owner's agent: not found.
    for cx in [
        member_cx(&f, ZOE),
        admin_cx(&f, MAYA, 0),
        cx_with(&f, TOM, Role::Member, PrincipalKind::Agent, None),
    ] {
        let e = grants.amend(&cx, g.id, amendment(&f)).await.unwrap_err();
        assert_eq!(code(&e), ErrorCode::NotFound, "{e}");
    }
    // A personal access token of the owner works, as does the system.
    let pat = cx_with(&f, TOM, Role::Member, PrincipalKind::Pat, None);
    grants.amend(&pat, g.id, amendment(&f)).await.unwrap();
    grants.amend(&sys(&f), g.id, amendment(&f)).await.unwrap();
    let e = grants
        .amend(&member_cx(&f, TOM), GrantId::new(), amendment(&f))
        .await
        .unwrap_err();
    assert_eq!(code(&e), ErrorCode::NotFound);
}

#[tokio::test]
async fn amend_refuses_revoked_expired_stale_and_frozen_grants() {
    let f = seeded().await;
    let grants = f.identity.agent_grants();

    let revoked = issue(&f, TOM, "th-r").await;
    grants
        .revoke(&member_cx(&f, TOM), revoked.id, "thread_finished")
        .await
        .unwrap();
    let e = grants
        .amend(&member_cx(&f, TOM), revoked.id, amendment(&f))
        .await
        .unwrap_err();
    assert_eq!(code(&e), ErrorCode::Conflict, "{e}");
    assert!(matches!(e, IdentityError::GrantRevoked), "{e}");

    let expiring = issue(&f, TOM, "th-e").await;
    advance(&f, 2 * HOUR);
    let mut a = amendment(&f);
    a.expires_at = at(&f, HOUR);
    let e = grants
        .amend(&member_cx(&f, TOM), expiring.id, a)
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::GrantRevoked), "{e}");

    // Frozen: refused with a conflict; after the unfreeze the old grant is of an old epoch.
    let live = issue(&f, TOM, "th-f").await;
    let admin = admin_cx(&f, MAYA, 0);
    grants.freeze(&admin, "incident").await.unwrap();
    let e = grants
        .amend(&member_cx(&f, TOM), live.id, amendment(&f))
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::Conflict(_)), "{e}");
    grants.unfreeze(&admin, "all clear").await.unwrap();
    let e = grants
        .amend(&member_cx(&f, TOM), live.id, amendment(&f))
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::GrantRevoked), "{e}");
}

#[tokio::test]
async fn amend_refuses_what_issue_refuses() {
    let f = seeded().await;
    let g = issue(&f, TOM, SANDBOX).await;
    let grants = f.identity.agent_grants();
    let cx = member_cx(&f, TOM);
    let bad: Vec<(&str, AgentAmendment, ErrorCode)> = vec![
        (
            "secrets",
            AgentAmendment {
                data_classes: vec![DataClass::Secrets],
                ..amendment(&f)
            },
            ErrorCode::Forbidden,
        ),
        (
            "sandbox scope",
            AgentAmendment {
                scopes: vec!["sandbox:admin".parse().unwrap()],
                ..amendment(&f)
            },
            ErrorCode::ValidationFailed,
        ),
        (
            "dc scope",
            AgentAmendment {
                scopes: vec!["dc:revenue".parse().unwrap()],
                ..amendment(&f)
            },
            ErrorCode::ValidationFailed,
        ),
        (
            "toolset",
            AgentAmendment {
                toolsets: vec!["nonsense".to_owned()],
                ..amendment(&f)
            },
            ErrorCode::ValidationFailed,
        ),
        (
            "policies",
            AgentAmendment {
                policies: json!({"tasks:write": {"mode": "bogus"}}),
                ..amendment(&f)
            },
            ErrorCode::ValidationFailed,
        ),
        (
            "past expiry",
            AgentAmendment {
                expires_at: at(&f, -1),
                ..amendment(&f)
            },
            ErrorCode::ValidationFailed,
        ),
        (
            "longer than created + 7 days",
            AgentAmendment {
                expires_at: at(&f, 7 * DAY + 1),
                ..amendment(&f)
            },
            ErrorCode::ValidationFailed,
        ),
    ];
    for (name, a, expected) in bad {
        let e = grants.amend(&cx, g.id, a).await.unwrap_err();
        assert_eq!(code(&e), expected, "{name}: {e}");
    }
    // Exactly created + 7 days is allowed (and the cap counts from the creation, not from now).
    advance(&f, HOUR);
    let limit = at(&f, 7 * DAY - HOUR);
    let mut a = amendment(&f);
    a.expires_at = limit;
    grants.amend(&cx, g.id, a).await.unwrap();
    let mut a = amendment(&f);
    a.expires_at = at(&f, 7 * DAY - HOUR + 1);
    assert!(grants.amend(&cx, g.id, a).await.is_err());
    // Nothing from the refusals stuck.
    let stored = grants.get(&cx, g.id).await.unwrap();
    assert_eq!(stored.expires_at, limit);
}

#[tokio::test]
async fn amend_refuses_a_guest_and_an_inactive_owner() {
    let f = seeded().await;
    let g = issue(&f, TOM, SANDBOX).await;
    let grants = f.identity.agent_grants();
    // Downgrading to guest revokes the grant already; a grant row of a guest (inserted directly,
    // as an older database could hold) is refused too.
    let sql = |q: &'static str, id: Uuid| {
        let pool = f.test.admin().clone();
        async move {
            sqlx::query(q).bind(id).execute(&pool).await.unwrap();
        }
    };
    sql(
        "UPDATE identity.\"user\" SET role = 'guest' WHERE id = $1",
        TOM.as_uuid(),
    )
    .await;
    let e = grants
        .amend(&sys(&f), g.id, amendment(&f))
        .await
        .unwrap_err();
    assert_eq!(code(&e), ErrorCode::Forbidden, "{e}");
    sql(
        "UPDATE identity.\"user\" SET role = 'member', status = 'suspended' WHERE id = $1",
        TOM.as_uuid(),
    )
    .await;
    let e = grants
        .amend(&sys(&f), g.id, amendment(&f))
        .await
        .unwrap_err();
    assert_eq!(code(&e), ErrorCode::Forbidden, "{e}");
}

#[tokio::test]
async fn a_revoke_that_starts_during_an_amend_wins() {
    let f = seeded().await;
    let g = issue(&f, TOM, SANDBOX).await;
    let t = token(&f, g.id).await;
    let db = big_db(&f.test, 6);
    let sink = HoldSink::new();
    let holder = with_sink(&f, &db, sink.clone());
    let cx = member_cx(&f, TOM);
    let a = amendment(&f);
    let id = g.id;
    let amending = {
        let cx = cx.clone();
        tokio::spawn(async move { holder.agent_grants().amend(&cx, id, a).await.map(drop) })
    };
    sink.wait_entered().await;

    let identity = f.identity.clone();
    let rcx = cx.clone();
    let revoking = tokio::spawn(async move {
        identity
            .agent_grants()
            .revoke(&rcx, id, "thread_finished")
            .await
    });
    wait_for_a_lock_waiter(&f).await;
    assert!(!revoking.is_finished(), "the revoke waits for the amend");
    sink.released.store(true, SeqCst);
    amending.await.unwrap().unwrap();
    revoking.await.unwrap().unwrap();

    // No resurrection: the grant ends revoked and the token is dead.
    let stored = f.identity.agent_grants().get(&cx, id).await.unwrap();
    assert!(stored.revoked_at.is_some());
    assert!(matches!(
        resolve(&f, &t.token).await,
        Err(IdentityError::Unauthenticated)
    ));
}

#[tokio::test]
async fn an_amend_that_starts_during_a_revoke_is_refused() {
    let f = seeded().await;
    let g = issue(&f, TOM, SANDBOX).await;
    let db = big_db(&f.test, 6);
    let sink = HoldSink::new();
    let holder = with_sink(&f, &db, sink.clone());
    let cx = member_cx(&f, TOM);
    let id = g.id;
    let revoking = {
        let cx = cx.clone();
        tokio::spawn(async move {
            holder
                .agent_grants()
                .revoke(&cx, id, "thread_finished")
                .await
        })
    };
    sink.wait_entered().await;

    let identity = f.identity.clone();
    let a = amendment(&f);
    let acx = cx.clone();
    let amending = tokio::spawn(async move { identity.agent_grants().amend(&acx, id, a).await });
    wait_for_a_lock_waiter(&f).await;
    assert!(!amending.is_finished(), "the amend waits for the revoke");
    sink.released.store(true, SeqCst);
    revoking.await.unwrap().unwrap();
    let e = amending.await.unwrap().unwrap_err();
    assert!(matches!(e, IdentityError::GrantRevoked), "{e}");
    let stored = f.identity.agent_grants().get(&cx, id).await.unwrap();
    assert!(stored.revoked_at.is_some());
    assert_eq!(stored.scopes, g.scopes, "the refused amend changed nothing");
}

#[tokio::test]
async fn renew_expiry_changes_only_the_expiry() {
    let f = seeded().await;
    let g = issue(&f, TOM, SANDBOX).await;
    // Permissions change first (what a source toggle does) ...
    let amended = f
        .identity
        .agent_grants()
        .amend(&member_cx(&f, TOM), g.id, amendment(&f))
        .await
        .unwrap();
    // ... then a renewal that knows nothing of them moves only the expiry.
    let renewed = f
        .identity
        .agent_grants()
        .renew_expiry(&sys(&f), g.id, at(&f, 6 * HOUR))
        .await
        .unwrap();
    assert_eq!(renewed.id, g.id);
    assert_eq!(renewed.expires_at, at(&f, 6 * HOUR));
    assert_eq!(renewed.scopes, amended.scopes);
    assert_eq!(renewed.toolsets, amended.toolsets);
    assert_eq!(renewed.data_classes, amended.data_classes);
    assert_eq!(renewed.policies, amended.policies);
    // The same expiry rules as amend: at most 7 days after creation.
    let e = f
        .identity
        .agent_grants()
        .renew_expiry(&sys(&f), g.id, at(&f, 8 * 24 * HOUR))
        .await
        .unwrap_err();
    assert_eq!(code(&e), ErrorCode::ValidationFailed);
}

#[tokio::test]
async fn issue_accepts_legacy_and_registered_plugin_toolsets_and_refuses_unknown_ones() {
    let f = seeded().await;
    let cx = member_cx(&f, TOM);
    let grants = f.identity.agent_grants();
    let all: Vec<String> = wrapt_core::agent::TOOLSET_IDS
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let try_issue = |toolsets: Vec<String>, sandbox: &'static str| {
        let g = NewAgentGrant {
            toolsets,
            ..new_grant(&f, TOM, sandbox)
        };
        let (cx, grants) = (&cx, &grants);
        let db = f.test.db();
        async move {
            let mut tx = Tx::begin(db, SCHEMA, cx).await.unwrap();
            let r = grants.issue(&mut tx, cx, g).await;
            if r.is_ok() {
                tx.commit().await.unwrap();
            }
            r
        }
    };
    assert!(try_issue(all.clone(), "th-a").await.is_ok());
    // Unregistered plugin id: refused, as an unknown id always was.
    let mut with_plugin = all.clone();
    with_plugin.push("idn-demo.read".to_owned());
    let e = try_issue(with_plugin.clone(), "th-b").await.unwrap_err();
    assert_eq!(code(&e), ErrorCode::ValidationFailed, "{e}");
    wrapt_core::agent::register_plugin_toolset("idn-demo.read").unwrap();
    let g = try_issue(with_plugin, "th-c").await.unwrap();
    assert!(g.toolsets.contains(&"idn-demo.read".to_owned()));
    for bad in ["nope", "Tasks", "idn-demo.", ".x", "idn-demo.read.extra"] {
        let e = try_issue(vec![bad.to_owned()], "th-d").await.unwrap_err();
        assert_eq!(code(&e), ErrorCode::ValidationFailed, "{bad}: {e}");
    }
}
