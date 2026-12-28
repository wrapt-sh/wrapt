//! The token of a service-tier plugin (PL8 amendment A1, ADR-0115): creation by the system or an
//! admin under the agent ceiling, resolution on the public listener by the `hrn_plg_` prefix only
//! (never on the sandbox listener), effective permissions re-read on every request (narrowing and
//! revocation are immediate), the plugin marker on the principal and the actor. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{Fixture, MAYA, TOM, admin_cx, fixture, member_cx, seeds};
use uuid::Uuid;
use wrapt_authz::{WriteDecision, agent_write_policy, require_admin};
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::auth::{Authorization, Credentials};
use wrapt_core::principal::{DataClass, PrincipalKind, Role, SYSTEM_USER_ID, Scope};
use wrapt_identity::{
    Authentication, IdentityError, Listener, PluginAccountSpec, plugin_token_is_well_formed,
};
use wrapt_testkit::system_ctx;

async fn seeded() -> Fixture {
    // `plugins` is a plugin module: the composition root registers it at start.
    wrapt_core::principal::register_plugin_module("plugins").unwrap();
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f
}

fn sys(f: &Fixture) -> Ctx {
    system_ctx(f.clock.clone())
}

fn scope(s: &str) -> Scope {
    s.parse().unwrap()
}

fn spec(plugin: &str, scopes: &[&str], classes: &[DataClass]) -> PluginAccountSpec {
    PluginAccountSpec {
        plugin_id: plugin.to_owned(),
        scopes: scopes.iter().map(|s| scope(s)).collect(),
        data_classes: classes.to_vec(),
        projects: vec![],
    }
}

fn creds(listener: Listener, token: &str) -> Credentials {
    Credentials {
        listener,
        session: None,
        authorization: Some(Authorization::Bearer(token.to_owned())),
        client_ip: None,
        sandbox: None,
    }
}

async fn resolve(f: &Fixture, token: &str) -> Result<Authentication, IdentityError> {
    f.identity.resolve(&creds(Listener::Public, token)).await
}

#[tokio::test]
async fn the_token_resolves_on_the_public_listener_to_a_plugin_principal_under_the_agent_ceiling() {
    let f = seeded().await;
    let made = f
        .identity
        .plugin_accounts()
        .create(
            &sys(&f),
            &spec(
                "acme-scoring",
                &["tasks:read", "tasks:write"],
                &[DataClass::Revenue],
            ),
        )
        .await
        .unwrap();
    assert!(made.token.starts_with("hrn_plg_"), "{}", made.token);
    assert!(plugin_token_is_well_formed(&made.token));
    assert!(made.token.starts_with(&made.token_prefix));
    assert!(!format!("{made:?}").contains(&made.token));

    let auth = resolve(&f, &made.token).await.unwrap();
    let Authentication::ServiceAccount {
        principal,
        account_id,
        ..
    } = &auth
    else {
        panic!("expected a service account, got {auth:?}");
    };
    assert_eq!(*account_id, made.account_id);
    assert_eq!(principal.kind, PrincipalKind::ServiceAccount);
    assert_eq!(principal.plugin_id.as_deref(), Some("acme-scoring"));
    assert_eq!(principal.user_id, SYSTEM_USER_ID);
    assert_eq!(principal.role, Role::Member);
    assert!(principal.data_classes.contains(DataClass::Revenue));
    let scopes = principal.scopes.as_ref().unwrap();
    assert!(scopes.iter().any(|s| *s == scope("tasks:write")));
    assert!(scopes.iter().any(|s| *s == scope("dc:revenue")));
    // The ceiling: writes are held for review (never applied), no admin.
    assert_eq!(
        agent_write_policy(principal, scope("tasks:write")),
        WriteDecision::Gate(wrapt_core::principal::PolicyMode::Review)
    );
    assert!(require_admin(principal).is_err());
    // The actor names the plugin.
    match auth.actor().unwrap() {
        Actor::Integration { integration, .. } => assert_eq!(integration, "plugin:acme-scoring"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_sandbox_listener_refuses_a_plugin_token() {
    let f = seeded().await;
    let made = f
        .identity
        .plugin_accounts()
        .create(&sys(&f), &spec("acme-scoring", &["tasks:read"], &[]))
        .await
        .unwrap();
    let r = f
        .identity
        .resolve(&creds(Listener::Sandbox, &made.token))
        .await;
    assert!(matches!(r, Err(IdentityError::Unauthenticated)), "{r:?}");
    // And a sandbox-only `hrn_sat_` style token is not accepted as a plugin token.
    let r = resolve(&f, "hrn_plg_not-a-real-token").await;
    assert!(matches!(r, Err(IdentityError::Unauthenticated)), "{r:?}");
}

#[tokio::test]
async fn narrowing_and_revocation_are_effective_on_the_next_request() {
    let f = seeded().await;
    let accounts = f.identity.plugin_accounts();
    let made = accounts
        .create(
            &sys(&f),
            &spec(
                "acme-scoring",
                &["tasks:read", "crm:read"],
                &[DataClass::Revenue, DataClass::CrmPii],
            ),
        )
        .await
        .unwrap();
    // Warm anything that might cache.
    resolve(&f, &made.token).await.unwrap();
    accounts
        .renarrow(
            &sys(&f),
            made.account_id,
            &spec("acme-scoring", &["tasks:read"], &[DataClass::Revenue]),
        )
        .await
        .unwrap();
    let Authentication::ServiceAccount { principal, .. } = resolve(&f, &made.token).await.unwrap()
    else {
        panic!()
    };
    let scopes = principal.scopes.as_ref().unwrap();
    assert!(scopes.iter().all(|s| *s != scope("crm:read")));
    assert!(!principal.data_classes.contains(DataClass::CrmPii));
    assert!(principal.data_classes.contains(DataClass::Revenue));
    accounts.revoke(&sys(&f), made.account_id).await.unwrap();
    let r = resolve(&f, &made.token).await;
    assert!(matches!(r, Err(IdentityError::Unauthenticated)), "{r:?}");
    // Revoking twice is a no-op; narrowing a revoked account is not found.
    accounts.revoke(&sys(&f), made.account_id).await.unwrap();
    let r = accounts
        .renarrow(&sys(&f), made.account_id, &spec("acme-scoring", &[], &[]))
        .await;
    assert!(matches!(r, Err(IdentityError::NotFound)), "{r:?}");
    // The name is free again: a second token for the plugin can be minted.
    accounts
        .create(&sys(&f), &spec("acme-scoring", &[], &[]))
        .await
        .unwrap();
}

#[tokio::test]
async fn the_ceiling_refuses_admin_plugin_sandbox_dc_and_secrets_scopes_at_creation() {
    let f = seeded().await;
    let accounts = f.identity.plugin_accounts();
    for bad in ["tasks:admin", "plugins:read", "sandbox:admin", "dc:revenue"] {
        let r = accounts
            .create(&sys(&f), &spec("acme-scoring", &[bad], &[]))
            .await;
        assert!(matches!(r, Err(IdentityError::Invalid(_))), "{bad}: {r:?}");
    }
    let r = accounts
        .create(&sys(&f), &spec("acme-scoring", &[], &[DataClass::Secrets]))
        .await;
    assert!(matches!(r, Err(IdentityError::Invalid(_))), "{r:?}");
}

#[tokio::test]
async fn only_the_system_or_an_admin_manages_plugin_accounts_and_a_plugin_has_one_live_account() {
    let f = seeded().await;
    let accounts = f.identity.plugin_accounts();
    let r = accounts
        .create(&member_cx(&f, TOM), &spec("acme-scoring", &[], &[]))
        .await;
    assert!(matches!(r, Err(IdentityError::Authz(_))), "{r:?}");
    accounts
        .create(&admin_cx(&f, MAYA, 60), &spec("acme-scoring", &[], &[]))
        .await
        .unwrap();
    let r = accounts
        .create(&sys(&f), &spec("acme-scoring", &[], &[]))
        .await;
    assert!(matches!(r, Err(IdentityError::Conflict(_))), "{r:?}");
    // A plugin account is not revocable through an unknown id.
    accounts.revoke(&sys(&f), Uuid::now_v7()).await.unwrap();
}

#[tokio::test]
async fn the_installing_admin_is_the_person_who_created_the_live_account() {
    let f = seeded().await;
    let accounts = f.identity.plugin_accounts();
    assert_eq!(
        accounts.installing_admin("acme-scoring").await.unwrap(),
        None
    );
    let made = accounts
        .create(
            &admin_cx(&f, MAYA, 60),
            &spec("acme-scoring", &["tasks:read"], &[]),
        )
        .await
        .unwrap();
    assert_eq!(
        accounts.installing_admin("acme-scoring").await.unwrap(),
        Some(MAYA.as_uuid())
    );
    // An account made by the system has no installing person; a revoked one has none either.
    accounts
        .create(&sys(&f), &spec("acme-other", &["tasks:read"], &[]))
        .await
        .unwrap();
    assert_eq!(accounts.installing_admin("acme-other").await.unwrap(), None);
    accounts.revoke(&sys(&f), made.account_id).await.unwrap();
    assert_eq!(
        accounts.installing_admin("acme-scoring").await.unwrap(),
        None
    );
}

/// A projects provider whose view of the system user carries off pairs for several projects.
struct OffFake {
    on: std::sync::atomic::AtomicBool,
    off: Vec<wrapt_core::principal::ModuleOff>,
}

impl wrapt_identity::ProjectsProvider for OffFake {
    fn projects_for_many<'a>(
        &'a self,
        users: &'a [wrapt_core::id::UserId],
    ) -> futures_core::future::BoxFuture<
        'a,
        Result<
            std::collections::HashMap<wrapt_core::id::UserId, wrapt_identity::ProjectsView>,
            IdentityError,
        >,
    > {
        Box::pin(async move {
            Ok(users
                .iter()
                .map(|u| {
                    (
                        *u,
                        wrapt_identity::ProjectsView {
                            isolation_on: self.on.load(std::sync::atomic::Ordering::SeqCst),
                            member_projects: vec![],
                            off: self.off.clone(),
                        },
                    )
                })
                .collect())
        })
    }

    fn resolve_slug<'a>(
        &'a self,
        _slug: &'a str,
    ) -> futures_core::future::BoxFuture<'a, Result<Option<Uuid>, IdentityError>> {
        Box::pin(async { Ok(None) })
    }

    fn on_user_created<'a>(
        &'a self,
        _tx: &'a mut wrapt_db::Tx,
        _user: wrapt_core::id::UserId,
        _requested: &'a [(Uuid, wrapt_identity::ProjectMemberRole)],
    ) -> futures_core::future::BoxFuture<'a, Result<(), IdentityError>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn the_plugin_principal_carries_only_the_off_pairs_of_its_projects_and_only_while_isolation_is_on()
 {
    use wrapt_core::principal::ModuleOff;
    let mine = Uuid::from_u128(0x0192_dddd_0000_7000_8000_0000_0000_0011);
    let other = Uuid::from_u128(0x0192_dddd_0000_7000_8000_0000_0000_0012);
    let pair = |m: &str, p: Uuid| ModuleOff {
        module: m.to_owned(),
        project: p,
    };
    let f = seeded().await;
    let fake = std::sync::Arc::new(OffFake {
        on: std::sync::atomic::AtomicBool::new(true),
        off: vec![
            pair("acme-scoring", mine),
            pair("tasks", mine),
            pair("acme-scoring", other),
            pair("notes", other),
        ],
    });
    f.identity.set_projects_provider(fake.clone());
    let mut s = spec("acme-scoring", &["tasks:read"], &[]);
    s.projects = vec![mine];
    let made = f
        .identity
        .plugin_accounts()
        .create(&sys(&f), &s)
        .await
        .unwrap();

    let Authentication::ServiceAccount { principal, .. } = resolve(&f, &made.token).await.unwrap()
    else {
        panic!("expected a service account");
    };
    let mut got = principal.modules_off.clone();
    got.sort_by(|a, b| a.module.cmp(&b.module));
    assert_eq!(
        got,
        vec![pair("acme-scoring", mine), pair("tasks", mine)],
        "only the off pairs of the plugin's own projects"
    );

    fake.on.store(false, std::sync::atomic::Ordering::SeqCst);
    let Authentication::ServiceAccount { principal, .. } = resolve(&f, &made.token).await.unwrap()
    else {
        panic!("expected a service account");
    };
    assert!(
        principal.modules_off.is_empty(),
        "nothing is applied while isolation is off"
    );
}

#[tokio::test]
async fn a_plugin_switched_off_in_a_project_loses_that_project_while_isolation_is_on() {
    use wrapt_core::principal::{ModuleOff, ProjectSet};
    let p1 = Uuid::from_u128(0x0192_dddd_0000_7000_8000_0000_0000_0021);
    let p2 = Uuid::from_u128(0x0192_dddd_0000_7000_8000_0000_0000_0022);
    let pair = |m: &str, p: Uuid| ModuleOff {
        module: m.to_owned(),
        project: p,
    };
    let f = seeded().await;
    let fake = std::sync::Arc::new(OffFake {
        on: std::sync::atomic::AtomicBool::new(true),
        off: vec![pair("acme-scoring", p1), pair("tasks", p2)],
    });
    f.identity.set_projects_provider(fake.clone());
    let mut s = spec("acme-scoring", &["tasks:read"], &[]);
    s.projects = vec![p1, p2];
    let made = f
        .identity
        .plugin_accounts()
        .create(&sys(&f), &s)
        .await
        .unwrap();

    let Authentication::ServiceAccount { principal, .. } = resolve(&f, &made.token).await.unwrap()
    else {
        panic!("expected a service account");
    };
    // The layer Tasks checks: `principal.projects.contains(resource project)`.
    assert!(
        !principal.projects.contains(p1),
        "a plugin that is off in P1 must not reach P1"
    );
    assert!(principal.projects.contains(p2));
    assert_eq!(principal.projects, ProjectSet::list([p2]));
    let mut got = principal.modules_off.clone();
    got.sort_by(|a, b| a.module.cmp(&b.module));
    assert_eq!(
        got,
        vec![pair("acme-scoring", p1), pair("tasks", p2)],
        "the off pairs stay"
    );

    fake.on.store(false, std::sync::atomic::Ordering::SeqCst);
    let Authentication::ServiceAccount { principal, .. } = resolve(&f, &made.token).await.unwrap()
    else {
        panic!("expected a service account");
    };
    assert_eq!(principal.projects, ProjectSet::Unscoped);
}

/// A plugin account may read the Directory and set its own fields there; only its administrators
/// hold more, and no other kind of token holds either yet.
#[tokio::test]
async fn a_plugin_account_holds_directory_read_and_write_never_admin() {
    let f = seeded().await;
    let accounts = f.identity.plugin_accounts();
    let made = accounts
        .create(
            &sys(&f),
            &spec("acme-scoring", &["directory:read", "directory:write"], &[]),
        )
        .await
        .unwrap();
    let Authentication::ServiceAccount { principal, .. } = resolve(&f, &made.token).await.unwrap()
    else {
        panic!("expected a service account");
    };
    let scopes = principal.scopes.clone().unwrap();
    assert!(scopes.opens_module("directory", wrapt_core::principal::ScopeLevel::Write));
    assert!(!scopes.opens_module("crm", wrapt_core::principal::ScopeLevel::Read));
    let r = accounts
        .create(&sys(&f), &spec("acme-other", &["directory:admin"], &[]))
        .await;
    assert!(matches!(r, Err(IdentityError::Invalid(_))), "{r:?}");
}
