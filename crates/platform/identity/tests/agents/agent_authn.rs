//! Resolution of `hrn_agt_` tokens (ADR-0012 plan D6). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::{
    Fixture, MAYA, TOM, admin_cx, advance, another, base_config, cookie_pair, fixture, member_cx,
    seeds, sign_in,
};
use uuid::Uuid;
use wrapt_core::actor::{Actor, AgentKind};
use wrapt_core::auth::{AuthError, Authenticated, Authenticator, Authorization, Credentials};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    DataClass, LimitedEntity, PolicyKey, PolicyMode, PrincipalKind, ResourceLimit, Role,
};
use wrapt_core::time::Timestamp;
use wrapt_core::{Clock, Ctx};
use wrapt_db::Tx;
use wrapt_identity::{
    AgentToken, Authentication, Binding, GrantTarget, Identity, IdentityError, Listener,
    NewAgentGrant, SCHEMA, UserStatus, generate_agent_token, generate_pat,
};
use wrapt_testkit::system_ctx;

const HOUR: i64 = 3_600;
const SANDBOX: &str = "sb-fictional-1";

async fn seeded() -> Fixture {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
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
        scopes: vec![
            "tasks:read".parse().unwrap(),
            "notes:write".parse().unwrap(),
        ],
        data_classes: vec![DataClass::Revenue, DataClass::CrmPii],
        resource_limit: Some(ResourceLimit::new([LimitedEntity {
            module: "threads".to_owned(),
            id: Uuid::from_u128(7),
            reference: "TH-1".parse().unwrap(),
        }])),
        toolsets: vec!["core".to_owned(), "tasks".to_owned()],
        policies: json!({"notes:write": {"mode": "direct_above", "min_confidence": 0.8},
                         "*": {"mode": "deny"}}),
        binding: Binding::Sandbox,
        sandbox_id: Some(sandbox.to_owned()),
        expires_at: at(f, 2 * HOUR),
        project_id: None,
    }
}

async fn grant_with(
    f: &Fixture,
    identity: &Identity,
    grant: NewAgentGrant,
) -> (GrantId, AgentToken) {
    let cx = member_cx(f, grant.on_behalf_of);
    let mut tx = Tx::begin(f.test.db(), SCHEMA, &cx).await.unwrap();
    let g = identity
        .agent_grants()
        .issue(&mut tx, &cx, grant)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let t = identity
        .agent_grants()
        .mint_token(&system_ctx(f.clock.clone()), g.id)
        .await
        .unwrap();
    (g.id, t)
}

async fn grant(f: &Fixture, sandbox: &str) -> (GrantId, AgentToken) {
    grant_with(f, &f.identity, new_grant(f, TOM, sandbox)).await
}

fn creds(listener: Listener, sandbox: Option<&str>, token: Option<&str>) -> Credentials {
    Credentials {
        listener,
        session: None,
        authorization: token.map(|t| Authorization::Bearer(t.to_owned())),
        client_ip: None,
        sandbox: sandbox.map(str::to_owned),
    }
}

fn sandbox_creds(token: &str) -> Credentials {
    creds(Listener::Sandbox, Some(SANDBOX), Some(token))
}

async fn resolve(identity: &Identity, c: &Credentials) -> Result<Authentication, IdentityError> {
    identity.resolve(c).await
}

async fn ok(identity: &Identity, token: &str) -> Authentication {
    resolve(identity, &sandbox_creds(token)).await.unwrap()
}

#[allow(clippy::needless_pass_by_value)]
fn unauthenticated(r: Result<Authentication, IdentityError>) {
    assert!(
        matches!(r, Err(IdentityError::Unauthenticated)),
        "expected unauthenticated, got {r:?}"
    );
}

async fn sql(f: &Fixture, statement: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(statement.to_owned()))
        .execute(f.test.admin())
        .await
        .unwrap();
}

fn admin(f: &Fixture) -> Ctx {
    admin_cx(f, MAYA, 60)
}

#[tokio::test]
async fn a_live_token_on_the_sandbox_listener_is_an_agent_principal() {
    let f = seeded().await;
    let (grant_id, token) = grant(&f, SANDBOX).await;
    let auth = ok(&f.identity, &token.token).await;
    let Authentication::Agent {
        principal,
        grant_id: gid,
        token_id,
        epoch,
    } = &auth
    else {
        panic!("expected an agent, got {auth:?}")
    };
    assert_eq!((*gid, *token_id, *epoch), (grant_id, token.token_id, 1));
    assert_eq!(
        (principal.kind, principal.role, principal.user_id),
        (PrincipalKind::Agent, Role::Member, TOM)
    );
    // Scopes: the grant's plus one dc: scope per grant class; classes: the user's within the
    // grant's (TOM holds revenue only).
    let mut scopes: Vec<String> = principal
        .scopes
        .as_ref()
        .unwrap()
        .iter()
        .map(ToString::to_string)
        .collect();
    scopes.sort();
    assert_eq!(
        scopes,
        ["dc:crm.pii", "dc:revenue", "notes:write", "tasks:read"]
    );
    assert_eq!(
        principal.data_classes.iter().collect::<Vec<_>>(),
        [DataClass::Revenue]
    );
    let scope = principal.agent.as_ref().unwrap();
    assert_eq!(scope.grant_id, grant_id);
    assert_eq!(scope.subject.to_string(), "TH-1");
    assert_eq!(scope.expires_at, at(&f, 2 * HOUR));
    assert_eq!(scope.sandbox.as_deref(), Some(SANDBOX));
    assert_eq!(
        scope
            .toolsets
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["core", "tasks"]
    );
    assert_eq!(
        scope.policies.get(&"notes:write".parse().unwrap()),
        PolicyMode::DirectAbove {
            min_confidence: wrapt_core::principal::Confidence::from_thousandths(800).unwrap()
        }
    );
    assert_eq!(scope.policies.iter().next().unwrap().0, &PolicyKey::Any);
    assert!(scope.resource_limit.as_ref().unwrap().limits("threads"));
    // The actor is the agent.
    match auth.actor().unwrap() {
        Actor::Agent { user_id, agent } => {
            assert_eq!(user_id, TOM);
            assert_eq!((agent.kind, agent.grant_id), (AgentKind::Thread, grant_id));
            assert_eq!(agent.reference.to_string(), "TH-1");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(auth.credential_id(), Some(grant_id.as_uuid()));
    assert_eq!(auth.subject(), Some(TOM.as_uuid()));
    assert!(auth.csrf_token().is_none());
}

#[tokio::test]
async fn a_class_the_user_lost_since_issue_is_gone_and_secrets_never_appear() {
    let f = seeded().await;
    let (grant_id, token) = grant(&f, SANDBOX).await;
    // Tamper: the stored grant lists secrets, and the user holds it.
    sql(
        &f,
        &format!(
            "UPDATE identity.agent_grant SET data_classes = '{{revenue,secrets}}' WHERE id = '{grant_id}'"
        ),
    )
    .await;
    f.identity
        .grant_data_class(
            &admin_cx(&f, MAYA, 0),
            GrantTarget::User(TOM),
            DataClass::Secrets,
            "s",
            None,
        )
        .await
        .unwrap();
    let Authentication::Agent { principal, .. } = ok(&f.identity, &token.token).await else {
        panic!()
    };
    assert_eq!(
        principal.data_classes.iter().collect::<Vec<_>>(),
        [DataClass::Revenue]
    );
    assert!(
        !principal
            .scopes
            .as_ref()
            .unwrap()
            .iter()
            .any(|s| s.to_string() == "dc:secrets")
    );
    // The user's revenue grant is revoked: the class is gone at the next resolution.
    let revenue: Uuid = sqlx::query_scalar(
        "SELECT id FROM identity.\"grant\" WHERE data_class = 'revenue' AND revoked_at IS NULL",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    f.identity.revoke_grant(&admin(&f), revenue).await.unwrap();
    let Authentication::Agent { principal, .. } = ok(&f.identity, &token.token).await else {
        panic!()
    };
    assert!(principal.data_classes.is_empty());
}

#[tokio::test]
async fn the_authenticator_maps_an_agent_to_the_grant_id_and_a_fingerprint_of_what_it_may_do() {
    let f = seeded().await;
    let (grant_id, token) = grant(&f, SANDBOX).await;
    let a: Authenticated = Authenticator::authenticate(&f.identity, &sandbox_creds(&token.token))
        .await
        .unwrap();
    assert_eq!(a.credential_id, grant_id.as_uuid());
    assert_eq!(a.principal.kind, PrincipalKind::Agent);
    assert!(a.csrf_token.is_none());
    match a.actor() {
        Actor::Agent { agent, .. } => assert_eq!(agent.grant_id, grant_id),
        other => panic!("{other:?}"),
    }
    // The same grant gives the same fingerprint.
    let again = Authenticator::authenticate(&f.identity, &sandbox_creds(&token.token))
        .await
        .unwrap();
    assert_eq!(a.access_fingerprint, again.access_fingerprint);

    // Another grant of the same shape differs by its id; with the same id-independent parts
    // changed one by one, each change moves the fingerprint.
    let mut seen = vec![a.access_fingerprint.clone()];
    type Edit = Box<dyn Fn(&mut NewAgentGrant)>;
    let variants: Vec<(&str, Edit)> = vec![
        ("same", Box::new(|_| {})),
        (
            "policies",
            Box::new(|g| g.policies = json!({"*": {"mode": "review"}})),
        ),
        (
            "toolsets",
            Box::new(|g| g.toolsets = vec!["core".to_owned()]),
        ),
        ("limit", Box::new(|g| g.resource_limit = None)),
    ];
    for (i, (name, edit)) in variants.into_iter().enumerate() {
        let mut g = new_grant(&f, TOM, &format!("sb-v{i}"));
        edit(&mut g);
        let (_, t) = grant_with(&f, &f.identity, g).await;
        let c = creds(Listener::Sandbox, Some(&format!("sb-v{i}")), Some(&t.token));
        let fp = Authenticator::authenticate(&f.identity, &c)
            .await
            .unwrap()
            .access_fingerprint;
        assert!(!seen.contains(&fp), "{name} must differ");
        seen.push(fp);
    }
    // The epoch moves it too: freeze, unfreeze, issue the same shape again.
    f.identity
        .agent_grants()
        .freeze(&admin(&f), "x")
        .await
        .unwrap();
    f.identity
        .agent_grants()
        .unfreeze(&admin(&f), "x")
        .await
        .unwrap();
    let (_, t) = grant_with(&f, &f.identity, new_grant(&f, TOM, "sb-e")).await;
    let fp = Authenticator::authenticate(
        &f.identity,
        &creds(Listener::Sandbox, Some("sb-e"), Some(&t.token)),
    )
    .await
    .unwrap()
    .access_fingerprint;
    assert!(!seen.contains(&fp), "epoch must differ");
}

#[tokio::test]
async fn the_binding_and_the_listener_decide() {
    let f = seeded().await;
    let (_, token) = grant(&f, SANDBOX).await;
    let t = token.token.as_str();
    // Wrong or missing sandbox header, and the public listener, with or without a header.
    unauthenticated(
        resolve(
            &f.identity,
            &creds(Listener::Sandbox, Some("sb-other"), Some(t)),
        )
        .await,
    );
    unauthenticated(resolve(&f.identity, &creds(Listener::Sandbox, None, Some(t))).await);
    unauthenticated(resolve(&f.identity, &creds(Listener::Public, None, Some(t))).await);
    unauthenticated(
        resolve(
            &f.identity,
            &creds(Listener::Public, Some(SANDBOX), Some(t)),
        )
        .await,
    );
    // The right one works, repeatedly (the second answer comes from the cache and is checked
    // against the binding again).
    ok(&f.identity, t).await;
    ok(&f.identity, t).await;
    unauthenticated(
        resolve(
            &f.identity,
            &creds(Listener::Sandbox, Some("sb-other"), Some(t)),
        )
        .await,
    );
    unauthenticated(resolve(&f.identity, &creds(Listener::Sandbox, None, Some(t))).await);
}

#[tokio::test]
async fn other_credentials_and_malformed_tokens_stay_unauthenticated_on_the_sandbox_listener() {
    let f = seeded().await;
    let _ = grant(&f, SANDBOX).await;
    // A PAT.
    let pat = f
        .identity
        .tokens()
        .create(
            &member_cx(&f, TOM),
            wrapt_identity::CreatePat {
                name: "t".to_owned(),
                scopes: None,
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token;
    unauthenticated(resolve(&f.identity, &sandbox_creds(&pat)).await);
    unauthenticated(resolve(&f.identity, &sandbox_creds(&generate_pat())).await);
    // A session cookie, alone and next to a valid agent token.
    let s = sign_in(&f, TOM).await;
    let cookie = cookie_pair(&s.set_cookie)
        .split_once('=')
        .unwrap()
        .1
        .to_owned();
    let mut c = creds(Listener::Sandbox, Some(SANDBOX), None);
    c.session = Some(cookie);
    unauthenticated(resolve(&f.identity, &c).await);
    // Well formed but unknown, malformed, another prefix, an unknown scheme.
    unauthenticated(resolve(&f.identity, &sandbox_creds(&generate_agent_token())).await);
    unauthenticated(resolve(&f.identity, &sandbox_creds("hrn_agt_short")).await);
    unauthenticated(resolve(&f.identity, &sandbox_creds("hrn_sat_xxxx")).await);
    let mut other = creds(Listener::Sandbox, Some(SANDBOX), None);
    other.authorization = Some(Authorization::Other);
    unauthenticated(resolve(&f.identity, &other).await);
    // Nothing at all is anonymous.
    assert!(matches!(
        resolve(&f.identity, &creds(Listener::Sandbox, Some(SANDBOX), None)).await,
        Ok(Authentication::Anonymous)
    ));
    // Through the adapter an agent token on the public listener is unauthenticated.
    assert_eq!(
        Authenticator::authenticate(
            &f.identity,
            &creds(Listener::Public, None, Some(&generate_agent_token()))
        )
        .await
        .unwrap_err(),
        AuthError::Unauthenticated
    );
}

#[tokio::test]
async fn revoked_expired_frozen_inactive_and_guest_are_refused() {
    // A revoked token row.
    let f = seeded().await;
    let (_, t) = grant(&f, SANDBOX).await;
    sql(
        &f,
        &format!(
            "UPDATE identity.agent_token SET revoked_at = now() WHERE id = '{}'",
            t.token_id
        ),
    )
    .await;
    unauthenticated(resolve(&f.identity, &sandbox_creds(&t.token)).await);

    // A revoked grant row (no local eviction involved: the first resolution reads it).
    let f = seeded().await;
    let (g, t) = grant(&f, SANDBOX).await;
    sql(
        &f,
        &format!("UPDATE identity.agent_grant SET revoked_at = now() WHERE id = '{g}'"),
    )
    .await;
    unauthenticated(resolve(&f.identity, &sandbox_creds(&t.token)).await);

    // An expired token (manual clock) after a live resolution: the cache entry expires with it.
    let f = seeded().await;
    let (_, t) = grant(&f, SANDBOX).await;
    ok(&f.identity, &t.token).await;
    advance(&f, 30 * 60);
    unauthenticated(resolve(&f.identity, &sandbox_creds(&t.token)).await);

    // An expired grant: mint at the end of its life, a short token, then the grant ends.
    let f = seeded().await;
    let (_, _) = grant(&f, "sb-x").await;
    advance(&f, 2 * HOUR - 60);
    let (g, _) = (
        sqlx::query_scalar::<_, Uuid>("SELECT id FROM identity.agent_grant")
            .fetch_one(f.test.admin())
            .await
            .unwrap(),
        (),
    );
    let t = f
        .identity
        .agent_grants()
        .mint_token(&system_ctx(f.clock.clone()), GrantId::from_uuid(g))
        .await
        .unwrap();
    assert_eq!(t.expires_at, at(&f, 60));
    let c = creds(Listener::Sandbox, Some("sb-x"), Some(&t.token));
    resolve(&f.identity, &c).await.unwrap();
    advance(&f, 60);
    unauthenticated(resolve(&f.identity, &c).await);

    // An expired grant with a token that outlives it cannot exist (capped), but a grant row
    // edited to expire earlier is honoured on the next read.
    let f = seeded().await;
    let (g, t) = grant(&f, SANDBOX).await;
    sql(&f, &format!("UPDATE identity.agent_grant SET expires_at = created_at + interval '1 second' WHERE id = '{g}'")).await;
    advance(&f, 2);
    unauthenticated(resolve(&f.identity, &sandbox_creds(&t.token)).await);

    // An inactive user (status edited directly, so no revocation helped).
    let f = seeded().await;
    let (_, t) = grant(&f, SANDBOX).await;
    sql(
        &f,
        &format!("UPDATE identity.\"user\" SET status = 'suspended' WHERE id = '{TOM}'"),
    )
    .await;
    unauthenticated(resolve(&f.identity, &sandbox_creds(&t.token)).await);

    // A guest (role edited directly).
    let f = seeded().await;
    let (_, t) = grant(&f, SANDBOX).await;
    sql(
        &f,
        &format!("UPDATE identity.\"user\" SET role = 'guest' WHERE id = '{TOM}'"),
    )
    .await;
    unauthenticated(resolve(&f.identity, &sandbox_creds(&t.token)).await);
}

#[tokio::test]
async fn a_revoke_or_a_freeze_in_this_process_takes_effect_on_the_next_request() {
    let f = seeded().await;
    let (g, t) = grant(&f, SANDBOX).await;
    ok(&f.identity, &t.token).await;
    f.identity
        .agent_grants()
        .revoke(&member_cx(&f, TOM), g, "done")
        .await
        .unwrap();
    unauthenticated(resolve(&f.identity, &sandbox_creds(&t.token)).await);

    let (_, t2) = grant(&f, "sb-2").await;
    let c2 = creds(Listener::Sandbox, Some("sb-2"), Some(&t2.token));
    resolve(&f.identity, &c2).await.unwrap();
    f.identity
        .agent_grants()
        .freeze(&admin(&f), "incident")
        .await
        .unwrap();
    unauthenticated(resolve(&f.identity, &c2).await);
    // Unfreezing does not resurrect it.
    f.identity
        .agent_grants()
        .unfreeze(&admin(&f), "ok")
        .await
        .unwrap();
    unauthenticated(resolve(&f.identity, &c2).await);
    // A grant issued after the unfreeze works.
    let (_, t3) = grant(&f, "sb-3").await;
    resolve(
        &f.identity,
        &creds(Listener::Sandbox, Some("sb-3"), Some(&t3.token)),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn suspending_the_user_stops_the_token_at_once() {
    let f = seeded().await;
    let (_, t) = grant(&f, SANDBOX).await;
    ok(&f.identity, &t.token).await;
    f.identity
        .set_status(&admin_cx(&f, MAYA, 0), TOM, UserStatus::Suspended)
        .await
        .unwrap();
    unauthenticated(resolve(&f.identity, &sandbox_creds(&t.token)).await);
}

#[tokio::test]
async fn two_instances_converge_within_five_seconds_on_a_freeze_and_thirty_on_a_revoke() {
    let f = seeded().await;
    let (second, _) = another(&f, base_config());
    let (_, t) = grant(&f, SANDBOX).await;
    let (g2, t2) = grant(&f, "sb-2").await;
    let c2 = creds(Listener::Sandbox, Some("sb-2"), Some(&t2.token));
    // Both warm their caches.
    for identity in [&f.identity, &second] {
        ok(identity, &t.token).await;
        resolve(identity, &c2).await.unwrap();
    }

    // A revoke through the first reaches the second within the cache's 30 seconds.
    f.identity
        .agent_grants()
        .revoke(&member_cx(&f, TOM), g2, "done")
        .await
        .unwrap();
    unauthenticated(resolve(&f.identity, &c2).await);
    advance(&f, 1);
    resolve(&second, &c2).await.unwrap();
    advance(&f, 28);
    resolve(&second, &c2).await.unwrap();
    advance(&f, 1);
    unauthenticated(resolve(&second, &c2).await);

    // A freeze through the first: the first refuses at once, the second once 5 seconds passed
    // since it last read the epoch (read it now).
    advance(&f, 5);
    resolve(&second, &sandbox_creds(&t.token)).await.unwrap();
    f.identity
        .agent_grants()
        .freeze(&admin(&f), "incident")
        .await
        .unwrap();
    unauthenticated(resolve(&f.identity, &sandbox_creds(&t.token)).await);
    resolve(&second, &sandbox_creds(&t.token)).await.unwrap();
    advance(&f, 4);
    resolve(&second, &sandbox_creds(&t.token)).await.unwrap();
    advance(&f, 1);
    unauthenticated(resolve(&second, &sandbox_creds(&t.token)).await);
}

#[tokio::test]
async fn debug_output_hides_secrets() {
    let f = seeded().await;
    let (_, t) = grant(&f, SANDBOX).await;
    let auth = ok(&f.identity, &t.token).await;
    let dump = format!("{auth:?} {t:?} {:?}", sandbox_creds(&t.token));
    assert!(!dump.contains(&t.token));
    assert!(!dump.contains("hrn_agt_"));
    let events = format!("{:?}", f.sink.events());
    assert!(!events.contains(&t.token));
}

/// A projects provider with isolation on: Tom is a member of Halcyon and Default.
struct TwoProjects;

const HALCYON: Uuid = Uuid::from_u128(0x0192_dddd_0000_7000_8000_0000_0000_0001);
const DEFAULT_P: Uuid = Uuid::from_u128(0x0192_dddd_0000_7000_8000_0000_0000_0002);

impl wrapt_identity::ProjectsProvider for TwoProjects {
    fn projects_for_many<'a>(
        &'a self,
        users: &'a [UserId],
    ) -> futures_core::future::BoxFuture<
        'a,
        Result<std::collections::HashMap<UserId, wrapt_identity::ProjectsView>, IdentityError>,
    > {
        Box::pin(async move {
            Ok(users
                .iter()
                .map(|u| {
                    (
                        *u,
                        wrapt_identity::ProjectsView {
                            isolation_on: true,
                            member_projects: vec![DEFAULT_P, HALCYON],
                            off: vec![],
                        },
                    )
                })
                .collect())
        })
    }

    fn resolve_slug<'a>(
        &'a self,
        slug: &'a str,
    ) -> futures_core::future::BoxFuture<'a, Result<Option<Uuid>, IdentityError>> {
        Box::pin(async move {
            Ok(match slug {
                "halcyon" => Some(HALCYON),
                "default" => Some(DEFAULT_P),
                _ => None,
            })
        })
    }

    fn on_user_created<'a>(
        &'a self,
        _tx: &'a mut Tx,
        _user: UserId,
        _requested: &'a [(Uuid, wrapt_identity::ProjectMemberRole)],
    ) -> futures_core::future::BoxFuture<'a, Result<(), IdentityError>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn a_grant_with_a_prj_scope_narrows_the_agent_to_that_project() {
    use wrapt_core::principal::ProjectSet;
    let f = seeded().await;
    f.identity
        .set_projects_provider(std::sync::Arc::new(TwoProjects));
    let mut narrow = new_grant(&f, TOM, SANDBOX);
    narrow.scopes.push("prj:halcyon".parse().unwrap());
    let (_, token) = grant_with(&f, &f.identity, narrow).await;
    let auth = ok(&f.identity, &token.token).await;
    let Authentication::Agent { principal, .. } = &auth else {
        panic!("expected an agent, got {auth:?}")
    };
    assert_eq!(principal.projects, ProjectSet::list([HALCYON]));
    // A grant without prj: keeps everything its owner reaches.
    let (_, plain) = grant_with(&f, &f.identity, new_grant(&f, TOM, "sb-fictional-2")).await;
    let auth = resolve(
        &f.identity,
        &creds(
            Listener::Sandbox,
            Some("sb-fictional-2"),
            Some(&plain.token),
        ),
    )
    .await
    .unwrap();
    let Authentication::Agent { principal, .. } = &auth else {
        panic!("expected an agent")
    };
    assert_eq!(principal.projects, ProjectSet::list([DEFAULT_P, HALCYON]));
}

/// Tom is a member of Halcyon only; isolation on (or off, per `on`).
struct HalcyonOnly {
    on: bool,
}

impl wrapt_identity::ProjectsProvider for HalcyonOnly {
    fn projects_for_many<'a>(
        &'a self,
        users: &'a [UserId],
    ) -> futures_core::future::BoxFuture<
        'a,
        Result<std::collections::HashMap<UserId, wrapt_identity::ProjectsView>, IdentityError>,
    > {
        Box::pin(async move {
            Ok(users
                .iter()
                .map(|u| {
                    (
                        *u,
                        wrapt_identity::ProjectsView {
                            isolation_on: self.on,
                            member_projects: if self.on && *u == TOM {
                                vec![HALCYON]
                            } else {
                                vec![]
                            },
                            off: vec![],
                        },
                    )
                })
                .collect())
        })
    }

    fn resolve_slug<'a>(
        &'a self,
        slug: &'a str,
    ) -> futures_core::future::BoxFuture<'a, Result<Option<Uuid>, IdentityError>> {
        Box::pin(async move {
            Ok(match slug {
                "halcyon" => Some(HALCYON),
                "default" => Some(DEFAULT_P),
                _ => None,
            })
        })
    }

    fn on_user_created<'a>(
        &'a self,
        _tx: &'a mut Tx,
        _user: UserId,
        _requested: &'a [(Uuid, wrapt_identity::ProjectMemberRole)],
    ) -> futures_core::future::BoxFuture<'a, Result<(), IdentityError>> {
        Box::pin(async { Ok(()) })
    }
}

async fn try_issue(f: &Fixture, grant: NewAgentGrant) -> Result<(), IdentityError> {
    let cx = member_cx(f, grant.on_behalf_of);
    let mut tx = Tx::begin(f.test.db(), SCHEMA, &cx).await.unwrap();
    let r = f.identity.agent_grants().issue(&mut tx, &cx, grant).await;
    match r {
        Ok(_) => {
            tx.commit().await.unwrap();
            Ok(())
        }
        Err(e) => {
            let _ = tx.rollback().await;
            Err(e)
        }
    }
}

#[tokio::test]
async fn a_bound_grant_reaches_exactly_its_project_and_a_prj_scope_for_another_leaves_none() {
    use wrapt_core::principal::ProjectSet;
    let f = seeded().await;
    f.identity
        .set_projects_provider(std::sync::Arc::new(TwoProjects));
    let mut bound = new_grant(&f, TOM, SANDBOX);
    bound.project_id = Some(HALCYON);
    let (_, token) = grant_with(&f, &f.identity, bound).await;
    let Authentication::Agent { principal, .. } = ok(&f.identity, &token.token).await else {
        panic!("expected an agent")
    };
    assert_eq!(principal.projects, ProjectSet::list([HALCYON]));
    assert_eq!(principal.agent.as_ref().unwrap().project, Some(HALCYON));

    // a `prj:` scope for another project: the intersection is empty
    let mut conflict = new_grant(&f, TOM, "sb-fictional-2");
    conflict.project_id = Some(HALCYON);
    conflict.scopes.push("prj:default".parse().unwrap());
    let (_, t2) = grant_with(&f, &f.identity, conflict).await;
    let c = creds(Listener::Sandbox, Some("sb-fictional-2"), Some(&t2.token));
    let Authentication::Agent { principal, .. } = resolve(&f.identity, &c).await.unwrap() else {
        panic!("expected an agent")
    };
    assert_eq!(principal.projects, ProjectSet::List(vec![]));

    // an unbound grant is unchanged
    let (_, t3) = grant_with(&f, &f.identity, new_grant(&f, TOM, "sb-fictional-3")).await;
    let c = creds(Listener::Sandbox, Some("sb-fictional-3"), Some(&t3.token));
    let Authentication::Agent { principal, .. } = resolve(&f.identity, &c).await.unwrap() else {
        panic!("expected an agent")
    };
    assert_eq!(principal.projects, ProjectSet::list([DEFAULT_P, HALCYON]));
}

#[tokio::test]
async fn issue_stores_the_project_and_refuses_one_the_user_is_not_a_member_of() {
    let f = seeded().await;
    f.identity
        .set_projects_provider(std::sync::Arc::new(HalcyonOnly { on: true }));
    let mut other = new_grant(&f, TOM, SANDBOX);
    other.project_id = Some(DEFAULT_P);
    let refused = try_issue(&f, other).await;
    assert!(
        matches!(refused, Err(IdentityError::Forbidden(_))),
        "{refused:?}"
    );
    let mut mine = new_grant(&f, TOM, SANDBOX);
    mine.project_id = Some(HALCYON);
    try_issue(&f, mine).await.unwrap();
    let stored: Option<Uuid> = sqlx::query_scalar(
        "SELECT project_id FROM identity.agent_grant WHERE sandbox_id = $1 AND revoked_at IS NULL",
    )
    .bind(SANDBOX)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(stored, Some(HALCYON));

    // a workspace admin may bind any project
    let mut admin = new_grant(&f, MAYA, "sb-fictional-admin");
    admin.project_id = Some(DEFAULT_P);
    let cx = admin_cx(&f, MAYA, 0);
    let mut tx = Tx::begin(f.test.db(), SCHEMA, &cx).await.unwrap();
    f.identity
        .agent_grants()
        .issue(&mut tx, &cx, admin)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn with_isolation_off_a_bound_grant_stays_unscoped_and_issue_enforces_nothing() {
    use wrapt_core::principal::ProjectSet;
    let f = seeded().await;
    f.identity
        .set_projects_provider(std::sync::Arc::new(HalcyonOnly { on: false }));
    let mut g = new_grant(&f, TOM, SANDBOX);
    g.project_id = Some(DEFAULT_P);
    let (_, token) = grant_with(&f, &f.identity, g).await;
    let Authentication::Agent { principal, .. } = ok(&f.identity, &token.token).await else {
        panic!("expected an agent")
    };
    assert_eq!(principal.projects, ProjectSet::Unscoped);
    // the grant still names its project, so the gateway can fill and check it
    assert_eq!(principal.agent.as_ref().unwrap().project, Some(DEFAULT_P));
}
