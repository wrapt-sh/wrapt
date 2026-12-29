//! The projects provider (ADR-0112, PJ1a T4): principal construction with and without
//! isolation, `prj:` token narrowing, the 30 s cache with its eviction entry points, the batch
//! path and the new-user hook. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures_core::future::BoxFuture;
use support::{MAYA, TOM, ZOE, authenticate, bearer, fixture, google, member_cx, seeds, sign_in};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{ModuleOff, PrincipalKind, ProjectSet, Scope};
use wrapt_db::Tx;
use wrapt_identity::{
    Authentication, CreatePat, IdentityError, ProjectMemberRole, ProjectsProvider, ProjectsView,
};

const HALCYON: Uuid = Uuid::from_u128(0x0192_dddd_0000_7000_8000_0000_0000_0001);
const DEFAULT: Uuid = Uuid::from_u128(0x0192_dddd_0000_7000_8000_0000_0000_0002);
const OTHER: Uuid = Uuid::from_u128(0x0192_dddd_0000_7000_8000_0000_0000_0003);

#[derive(Default)]
struct Fake {
    on: AtomicBool,
    members: Mutex<HashMap<UserId, Vec<Uuid>>>,
    off: Mutex<Vec<ModuleOff>>,
    created: Mutex<Vec<(UserId, bool, usize)>>,
    fail_create: AtomicBool,
    many_calls: Mutex<usize>,
}

impl Fake {
    fn set_members(&self, user: UserId, ids: &[Uuid]) {
        self.members.lock().unwrap().insert(user, ids.to_vec());
    }
}

impl ProjectsProvider for Fake {
    fn projects_for_many<'a>(
        &'a self,
        users: &'a [UserId],
    ) -> BoxFuture<'a, Result<HashMap<UserId, ProjectsView>, IdentityError>> {
        Box::pin(async move {
            *self.many_calls.lock().unwrap() += 1;
            let members = self.members.lock().unwrap();
            Ok(users
                .iter()
                .map(|u| {
                    (
                        *u,
                        ProjectsView {
                            isolation_on: self.on.load(Ordering::SeqCst),
                            member_projects: members.get(u).cloned().unwrap_or_default(),
                            off: self.off.lock().unwrap().clone(),
                        },
                    )
                })
                .collect())
        })
    }

    fn resolve_slug<'a>(
        &'a self,
        slug: &'a str,
    ) -> BoxFuture<'a, Result<Option<Uuid>, IdentityError>> {
        Box::pin(async move {
            Ok(match slug {
                "halcyon" => Some(HALCYON),
                "default" => Some(DEFAULT),
                _ => None,
            })
        })
    }

    fn on_user_created<'a>(
        &'a self,
        tx: &'a mut Tx,
        user: UserId,
        requested: &'a [(Uuid, ProjectMemberRole)],
    ) -> BoxFuture<'a, Result<(), IdentityError>> {
        Box::pin(async move {
            let visible: bool = sqlx::query_scalar(
                r#"SELECT EXISTS (SELECT 1 FROM identity."user" WHERE id = $1)"#,
            )
            .bind(user.as_uuid())
            .fetch_one(&mut **tx)
            .await?;
            self.created
                .lock()
                .unwrap()
                .push((user, visible, requested.len()));
            if self.fail_create.load(Ordering::SeqCst) {
                return Err(IdentityError::Internal("the provider failed"));
            }
            Ok(())
        })
    }
}

async fn setup() -> (support::Fixture, Arc<Fake>) {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let fake = Arc::new(Fake::default());
    f.identity.set_projects_provider(fake.clone());
    (f, fake)
}

async fn projects_of(f: &support::Fixture, user: UserId) -> (ProjectSet, Vec<ModuleOff>) {
    let p = f
        .identity
        .principal_for(user, PrincipalKind::Session)
        .await
        .unwrap()
        .unwrap();
    (p.projects, p.modules_off)
}

#[tokio::test]
async fn without_a_provider_every_principal_is_unscoped() {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    for u in [MAYA, TOM] {
        assert_eq!(projects_of(&f, u).await, (ProjectSet::Unscoped, vec![]));
    }
}

#[tokio::test]
async fn isolation_off_leaves_members_and_admins_unscoped() {
    let (f, fake) = setup().await;
    fake.set_members(TOM, &[HALCYON]);
    for u in [MAYA, TOM] {
        assert_eq!(projects_of(&f, u).await, (ProjectSet::Unscoped, vec![]));
    }
}

#[tokio::test]
async fn isolation_on_gives_admins_all_and_members_their_projects() {
    let (f, fake) = setup().await;
    fake.on.store(true, Ordering::SeqCst);
    let off = ModuleOff {
        module: "crm".into(),
        project: HALCYON,
    };
    fake.off.lock().unwrap().push(off.clone());
    fake.set_members(TOM, &[HALCYON, DEFAULT, HALCYON]);
    assert_eq!(
        projects_of(&f, MAYA).await,
        (ProjectSet::All, vec![off.clone()])
    );
    assert_eq!(
        projects_of(&f, TOM).await,
        (ProjectSet::list([DEFAULT, HALCYON]), vec![off])
    );
    // a member of no project reaches nothing, not everything
    fake.members.lock().unwrap().clear();
    f.identity.evict_projects_all();
    assert_eq!(projects_of(&f, TOM).await.0, ProjectSet::List(vec![]));
}

#[tokio::test]
async fn batch_path_equals_the_single_path_with_one_provider_call() {
    let (f, fake) = setup().await;
    fake.on.store(true, Ordering::SeqCst);
    fake.set_members(TOM, &[HALCYON]);
    let single: Vec<_> = {
        let mut v = Vec::new();
        for u in [MAYA, TOM, ZOE] {
            v.push(
                f.identity
                    .principal_for(u, PrincipalKind::Session)
                    .await
                    .unwrap(),
            );
        }
        v
    };
    let before = *fake.many_calls.lock().unwrap();
    let many = f
        .identity
        .principals_for(&[MAYA, TOM, ZOE], PrincipalKind::Session)
        .await
        .unwrap();
    assert_eq!(*fake.many_calls.lock().unwrap(), before + 1);
    for (u, want) in [MAYA, TOM, ZOE].into_iter().zip(single) {
        assert_eq!(many[&u], want);
    }
}

async fn pat_with(f: &support::Fixture, user: UserId, scopes: &[&str]) -> String {
    f.identity
        .tokens()
        .create(
            &member_cx(f, user),
            CreatePat {
                name: "t".to_owned(),
                scopes: Some(scopes.iter().map(|s| s.parse::<Scope>().unwrap()).collect()),
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token
}

async fn token_projects(f: &support::Fixture, token: &str) -> ProjectSet {
    authenticate(&f.identity, &bearer(token))
        .await
        .unwrap()
        .principal()
        .unwrap()
        .projects
        .clone()
}

#[tokio::test]
async fn a_prj_scoped_token_gets_the_intersection() {
    let (f, fake) = setup().await;
    fake.on.store(true, Ordering::SeqCst);
    fake.set_members(TOM, &[DEFAULT, HALCYON]);
    fake.set_members(MAYA, &[]);
    let one = pat_with(&f, TOM, &["harness:read", "prj:halcyon"]).await;
    assert_eq!(token_projects(&f, &one).await, ProjectSet::list([HALCYON]));
    let unknown = pat_with(&f, TOM, &["harness:read", "prj:nowhere"]).await;
    assert_eq!(token_projects(&f, &unknown).await, ProjectSet::List(vec![]));
    let both = pat_with(&f, TOM, &["harness:read", "prj:halcyon", "prj:default"]).await;
    assert_eq!(
        token_projects(&f, &both).await,
        ProjectSet::list([DEFAULT, HALCYON])
    );
    // a token never widens: a member not in the project gets nothing
    fake.set_members(TOM, &[DEFAULT]);
    f.identity.evict_projects_for(TOM);
    assert_eq!(token_projects(&f, &one).await, ProjectSet::List(vec![]));
    // an admin's All becomes the named list
    let admin = pat_with(&f, MAYA, &["harness:read", "prj:halcyon"]).await;
    assert_eq!(
        token_projects(&f, &admin).await,
        ProjectSet::list([HALCYON])
    );
    // an unscoped token keeps the user's projects
    let plain = pat_with(&f, TOM, &["harness:read"]).await;
    assert_eq!(
        token_projects(&f, &plain).await,
        ProjectSet::list([DEFAULT])
    );
}

#[tokio::test]
async fn isolation_off_ignores_prj_scopes() {
    let (f, _fake) = setup().await;
    let t = pat_with(&f, TOM, &["harness:read", "prj:halcyon"]).await;
    assert_eq!(token_projects(&f, &t).await, ProjectSet::Unscoped);
}

#[tokio::test]
async fn the_cache_serves_a_stale_set_until_the_eviction_entry_point_runs() {
    let (f, fake) = setup().await;
    fake.on.store(true, Ordering::SeqCst);
    fake.set_members(TOM, &[DEFAULT]);
    let s = sign_in(&f, TOM).await;
    let h = support::cookie_headers(&s.set_cookie);
    let projects = |a: Authentication| a.principal().unwrap().projects.clone();
    assert_eq!(
        projects(authenticate(&f.identity, &h).await.unwrap()),
        ProjectSet::list([DEFAULT])
    );
    fake.set_members(TOM, &[DEFAULT, HALCYON]);
    assert_eq!(
        projects(authenticate(&f.identity, &h).await.unwrap()),
        ProjectSet::list([DEFAULT]),
        "stale within the 30 seconds"
    );
    f.identity.evict_projects_for(MAYA);
    assert_eq!(
        projects(authenticate(&f.identity, &h).await.unwrap()),
        ProjectSet::list([DEFAULT]),
        "another user's eviction changes nothing"
    );
    f.identity.evict_projects_for(TOM);
    assert_eq!(
        projects(authenticate(&f.identity, &h).await.unwrap()),
        ProjectSet::list([DEFAULT, HALCYON])
    );
    fake.set_members(TOM, &[OTHER]);
    f.identity.evict_projects_all();
    assert_eq!(
        projects(authenticate(&f.identity, &h).await.unwrap()),
        ProjectSet::list([OTHER])
    );
}

#[tokio::test]
async fn the_created_user_hook_runs_in_the_creating_transaction() {
    let (f, fake) = setup().await;
    let user = support::provision_invited(&f, &google("sub-new", "newcomer@wrapt.example"))
        .await
        .unwrap();
    let calls = fake.created.lock().unwrap().clone();
    // a user in the same transaction is visible to the hook; the requested list is empty
    assert_eq!(calls, vec![(user.id, true, 0)]);
}

#[tokio::test]
async fn a_failing_hook_rolls_the_user_back() {
    let (f, fake) = setup().await;
    fake.fail_create.store(true, Ordering::SeqCst);
    let err = support::provision_invited(&f, &google("sub-new", "newcomer@wrapt.example")).await;
    assert!(matches!(err, Err(IdentityError::Internal(_))), "{err:?}");
    let n: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM identity."user" WHERE email = 'newcomer@wrapt.example'"#,
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(n, 0, "the creation was rolled back with the failed hook");
}

/// The plugins that are not enabled reach every principal: a person's, a token's and a service
/// plugin's, and a new answer counts as soon as the cached credentials are dropped.
#[tokio::test]
async fn a_disabled_plugin_is_on_every_principal() {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let of = |kind| {
        let identity = f.identity.clone();
        async move {
            let p = identity.principal_for(MAYA, kind).await.unwrap().unwrap();
            p.sources_off
        }
    };
    assert_eq!(of(PrincipalKind::Session).await, None, "nobody answers");
    let answer = Arc::new(Mutex::new(None::<Vec<String>>));
    let source = answer.clone();
    f.identity
        .set_sources_off(Arc::new(move || source.lock().unwrap().clone()));
    assert_eq!(of(PrincipalKind::Session).await, None, "not known yet");
    *answer.lock().unwrap() = Some(vec!["crm".to_owned()]);
    for kind in [
        PrincipalKind::Session,
        PrincipalKind::Pat,
        PrincipalKind::Agent,
    ] {
        assert_eq!(of(kind).await, Some(vec!["crm".to_owned()]), "{kind:?}");
    }
}
